use std::fs::{self, DirEntry, File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use crate::error::ArchiveError;
use crate::fsutil::is_link_like;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZipOptions {
    /// Paths relative to the source folder, '/' separated, to leave out together with everything under them.
    /// Each one that matches is listed in [`ZipReport::excluded`].
    pub exclude: Vec<String>,
}

/// Everything [`create_zip`] met. Nothing is dropped without being listed here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZipReport {
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
    /// Paths left out because of [`ZipOptions::exclude`] (or because they are the archive being written).
    pub excluded: Vec<String>,
    /// Symbolic links and Windows reparse points. They are never followed and never recorded.
    pub skipped_links: Vec<String>,
    /// Devices, pipes and sockets. Not recorded.
    pub skipped_specials: Vec<String>,
}

/// Writes the folder `src_dir` as a zip at `out_path`, with zip64 structures and UTF-8 names.
///
/// `out_path` must not exist (it is created exclusively). Symbolic links are never followed; each one is listed in
/// [`ZipReport::skipped_links`]. On error the partly written archive is removed.
pub fn create_zip(
    src_dir: &Path,
    out_path: &Path,
    opts: &ZipOptions,
) -> Result<ZipReport, ArchiveError> {
    if !fs::metadata(src_dir)?.is_dir() {
        return Err(ArchiveError::InvalidSource(format!(
            "{} is not a folder",
            src_dir.display()
        )));
    }
    let out_name = out_path.file_name().ok_or_else(|| {
        ArchiveError::InvalidSource(format!("{} has no file name", out_path.display()))
    })?;
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let out_abs = fs::canonicalize(parent)?.join(out_name);

    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out_path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(ArchiveError::AlreadyExists {
                name: out_path.display().to_string(),
            });
        }
        Err(e) => return Err(e.into()),
    };
    let mut writer = zip::ZipWriter::new(file);
    let mut report = ZipReport::default();
    if let Err(e) = write_tree(&mut writer, src_dir, "", &out_abs, opts, &mut report) {
        drop(writer);
        let _ = fs::remove_file(out_path);
        return Err(e);
    }
    match writer.finish() {
        Ok(file) => {
            drop(file);
            Ok(report)
        }
        Err(e) => {
            let _ = fs::remove_file(out_path);
            Err(e.into())
        }
    }
}

fn write_tree(
    writer: &mut zip::ZipWriter<File>,
    dir: &Path,
    prefix: &str,
    out_abs: &Path,
    opts: &ZipOptions,
    report: &mut ZipReport,
) -> Result<(), ArchiveError> {
    let mut children: Vec<DirEntry> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    children.sort_by_key(|child| child.file_name());
    for child in children {
        let name = child.file_name().into_string().map_err(|raw| {
            ArchiveError::Unsupported(format!("file name is not UTF-8: {}", raw.to_string_lossy()))
        })?;
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if opts.exclude.iter().any(|ex| {
            rel == *ex
                || rel
                    .strip_prefix(ex.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        }) {
            report.excluded.push(rel);
            continue;
        }
        let path = child.path();
        let md = fs::symlink_metadata(&path)?;
        if is_link_like(&md) {
            report.skipped_links.push(rel);
        } else if md.is_dir() {
            writer.add_directory(format!("{rel}/"), file_options(&md))?;
            report.directories += 1;
            write_tree(writer, &path, &rel, out_abs, opts, report)?;
        } else if md.is_file() {
            if fs::canonicalize(&path)? == out_abs {
                report.excluded.push(rel);
                continue;
            }
            writer.start_file(rel.as_str(), file_options(&md))?;
            let mut source = File::open(&path)?;
            let copied = io::copy(&mut source, &mut *writer)?;
            report.files += 1;
            report.bytes = report.bytes.saturating_add(copied);
        } else {
            report.skipped_specials.push(rel);
        }
    }
    Ok(())
}

fn file_options(md: &Metadata) -> SimpleFileOptions {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    with_mode(options, md)
}

#[cfg(unix)]
fn with_mode(options: SimpleFileOptions, md: &Metadata) -> SimpleFileOptions {
    use std::os::unix::fs::PermissionsExt;
    options.unix_permissions(md.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn with_mode(options: SimpleFileOptions, _md: &Metadata) -> SimpleFileOptions {
    options
}
