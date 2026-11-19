#![allow(clippy::result_large_err)]
//! The one file of a mod upload, streamed to a temp file under the uploads folder as it arrives (Node's multer `single("mod")`
//! with a 500 MB cap). Nothing is held in memory: a chunk is written as it is read.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::multipart::Field;
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::routes::json_response;

/// The largest upload Node accepts for a mod (its multer limit).
pub const MAX_UPLOAD_BYTES: u64 = 500 * 1024 * 1024;
/// The field the file must arrive on.
pub const FIELD: &str = "mod";

/// A saved upload: where its bytes are, and the file name the sender gave.
#[derive(Debug)]
pub struct Upload {
    pub path: PathBuf,
    pub original_name: String,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Reads the request as a multipart form and saves its `mod` file. `Ok(None)` when no file came (Node answers that with
/// "Choose a file to add."). A refusal (wrong field, too large, unreadable) is the response to send. The rest of the form is
/// read through even after a refusal, so the client gets the answer rather than a closed connection.
pub async fn receive(req: Request, uploads: &Path) -> Result<Option<Upload>, Response> {
    let Ok(mut form) = Multipart::from_request(req, &()).await else {
        return Ok(None);
    };
    let mut saved: Option<Upload> = None;
    let mut refusal: Option<Response> = None;
    loop {
        let mut field = match form.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => {
                refusal.get_or_insert_with(|| {
                    refuse(StatusCode::BAD_REQUEST, "That upload could not be read.")
                });
                break;
            }
        };
        let Some(original) = field.file_name().map(str::to_owned) else {
            // A plain text field: not the file, so it is read and dropped.
            drain(&mut field).await;
            continue;
        };
        if refusal.is_some() {
            drain(&mut field).await;
            continue;
        }
        if field.name() != Some(FIELD) || saved.is_some() {
            refusal = Some(refuse(
                StatusCode::BAD_REQUEST,
                &format!("Send the file as \"{FIELD}\"."),
            ));
            drain(&mut field).await;
            continue;
        }
        let path = fresh_path(uploads);
        match stream_to(&mut field, &path).await {
            Ok(()) => {
                saved = Some(Upload {
                    path,
                    original_name: original,
                })
            }
            Err(response) => {
                let _ = tokio::fs::remove_file(&path).await;
                refusal = Some(response);
            }
        }
    }
    if let Some(response) = refusal {
        discard(saved.take());
        return Err(response);
    }
    Ok(saved)
}

/// Reads a field to its end without keeping it.
async fn drain(field: &mut Field<'_>) {
    while let Ok(Some(_)) = field.chunk().await {}
}

/// Writes one field to `path`, stopping at the size cap (the rest of it is then drained by the caller).
async fn stream_to(field: &mut Field<'_>, path: &Path) -> Result<(), Response> {
    let failed = || {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The upload could not be saved.",
        )
    };
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|_| failed())?;
    }
    let mut out = tokio::fs::File::create(path).await.map_err(|_| failed())?;
    let mut total: u64 = 0;
    loop {
        let chunk = match field.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "That upload could not be read.",
                ))
            }
        };
        total += chunk.len() as u64;
        if total > MAX_UPLOAD_BYTES {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "That file is too large — the limit is 500 MB.",
            ));
        }
        out.write_all(&chunk).await.map_err(|_| failed())?;
    }
    out.flush().await.map_err(|_| failed())?;
    Ok(())
}

/// A name nothing else uses: the time, a counter, and the process id.
fn fresh_path(dir: &Path) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{now}-{}-{n}.upload", std::process::id()))
}

/// Removes a saved upload that will not be used.
pub fn discard(upload: Option<Upload>) {
    if let Some(upload) = upload {
        let _ = std::fs::remove_file(upload.path);
    }
}

/// An error answer with Node's `{error}` shape.
pub fn refuse(status: StatusCode, message: &str) -> Response {
    let body: Value = json!({ "error": message });
    json_response(status.as_u16(), &body)
}
