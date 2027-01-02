//! The release's `update-manifest.json` (format 1), its Ed25519 signature, and the SHA-256 checks made against it.
//!
//! Ported from `src/shared/updateKey.js`, `src/server/util/updateSignature.js` and the checks in
//! `src/server/services/selfUpdate.js` (ADR-016 item 5). Nothing here reads the environment: the caller passes the
//! override key and the test waiver in, so every rule can be tested on any machine.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::pkcs8::DecodePublicKey;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The only manifest format this code reads.
pub const FORMAT: u64 = 1;
/// The release asset that holds the manifest.
pub const MANIFEST_ASSET: &str = "update-manifest.json";
/// The release asset that holds the base64 signature of the manifest's exact bytes.
pub const SIGNATURE_ASSET: &str = "update-manifest.json.sig";

/// What is signed is this label followed by the manifest's exact bytes, so a signature made for another purpose with the
/// same key cannot be passed off as one for a manifest.
const LABEL: &[u8] = b"GodlyPanel update manifest v1\n";

/// The project's public keys (base64 SPKI DER), built into the app. Mirrors `UPDATE_PUBLIC_KEYS` in `updateKey.js`.
pub const UPDATE_PUBLIC_KEYS: &[&str] =
    &["MCowBQYDK2VwAyEAYpxpDVYQlvoIHsDXRKOMULc6kQ7+ZQr83WYTsHzisFY="];

/// One downloadable file of a release: the whole package or the app-only update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// One file inside the app-only update, as listed by the update's own manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// `update-manifest.json`. The release manifest names the two downloads; the list inside the app-only zip names its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u64,
    pub version: String,
    pub electron: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<Entry>,
    /// The Linux system install's package. Older panels ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileEntry>,
}

/// Read a manifest's bytes. A UTF-8 byte order mark is allowed; anything else that is not format 1 is refused.
pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let manifest: Manifest = serde_json::from_slice(body)
        .map_err(|_| "The update manifest isn't readable.".to_owned())?;
    if manifest.format != FORMAT {
        return Err(
            "The update manifest is in a format this version of the panel doesn't understand."
                .to_owned(),
        );
    }
    Ok(manifest)
}

/// The bytes a signature covers: the label, then the manifest exactly as it was published.
pub fn signed_message(manifest: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(LABEL.len() + manifest.len());
    message.extend_from_slice(LABEL);
    message.extend_from_slice(manifest);
    message
}

/// The keys in force: the override (`GHP_UPDATE_PUBLIC_KEY`, read by the caller) when it is non-empty, else the built-in ones.
pub fn trusted_keys(override_key: Option<&str>) -> Vec<String> {
    match override_key.filter(|k| !k.is_empty()) {
        Some(key) => vec![key.to_owned()],
        None => UPDATE_PUBLIC_KEYS.iter().map(|k| (*k).to_owned()).collect(),
    }
}

/// Must an update be signed? Yes whenever there is a key to check against, unless the test waiver applies (the caller
/// computes it from `GHP_UPDATE_UNSIGNED_OK=1` together with `GHP_UPDATE_API`).
pub fn signature_required(keys: &[String], waived: bool) -> bool {
    !waived && !keys.is_empty()
}

/// Is `signature` (base64) a valid Ed25519 signature of this manifest by any of `public_keys` (base64 SPKI DER)?
/// Never fails: anything malformed is simply not valid.
pub fn verify_signature(manifest: &[u8], signature: &str, public_keys: &[String]) -> bool {
    let Ok(sig_bytes) = STANDARD.decode(signature.trim()) else {
        return false;
    };
    let Ok(sig_array) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    let signature = Signature::from_bytes(&sig_array);
    let message = signed_message(manifest);
    public_keys.iter().any(|key| {
        STANDARD
            .decode(key.trim())
            .ok()
            .and_then(|der| VerifyingKey::from_public_key_der(&der).ok())
            .is_some_and(|verifying| verifying.verify(&message, &signature).is_ok())
    })
}

/// Lowercase hex SHA-256 of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Lowercase hex SHA-256 of a file, read in chunks.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Check a file against the size and SHA-256 its manifest entry gives. The message names the file, not its contents.
pub fn verify_file(path: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let name = path.display();
    let len = fs::metadata(path)
        .map_err(|e| format!("{name} can't be read: {e}"))?
        .len();
    if len != size {
        return Err(format!(
            "{name} isn't what its list says, so it was not used."
        ));
    }
    let digest = sha256_file(path).map_err(|e| format!("{name} can't be read: {e}"))?;
    if digest != sha256 {
        return Err(format!(
            "{name} isn't what its list says, so it was not used."
        ));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::pkcs8::EncodePublicKey;
    use ed25519_dalek::Signer;
    use ed25519_dalek::SigningKey;

    // Made by scripts/sign-update.mjs with a throwaway key (its private half was not kept). Only the public half is here.
    const FIXTURE_MANIFEST: &[u8] = include_bytes!("../tests/fixtures/update-manifest.json");
    const FIXTURE_SIGNATURE: &str = include_str!("../tests/fixtures/update-manifest.json.sig");
    const FIXTURE_PUBLIC_KEY: &str = include_str!("../tests/fixtures/test-public-key.txt");

    /// A key pair from a fixed seed, so no randomness is needed: (base64 signature, base64 SPKI public key).
    fn sign_with(seed: u8, manifest: &[u8]) -> (String, String) {
        let key = SigningKey::from_bytes(&[seed; 32]);
        let signature = key.sign(&signed_message(manifest));
        let der = key
            .verifying_key()
            .to_public_key_der()
            .expect("an Ed25519 public key encodes");
        (
            STANDARD.encode(signature.to_bytes()),
            STANDARD.encode(der.as_bytes()),
        )
    }

    fn release_manifest() -> Vec<u8> {
        br#"{"format":1,"version":"1.2.3","electron":"44.4.5","full":{"name":"GodlyPanel-1.2.3-win.zip","size":10,"sha256":"aa"}}"#.to_vec()
    }

    #[test]
    fn fixture_made_by_the_signing_script_verifies() {
        assert!(verify_signature(
            FIXTURE_MANIFEST,
            FIXTURE_SIGNATURE,
            &[FIXTURE_PUBLIC_KEY.trim().to_owned()]
        ));
    }

    #[test]
    fn fixture_manifest_parses_as_format_one() {
        let manifest = parse(FIXTURE_MANIFEST).expect("the fixture is a valid manifest");
        assert_eq!(manifest.version, "9.9.9-fixture");
        assert_eq!(manifest.electron, "44.4.5");
        assert!(manifest.app.is_some() && manifest.full.is_some());
    }

    #[test]
    fn a_manifest_changed_by_one_byte_fails() {
        let mut changed = FIXTURE_MANIFEST.to_vec();
        changed.push(b' ');
        assert!(!verify_signature(
            &changed,
            FIXTURE_SIGNATURE,
            &[FIXTURE_PUBLIC_KEY.trim().to_owned()]
        ));
    }

    #[test]
    fn a_signature_from_another_key_fails() {
        let manifest = release_manifest();
        let (signature, mine) = sign_with(1, &manifest);
        let (_, other) = sign_with(2, &manifest);
        assert!(verify_signature(
            &manifest,
            &signature,
            std::slice::from_ref(&mine)
        ));
        assert!(!verify_signature(&manifest, &signature, &[other]));
    }

    #[test]
    fn any_of_several_keys_is_enough() {
        let manifest = release_manifest();
        let (signature, theirs) = sign_with(2, &manifest);
        let (_, mine) = sign_with(1, &manifest);
        assert!(verify_signature(&manifest, &signature, &[mine, theirs]));
    }

    #[test]
    fn missing_or_malformed_signatures_fail() {
        let manifest = release_manifest();
        let (_, key) = sign_with(1, &manifest);
        let keys = std::slice::from_ref(&key);
        assert!(!verify_signature(&manifest, "", keys), "unsigned");
        assert!(!verify_signature(&manifest, "not base64 !!", keys));
        assert!(
            !verify_signature(&manifest, &STANDARD.encode([0u8; 12]), keys),
            "too short"
        );
        assert!(!verify_signature(
            &manifest,
            &STANDARD.encode([0u8; 64]),
            &["not a key".to_owned()]
        ));
    }

    #[test]
    fn the_built_in_key_is_a_valid_public_key() {
        let built_in = trusted_keys(None);
        let der = STANDARD.decode(&built_in[0]).expect("base64");
        assert!(VerifyingKey::from_public_key_der(&der).is_ok());
    }

    #[test]
    fn the_override_key_replaces_the_built_in_ones() {
        assert_eq!(trusted_keys(Some("abc")), vec!["abc".to_owned()]);
        assert_eq!(
            trusted_keys(Some("")),
            trusted_keys(None),
            "an empty override is no override"
        );
        assert_eq!(
            trusted_keys(None),
            UPDATE_PUBLIC_KEYS
                .iter()
                .map(|k| (*k).to_owned())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn signatures_are_required_unless_there_is_no_key_or_the_test_waiver_applies() {
        let keys = trusted_keys(None);
        assert!(signature_required(&keys, false));
        assert!(!signature_required(&keys, true), "the test waiver");
        assert!(!signature_required(&[], false), "nothing to check against");
    }

    #[test]
    fn sha256_matches_the_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_file_is_checked_for_size_and_checksum() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("payload.bin");
        fs::write(&file, b"abc").expect("write");
        let good = sha256_hex(b"abc");
        assert!(verify_file(&file, 3, &good).is_ok());
        assert!(verify_file(&file, 4, &good).is_err(), "wrong size");
        let other = sha256_hex(b"abd");
        assert!(
            verify_file(&file, 3, &other).is_err(),
            "same size, different content"
        );
        assert!(
            verify_file(&dir.path().join("missing"), 3, &good).is_err(),
            "missing file"
        );
    }

    #[test]
    fn parse_refuses_other_formats_and_garbage() {
        assert!(parse(br#"{"format":2,"version":"1","electron":"1"}"#).is_err());
        assert!(parse(b"not json").is_err());
        assert!(parse(br#"{"format":1,"version":"1","electron":"1"}"#).is_ok());
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(br#"{"format":1,"version":"1","electron":"1"}"#);
        assert!(parse(&with_bom).is_ok(), "a byte order mark is allowed");
    }
}
