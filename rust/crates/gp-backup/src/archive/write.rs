//! Writing an archive: the manifest first, then each source folder or file under its leaf name.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::{check_available, failed, ArchiveReport, MANIFEST_NAME};
use crate::types::{BackupError, Format, Level};

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// One source folder or file, stored under `leaf`. `exclude` holds names as the settings give them (`Logs`,
/// `*.tmp`); each becomes `leaf/<name>` when matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSpec {
    pub leaf: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub exclude: Vec<String>,
}

/// Writes `out_partial` with the manifest and every spec. On failure the partial file is removed. The caller renames
/// it once the archive has been read back.
pub fn create_archive(
    out_partial: &Path,
    format: Format,
    level: Level,
    manifest_json: &[u8],
    specs: &[ArchiveSpec],
) -> Result<ArchiveReport, BackupError> {
    check_available(format)?;
    let result = write_all(out_partial, format, level, manifest_json, specs);
    if result.is_err() {
        let _ = fs::remove_file(out_partial);
    }
    result
}

fn write_all(
    out_partial: &Path,
    format: Format,
    level: Level,
    manifest_json: &[u8],
    specs: &[ArchiveSpec],
) -> Result<ArchiveReport, BackupError> {
    let mut out = Writer::open(out_partial, format, level)?;
    let manifest_len = u64::try_from(manifest_json.len()).unwrap_or(u64::MAX);
    out.add_file(MANIFEST_NAME, manifest_len, 0, &mut &manifest_json[..])?;
    for spec in specs {
        add_spec(&mut out, spec)?;
    }
    out.finish()
}

/// One archive being written. Zip uses the `zip` crate; zstd and xz wrap a tar stream.
pub(crate) struct Writer {
    sink: Sink,
    report: ArchiveReport,
}

enum Sink {
    Zip {
        zip: zip::ZipWriter<BufWriter<File>>,
        options: zip::write::SimpleFileOptions,
    },
    #[cfg(feature = "native-compression")]
    Tar(tar::Builder<Encoder>),
}

/// The compressor under a tar stream.
#[cfg(feature = "native-compression")]
pub(crate) enum Encoder {
    Zstd(zstd::stream::write::Encoder<'static, BufWriter<File>>),
    Xz(xz2::write::XzEncoder<BufWriter<File>>),
}

#[cfg(feature = "native-compression")]
impl Write for Encoder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Zstd(encoder) => encoder.write(buf),
            Self::Xz(encoder) => encoder.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Zstd(encoder) => encoder.flush(),
            Self::Xz(encoder) => encoder.flush(),
        }
    }
}

#[cfg(feature = "native-compression")]
impl Encoder {
    /// Ends the compressed stream and flushes the file.
    fn finish(self) -> io::Result<()> {
        match self {
            Self::Zstd(encoder) => encoder.finish()?.flush(),
            Self::Xz(encoder) => encoder.finish()?.flush(),
        }
    }
}

impl Writer {
    pub(crate) fn open(out: &Path, format: Format, level: Level) -> Result<Self, BackupError> {
        check_available(format)?;
        let file = File::create(out).map_err(|e| failed("could not create the archive", e))?;
        let buffer = BufWriter::new(file);
        let sink = match format {
            Format::Zip => {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .compression_level(Some(i64::from(level.number(format))))
                    .large_file(true);
                Sink::Zip {
                    zip: zip::ZipWriter::new(buffer),
                    options,
                }
            }
            #[cfg(feature = "native-compression")]
            Format::Zstd => {
                let encoder = zstd::stream::write::Encoder::new(buffer, level.number(format))
                    .map_err(|e| failed("could not start the zstd stream", e))?;
                Sink::Tar(tar::Builder::new(Encoder::Zstd(encoder)))
            }
            #[cfg(feature = "native-compression")]
            Format::Xz => {
                let encoder = xz2::write::XzEncoder::new(buffer, level.number(format) as u32);
                Sink::Tar(tar::Builder::new(Encoder::Xz(encoder)))
            }
            #[cfg(not(feature = "native-compression"))]
            Format::Zstd | Format::Xz => return Err(super::unavailable()),
        };
        Ok(Self {
            sink,
            report: ArchiveReport::default(),
        })
    }

    /// Adds a file. `data` must give exactly `size` bytes.
    pub(crate) fn add_file(
        &mut self,
        name: &str,
        size: u64,
        mtime: u64,
        data: &mut dyn Read,
    ) -> Result<(), BackupError> {
        match &mut self.sink {
            Sink::Zip { zip, options } => {
                zip.start_file(name, *options)
                    .map_err(|e| failed(&format!("could not add {name}"), e))?;
                let copied = io::copy(&mut data.take(size), zip)
                    .map_err(|e| failed(&format!("could not write {name}"), e))?;
                if copied != size {
                    return Err(changed(name));
                }
            }
            #[cfg(feature = "native-compression")]
            Sink::Tar(builder) => {
                pax_path(builder, name).map_err(|e| failed(&format!("could not add {name}"), e))?;
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(size);
                header.set_mode(0o644);
                header.set_mtime(mtime);
                builder
                    .append_data(&mut header, name, data.take(size))
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::UnexpectedEof {
                            changed(name)
                        } else {
                            failed(&format!("could not write {name}"), e)
                        }
                    })?;
            }
        }
        self.report.files += 1;
        self.report.bytes += size;
        Ok(())
    }

    /// Adds a folder. `name` ends with `/`.
    pub(crate) fn add_dir(&mut self, name: &str, mtime: u64) -> Result<(), BackupError> {
        match &mut self.sink {
            Sink::Zip { zip, options } => {
                zip.add_directory(name, *options)
                    .map_err(|e| failed(&format!("could not add {name}"), e))?;
            }
            #[cfg(feature = "native-compression")]
            Sink::Tar(builder) => {
                pax_path(builder, name).map_err(|e| failed(&format!("could not add {name}"), e))?;
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_mode(0o755);
                header.set_mtime(mtime);
                builder
                    .append_data(&mut header, name, io::empty())
                    .map_err(|e| failed(&format!("could not add {name}"), e))?;
            }
        }
        self.report.dirs += 1;
        Ok(())
    }

    /// Finishes the archive and flushes it to disk.
    pub(crate) fn finish(self) -> Result<ArchiveReport, BackupError> {
        match self.sink {
            Sink::Zip { zip, .. } => {
                let mut buffer = zip
                    .finish()
                    .map_err(|e| failed("could not finish the archive", e))?;
                buffer
                    .flush()
                    .map_err(|e| failed("could not finish the archive", e))?;
            }
            #[cfg(feature = "native-compression")]
            Sink::Tar(mut builder) => {
                builder
                    .finish()
                    .map_err(|e| failed("could not finish the archive", e))?;
                let encoder = builder
                    .into_inner()
                    .map_err(|e| failed("could not finish the archive", e))?;
                encoder
                    .finish()
                    .map_err(|e| failed("could not finish the archive", e))?;
            }
        }
        Ok(self.report)
    }
}

/// bsdtar reads a plain tar name in the ANSI code page, so a name with non-ASCII letters gets a PAX `path` record
/// (UTF-8) in front of it. Node's reader then sees the same name as the manifest holds.
#[cfg(feature = "native-compression")]
fn pax_path(builder: &mut tar::Builder<Encoder>, name: &str) -> io::Result<()> {
    if name.is_ascii() {
        return Ok(());
    }
    let record = pax_record("path", name.as_bytes());
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::XHeader);
    header.set_size(u64::try_from(record.len()).unwrap_or(u64::MAX));
    header.set_mode(0o644);
    builder.append_data(&mut header, "PaxHeader/entry", &record[..])
}

/// One PAX record, `<length> <key>=<value>\n`, where the length counts the whole record, its own digits included.
#[cfg(feature = "native-compression")]
fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    let body = 1 + key.len() + 1 + value.len() + 1;
    let mut total = body;
    loop {
        let next = body + total.to_string().len();
        if next == total {
            break;
        }
        total = next;
    }
    let mut record = format!("{total} {key}=").into_bytes();
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

fn changed(name: &str) -> BackupError {
    failed(
        &format!("{name} changed while it was being backed up"),
        "the file's size is not what was read",
    )
}

fn add_spec(out: &mut Writer, spec: &ArchiveSpec) -> Result<(), BackupError> {
    let metadata = fs::symlink_metadata(&spec.path)
        .map_err(|e| failed(&format!("could not read {}", spec.path.display()), e))?;
    if is_link_like(&metadata) {
        return Err(failed(
            &spec.path.display().to_string(),
            "is a link or reparse point, which is never followed",
        ));
    }
    let patterns: Vec<String> = spec
        .exclude
        .iter()
        .map(|name| format!("{}/{}", spec.leaf, name))
        .collect();
    let mtime = mtime_of(&metadata);
    if spec.is_dir {
        out.add_dir(&format!("{}/", spec.leaf), mtime)?;
        walk_dir(out, &spec.path, &spec.leaf, &patterns)
    } else {
        let mut file = File::open(&spec.path)
            .map_err(|e| failed(&format!("could not open {}", spec.path.display()), e))?;
        out.add_file(&spec.leaf, metadata.len(), mtime, &mut file)
    }
}

/// Walks a folder in name order. Links are skipped, so nothing outside the folder is copied; the names are never
/// followed. Excluded names are not entered.
fn walk_dir(
    out: &mut Writer,
    dir: &Path,
    prefix: &str,
    patterns: &[String],
) -> Result<(), BackupError> {
    let mut children = Vec::new();
    for entry in
        fs::read_dir(dir).map_err(|e| failed(&format!("could not read {}", dir.display()), e))?
    {
        children.push(entry.map_err(|e| failed(&format!("could not read {}", dir.display()), e))?);
    }
    children.sort_by_key(|child| child.file_name());
    for child in children {
        let file_name = child.file_name();
        let Some(name) = file_name.to_str() else {
            return Err(failed(
                &format!("a name in {} is not valid text", dir.display()),
                "it can't be stored in an archive",
            ));
        };
        let entry_name = format!("{prefix}/{name}");
        if excluded(&entry_name, patterns) {
            continue;
        }
        let path = child.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|e| failed(&format!("could not read {}", path.display()), e))?;
        if is_link_like(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            out.add_dir(&format!("{entry_name}/"), mtime_of(&metadata))?;
            walk_dir(out, &path, &entry_name, patterns)?;
        } else if metadata.is_file() {
            let mut file = File::open(&path)
                .map_err(|e| failed(&format!("could not open {}", path.display()), e))?;
            out.add_file(&entry_name, metadata.len(), mtime_of(&metadata), &mut file)?;
        }
    }
    Ok(())
}

/// True when an entry matches one of the `leaf/name` patterns, as a whole name or from any component on. Patterns
/// are matched with `*` and `?` (case-sensitive, `*` also crosses `/`).
pub(crate) fn excluded(name: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        glob_match(pattern.as_bytes(), name.as_bytes())
            || name
                .match_indices('/')
                .any(|(at, _)| glob_match(pattern.as_bytes(), &name.as_bytes()[at + 1..]))
    })
}

/// `*` matches any run of bytes, `?` one byte. Everything else matches itself.
pub(crate) fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<usize> = None;
    let mut resume = 0;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if let Some(at) = star {
            p = at + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

fn mtime_of(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs())
}

/// A symbolic link, or on Windows a reparse point such as a junction.
#[cfg(windows)]
pub(crate) fn is_link_like(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// A symbolic link.
#[cfg(not(windows))]
pub(crate) fn is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn glob_star_crosses_separators_and_question_mark_is_one_byte() {
        assert!(glob_match(
            b"world/*DistantHorizons*",
            b"world/data/DistantHorizons.sqlite"
        ));
        assert!(glob_match(b"a?c", b"abc"));
        assert!(!glob_match(b"a?c", b"ac"));
        assert!(glob_match(b"*", b""));
        assert!(glob_match(b"a*b*c", b"aXXbYYc"));
        assert!(!glob_match(b"a*b*c", b"aXXbYY"));
        assert!(!glob_match(b"Logs", b"logs"));
    }

    #[test]
    fn exclusion_matches_the_name_or_a_component_on() {
        let patterns = vec!["Saved/Logs".to_owned(), "Saved/*.tmp".to_owned()];
        assert!(excluded("Saved/Logs", &patterns));
        assert!(!excluded("Saved/Logs/game.log", &patterns));
        assert!(excluded("Saved/x.tmp", &patterns));
        assert!(!excluded("Saved/Config/x.ini", &patterns));
        assert!(excluded("Saved/Other/Saved/Logs", &patterns));
    }
}
