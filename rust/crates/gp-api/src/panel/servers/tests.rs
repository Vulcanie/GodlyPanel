#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;

use serde_json::json;

use super::detail::{config_names, launch_option_games, LAUNCH_OPTIONS_FILE};
use super::labels::{collapse, tags_of, valid_tag};

#[test]
fn tag_rules_match_the_pattern() {
    assert!(valid_tag("Test Bed"));
    assert!(valid_tag("v1.2"));
    assert!(valid_tag("Freunde"));
    assert!(valid_tag("友達"));
    assert!(valid_tag("Équipe"));
    assert!(valid_tag(&"x".repeat(24)));
    assert!(!valid_tag(""));
    assert!(!valid_tag(&"x".repeat(25)));
    assert!(!valid_tag("<b>"));
    assert!(!valid_tag("a;b"));
}

#[test]
fn whitespace_is_collapsed_and_trimmed() {
    assert_eq!(collapse("  Test   Bed \t"), "Test Bed");
    assert_eq!(collapse("   "), "");
}

#[test]
fn tags_are_trimmed_and_deduplicated_ignoring_case() {
    let raw = vec![
        json!("  Community "),
        json!("community"),
        json!("Test  Bed"),
    ];
    assert_eq!(
        tags_of(&raw).unwrap(),
        vec!["Community".to_string(), "Test Bed".to_string()]
    );
}

#[test]
fn a_tag_that_is_not_text_or_not_valid_is_refused() {
    assert!(tags_of(&[json!(1)]).is_err());
    assert!(tags_of(&[json!("<b>")]).is_err());
    assert!(tags_of(&[json!("   ")]).is_err());
}

#[test]
fn more_than_ten_tags_is_refused_but_duplicates_do_not_count() {
    let eleven: Vec<_> = (0..11).map(|i| json!(format!("t{i}"))).collect();
    assert!(tags_of(&eleven).is_err());
    let ten_with_repeats: Vec<_> = (0..10)
        .map(|i| json!(format!("t{i}")))
        .chain([json!("T0")])
        .collect();
    assert_eq!(tags_of(&ten_with_repeats).unwrap().len(), 10);
}

#[test]
fn config_names_list_the_settings_files_then_launch_options() {
    let none = HashSet::new();
    let games: HashSet<String> = ["valheim".to_string()].into_iter().collect();

    let paths = json!({ "configPaths": { "server": "a.ini", "game": "b.ini" } });
    assert_eq!(config_names(&none, &paths), vec!["server", "game"]);

    let single = json!({ "configPath": "x.ini" });
    assert_eq!(config_names(&none, &single), vec!["config"]);

    let valheim = json!({ "type": "Valheim", "startScriptPath": "start.bat" });
    assert_eq!(config_names(&games, &valheim), vec![LAUNCH_OPTIONS_FILE]);

    let no_script = json!({ "type": "Valheim" });
    assert!(config_names(&games, &no_script).is_empty());

    let other_game = json!({ "type": "minecraft", "startScriptPath": "start.bat" });
    assert!(config_names(&games, &other_game).is_empty());
}

#[test]
fn the_fixed_launch_option_games_are_always_there() {
    let set = launch_option_games(std::path::Path::new("no-such-games-folder"));
    for kind in ["valheim", "rust", "zomboid", "terraria"] {
        assert!(set.contains(kind), "{kind}");
    }
}
