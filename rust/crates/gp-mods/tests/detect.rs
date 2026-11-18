#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `detect_source`: every host rule, the package-name form, the direct-file extensions, and every refusal the Node code makes.

use gp_mods::detect_source;

fn source_of(input: &str) -> Option<(&'static str, String)> {
    detect_source(input).map(|d| (d.source, d.reference))
}

#[test]
fn a_bare_number_of_three_to_twelve_digits_is_a_workshop_item() {
    assert_eq!(
        source_of("1234567890"),
        Some(("workshop", "1234567890".to_owned()))
    );
    assert_eq!(source_of("123"), Some(("workshop", "123".to_owned())));
    assert_eq!(source_of("12"), None);
    assert_eq!(source_of("1234567890123"), None);
    assert_eq!(
        source_of("  1234567  "),
        Some(("workshop", "1234567".to_owned())),
        "input is trimmed"
    );
}

#[test]
fn steam_workshop_pages_name_their_item_by_id() {
    assert_eq!(
        source_of("https://steamcommunity.com/sharedfiles/filedetails/?id=1234567"),
        Some(("workshop", "1234567".to_owned()))
    );
    assert_eq!(
        source_of("https://www.steamcommunity.com/workshop/filedetails/?id=7654321&searchtext=x"),
        Some(("workshop", "7654321".to_owned()))
    );
    assert_eq!(
        source_of("https://steamcommunity.com/sharedfiles/filedetails/?id=abc"),
        None
    );
    assert_eq!(source_of("https://steamcommunity.com/app/440900"), None);
}

#[test]
fn owner_name_and_owner_name_with_a_version_are_thunderstore_packages() {
    assert_eq!(
        source_of("Owner-Name"),
        Some(("thunderstore", "Owner-Name".to_owned()))
    );
    assert_eq!(
        source_of("Owner_1-Name_2"),
        Some(("thunderstore", "Owner_1-Name_2".to_owned()))
    );
    assert_eq!(
        source_of("Owner_1-Name_2-1.2.3"),
        Some(("thunderstore", "Owner_1-Name_2-1.2.3".to_owned()))
    );
    assert_eq!(
        source_of("Owner-Name-Extra-1.2.3"),
        None,
        "three dashes is not a package name"
    );
    assert_eq!(
        source_of("Owner-Name-1.2.3"),
        Some(("thunderstore", "Owner-Name-1.2.3".to_owned()))
    );
    assert_eq!(source_of("Owner-Name-1.2"), None);
    assert_eq!(source_of("Owner Name"), None);
}

#[test]
fn thunderstore_page_addresses_name_the_package() {
    assert_eq!(
        source_of("https://thunderstore.io/c/valheim/p/Owner/Name/"),
        Some(("thunderstore", "Owner-Name".to_owned()))
    );
    assert_eq!(
        source_of("https://thunderstore.io/c/valheim/p/Owner/Name/versions/"),
        Some(("thunderstore", "Owner-Name".to_owned())),
        "anything after the package is allowed"
    );
    assert_eq!(source_of("https://thunderstore.io/c/valheim/"), None);
    assert_eq!(
        source_of("https://thunderstore.io.evil.example/c/valheim/p/Owner/Name/"),
        None,
        "the host must match exactly"
    );
}

#[test]
fn modrinth_project_pages_name_the_slug() {
    assert_eq!(
        source_of("https://modrinth.com/mod/sodium"),
        Some(("modrinth", "sodium".to_owned()))
    );
    assert_eq!(
        source_of("https://modrinth.com/mod/sodium/version/1.0"),
        Some(("modrinth", "sodium".to_owned()))
    );
    assert_eq!(
        source_of("https://modrinth.com/plugin/essentials"),
        Some(("modrinth", "essentials".to_owned()))
    );
    assert_eq!(source_of("https://modrinth.com/user/someone"), None);
    assert_eq!(source_of("https://modrinth.com/mod/bad%20slug"), None);
}

#[test]
fn curseforge_project_pages_name_the_slug_in_lower_case_only() {
    assert_eq!(
        source_of("https://www.curseforge.com/minecraft/mc-mods/jei"),
        Some(("curseforge", "jei".to_owned()))
    );
    assert_eq!(
        source_of("https://curseforge.com/minecraft/mc-mods/jei/files"),
        Some(("curseforge", "jei".to_owned()))
    );
    assert_eq!(
        source_of("https://curseforge.com/Minecraft/mc-mods/JEI"),
        None
    );
    assert_eq!(source_of("https://curseforge.com/minecraft"), None);
}

#[test]
fn github_repositories_and_releases_name_owner_and_repo_with_an_optional_tag() {
    assert_eq!(
        source_of("https://github.com/owner/repo"),
        Some(("github", "owner/repo".to_owned()))
    );
    assert_eq!(
        source_of("https://github.com/owner/repo/"),
        Some(("github", "owner/repo".to_owned()))
    );
    assert_eq!(
        source_of("https://github.com/owner/repo/releases"),
        Some(("github", "owner/repo".to_owned()))
    );
    assert_eq!(
        source_of("https://github.com/owner/repo/releases/latest"),
        Some(("github", "owner/repo".to_owned()))
    );
    assert_eq!(
        source_of("https://github.com/owner/repo/releases/tag/v1.0"),
        Some(("github", "owner/repo@v1.0".to_owned()))
    );
    assert_eq!(source_of("https://github.com/owner/repo/tree/main"), None);
}

#[test]
fn a_release_asset_on_github_is_a_direct_file() {
    assert_eq!(
        source_of("https://github.com/owner/repo/releases/download/v1/mod.jar"),
        Some((
            "url",
            "https://github.com/owner/repo/releases/download/v1/mod.jar".to_owned()
        ))
    );
}

#[test]
fn any_other_https_address_is_a_direct_file_only_when_the_path_names_a_mod_type() {
    for ext in ["zip", "jar", "dll", "pak", "vpk", "JAR", "Zip"] {
        let link = format!("https://files.example.org/downloads/thing.{ext}");
        assert_eq!(source_of(&link), Some(("url", link.clone())), "{ext}");
    }
    assert_eq!(
        source_of("https://files.example.org/mod.jar?token=abc#frag"),
        Some((
            "url",
            "https://files.example.org/mod.jar?token=abc#frag".to_owned()
        )),
        "the query and fragment don't count toward the type"
    );
    assert_eq!(source_of("https://files.example.org/page"), None);
    assert_eq!(source_of("https://files.example.org/mod.jar.html"), None);
}

#[test]
fn addresses_on_this_machine_or_its_network_are_not_downloaded_from() {
    for link in [
        "https://localhost/mod.jar",
        "https://printer.local/mod.jar",
        "https://svc.internal/mod.jar",
        "https://svc.localhost/mod.jar",
        "https://svc.internal./mod.jar",
        "https://10.0.0.1/mod.jar",
        "https://192.168.1.10/mod.jar",
        "https://93.184.216.34/mod.jar",
        "https://[::1]/mod.jar",
        "https://[fd00::1]/mod.jar",
    ] {
        assert_eq!(source_of(link), None, "{link}");
    }
}

#[test]
fn a_link_must_be_https_with_no_user_name_and_no_explicit_port() {
    assert_eq!(source_of("http://files.example.org/mod.jar"), None);
    assert_eq!(
        source_of("https://user:pass@files.example.org/mod.jar"),
        None
    );
    assert_eq!(source_of("https://user@files.example.org/mod.jar"), None);
    assert_eq!(source_of("https://files.example.org:8443/mod.jar"), None);
    assert_eq!(
        source_of("https://files.example.org:443/mod.jar"),
        Some(("url", "https://files.example.org:443/mod.jar".to_owned())),
        "the default port is the same as no port"
    );
}

#[test]
fn control_characters_empty_input_and_overlong_input_are_refused() {
    assert_eq!(source_of("https://files.example.org/mod\u{7}.jar"), None);
    assert_eq!(
        source_of("https://files.example.org/mod.jar\n"),
        Some(("url", "https://files.example.org/mod.jar".to_owned())),
        "a trailing newline is trimmed away"
    );
    assert_eq!(source_of(""), None);
    assert_eq!(source_of("   "), None);
    let long = format!("https://files.example.org/{}.jar", "a".repeat(2100));
    assert_eq!(source_of(&long), None);
}

#[test]
fn a_plain_word_with_a_slash_is_not_a_package_name() {
    assert_eq!(source_of("owner/repo"), None);
    assert_eq!(source_of("just words"), None);
}

#[test]
fn a_host_that_only_contains_a_known_name_is_not_that_host() {
    assert_eq!(
        source_of("https://thunderstore.io.example.org/mod.jar"),
        Some((
            "url",
            "https://thunderstore.io.example.org/mod.jar".to_owned()
        )),
        "it is a direct file, not a Thunderstore page"
    );
    assert_eq!(
        source_of("https://example.org/thunderstore.io/mod.jar"),
        Some((
            "url",
            "https://example.org/thunderstore.io/mod.jar".to_owned()
        ))
    );
}
