//! Sign-in tokens and the `gp_session` cookie, byte-compatible with the Node panel (`src/server/middleware/auth.js`).
//!
//! A token is a JWT signed with HS256, built by hand from HMAC-SHA256 and unpadded base64url, the same
//! bytes that `jsonwebtoken` produces. The cookie is formatted the way Express's `res.cookie` and
//! `res.clearCookie` format it, so a browser sees no difference between the two panels.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Name of the session cookie. Same as the Node panel.
pub const COOKIE_NAME: &str = "gp_session";

/// How long a sign-in lasts: seven days, in seconds.
pub const TOKEN_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

/// The fixed JOSE header that every token this module signs carries.
const HEADER_JSON: &str = r#"{"alg":"HS256","typ":"JWT"}"#;

/// The claims of a sign-in token, as they appear in the payload.
///
/// Field names match the Node panel exactly (`u` is the username, `sv` the session version, `sid` the session record).
/// Unknown extra claims are ignored when decoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    /// User id.
    pub sub: String,
    /// Username at sign-in time.
    pub u: String,
    /// Role at sign-in time. The store is re-read on every request, so this is informational.
    pub role: String,
    /// Session version at sign-in time. Must still match the user record to be accepted.
    pub sv: i64,
    /// Id of the server-side session record. Absent on tokens minted before sessions existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// Issued-at, in whole seconds since the Unix epoch.
    pub iat: i64,
    /// Expiry, in whole seconds since the Unix epoch.
    pub exp: i64,
}

/// The claims to sign, without the issued-at and expiry times, which `sign` fills in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignClaims {
    /// User id.
    pub sub: String,
    /// Username.
    pub u: String,
    /// Role.
    pub role: String,
    /// Session version.
    pub sv: i64,
    /// Session record id, if any.
    pub sid: Option<String>,
}

/// Why a token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// Not three dot-separated base64url parts, or the header or payload is not valid JSON of the expected shape.
    Malformed,
    /// The header's `alg` is missing or is anything other than `HS256`.
    UnsupportedAlgorithm,
    /// The signature does not match the header and payload under this secret.
    InvalidSignature,
    /// The token's `exp` is at or before the current time.
    Expired,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Malformed => "malformed token",
            Self::UnsupportedAlgorithm => "unsupported token algorithm",
            Self::InvalidSignature => "invalid token signature",
            Self::Expired => "token expired",
        };
        f.write_str(text)
    }
}

impl std::error::Error for TokenError {}

/// Just the header field we check.
#[derive(Deserialize)]
struct Header {
    alg: Option<String>,
}

/// HMAC-SHA256 of `data` under `secret`. `None` only if the key cannot be used, which HMAC never reports in practice.
fn mac(secret: &str, data: &[u8]) -> Option<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(data);
    Some(mac.finalize().into_bytes().to_vec())
}

/// Sign `claims` with `secret`, valid from `now_secs` for `ttl_secs` seconds.
///
/// Returns `header.payload.signature`, each part unpadded base64url. If the MAC could not be computed (which does not happen
/// for HMAC), the signature part is empty, so the token fails verification rather than being trusted.
pub fn sign(claims: &SignClaims, secret: &str, now_secs: i64, ttl_secs: i64) -> String {
    let full = Claims {
        sub: claims.sub.clone(),
        u: claims.u.clone(),
        role: claims.role.clone(),
        sv: claims.sv,
        sid: claims.sid.clone(),
        iat: now_secs,
        exp: now_secs.saturating_add(ttl_secs),
    };
    let payload = serde_json::to_vec(&full).unwrap_or_default();
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(HEADER_JSON),
        URL_SAFE_NO_PAD.encode(payload)
    );
    let signature = mac(secret, signing_input.as_bytes()).unwrap_or_default();
    format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

/// Check a token and return its claims.
///
/// Only `HS256` is accepted. The signature is compared in constant time. A token whose `exp` is at or before `now_secs` is refused.
pub fn verify(token: &str, secret: &str, now_secs: i64) -> Result<Claims, TokenError> {
    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TokenError::Malformed);
    };

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| TokenError::Malformed)?;
    let header: Header =
        serde_json::from_slice(&header_bytes).map_err(|_| TokenError::Malformed)?;
    if header.alg.as_deref() != Some("HS256") {
        return Err(TokenError::UnsupportedAlgorithm);
    }

    let signature = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| TokenError::Malformed)?;
    let signing_input = format!("{header_b64}.{payload_b64}");
    let mut check =
        HmacSha256::new_from_slice(secret.as_bytes()).map_err(|_| TokenError::InvalidSignature)?;
    check.update(signing_input.as_bytes());
    check
        .verify_slice(&signature)
        .map_err(|_| TokenError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| TokenError::Malformed)?;
    let claims: Claims =
        serde_json::from_slice(&payload_bytes).map_err(|_| TokenError::Malformed)?;
    if claims.exp <= now_secs {
        return Err(TokenError::Expired);
    }
    Ok(claims)
}

/// Read the `gp_session` value out of a `Cookie` header.
///
/// Takes the first cookie with that name, splitting on `;` as Node does. Returns `None` when there is no header, no such
/// cookie, or the value has a malformed percent-escape or decodes to invalid UTF-8. A bad cookie is treated as no cookie.
pub fn read_session_cookie(cookie_header: Option<&str>) -> Option<String> {
    for part in cookie_header?.split(';') {
        let Some(eq) = part.find('=') else {
            continue;
        };
        if part[..eq].trim() == COOKIE_NAME {
            return percent_decode(part[eq + 1..].trim());
        }
    }
    None
}

/// Decode `%XX` escapes the way `decodeURIComponent` does. `None` on a bad escape or non-UTF-8 result.
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_value(*bytes.get(i + 1)?)?;
            let lo = hex_value(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Value of one ASCII hex digit.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The `Set-Cookie` value that signs a browser in with `token`.
///
/// Matches Express: `Max-Age` and `Expires` both describe the seven-day lifetime counted from `now_ms`, then `Path=/`,
/// `HttpOnly`, `Secure` when `secure`, and `SameSite=Strict`. The token is written unencoded, which is safe because a JWT
/// is only base64url characters and dots.
pub fn set_cookie(token: &str, secure: bool, now_ms: i64) -> String {
    set_cookie_for(token, secure, now_ms, TOKEN_TTL_SECONDS)
}

/// Like [`set_cookie`], with a lifetime of `max_age_secs` instead of seven days (a re-issued older sign-in keeps the time it had left).
pub fn set_cookie_for(token: &str, secure: bool, now_ms: i64, max_age_secs: i64) -> String {
    let expires_secs = now_ms.div_euclid(1000).saturating_add(max_age_secs);
    let mut cookie = format!(
        "{COOKIE_NAME}={token}; Max-Age={max_age_secs}; Path=/; Expires={}; HttpOnly",
        http_date(expires_secs)
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie.push_str("; SameSite=Strict");
    cookie
}

/// The `Set-Cookie` value that clears the session cookie, as Express's `res.clearCookie` writes it for path `/`.
pub fn clear_cookie() -> String {
    format!("{COOKIE_NAME}=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
}

/// Whether a request arrived over https (through the tunnel), so the cookie should carry `Secure`.
///
/// True when `x-forwarded-proto` is exactly `https`, or when a `cf-ray` header is present and non-empty.
pub fn is_secure_request(x_forwarded_proto: Option<&str>, cf_ray: Option<&str>) -> bool {
    x_forwarded_proto == Some("https") || cf_ray.is_some_and(|ray| !ray.is_empty())
}

/// Format Unix seconds as an RFC 7231 date, the way `Date.prototype.toUTCString` does.
fn http_date(epoch_secs: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let days = epoch_secs.div_euclid(86_400);
    let secs_of_day = epoch_secs.rem_euclid(86_400);
    // 1970-01-01 was a Thursday, which is index 4.
    let weekday = WEEKDAYS[usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0)];
    let (year, month, day) = civil_from_days(days);
    let month_name = MONTHS[usize::try_from(month - 1).unwrap_or(0).min(11)];
    format!(
        "{weekday}, {day:02} {month_name} {year:04} {:02}:{:02}:{:02} GMT",
        secs_of_day / 3600,
        secs_of_day % 3600 / 60,
        secs_of_day % 60
    )
}

/// Civil (year, month 1-12, day 1-31) for a count of days since 1970-01-01. Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const SECRET: &str = "test-secret-do-not-use";
    const IAT: i64 = 1_700_000_000;
    const EXP: i64 = 1_700_604_800;
    /// A moment inside the token's lifetime.
    const NOW: i64 = 1_700_000_100;

    /// Minted by the Node panel's jsonwebtoken 9.0.3:
    /// `jwt.sign({sub:'u_1',u:'alice',role:'admin',sv:3,sid:'sess-abc',iat,exp},SECRET,{algorithm:'HS256'})`.
    const NODE_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1XzEiLCJ1IjoiYWxpY2UiLCJyb2xlIjoiYWRtaW4iLCJzdiI6Mywic2lkIjoic2Vzcy1hYmMiLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDYwNDgwMH0.Ld9fhy1GfUGOkfCB8j-Ya900sEhorWBHdpYxCItmgt8";
    /// Minted by Node without a `sid` (a token from before sessions existed).
    const NODE_TOKEN_NO_SID: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1XzIiLCJ1IjoiYm9iIiwicm9sZSI6InZpZXdlciIsInN2IjowLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDYwNDgwMH0.C9mATuBAwj_tjUjcvms3qEHtLOEJErx62VdC2BL0jdk";
    /// Minted by Node with extra `extra` and `scope` claims.
    const NODE_TOKEN_EXTRA: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1XzEiLCJ1IjoiYWxpY2UiLCJyb2xlIjoiYWRtaW4iLCJzdiI6Mywic2lkIjoic2Vzcy1hYmMiLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDYwNDgwMCwiZXh0cmEiOnsieCI6MX0sInNjb3BlIjoiYSJ9.gd9I5FExHxLjCLfPvzxI4ceBfVPwxmxELMEFaqkTkjo";
    /// Minted by Node with exp at 1700000050, which is before NOW.
    const NODE_TOKEN_EXPIRED: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1XzEiLCJ1IjoiYWxpY2UiLCJyb2xlIjoiYWRtaW4iLCJzdiI6Mywic2lkIjoic2Vzcy1hYmMiLCJpYXQiOjE2OTk5OTAwMDAsImV4cCI6MTcwMDAwMDA1MH0.vYTYFDGCS26mJnE8Gzi9o-RpNGh3tJFqkogkMOQ5LzM";

    fn claims() -> SignClaims {
        SignClaims {
            sub: "u_1".into(),
            u: "alice".into(),
            role: "admin".into(),
            sv: 3,
            sid: Some("sess-abc".into()),
        }
    }

    /// Re-sign a token with its header replaced, keeping the payload and key.
    fn with_header(header_json: &str, token: &str) -> String {
        let parts: Vec<&str> = token.split('.').collect();
        let header = URL_SAFE_NO_PAD.encode(header_json);
        format!("{header}.{}.{}", parts[1], parts[2])
    }

    #[test]
    fn sign_matches_node_output_byte_for_byte() {
        assert_eq!(sign(&claims(), SECRET, IAT, EXP - IAT), NODE_TOKEN);
    }

    #[test]
    fn sign_without_sid_omits_the_claim() {
        let no_sid = SignClaims {
            sid: None,
            sub: "u_2".into(),
            u: "bob".into(),
            role: "viewer".into(),
            sv: 0,
        };
        assert_eq!(sign(&no_sid, SECRET, IAT, EXP - IAT), NODE_TOKEN_NO_SID);
    }

    #[test]
    fn verify_accepts_node_minted_token() {
        let got = verify(NODE_TOKEN, SECRET, NOW).expect("node token verifies");
        assert_eq!(got.sub, "u_1");
        assert_eq!(got.u, "alice");
        assert_eq!(got.role, "admin");
        assert_eq!(got.sv, 3);
        assert_eq!(got.sid.as_deref(), Some("sess-abc"));
        assert_eq!(got.iat, IAT);
        assert_eq!(got.exp, EXP);
    }

    #[test]
    fn verify_accepts_token_without_sid() {
        let got = verify(NODE_TOKEN_NO_SID, SECRET, NOW).expect("legacy token verifies");
        assert_eq!(got.sid, None);
    }

    #[test]
    fn verify_ignores_extra_claims() {
        let got = verify(NODE_TOKEN_EXTRA, SECRET, NOW).expect("extra claims ignored");
        assert_eq!(got.u, "alice");
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let token = sign(&claims(), SECRET, NOW, TOKEN_TTL_SECONDS);
        let got = verify(&token, SECRET, NOW + 1).expect("fresh token verifies");
        assert_eq!(got.sid.as_deref(), Some("sess-abc"));
        assert_eq!(got.exp, NOW + TOKEN_TTL_SECONDS);
    }

    #[test]
    fn verify_rejects_tampered_payload() {
        let parts: Vec<&str> = NODE_TOKEN.split('.').collect();
        let forged_payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"u_1","u":"alice","role":"admin","sv":3,"sid":"sess-abc","iat":1700000000,"exp":1700604800,"x":1}"#);
        let token = format!("{}.{forged_payload}.{}", parts[0], parts[2]);
        assert_eq!(
            verify(&token, SECRET, NOW),
            Err(TokenError::InvalidSignature)
        );
    }

    #[test]
    fn verify_rejects_tampered_signature() {
        let mut token = NODE_TOKEN.to_string();
        let last = token.pop().expect("non-empty");
        token.push(if last == 'A' { 'B' } else { 'A' });
        assert_eq!(
            verify(&token, SECRET, NOW),
            Err(TokenError::InvalidSignature)
        );
    }

    #[test]
    fn verify_rejects_wrong_secret() {
        assert_eq!(
            verify(NODE_TOKEN, "another-secret", NOW),
            Err(TokenError::InvalidSignature)
        );
    }

    #[test]
    fn verify_rejects_expired() {
        assert_eq!(
            verify(NODE_TOKEN_EXPIRED, SECRET, NOW),
            Err(TokenError::Expired)
        );
    }

    #[test]
    fn verify_rejects_exp_equal_to_now() {
        assert_eq!(verify(NODE_TOKEN, SECRET, EXP), Err(TokenError::Expired));
        assert!(verify(NODE_TOKEN, SECRET, EXP - 1).is_ok());
    }

    #[test]
    fn verify_rejects_alg_none() {
        let token = with_header(r#"{"alg":"none","typ":"JWT"}"#, NODE_TOKEN);
        assert_eq!(
            verify(&token, SECRET, NOW),
            Err(TokenError::UnsupportedAlgorithm)
        );
        let unsigned = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#),
            NODE_TOKEN.split('.').nth(1).unwrap_or("")
        );
        assert_eq!(
            verify(&unsigned, SECRET, NOW),
            Err(TokenError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn verify_rejects_alg_hs512() {
        let token = with_header(r#"{"alg":"HS512","typ":"JWT"}"#, NODE_TOKEN);
        assert_eq!(
            verify(&token, SECRET, NOW),
            Err(TokenError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn verify_rejects_missing_alg() {
        let token = with_header(r#"{"typ":"JWT"}"#, NODE_TOKEN);
        assert_eq!(
            verify(&token, SECRET, NOW),
            Err(TokenError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn verify_rejects_truncated() {
        let parts: Vec<&str> = NODE_TOKEN.split('.').collect();
        assert_eq!(
            verify(&format!("{}.{}", parts[0], parts[1]), SECRET, NOW),
            Err(TokenError::Malformed)
        );
        assert!(verify(&NODE_TOKEN[..NODE_TOKEN.len() - 10], SECRET, NOW).is_err());
        assert!(verify(&NODE_TOKEN[..NODE_TOKEN.len() - 1], SECRET, NOW).is_err());
        assert_eq!(verify("", SECRET, NOW), Err(TokenError::Malformed));
        assert_eq!(
            verify("not-a-token", SECRET, NOW),
            Err(TokenError::Malformed)
        );
        assert_eq!(
            verify(&format!("{NODE_TOKEN}.extra"), SECRET, NOW),
            Err(TokenError::Malformed)
        );
    }

    #[test]
    fn verify_rejects_non_json_payload() {
        let parts: Vec<&str> = NODE_TOKEN.split('.').collect();
        let bad = URL_SAFE_NO_PAD.encode("not json");
        let signing_input = format!("{}.{bad}", parts[0]);
        let sig = URL_SAFE_NO_PAD.encode(mac(SECRET, signing_input.as_bytes()).unwrap_or_default());
        assert_eq!(
            verify(&format!("{signing_input}.{sig}"), SECRET, NOW),
            Err(TokenError::Malformed)
        );
    }

    #[test]
    fn read_cookie_finds_named_cookie_among_others() {
        let header = "theme=dark; gp_session=abc.def.ghi; other=1";
        assert_eq!(
            read_session_cookie(Some(header)).as_deref(),
            Some("abc.def.ghi")
        );
    }

    #[test]
    fn read_cookie_takes_first_match() {
        assert_eq!(
            read_session_cookie(Some("gp_session=first; gp_session=second")).as_deref(),
            Some("first")
        );
    }

    #[test]
    fn read_cookie_percent_decodes() {
        assert_eq!(
            read_session_cookie(Some("gp_session=a%2Eb%2fc")).as_deref(),
            Some("a.b/c")
        );
        assert_eq!(
            read_session_cookie(Some("gp_session=%C3%A9")).as_deref(),
            Some("\u{e9}")
        );
    }

    #[test]
    fn read_cookie_bad_escape_is_none() {
        assert_eq!(read_session_cookie(Some("gp_session=abc%zz")), None);
        assert_eq!(read_session_cookie(Some("gp_session=abc%2")), None);
        assert_eq!(read_session_cookie(Some("gp_session=abc%")), None);
        assert_eq!(read_session_cookie(Some("gp_session=%FF")), None);
    }

    #[test]
    fn read_cookie_missing_is_none() {
        assert_eq!(read_session_cookie(None), None);
        assert_eq!(read_session_cookie(Some("")), None);
        assert_eq!(read_session_cookie(Some("theme=dark")), None);
        assert_eq!(
            read_session_cookie(Some("gp_session_x=1; xgp_session=2")),
            None
        );
        assert_eq!(read_session_cookie(Some("gp_session")), None);
    }

    #[test]
    fn read_cookie_trims_whitespace() {
        assert_eq!(
            read_session_cookie(Some("a=1;   gp_session =  tok  ")).as_deref(),
            Some("tok")
        );
    }

    #[test]
    fn set_cookie_plain_matches_express() {
        let got = set_cookie(NODE_TOKEN, false, NOW * 1000);
        let expected = format!(
            "gp_session={NODE_TOKEN}; Max-Age=604800; Path=/; Expires=Tue, 21 Nov 2023 22:15:00 GMT; HttpOnly; SameSite=Strict"
        );
        assert_eq!(got, expected);
    }

    #[test]
    fn set_cookie_secure_adds_flag_before_samesite() {
        let got = set_cookie(NODE_TOKEN, true, NOW * 1000);
        let expected = format!(
            "gp_session={NODE_TOKEN}; Max-Age=604800; Path=/; Expires=Tue, 21 Nov 2023 22:15:00 GMT; HttpOnly; Secure; SameSite=Strict"
        );
        assert_eq!(got, expected);
    }

    #[test]
    fn set_cookie_for_uses_the_given_lifetime() {
        let got = set_cookie_for(NODE_TOKEN, false, NOW * 1000, 120);
        let expected = format!(
            "gp_session={NODE_TOKEN}; Max-Age=120; Path=/; Expires=Tue, 14 Nov 2023 22:17:00 GMT; HttpOnly; SameSite=Strict"
        );
        assert_eq!(got, expected);
    }

    #[test]
    fn clear_cookie_matches_express() {
        assert_eq!(
            clear_cookie(),
            "gp_session=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
        );
    }

    #[test]
    fn http_date_handles_leap_day_and_epoch() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        // 2024-02-29 12:00:00 UTC
        assert_eq!(http_date(1_709_208_000), "Thu, 29 Feb 2024 12:00:00 GMT");
    }

    #[test]
    fn secure_request_detection() {
        assert!(is_secure_request(Some("https"), None));
        assert!(is_secure_request(None, Some("8a1b2c3d4e5f-LHR")));
        assert!(!is_secure_request(Some("HTTPS"), None));
        assert!(!is_secure_request(Some("http"), None));
        assert!(!is_secure_request(None, Some("")));
        assert!(!is_secure_request(None, None));
    }
}
