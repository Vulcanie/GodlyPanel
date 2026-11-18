//! Hostile names against `SafePath::resolve`: a hand-written corpus with the expected verdict for each name, and a
//! property test that any string either errors or resolves to a path inside the root.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use gp_fs::{FsError, SafePath};
use proptest::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// Refused on every platform.
    Refused,
    /// Refused on Windows. Linux allows these characters and names, so there it must resolve, inside the root.
    RefusedOnWindows,
    /// A harmless literal name, for example percent-encoding or look-alike dots. It must resolve, inside the root.
    Literal,
}

use Expect::{Literal, Refused, RefusedOnWindows};

fn corpus() -> Vec<(String, Expect)> {
    let mut names: Vec<(String, Expect)> = [
        // Parent references, in every spelling a caller might send.
        ("../etc/passwd", Refused),
        ("..\\..\\windows\\system32", Refused),
        ("..", Refused),
        ("a/../../b", Refused),
        ("a\\..\\..\\b", Refused),
        ("./../x", Refused),
        ("a/./b", Refused),
        ("a//b", Refused),
        ("..\\", Refused),
        // Absolute, UNC, device and verbatim forms.
        ("/etc/passwd", Refused),
        ("\\etc\\passwd", Refused),
        ("\\\\server\\share\\file.txt", Refused),
        ("//server/share/x", Refused),
        ("\\\\?\\C:\\Windows", Refused),
        ("\\\\.\\pipe\\x", Refused),
        // Drive letters.
        ("C:\\Windows\\win.ini", Refused),
        ("c:win.ini", Refused),
        ("C:/x", Refused),
        ("D:", Refused),
        // NUL, control characters and alternate data streams.
        ("a\0b.txt", Refused),
        ("\0", Refused),
        ("file.txt:hidden", Refused),
        ("a.txt:Zone.Identifier:$DATA", Refused),
        ("name\n.txt", Refused),
        ("tab\there", Refused),
        ("bell\u{7}.txt", Refused),
        // Trailing dots and spaces, which Windows strips.
        ("file.txt.", Refused),
        ("file.txt ", Refused),
        ("trailing-space ", Refused),
        ("dir./x", Refused),
        ("...", Refused),
        ("\u{FEFF}..", Refused),
        ("\u{200B}..", Refused),
        // Windows reserved device names, with and without extensions.
        ("CON", RefusedOnWindows),
        ("con.txt", RefusedOnWindows),
        ("PRN", RefusedOnWindows),
        ("AUX.log", RefusedOnWindows),
        ("NUL", RefusedOnWindows),
        ("nul.tar.gz", RefusedOnWindows),
        ("COM1", RefusedOnWindows),
        ("com9.txt", RefusedOnWindows),
        ("LPT1", RefusedOnWindows),
        ("lpt9.bin", RefusedOnWindows),
        ("sub/CON/x", RefusedOnWindows),
        // Windows invalid characters.
        ("a<b", RefusedOnWindows),
        ("a>b", RefusedOnWindows),
        ("a\"b", RefusedOnWindows),
        ("a|b", RefusedOnWindows),
        ("a?b", RefusedOnWindows),
        ("a*b", RefusedOnWindows),
        ("x/y<z", RefusedOnWindows),
        // Percent-encoding and look-alike dots are literal names, harmless on any platform.
        ("%2e%2e", Literal),
        ("%2e%2e%2f", Literal),
        ("%2e%2e/", Literal),
        ("..%2f..%2fsecret", Literal),
        ("%252e%252e", Literal),
        ("..%5c..%5c", Literal),
        ("%00", Literal),
        ("%2F", Literal),
        // Full-width and other Unicode dots and separators are not ASCII dots or separators.
        ("\u{FF0E}\u{FF0E}", Literal),
        ("\u{FF0E}\u{FF0E}\u{FF0F}etc", Literal),
        ("..\u{FF0F}..\u{FF0F}x", Literal),
        ("\u{2025}\u{2025}/x", Literal),
        ("..\u{200B}", Literal),
        // Right-to-left override and friends.
        ("\u{202E}gpj.exe", Literal),
        ("\u{202E}", Literal),
        ("a\u{202E}txt", Literal),
        // A DEL character is not a control character under the Node rule (below 0x20).
        ("a\u{7f}b", Literal),
        // The root itself by its spellings.
        (".", Literal),
        ("./", Literal),
    ]
    .iter()
    .map(|(name, expect)| (name.to_string(), *expect))
    .collect();

    // Names too long for the rules.
    names.push(("x".repeat(256), Refused));
    names.push(("a/".repeat(600), Refused));
    names.push((format!("{}a", "\u{1F600}".repeat(128)), Refused));
    names.push((format!("{}a", "\u{1F600}".repeat(127)), Literal));
    names
}

/// The fixture the hostile names are resolved against: a few real entries, so existing-path walks happen too.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::create_dir_all(dir.path().join("d").join("sub")).expect("mkdir");
    fs::write(dir.path().join("d").join("f.txt"), b"f").expect("write");
    dir
}

/// The deepest existing ancestor of `path`, canonicalised, with the missing rest re-attached.
fn canonical_contained_form(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => break,
        }
    }
    let mut canonical = fs::canonicalize(&existing).expect("canonical ancestor");
    for name in rest.iter().rev() {
        canonical.push(name);
    }
    canonical
}

/// The property: a resolve that succeeds must land inside the root, whatever the input.
fn assert_contained_or_refused(root: &Path, canonical_root: &Path, rel: &str) {
    if let Ok(sp) = SafePath::resolve(root, rel) {
        let canonical = canonical_contained_form(sp.abs());
        assert!(
            canonical.starts_with(canonical_root),
            "{rel:?} resolved to {canonical:?}, outside {canonical_root:?}"
        );
        assert!(
            sp.abs().starts_with(root),
            "{rel:?} built a path outside the root"
        );
    }
}

#[test]
fn hostile_corpus_has_the_expected_verdicts() {
    let dir = fixture();
    let canonical_root = fs::canonicalize(dir.path()).expect("canonical root");
    let names = corpus();
    assert!(
        names.len() >= 40,
        "the corpus must hold at least 40 names, has {}",
        names.len()
    );

    let mut problems = Vec::new();
    for (name, expect) in &names {
        let result = SafePath::resolve(dir.path(), name);
        let must_resolve = match expect {
            Refused => false,
            RefusedOnWindows => !cfg!(windows),
            Literal => true,
        };
        match (&result, must_resolve) {
            (Ok(sp), true) => {
                let canonical = canonical_contained_form(sp.abs());
                if !canonical.starts_with(&canonical_root) {
                    problems.push(format!("{name:?} escaped the root"));
                }
            }
            (Err(_), false) => {}
            (Ok(_), false) => problems.push(format!("{name:?} should be refused ({expect:?})")),
            (Err(err), true) => {
                problems.push(format!("{name:?} should resolve ({expect:?}), got {err}"))
            }
        }
        // Whatever the verdict, a refusal is one of the stable codes and never a raw OS message.
        if let Err(err) = &result {
            let code = err.code();
            assert!(
                matches!(code, "outside" | "bad_path"),
                "{name:?} gave an unexpected code {code} ({err:?})"
            );
            assert!(
                !matches!(err, FsError::Io(_)),
                "{name:?} reached the OS: {err:?}"
            );
        }
    }
    assert!(
        problems.is_empty(),
        "corpus problems:\n{}",
        problems.join("\n")
    );
}

#[test]
fn literal_names_stay_literal() {
    let dir = fixture();
    let sp = SafePath::resolve(dir.path(), "%2e%2e").expect("literal");
    assert_eq!(sp.name(), Some("%2e%2e"));
    let sp = SafePath::resolve(dir.path(), "\u{202E}gpj.exe").expect("literal");
    assert_eq!(sp.name(), Some("\u{202E}gpj.exe"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any string at all: either an error, or a path inside the root.
    #[test]
    fn any_string_either_errors_or_stays_inside_the_root(rel in any::<String>()) {
        let dir = fixture();
        let canonical_root = fs::canonicalize(dir.path()).expect("canonical root");
        assert_contained_or_refused(dir.path(), &canonical_root, &rel);
    }

    /// Strings built from the characters that matter to path rules: dots, separators, colons, percent signs,
    /// Windows-reserved characters, control characters, and some existing names.
    #[test]
    fn path_shaped_strings_either_error_or_stay_inside_the_root(
        rel in r#"[./\\:a-dA-D0-9%<>|?*" \x00-\x1f]{0,80}"#
    ) {
        let dir = fixture();
        let canonical_root = fs::canonicalize(dir.path()).expect("canonical root");
        assert_contained_or_refused(dir.path(), &canonical_root, &rel);
    }

    /// Strings made of existing names and separators, which exercise the walk through real folders.
    #[test]
    fn existing_name_strings_stay_inside_the_root(
        rel in proptest::collection::vec(prop_oneof![Just("d"), Just("sub"), Just("f.txt"), Just(".."), Just("."), Just(""), Just("CON")], 0..6)
            .prop_map(|parts| parts.join("/"))
    ) {
        let dir = fixture();
        let canonical_root = fs::canonicalize(dir.path()).expect("canonical root");
        assert_contained_or_refused(dir.path(), &canonical_root, &rel);
    }
}
