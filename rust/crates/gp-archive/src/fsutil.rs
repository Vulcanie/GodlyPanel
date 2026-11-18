use std::fs::Metadata;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// True for anything the extractor must never write through or copy from: a symbolic link, or on Windows a
/// reparse point such as a junction.
#[cfg(windows)]
pub(crate) fn is_link_like(md: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_type().is_symlink() || md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link_like(md: &Metadata) -> bool {
    md.file_type().is_symlink()
}
