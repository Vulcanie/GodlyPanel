//! Downloads to a file: streamed to a temp file beside the destination, hashed as it arrives, renamed into place only
//! when every check passed. Any failure deletes the temp file, so the destination is never a partial download.

use std::path::Path;

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::client::{check_declared_length, map_body_error, random_u64, Client, Kind};
use crate::error::NetError;

/// Options for [`Client::download_to_file`]. The default checks nothing but the size cap.
#[derive(Default)]
pub struct DownloadOpts {
    /// Byte cap for this download. None uses the client's download cap (512 MiB by default).
    pub max_bytes: Option<u64>,
    /// Expected SHA-256 as 64 hex characters. Case does not matter.
    pub sha256: Option<String>,
    /// Expected SHA-1 as 40 hex characters.
    pub sha1: Option<String>,
    /// Expected MD5 as 32 hex characters.
    pub md5: Option<String>,
    /// Called with the running byte count as the body streams in.
    pub progress_cb: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

/// What a successful download wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    /// Bytes written to the destination.
    pub bytes: u64,
    /// The SHA-256 of the file, lower-case hex, whether or not one was expected.
    pub sha256: String,
}

/// The checksums a download must match, after validation.
struct Expect {
    sha256: Option<String>,
    sha1: Option<String>,
    md5: Option<String>,
}

/// The running hashes for one download. SHA-256 is always computed so the result can report it.
struct Hashers {
    sha256: Sha256,
    sha1: Option<Sha1>,
    md5: Option<Md5>,
}

impl Expect {
    fn from_opts(opts: &DownloadOpts) -> Result<Self, NetError> {
        Ok(Self {
            sha256: normalize("sha256", opts.sha256.as_deref(), 64)?,
            sha1: normalize("sha1", opts.sha1.as_deref(), 40)?,
            md5: normalize("md5", opts.md5.as_deref(), 32)?,
        })
    }
}

fn normalize(name: &str, value: Option<&str>, len: usize) -> Result<Option<String>, NetError> {
    match value {
        None => Ok(None),
        Some(v) => {
            let v = v.trim().to_ascii_lowercase();
            if v.len() == len && v.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(Some(v))
            } else {
                Err(NetError::BadOption(format!(
                    "the {name} checksum must be {len} hex characters"
                )))
            }
        }
    }
}

impl Hashers {
    fn new(expect: &Expect) -> Self {
        Self {
            sha256: Sha256::new(),
            sha1: expect.sha1.as_ref().map(|_| Sha1::new()),
            md5: expect.md5.as_ref().map(|_| Md5::new()),
        }
    }

    fn update(&mut self, chunk: &[u8]) {
        self.sha256.update(chunk);
        if let Some(h) = self.sha1.as_mut() {
            h.update(chunk);
        }
        if let Some(h) = self.md5.as_mut() {
            h.update(chunk);
        }
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Client {
    /// Downloads `url` to `dest`. The bytes go to a temp file next to `dest`; on success the file is renamed to `dest`
    /// (replacing one that is there), and on any failure the temp file is deleted and `dest` is left as it was.
    pub async fn download_to_file(
        &self,
        url: &str,
        dest: &Path,
        opts: DownloadOpts,
    ) -> Result<Downloaded, NetError> {
        let expect = Expect::from_opts(&opts)?;
        let limit = opts.max_bytes.unwrap_or_else(|| self.download_max_bytes());
        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| NetError::BadOption("the destination has no file name".into()))?
            .to_owned();
        let parent = match dest.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        };
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(|e| NetError::Io(e.to_string()))?;
        let temp = parent.join(format!("{file_name}.{:016x}.partial", random_u64()));

        let outcome = async {
            let done = self
                .stream_to_temp(url, &temp, limit, &expect, opts.progress_cb.as_deref())
                .await?;
            tokio::fs::rename(&temp, dest)
                .await
                .map_err(|e| NetError::Io(e.to_string()))?;
            Ok(done)
        }
        .await;
        if outcome.is_err() {
            let _ = tokio::fs::remove_file(&temp).await;
        }
        outcome
    }

    async fn stream_to_temp(
        &self,
        url: &str,
        temp: &Path,
        limit: u64,
        expect: &Expect,
        progress: Option<&(dyn Fn(u64) + Send + Sync)>,
    ) -> Result<Downloaded, NetError> {
        let mut resp = self.send(url, Kind::Download, &[]).await?;
        check_declared_length(&resp, limit)?;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)
            .await
            .map_err(|e| NetError::Io(e.to_string()))?;

        let mut hashers = Hashers::new(expect);
        let mut total: u64 = 0;
        while let Some(chunk) = resp.chunk().await.map_err(map_body_error)? {
            total = total.saturating_add(chunk.len() as u64);
            if total > limit {
                return Err(NetError::TooLarge { limit });
            }
            hashers.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| NetError::Io(e.to_string()))?;
            if let Some(cb) = progress {
                cb(total);
            }
        }
        file.flush()
            .await
            .map_err(|e| NetError::Io(e.to_string()))?;
        drop(file);

        let sha256 = to_hex(&hashers.sha256.finalize());
        if let Some(expected) = &expect.sha256 {
            if *expected != sha256 {
                return Err(NetError::ChecksumMismatch {
                    algorithm: "SHA-256",
                });
            }
        }
        if let (Some(expected), Some(h)) = (&expect.sha1, hashers.sha1) {
            if *expected != to_hex(&h.finalize()) {
                return Err(NetError::ChecksumMismatch { algorithm: "SHA-1" });
            }
        }
        if let (Some(expected), Some(h)) = (&expect.md5, hashers.md5) {
            if *expected != to_hex(&h.finalize()) {
                return Err(NetError::ChecksumMismatch { algorithm: "MD5" });
            }
        }
        Ok(Downloaded {
            bytes: total,
            sha256,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn checksums_must_be_the_right_length_and_hex() {
        assert!(normalize("sha256", Some(&"A".repeat(64)), 64)
            .unwrap()
            .is_some());
        assert!(matches!(
            normalize("sha256", Some("abc"), 64),
            Err(NetError::BadOption(_))
        ));
        assert!(matches!(
            normalize("md5", Some(&"g".repeat(32)), 32),
            Err(NetError::BadOption(_))
        ));
        assert_eq!(normalize("sha1", None, 40).unwrap(), None);
    }

    #[test]
    fn checksums_are_compared_in_lower_case() {
        let upper = "AB".repeat(32);
        assert_eq!(
            normalize("sha256", Some(&upper), 64).unwrap(),
            Some("ab".repeat(32))
        );
    }
}
