//! Upload and download. An upload streams into a hidden part file beside its target and is linked into place only once the whole
//! body has arrived, so a refused or interrupted upload leaves nothing behind. A download streams out in chunks; a folder goes out
//! as a zip made in a temp folder that is removed when the send ends, whether it worked or not.

use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::multipart::{Field, Multipart};
use axum::extract::{FromRequest, Request};
use axum::http::header;
use axum::response::Response;
use gp_archive::{create_zip, ZipOptions};
use gp_fs::classify::{is_launcher_name, is_protected_path, TRASH_FOLDER};
use gp_fs::error::NOT_FOUND_MSG;
use gp_fs::safe_path::is_link_like;
use gp_fs::{FsError, SafePath};
use tokio::io::AsyncWriteExt;
use tokio_stream::Stream;
use tokio_util::io::ReaderStream;

use super::{mb, Fail, MAX_UPLOAD};

/// Most items a folder can hold and still be zipped for download (Node's `MAX_DOWNLOAD_ENTRIES`).
const MAX_DOWNLOAD_ENTRIES: usize = 20_000;
/// The largest folder that can be zipped for download, in bytes of file content.
const MAX_ZIP_BYTES: u64 = 200 * 1024 * 1024;

/// What an upload answers with once it is in place.
pub(crate) struct Saved {
    pub(crate) path: String,
    pub(crate) size: u64,
}

/// Where the upload goes: the folder it is staged in, the file it becomes, and its path below the server's folder.
struct Target {
    dir_abs: PathBuf,
    abs: PathBuf,
    rel: String,
}

/// A part file being written. It is removed on drop unless it was renamed, so every failure path cleans up.
struct Part {
    path: PathBuf,
    file: Option<tokio::fs::File>,
}

impl Part {
    async fn create(dir: &Path) -> Result<Part, Fail> {
        let path = dir.join(format!(".gp-upload-{}.part", random_hex()));
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(FsError::Io)?;
        Ok(Part {
            path,
            file: Some(file),
        })
    }

    /// Flushes and closes the file, so it can be linked and removed.
    async fn close(&mut self) -> Result<(), Fail> {
        if let Some(mut file) = self.file.take() {
            file.flush().await.map_err(FsError::Io)?;
        }
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // The handle is closed first: Windows will not remove a file that is open.
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

/// A part file that holds the whole upload, with what it is for.
struct Staged {
    part: Part,
    target: Target,
    size: u64,
}

/// Why streaming the body stopped.
enum Stop {
    TooLarge,
    Unreadable,
    Io(io::Error),
}

/// Receives the one file of a multipart upload into `root`'s `dir`. The file is named by the form field's file name, and it must
/// be sent as `file`. Nothing is written under its real name until the body has been read in full.
pub(crate) async fn receive(
    root: PathBuf,
    dir: Option<String>,
    is_admin: bool,
    req: Request,
) -> Result<Saved, Fail> {
    // A request that is not multipart holds no file, which is the same answer as one with no file in it.
    let mut multipart = match Multipart::from_request(req, &()).await {
        Ok(multipart) => multipart,
        Err(_) => return Err(no_file()),
    };
    let mut staged: Option<Staged> = None;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => return Err(unreadable()),
        };
        let file_name = field.file_name().map(str::to_string);
        let Some(file_name) = file_name else {
            // A text field is read past and kept nowhere.
            drain(&mut field).await?;
            continue;
        };
        if staged.is_some() || field.name() != Some("file") {
            return Err(Fail::plain(400, "Send the file as \"file\"."));
        }

        let target = match prepare(&root, dir.as_deref(), is_admin, &file_name) {
            Ok(target) => target,
            Err(refused) => {
                // Answering while the file is still being sent closes the connection, and the sender sees a network
                // failure instead of the reason. So the rest is read first; the request's own size limit still applies.
                let _ = drain(&mut field).await;
                drop(field);
                while let Ok(Some(mut rest)) = multipart.next_field().await {
                    let _ = drain(&mut rest).await;
                }
                return Err(refused);
            }
        };
        let mut part = Part::create(&target.dir_abs).await?;
        let size = match copy(&mut field, &mut part).await {
            Ok(size) => size,
            Err(Stop::TooLarge) => return Err(too_large()),
            Err(Stop::Unreadable) => return Err(unreadable()),
            Err(Stop::Io(err)) => return Err(FsError::Io(err).into()),
        };
        staged = Some(Staged { part, target, size });
    }
    let Some(mut staged) = staged else {
        return Err(no_file());
    };
    staged.part.close().await?;
    commit(&staged)
}

/// The checks Node makes for an upload, in its order: the folder was given, the name is not a launcher for someone who is not an
/// administrator, the name is a name, the folder exists, the target is free and is not the panel's own.
fn prepare(root: &Path, dir: Option<&str>, is_admin: bool, name: &str) -> Result<Target, Fail> {
    let dir = dir.ok_or_else(Fail::bad_input)?;
    if !is_admin && is_launcher_name(name) {
        return Err(Fail::restricted());
    }
    // A name is one piece of a path. A separator, or a "." or "..", would reach into a folder the caller did not name.
    if name.is_empty() {
        return Err(Fail::coded(400, "The file needs a name.", "empty_name"));
    }
    if name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(FsError::Outside.into());
    }

    let folder = SafePath::resolve(root, dir)?;
    let folder_md = if folder.is_root() {
        fs::metadata(folder.abs())
    } else {
        fs::symlink_metadata(folder.abs())
    };
    match folder_md {
        Ok(md) if md.is_dir() => {}
        Ok(_) => return Err(FsError::NotADir.into()),
        Err(err) if is_missing(&err) => return Err(FsError::NotFound(NOT_FOUND_MSG).into()),
        Err(err) => return Err(FsError::Io(err).into()),
    }

    let rel = folder
        .parts()
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(name))
        .collect::<Vec<_>>()
        .join("/");
    let target = SafePath::resolve(root, &rel)?;
    if is_protected_path(&rel) {
        return Err(FsError::Protected.into());
    }
    if fs::symlink_metadata(target.abs()).is_ok() {
        return Err(FsError::Exists.into());
    }
    Ok(Target {
        dir_abs: folder.abs().to_path_buf(),
        abs: target.abs().to_path_buf(),
        rel,
    })
}

/// Links the part file to its target without replacing anything, then the part is removed by its drop.
fn commit(staged: &Staged) -> Result<Saved, Fail> {
    let target = &staged.target;
    if fs::symlink_metadata(&target.abs).is_ok() {
        return Err(FsError::Exists.into());
    }
    match fs::hard_link(&staged.part.path, &target.abs) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Err(FsError::Exists.into());
        }
        // A file system without hard links: the same check, then a rename.
        Err(_) => fs::rename(&staged.part.path, &target.abs).map_err(FsError::Io)?,
    }
    Ok(Saved {
        path: target.rel.clone(),
        size: staged.size,
    })
}

/// Copies one file field into the part file, stopping at the upload cap.
async fn copy(field: &mut Field<'_>, part: &mut Part) -> Result<u64, Stop> {
    let Some(file) = part.file.as_mut() else {
        return Err(Stop::Io(io::Error::other("the part file is closed")));
    };
    let mut size = 0u64;
    loop {
        match field.chunk().await {
            Ok(Some(bytes)) => {
                size += bytes.len() as u64;
                if size > MAX_UPLOAD {
                    return Err(Stop::TooLarge);
                }
                file.write_all(&bytes).await.map_err(Stop::Io)?;
            }
            Ok(None) => return Ok(size),
            Err(_) => return Err(Stop::Unreadable),
        }
    }
}

/// Reads a field to its end and keeps nothing.
async fn drain(field: &mut Field<'_>) -> Result<(), Fail> {
    loop {
        match field.chunk().await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(_) => return Err(unreadable()),
        }
    }
}

fn no_file() -> Fail {
    Fail::coded(400, "Choose a file to upload.", "bad_input")
}

fn unreadable() -> Fail {
    Fail::plain(400, "That upload could not be read.")
}

fn too_large() -> Fail {
    Fail::plain(
        413,
        &format!(
            "That file is too large \u{2014} the limit is {} MB.",
            MAX_UPLOAD / (1024 * 1024)
        ),
    )
}

/// A file made ready to send. A folder becomes a zip in `temp`, which is removed when this is dropped.
pub(crate) struct Prepared {
    pub(crate) file: PathBuf,
    name: String,
    size: u64,
    temp: Option<TempFolder>,
}

/// A temp folder removed when dropped.
struct TempFolder(PathBuf);

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Finds what a download sends. A file goes as it is. A folder is zipped, with links and the trash left out, after its size and
/// count have been checked.
pub(crate) fn prepare_download(root: &Path, rel: &str) -> Result<Prepared, Fail> {
    let target = SafePath::resolve(root, rel)?;
    let md = if target.is_root() {
        fs::metadata(target.abs())
    } else {
        fs::symlink_metadata(target.abs())
    };
    let md = match md {
        Ok(md) => md,
        Err(err) if is_missing(&err) => return Err(FsError::NotFound(NOT_FOUND_MSG).into()),
        Err(err) => return Err(FsError::Io(err).into()),
    };
    if md.is_file() {
        return Ok(Prepared {
            file: target.abs().to_path_buf(),
            name: target.name().unwrap_or("").to_string(),
            size: md.len(),
            temp: None,
        });
    }
    if !md.is_dir() || is_link_like(&md) {
        return Err(FsError::NotAFile.into());
    }

    let folder_name = match target.name() {
        Some(name) => name.to_string(),
        None => root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let zip_name = format!(
        "{}.zip",
        if folder_name.is_empty() {
            "server"
        } else {
            folder_name.as_str()
        }
    );

    // The walk and the size check come first, so a folder that is too big costs nothing on disk.
    let mut items = Vec::new();
    let mut excludes = Vec::new();
    gather(target.abs(), "", &mut items, &mut excludes)?;
    let total: u64 = items
        .iter()
        .filter(|item| !item.dir)
        .map(|item| item.size)
        .sum();
    if total > MAX_ZIP_BYTES {
        return Err(Fail::coded(
            413,
            &format!(
                "This folder is {} MB, and the most that can be zipped here is {} MB.",
                mb(total),
                mb(MAX_ZIP_BYTES)
            ),
            "too_big",
        ));
    }

    let dir = std::env::temp_dir().join(format!("ghp-dl-{}", random_hex()));
    fs::create_dir(&dir).map_err(FsError::Io)?;
    let temp = TempFolder(dir.clone());
    let file = dir.join(&zip_name);
    create_zip(target.abs(), &file, &ZipOptions { exclude: excludes }).map_err(|err| {
        tracing::error!(code = err.code(), "file manager: zipping a folder failed");
        Fail::plain(500, "That file operation failed.")
    })?;
    let size = fs::metadata(&file).map_err(FsError::Io)?.len();
    Ok(Prepared {
        file,
        name: zip_name,
        size,
        temp: Some(temp),
    })
}

/// One item a folder zip would hold: a folder, or a plain file with its size.
struct Item {
    dir: bool,
    size: u64,
}

/// Lists the plain files and folders under a folder, leaving out links. Every trash folder is left out of the zip, at any depth,
/// and its path is listed in `excludes`, relative to the folder being zipped.
fn gather(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<Item>,
    excludes: &mut Vec<String>,
) -> Result<(), Fail> {
    for entry in fs::read_dir(dir).map_err(FsError::Io)? {
        let entry = entry.map_err(FsError::Io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if name.to_lowercase() == TRASH_FOLDER {
            excludes.push(rel);
            continue;
        }
        let full = entry.path();
        let md = match fs::symlink_metadata(&full) {
            Ok(md) => md,
            Err(err) if is_missing(&err) => continue,
            Err(err) => return Err(FsError::Io(err).into()),
        };
        if out.len() >= MAX_DOWNLOAD_ENTRIES {
            return Err(Fail::coded(
                413,
                "This folder holds more than 20000 items, which is too many to zip here.",
                "too_many",
            ));
        }
        if is_link_like(&md) {
            continue;
        }
        if md.is_dir() {
            out.push(Item { dir: true, size: 0 });
            gather(&full, &rel, out, excludes)?;
        } else if md.is_file() {
            out.push(Item {
                dir: false,
                size: md.len(),
            });
        }
    }
    Ok(())
}

/// The response for a prepared download: the bytes are streamed from disk, and the temp folder goes when the body is done.
pub(crate) async fn send(prepared: Prepared) -> Response {
    let Prepared {
        file,
        name,
        size,
        temp,
    } = prepared;
    let handle = match tokio::fs::File::open(&file).await {
        Ok(handle) => handle,
        Err(_) => return Fail::plain(500, "That file operation failed.").0,
    };
    let body = Body::from_stream(Guarded {
        inner: ReaderStream::new(handle),
        _temp: temp,
    });
    let built = Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, content_type(&name))
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::CONTENT_DISPOSITION, disposition(&name))
        .body(body);
    match built {
        Ok(response) => response,
        Err(_) => Fail::plain(500, "That file operation failed.").0,
    }
}

/// A stream that keeps a temp folder alive until the stream is dropped. `inner` is declared first, so its file closes before the
/// folder is removed.
struct Guarded<S> {
    inner: S,
    _temp: Option<TempFolder>,
}

impl<S: Stream + Unpin> Stream for Guarded<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

/// The content type a file is sent as, from its extension.
fn content_type(name: &str) -> &'static str {
    let ext = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    };
    match ext.as_str() {
        "txt" | "log" | "cfg" | "conf" | "properties" | "ini" | "yml" | "yaml" | "md" | "csv"
        | "toml" | "lang" | "mcmeta" => "text/plain; charset=UTF-8",
        "json" => "application/json; charset=UTF-8",
        "js" => "application/javascript; charset=UTF-8",
        "html" | "htm" => "text/html; charset=UTF-8",
        "css" => "text/css; charset=UTF-8",
        "zip" => "application/zip",
        "jar" => "application/java-archive",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

/// `attachment` with the name, as Node's download sends it: a plain name, or an ASCII name with the real one encoded beside it.
fn disposition(name: &str) -> String {
    let plain = name
        .chars()
        .all(|c| c.is_ascii() && !c.is_control() && c != '"' && c != '\\');
    if plain {
        return format!("attachment; filename=\"{name}\"");
    }
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn is_missing(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound
}

/// A name that is different on every call, for temp names. Two hashes of the clock, seeded at random, are enough: the names are
/// only ever created exclusively.
fn random_hex() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    format!("{:016x}", hasher.finish())
}
