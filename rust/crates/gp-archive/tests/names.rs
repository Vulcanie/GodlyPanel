#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Component, Path};

use gp_archive::validate_entry_name;
use proptest::prelude::*;

/// Whatever the validator accepts must stay inside the destination folder, whatever host it runs on.
fn assert_stays_inside(name: &str) -> Result<(), TestCaseError> {
    let Ok(parts) = validate_entry_name(name) else {
        return Ok(());
    };
    let dest = Path::new("extraction-root");
    let mut joined = dest.to_path_buf();
    for part in &parts {
        prop_assert!(!part.is_empty(), "empty component from {name:?}");
        prop_assert!(part != "." && part != "..", "dot component from {name:?}");
        prop_assert!(
            !part.contains(['/', '\\', ':', '\0']),
            "separator in component from {name:?}"
        );
        joined.push(part);
    }
    prop_assert!(joined.starts_with(dest), "{name:?} escapes the destination");
    let below: Vec<Component<'_>> = joined.strip_prefix(dest).unwrap().components().collect();
    prop_assert_eq!(below.len(), parts.len());
    for component in below {
        prop_assert!(
            matches!(component, Component::Normal(_)),
            "non-normal component from {name:?}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn names_built_from_path_characters_never_escape(name in "[a-zA-Z0-9 ./\\\\:_~-]{0,40}") {
        assert_stays_inside(&name)?;
    }

    #[test]
    fn arbitrary_unicode_names_never_escape(name in ".{0,40}") {
        assert_stays_inside(&name)?;
    }

    #[test]
    fn names_with_dot_dot_segments_are_always_refused(prefix in "[a-z]{0,5}", sep in "[/\\\\]", suffix in "[a-z]{0,5}") {
        let name = format!("{prefix}{sep}..{sep}{suffix}");
        prop_assert!(validate_entry_name(&name).is_err(), "{name:?} should be refused");
    }
}
