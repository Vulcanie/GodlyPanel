//! Identifies an uploaded banner from its own bytes (PNG or JPEG only) and advises on its shape (Node's `util/imageMeta.js`).
//! The format comes from the bytes and nothing else, since the file is written to disk and served back later.

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::StatusCode;
use axum::response::Response;

use crate::routes::error_response;

/// The largest banner upload, in bytes (Node's multer limit of 12 MB).
pub const MAX_UPLOAD_BYTES: u64 = 12 * 1024 * 1024;
/// The form field the banner arrives on.
pub const FIELD: &str = "image";

/// What the bytes of an image say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sniffed {
    pub ext: &'static str,
    pub content_type: &'static str,
    pub width: u32,
    pub height: u32,
}

/// The format and size of a PNG or JPEG, or None for anything else.
pub fn sniff(buf: &[u8]) -> Option<Sniffed> {
    if buf.len() < 24 {
        return None;
    }
    let meta = read_png(buf).or_else(|| read_jpeg(buf))?;
    (meta.width > 0 && meta.height > 0).then_some(meta)
}

fn read_png(buf: &[u8]) -> Option<Sniffed> {
    const SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    if buf.len() < 24 || buf[..8] != SIGNATURE {
        return None;
    }
    // The IHDR chunk is required by the spec to come first.
    if &buf[12..16] != b"IHDR" {
        return None;
    }
    Some(Sniffed {
        ext: "png",
        content_type: "image/png",
        width: u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]),
        height: u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]),
    })
}

fn read_jpeg(buf: &[u8]) -> Option<Sniffed> {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return None;
    }
    // Walk the marker segments to a Start Of Frame, the only place the real size lives. Progressive and arithmetic variants use
    // other SOF markers, hence the ranges.
    let mut offset = 2usize;
    while offset + 9 < buf.len() {
        if buf[offset] != 0xff {
            offset += 1; // Padding between segments is legal.
            continue;
        }
        let marker = buf[offset + 1];
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd9).contains(&marker) {
            offset += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]));
        let is_sof = matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf);
        if is_sof {
            let height = u16::from_be_bytes([buf[offset + 5], buf[offset + 6]]);
            let width = u16::from_be_bytes([buf[offset + 7], buf[offset + 8]]);
            return Some(Sniffed {
                ext: "jpg",
                content_type: "image/jpeg",
                width: u32::from(width),
                height: u32::from(height),
            });
        }
        if length < 2 {
            return None; // Malformed; stop rather than loop forever.
        }
        offset += 2 + length;
    }
    None
}

/// The recommended banner size: Steam's own library art, the shape the dashboard was designed around.
pub const RECOMMENDED: (u32, u32) = (1920, 620);

/// Advice about an awkward shape. Never a refusal: it is the user's dashboard and their taste.
pub fn describe_fit(width: u32, height: u32) -> Vec<String> {
    let mut notes = Vec::new();
    if width < 960 {
        notes.push(format!(
            "It's only {width}px wide, so it will look soft \u{2014} 1920x620 is ideal."
        ));
    }
    let ratio = f64::from(width) / f64::from(height);
    if ratio < 2.0 {
        notes.push(format!(
            "It's fairly tall for a banner ({width}x{height}), so the top and bottom will be cropped off."
        ));
    } else if ratio > 5.0 {
        notes.push(format!(
            "It's very wide ({width}x{height}), so the sides will be cropped off."
        ));
    }
    notes
}

/// The `DefaultBodyLimit` a banner route needs: the file cap is enforced while the file is read, so the body limit is lifted.
pub fn body_limit_lifted() -> axum::extract::DefaultBodyLimit {
    axum::extract::DefaultBodyLimit::disable()
}

/// Reads the request as a multipart form and returns the banner's bytes. `Ok(None)` when no file came. A refusal (a file on
/// another field, a file over the limit, an unreadable form) is the response to send.
#[allow(clippy::result_large_err)]
pub async fn receive(req: Request) -> Result<Option<Bytes>, Response> {
    let Ok(mut form) = Multipart::from_request(req, &()).await else {
        return Ok(None);
    };
    let mut saved: Option<Vec<u8>> = None;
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
        if field.file_name().is_none() {
            // A text field: read and dropped.
            drain(&mut field).await;
            continue;
        }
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
        let mut bytes: Vec<u8> = Vec::new();
        let mut too_large = false;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if (bytes.len() + chunk.len()) as u64 > MAX_UPLOAD_BYTES {
                        too_large = true;
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(_) => {
                    refusal = Some(refuse(
                        StatusCode::BAD_REQUEST,
                        "That upload could not be read.",
                    ));
                    break;
                }
            }
        }
        if too_large {
            refusal = Some(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "That file is too large \u{2014} the limit is 12 MB.",
            ));
        } else if refusal.is_none() {
            saved = Some(bytes);
        }
    }
    if let Some(response) = refusal {
        return Err(response);
    }
    Ok(saved.map(Bytes::from))
}

async fn drain(field: &mut axum::extract::multipart::Field<'_>) {
    while let Ok(Some(_)) = field.chunk().await {}
}

fn refuse(status: StatusCode, message: &str) -> Response {
    error_response(status.as_u16(), message, None)
}

/// An empty answer with a status, for the routes that send no body.
pub fn empty(status: u16) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend_from_slice(&[0, 0, 0, 13]);
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0]);
        out
    }

    /// A JPEG with one SOF0 segment and nothing else that matters to the reader.
    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        // APP0 segment, skipped by the walk.
        out.extend_from_slice(&[0xff, 0xe0, 0x00, 0x04, 0x00, 0x00]);
        out.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        out
    }

    #[test]
    fn reads_a_png_and_a_jpeg_from_their_bytes() {
        let p = sniff(&png(1920, 620)).unwrap();
        assert_eq!((p.ext, p.width, p.height), ("png", 1920, 620));
        let j = sniff(&jpeg(1920, 620)).unwrap();
        assert_eq!(
            (j.ext, j.content_type, j.width, j.height),
            ("jpg", "image/jpeg", 1920, 620)
        );
    }

    #[test]
    fn refuses_what_only_claims_to_be_an_image() {
        assert!(sniff(b"<html>error page, long enough to pass the length check</html>").is_none());
        assert!(sniff(&png(0, 10)).is_none(), "a zero size is not an image");
        assert!(sniff(&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x00]).is_none());
    }

    #[test]
    fn advises_without_refusing() {
        assert!(describe_fit(1920, 620).is_empty());
        assert_eq!(
            describe_fit(10, 10).len(),
            2,
            "soft and tall-ish both noted"
        );
        assert!(describe_fit(1000, 100)[0].contains("very wide"));
        assert!(describe_fit(500, 800)[0].contains("only 500px wide"));
    }
}
