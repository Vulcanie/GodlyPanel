use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::error::ArchiveError;

/// The archive formats this crate recognises by their first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    TarZstd,
    TarXz,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarZstd => "tar.zst",
            Self::TarXz => "tar.xz",
        }
    }
}

const HEAD_LEN: usize = 512;
const USTAR_MAGIC_AT: usize = 257;
const CHECKSUM_AT: usize = 148;
const CHECKSUM_LEN: usize = 8;

/// Identifies the archive format from its first bytes. The file name is never consulted.
pub fn detect(source: &Path) -> Result<Format, ArchiveError> {
    let mut file = File::open(source)?;
    let mut head = [0u8; HEAD_LEN];
    let filled = read_head(&mut file, &mut head)?;
    detect_head(&head[..filled])
}

fn read_head(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Classifies the first bytes of a file. Exposed to the crate so the rules can be tested without files.
pub(crate) fn detect_head(head: &[u8]) -> Result<Format, ArchiveError> {
    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
    {
        return Ok(Format::Zip);
    }
    if head.starts_with(&[0x1f, 0x8b]) {
        return Ok(Format::TarGz);
    }
    if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok(Format::TarZstd);
    }
    if head.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        return Ok(Format::TarXz);
    }
    if head.get(USTAR_MAGIC_AT..USTAR_MAGIC_AT + 5) == Some(b"ustar".as_slice())
        || is_tar_header(head)
    {
        return Ok(Format::Tar);
    }
    Err(ArchiveError::UnknownFormat)
}

/// A v7 tar header has no magic, so its checksum is the test: the sum of the block with the checksum field read as spaces.
fn is_tar_header(head: &[u8]) -> bool {
    let Some(block) = head.get(..HEAD_LEN) else {
        return false;
    };
    if block.iter().all(|&b| b == 0) {
        return false;
    }
    let Some(stored) = parse_octal(&block[CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN]) else {
        return false;
    };
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (CHECKSUM_AT..CHECKSUM_AT + CHECKSUM_LEN).contains(&i) {
                u64::from(b' ')
            } else {
                u64::from(b)
            }
        })
        .sum();
    sum == stored
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let mut value: u64 = 0;
    let mut seen = false;
    for &b in field {
        match b {
            b'0'..=b'7' => {
                value = value.checked_mul(8)?.checked_add(u64::from(b - b'0'))?;
                seen = true;
            }
            b' ' | 0 if !seen => {}
            b' ' | 0 => break,
            _ => return None,
        }
    }
    seen.then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_bytes_decide_the_format() {
        assert_eq!(detect_head(b"PK\x03\x04rest").ok(), Some(Format::Zip));
        assert_eq!(detect_head(&[0x1f, 0x8b, 8, 0]).ok(), Some(Format::TarGz));
        assert_eq!(
            detect_head(&[0x28, 0xb5, 0x2f, 0xfd, 0]).ok(),
            Some(Format::TarZstd)
        );
        assert_eq!(
            detect_head(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0]).ok(),
            Some(Format::TarXz)
        );
        assert!(matches!(
            detect_head(b"hello world"),
            Err(ArchiveError::UnknownFormat)
        ));
        assert!(matches!(detect_head(b""), Err(ArchiveError::UnknownFormat)));
    }

    #[test]
    fn ustar_magic_is_recognised() {
        let mut block = [0u8; HEAD_LEN];
        block[USTAR_MAGIC_AT..USTAR_MAGIC_AT + 5].copy_from_slice(b"ustar");
        assert_eq!(detect_head(&block).ok(), Some(Format::Tar));
    }
}
