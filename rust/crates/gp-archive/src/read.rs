use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::detect::{detect, Format};
use crate::error::ArchiveError;
use crate::names::{decode_legacy_name, decode_name};

const S_IFMT: u32 = 0o170_000;
const S_IFIFO: u32 = 0o010_000;
const S_IFCHR: u32 = 0o020_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFBLK: u32 = 0o060_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFSOCK: u32 = 0o140_000;
const UTF8_FLAG: u16 = 1 << 11;
/// Offset of the general purpose bit flags inside a zip central directory header.
const CENTRAL_FLAGS_AT: u64 = 8;

/// What an entry is. Everything except `File` and `Directory` is refused by extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Hardlink,
    Device,
    Fifo,
    Other,
}

impl EntryKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Symlink => "symbolic link",
            Self::Hardlink => "hard link",
            Self::Device => "device",
            Self::Fifo => "pipe",
            Self::Other => "special file",
        }
    }

    pub fn is_refused(self) -> bool {
        !matches!(self, Self::File | Self::Directory)
    }
}

/// One entry as the archive declares it. Sizes are what the archive claims: extraction counts real bytes too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInfo {
    /// The name as stored, decoded (UTF-8, or Windows-1252 for legacy names).
    pub name: String,
    pub kind: EntryKind,
    /// Declared uncompressed size.
    pub size: u64,
    /// Compressed size in the archive. `None` for tar, whose compression is per stream, not per entry.
    pub compressed_size: Option<u64>,
    /// The archive marks the entry executable (any execute bit set).
    pub executable: bool,
    pub encrypted: bool,
}

/// Lists the entries of an archive without writing anything. Nothing is refused here; use [`crate::extract`] for that.
pub fn inspect(source: &Path) -> Result<Vec<EntryInfo>, ArchiveError> {
    let format = detect(source)?;
    read_entries(source, format)
}

pub(crate) fn read_entries(source: &Path, format: Format) -> Result<Vec<EntryInfo>, ArchiveError> {
    match format {
        Format::Zip => zip_entries(source),
        other => tar_entries(source, other),
    }
}

fn zip_entries(source: &Path) -> Result<Vec<EntryInfo>, ArchiveError> {
    let mut archive = zip::ZipArchive::new(BufReader::new(File::open(source)?))?;
    // A second handle reads the central directory flags, which the zip crate does not expose.
    let mut flags_file = File::open(source)?;
    let mut out = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index)?;
        let raw_name = entry.name_raw().to_vec();
        let central_start = entry.central_header_start();
        let size = entry.size();
        let compressed = entry.compressed_size();
        let encrypted = entry.encrypted();
        let mode = entry.unix_mode();
        let is_dir = entry.is_dir();
        let flags = read_central_flags(&mut flags_file, central_start)?;
        let name = if flags & UTF8_FLAG != 0 {
            String::from_utf8_lossy(&raw_name).into_owned()
        } else {
            decode_legacy_name(&raw_name)
        };
        out.push(EntryInfo {
            name,
            kind: zip_kind(mode, is_dir),
            size,
            compressed_size: Some(compressed),
            executable: mode.is_some_and(|m| m & 0o111 != 0),
            encrypted,
        });
    }
    Ok(out)
}

fn read_central_flags(file: &mut File, central_start: u64) -> io::Result<u16> {
    file.seek(SeekFrom::Start(central_start + CENTRAL_FLAGS_AT))?;
    let mut bytes = [0u8; 2];
    file.read_exact(&mut bytes)?;
    Ok(u16::from_le_bytes(bytes))
}

fn zip_kind(mode: Option<u32>, is_dir: bool) -> EntryKind {
    match mode.map(|m| m & S_IFMT) {
        Some(S_IFLNK) => EntryKind::Symlink,
        Some(S_IFDIR) => EntryKind::Directory,
        Some(S_IFCHR | S_IFBLK) => EntryKind::Device,
        Some(S_IFIFO) => EntryKind::Fifo,
        Some(S_IFSOCK) => EntryKind::Other,
        Some(S_IFREG) | Some(0) | None => {
            if is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            }
        }
        Some(_) => EntryKind::Other,
    }
}

fn tar_entries(source: &Path, format: Format) -> Result<Vec<EntryInfo>, ArchiveError> {
    let mut archive = tar::Archive::new(open_tar_stream(source, format)?);
    let mut out = Vec::new();
    for entry in archive.entries().map_err(tar_error)? {
        let entry = entry.map_err(tar_error)?;
        let name = decode_name(&entry.path_bytes());
        let header = entry.header();
        let kind = match header.entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous => EntryKind::File,
            tar::EntryType::Directory => EntryKind::Directory,
            tar::EntryType::Symlink => EntryKind::Symlink,
            tar::EntryType::Link => EntryKind::Hardlink,
            tar::EntryType::Char | tar::EntryType::Block => EntryKind::Device,
            tar::EntryType::Fifo => EntryKind::Fifo,
            _ => EntryKind::Other,
        };
        let mode = header.mode().unwrap_or(0);
        out.push(EntryInfo {
            name,
            kind,
            size: entry.size(),
            compressed_size: None,
            executable: mode & 0o111 != 0,
            encrypted: false,
        });
    }
    Ok(out)
}

/// A reader over the uncompressed tar stream of a tar, tar.gz or tar.zst file. Streams; never buffers the whole file.
pub(crate) fn open_tar_stream(
    source: &Path,
    format: Format,
) -> Result<Box<dyn Read>, ArchiveError> {
    let file = BufReader::new(File::open(source)?);
    let reader: Box<dyn Read> = match format {
        Format::Tar => Box::new(file),
        Format::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        Format::TarZstd => Box::new(
            ruzstd::decoding::StreamingDecoder::new(file)
                .map_err(|e| ArchiveError::Corrupt(format!("zstd stream: {e}")))?,
        ),
        Format::TarXz => return Err(ArchiveError::Unsupported("xz archives".to_owned())),
        Format::Zip => {
            return Err(ArchiveError::Corrupt(
                "a zip file is not a tar stream".to_owned(),
            ))
        }
    };
    Ok(reader)
}

/// Maps a read error from a tar stream: malformed data is `Corrupt`, anything else stays an I/O error.
pub(crate) fn tar_error(e: io::Error) -> ArchiveError {
    match e.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
            ArchiveError::Corrupt(e.to_string())
        }
        _ => ArchiveError::Io(e),
    }
}
