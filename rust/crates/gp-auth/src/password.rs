//! Password rules, hashing and checking. Ports the Node panel's `util/passwordRules.js` and the bcrypt
//! handling in `data/userStore.js`, so hashes and messages are interchangeable between the two.

/// Fewest characters (Unicode code points) a password may have.
pub const MIN_LENGTH: usize = 8;

/// Most bytes a password may have. bcrypt only reads the first 72, so anything longer is refused.
pub const MAX_BYTES: usize = 72;

/// bcrypt work factor for newly stored hashes, the same as the Node panel.
pub const BCRYPT_COST: u32 = 12;

/// Passwords that appear at the top of every list of leaked passwords, long enough to pass a length check.
const COMMON: &[&str] = &[
    "password",
    "password1",
    "password12",
    "password123",
    "password1234",
    "passw0rd",
    "p@ssw0rd",
    "p@ssword",
    "12345678",
    "123456789",
    "1234567890",
    "123123123",
    "11111111",
    "00000000",
    "87654321",
    "987654321",
    "qwertyui",
    "qwerty123",
    "qwertyuiop",
    "1q2w3e4r",
    "1qaz2wsx",
    "abc12345",
    "abcd1234",
    "abcdefgh",
    "asdfghjk",
    "iloveyou",
    "letmein1",
    "welcome1",
    "welcome123",
    "admin123",
    "administrator",
    "changeme",
    "godlypanel",
    "minecraft",
    "gameserver",
    "football",
    "baseball",
    "superman",
    "trustno1",
    "monkey123",
    "dragon123",
];

/// A real bcrypt hash (cost 12) of a throwaway value. Checking against it costs the same time as a real
/// check, so an unknown account cannot be told apart by how quickly the sign-in answers. Same as Node.
const DUMMY_HASH: &str = "$2b$12$bRaJFtoRlDkppltmf2rbWOoqcmUIn1j.qdYfTrC/9LkeASbbDhKHS";

/// What is wrong with `password`, as the message shown to the person setting it, or `None` if it is acceptable.
///
/// `username` is the account's name; a password that is just the name (ignoring case, dots, dashes and
/// other punctuation) is refused. An empty `username` skips that check.
pub fn problem(password: &str, username: &str) -> Option<String> {
    if password.chars().count() < MIN_LENGTH {
        return Some(format!(
            "Choose a password of at least {MIN_LENGTH} characters. A few random words work well and are easy to remember."
        ));
    }
    if password.len() > MAX_BYTES {
        return Some(format!(
            "That password is too long: {MAX_BYTES} bytes is the most that can be used (about {MAX_BYTES} letters). Choose a shorter one."
        ));
    }
    let lowered = password.to_lowercase();
    if COMMON.contains(&lowered.as_str()) || is_repeated_unit(password) {
        return Some(
            "That password is one of the most common ones, and is among the first an attacker would try. Choose something less guessable, such as a few random words."
                .to_string(),
        );
    }
    if !username.is_empty() && squash(&lowered) == squash(&username.to_lowercase()) {
        return Some("The password can't be the same as the username.".to_string());
    }
    None
}

/// True when the password is one character repeated (`^(.)\1+$` in Node). Node's `.` works on UTF-16 code
/// units and does not match line terminators, so this compares code units the same way.
fn is_repeated_unit(password: &str) -> bool {
    let units: Vec<u16> = password.encode_utf16().collect();
    let Some(&first) = units.first() else {
        return false;
    };
    units.len() >= 2
        && units
            .iter()
            .all(|&u| u == first && !matches!(u, 0x0A | 0x0D | 0x2028 | 0x2029))
}

/// Keeps only the lowercase ASCII letters and digits, as Node's `replace(/[^a-z0-9]/g, "")` does.
fn squash(lowered: &str) -> String {
    lowered
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// Hashes `password` with bcrypt at cost 12, producing a `$2b$` hash the Node panel can verify.
///
/// # Errors
/// Returns the bcrypt library's message if hashing fails.
pub fn hash(password: &str) -> Result<String, String> {
    bcrypt::hash(password, BCRYPT_COST).map_err(|e| e.to_string())
}

/// Checks `password` against a stored bcrypt `hash`. Accepts `$2a$`, `$2b$`, `$2x$` and `$2y$` hashes.
/// A malformed hash gives `false`; this never panics.
pub fn verify(password: &str, hash: &str) -> bool {
    bcrypt::verify(password, hash).unwrap_or(false)
}

/// A valid cost-12 bcrypt hash to check against when the account does not exist, so the answer takes
/// as long as a real check. It never matches a real password on purpose.
pub fn dummy_hash() -> &'static str {
    DUMMY_HASH
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    /// Produced by the Node panel's bcryptjs (`hashSync("correct horse 9", 12)`).
    const NODE_HASH: &str = "$2b$12$14eqM3JXQLBvEf5Of0HqnOvLyTzHSuXgE.8xfqnsSjzQlCcSOspgK";

    fn hash_with_cost(password: &str, cost: u32) -> String {
        bcrypt::hash(password, cost).unwrap()
    }

    #[test]
    fn node_hash_verifies() {
        assert!(verify("correct horse 9", NODE_HASH));
        assert!(!verify("correct horse 10", NODE_HASH));
    }

    #[test]
    fn node_hash_with_2a_prefix_verifies() {
        let older = NODE_HASH.replacen("$2b$", "$2a$", 1);
        assert!(verify("correct horse 9", &older));
    }

    #[test]
    fn round_trip_at_low_cost() {
        let stored = hash_with_cost("a fine passphrase", 4);
        assert!(stored.starts_with("$2b$04$"));
        assert!(verify("a fine passphrase", &stored));
        assert!(!verify("a fine passphrase!", &stored));
    }

    #[test]
    fn hash_uses_cost_12_and_2b() {
        let stored = hash("a fine passphrase").unwrap();
        assert!(stored.starts_with("$2b$12$"));
        assert!(verify("a fine passphrase", &stored));
    }

    #[test]
    fn malformed_hashes_never_verify() {
        assert!(!verify("correct horse 9", ""));
        assert!(!verify("correct horse 9", "not a hash"));
        assert!(!verify("correct horse 9", "$2b$12$short"));
    }

    #[test]
    fn dummy_hash_is_valid_and_never_matches() {
        assert!(!verify("correct horse 9", dummy_hash()));
        assert!(!verify("", dummy_hash()));
    }

    #[test]
    fn too_short_by_code_points() {
        let msg = "Choose a password of at least 8 characters. A few random words work well and are easy to remember.";
        assert_eq!(problem("abc1234", "").as_deref(), Some(msg));
        // Four emoji are four characters, so they are too short even though they are 16 UTF-16 units.
        assert_eq!(problem("😀😀😀😀", "").as_deref(), Some(msg));
    }

    #[test]
    fn eight_emoji_are_long_enough() {
        // Node's repeated-character rule compares UTF-16 units, so a repeated emoji is not "one character".
        assert_eq!(problem(&"😀".repeat(8), ""), None);
    }

    #[test]
    fn too_many_bytes() {
        let msg = "That password is too long: 72 bytes is the most that can be used (about 72 letters). Choose a shorter one.";
        // 37 two-byte characters: 37 code points (long enough), 74 bytes.
        assert_eq!(problem(&"é".repeat(37), "").as_deref(), Some(msg));
        assert_eq!(problem(&"a".repeat(73), "").as_deref(), Some(msg));
    }

    #[test]
    fn seventy_two_bytes_is_allowed() {
        assert_eq!(problem(&"a1".repeat(36), ""), None);
        // 24 pairs of a 2-byte and a 1-byte character: 72 bytes exactly.
        assert_eq!(problem(&"éa".repeat(24), ""), None);
    }

    #[test]
    fn common_passwords_are_refused_ignoring_case() {
        let msg = "That password is one of the most common ones, and is among the first an attacker would try. Choose something less guessable, such as a few random words.";
        assert_eq!(problem("password123", "").as_deref(), Some(msg));
        assert_eq!(problem("Password1", "").as_deref(), Some(msg));
        assert_eq!(problem("GodlyPanel", "").as_deref(), Some(msg));
        assert_eq!(problem("12345678", "").as_deref(), Some(msg));
    }

    #[test]
    fn repeated_single_character_is_refused() {
        let msg = "That password is one of the most common ones, and is among the first an attacker would try. Choose something less guessable, such as a few random words.";
        assert_eq!(problem("aaaaaaaa", "").as_deref(), Some(msg));
        assert_eq!(problem("AAAAAAAAAA", "").as_deref(), Some(msg));
        assert_eq!(problem("--------", "").as_deref(), Some(msg));
        // Two different characters are not a repeat.
        assert_eq!(problem("aaaaaaab", ""), None);
    }

    #[test]
    fn same_as_username_ignores_case_and_punctuation() {
        let msg = "The password can't be the same as the username.";
        assert_eq!(problem("Jordan-22", "jordan.22").as_deref(), Some(msg));
        assert_eq!(problem("JORDAN22", "Jordan_22").as_deref(), Some(msg));
        // Empty username skips the check.
        assert_eq!(problem("jordan22", ""), None);
    }

    #[test]
    fn acceptable_password_passes() {
        assert_eq!(problem("correct horse 9", "alice"), None);
    }
}
