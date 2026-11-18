#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The direct-link source: confirmation first, the file name a link gives, and the host the guard may ask.

use gp_mods::sources::url::DirectLink;
use gp_mods::{Ctx, ModSource};

fn trusted() -> Ctx {
    Ctx {
        trusted: true,
        ..Ctx::default()
    }
}

#[tokio::test]
async fn a_pasted_link_is_not_installed_until_the_person_trusts_it() {
    let link = "https://files.example.org/mods/Some%20Mod.jar";
    let err = DirectLink.resolve(link, &Ctx::default()).await.unwrap_err();
    assert_eq!(err.code(), "untrusted_address");
    assert_eq!(err.status(), 400);
}

#[tokio::test]
async fn a_trusted_link_names_the_file_it_gives_decoded_and_has_no_checksum() {
    let link = "https://files.example.org/mods/Some%20Mod.jar";
    let resolved = DirectLink.resolve(link, &trusted()).await.unwrap();
    assert_eq!(resolved.source, "url");
    assert_eq!(resolved.reference, link);
    assert_eq!(resolved.name, "Some Mod.jar");
    assert_eq!(resolved.files.len(), 1);
    assert_eq!(resolved.files[0].url, link);
    assert_eq!(resolved.files[0].name, "Some Mod.jar");
    assert!(
        resolved.files[0].sha256.is_none()
            && resolved.files[0].sha512.is_none()
            && resolved.files[0].sha1.is_none()
    );
}

#[tokio::test]
async fn a_name_that_does_not_decode_falls_back_to_download() {
    let link = "https://files.example.org/mods/%ZZbad.jar";
    let resolved = DirectLink.resolve(link, &trusted()).await.unwrap();
    assert_eq!(resolved.name, "download");
}

#[tokio::test]
async fn something_that_is_not_a_direct_link_is_refused_even_when_trusted() {
    let err = DirectLink
        .resolve("https://files.example.org/page", &trusted())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "bad_ref");
    let plain = DirectLink
        .resolve("owner-name", &trusted())
        .await
        .unwrap_err();
    assert_eq!(plain.code(), "bad_ref");
}

#[test]
fn the_host_the_guard_may_ask_is_the_links_own_host_and_nothing_else() {
    assert_eq!(
        DirectLink.hosts("https://files.example.org/x.jar"),
        vec!["files.example.org".to_owned()]
    );
    assert!(
        DirectLink
            .hosts("https://files.example.org/page")
            .is_empty(),
        "no host for an address that is not a link"
    );
    assert!(
        DirectLink.hosts("https://10.0.0.1/x.jar").is_empty(),
        "no host for a refused address"
    );
}
