//! Who is asking (ADR-010). Mirrors `attachUser` in `src/server/middleware/auth.js`: cookie, token, account, sign-in record.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use gp_auth::sessions::NewSession;
use gp_auth::token::{self, SignClaims, TOKEN_TTL_SECONDS};
use serde_json::{json, Value};

use crate::lan_only::normalise_ip;
use crate::state::AppState;

/// A signed-in caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Account id.
    pub id: String,
    /// Login name.
    pub username: String,
    /// Role id, as the account has it now.
    pub role: String,
    /// `None` for every server.
    pub servers: Option<Vec<String>>,
    /// Per-server roles, if any.
    pub server_roles: Option<BTreeMap<String, String>>,
    /// The sign-in record this request is using.
    pub sid: String,
}

impl Identity {
    /// The `x-gp-identity` header value the Node app reads.
    pub fn header_json(&self) -> String {
        json!({
            "id": self.id,
            "username": self.username,
            "role": self.role,
            "servers": self.servers,
            "serverRoles": self.server_roles,
            "sid": self.sid,
        })
        .to_string()
    }

    /// The caller as the routes that return `user` show it.
    pub fn public_json(&self) -> Value {
        json!({ "id": self.id, "username": self.username, "role": self.role })
    }
}

/// Stored in the request's extensions by [`attach_user`]. `Auth(None)` means not signed in.
#[derive(Debug, Clone, Default)]
pub struct Auth(pub Option<Identity>);

/// What [`resolve`] needs to know about a request.
#[derive(Debug, Clone, Copy)]
pub struct RequestFacts<'a> {
    /// The `Cookie` header.
    pub cookie: Option<&'a str>,
    /// The `X-Forwarded-Proto` header.
    pub forwarded_proto: Option<&'a str>,
    /// The `CF-Ray` header.
    pub cf_ray: Option<&'a str>,
    /// The caller's address, already normalised.
    pub ip: &'a str,
    /// The `User-Agent` header.
    pub user_agent: &'a str,
}

/// The outcome: who it is, and a `Set-Cookie` to send back (a clear, or a re-issued older token).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The caller, if signed in.
    pub identity: Option<Identity>,
    /// A cookie to set on the response.
    pub set_cookie: Option<String>,
}

fn cleared() -> Resolved {
    Resolved {
        identity: None,
        set_cookie: Some(token::clear_cookie()),
    }
}

/// Work out who is asking. Never refuses: the route guards decide what to do about an anonymous caller.
pub fn resolve(state: &AppState, facts: &RequestFacts<'_>, now_ms: i64) -> Resolved {
    let Some(raw) = token::read_session_cookie(facts.cookie) else {
        return Resolved::default();
    };
    let now_secs = now_ms.div_euclid(1000);
    let Ok(claims) = token::verify(&raw, &state.secrets.jwt_secret, now_secs) else {
        return Resolved::default();
    };

    let Some(user) = state.users_read().get_by_id(&claims.sub) else {
        return cleared();
    };
    if user.disabled || user.session_version != claims.sv {
        return cleared();
    }

    let mut set_cookie = None;
    let sid = match claims.sid.as_deref().filter(|s| !s.is_empty()) {
        Some(sid) => {
            let ok = state
                .sessions
                .find(sid, now_ms)
                .is_some_and(|rec| rec.user_id == user.id);
            if !ok {
                return cleared();
            }
            state.sessions.touch(sid, facts.ip, now_ms);
            sid.to_string()
        }
        None => {
            // Signed in before sessions existed: give it a record and re-issue the token for the time it had left.
            let expires_at = claims.exp.saturating_mul(1000);
            let created = match state.sessions.create(
                NewSession {
                    user_id: &user.id,
                    username: &user.username,
                    session_version: user.session_version,
                    ip: facts.ip,
                    user_agent: facts.user_agent,
                    via: "panel",
                    expires_at,
                },
                now_ms,
            ) {
                Ok(c) => c,
                Err(err) => {
                    tracing::warn!("couldn't record a sign-in: {err}");
                    return Resolved::default();
                }
            };
            let ttl = (claims.exp - now_secs).max(60);
            let upgraded = token::sign(
                &SignClaims {
                    sub: user.id.clone(),
                    u: user.username.clone(),
                    role: user.role.clone(),
                    sv: user.session_version,
                    sid: Some(created.id.clone()),
                },
                &state.secrets.jwt_secret,
                now_secs,
                ttl,
            );
            let secure = token::is_secure_request(facts.forwarded_proto, facts.cf_ray);
            let max_age = (expires_at - now_ms).max(60) / 1000;
            set_cookie = Some(token::set_cookie_for(&upgraded, secure, now_ms, max_age));
            created.id
        }
    };

    Resolved {
        identity: Some(Identity {
            id: user.id,
            username: user.username,
            role: user.role,
            servers: user.servers,
            server_roles: user.server_roles,
            sid,
        }),
        set_cookie,
    }
}

/// A fresh sign-in: make the record and the cookie. Returns the `Set-Cookie` value and the ids of sign-ins pushed out to make room.
pub fn issue_session(
    state: &AppState,
    user: &gp_auth::users::User,
    facts: &RequestFacts<'_>,
    via: &str,
    now_ms: i64,
) -> Result<(String, Vec<String>), gp_core::error::Error> {
    let expires_at = now_ms.saturating_add(TOKEN_TTL_SECONDS * 1000);
    let created = state.sessions.create(
        NewSession {
            user_id: &user.id,
            username: &user.username,
            session_version: user.session_version,
            ip: facts.ip,
            user_agent: facts.user_agent,
            via,
            expires_at,
        },
        now_ms,
    )?;
    let signed = token::sign(
        &SignClaims {
            sub: user.id.clone(),
            u: user.username.clone(),
            role: user.role.clone(),
            sv: user.session_version,
            sid: Some(created.id),
        },
        &state.secrets.jwt_secret,
        now_ms.div_euclid(1000),
        TOKEN_TTL_SECONDS,
    );
    let secure = token::is_secure_request(facts.forwarded_proto, facts.cf_ray);
    Ok((token::set_cookie(&signed, secure, now_ms), created.evicted))
}

/// Header text, or `None` if absent or not text.
pub fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The caller's address, normalised.
pub fn peer_ip(req: &Request) -> String {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| normalise_ip(&c.0.ip().to_string()))
        .unwrap_or_default()
}

/// Milliseconds since the epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Middleware: puts [`Auth`] in the request's extensions and sends back any cookie [`resolve`] asked for.
pub async fn attach_user(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let ip = peer_ip(&req);
    let resolved = {
        let h = req.headers();
        let facts = RequestFacts {
            cookie: header_str(h, "cookie"),
            forwarded_proto: header_str(h, "x-forwarded-proto"),
            cf_ray: header_str(h, "cf-ray"),
            ip: &ip,
            user_agent: header_str(h, "user-agent").unwrap_or(""),
        };
        resolve(&state, &facts, now_ms())
    };
    req.extensions_mut().insert(Auth(resolved.identity));
    let mut res = next.run(req).await;
    // A route that signed someone in or out has already said what the cookie should be; that wins over a clear from before it ran.
    let route_set_one = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .any(|v| v.as_bytes().starts_with(b"gp_session="));
    if let (Some(cookie), false) = (resolved.set_cookie, route_set_one) {
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    res
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use gp_auth::users::NewUser;
    use gp_core::paths::DataDirs;

    const NOW: i64 = 1_700_000_000_000;

    fn state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs::new(dir.path().join("data"), dir.path().join("secrets"), None);
        let st = AppState::open(dirs).unwrap();
        st.users_write()
            .create(
                NewUser {
                    username: "ann".into(),
                    password_hash: "x".into(),
                    role: "admin".into(),
                    servers: Value::Null,
                },
                |_| true,
            )
            .unwrap();
        (dir, st)
    }

    fn facts(cookie: Option<&str>) -> RequestFacts<'_> {
        RequestFacts {
            cookie,
            forwarded_proto: None,
            cf_ray: None,
            ip: "10.0.0.2",
            user_agent: "ua",
        }
    }

    fn cookie_pair(set_cookie: &str) -> String {
        set_cookie.split(';').next().unwrap().to_string()
    }

    fn sign_in(st: &AppState) -> String {
        let user = st.users_read().get_by_username("ann").unwrap();
        let (set, _) = issue_session(st, &user, &facts(None), "panel", NOW).unwrap();
        cookie_pair(&set)
    }

    #[test]
    fn a_fresh_sign_in_resolves_to_the_user() {
        let (_d, st) = state();
        let cookie = sign_in(&st);
        let got = resolve(&st, &facts(Some(&cookie)), NOW + 1000);
        let id = got.identity.unwrap();
        assert_eq!((id.username.as_str(), id.role.as_str()), ("ann", "admin"));
        assert!(got.set_cookie.is_none());
        assert!(!id.sid.is_empty());
    }

    #[test]
    fn no_cookie_or_a_bad_token_is_anonymous_and_clears_nothing() {
        let (_d, st) = state();
        assert_eq!(resolve(&st, &facts(None), NOW), Resolved::default());
        assert_eq!(
            resolve(&st, &facts(Some("gp_session=abc.def.ghi")), NOW),
            Resolved::default()
        );
        let tampered = format!("{}x", sign_in(&st));
        assert_eq!(
            resolve(&st, &facts(Some(&tampered)), NOW),
            Resolved::default()
        );
    }

    #[test]
    fn an_expired_token_is_anonymous() {
        let (_d, st) = state();
        let cookie = sign_in(&st);
        let later = NOW + (TOKEN_TTL_SECONDS + 5) * 1000;
        assert!(resolve(&st, &facts(Some(&cookie)), later)
            .identity
            .is_none());
    }

    #[test]
    fn a_disabled_account_is_refused_and_the_cookie_cleared() {
        let (_d, st) = state();
        let cookie = sign_in(&st);
        // The last admin can't be disabled, so add another.
        st.users_write()
            .create(
                NewUser {
                    username: "bob".into(),
                    password_hash: "x".into(),
                    role: "admin".into(),
                    servers: Value::Null,
                },
                |_| true,
            )
            .unwrap();
        let id = st.users_read().get_by_username("ann").unwrap().id;
        st.users_write().set_disabled(&id, true).unwrap();
        let got = resolve(&st, &facts(Some(&cookie)), NOW + 1);
        assert!(got.identity.is_none());
        assert_eq!(got.set_cookie.unwrap(), token::clear_cookie());
    }

    #[test]
    fn a_password_change_signs_the_token_out() {
        let (_d, st) = state();
        let cookie = sign_in(&st);
        let id = st.users_read().get_by_username("ann").unwrap().id;
        st.users_write().set_password_hash(&id, "y").unwrap();
        let got = resolve(&st, &facts(Some(&cookie)), NOW + 1);
        assert!(got.identity.is_none());
        assert_eq!(got.set_cookie.unwrap(), token::clear_cookie());
    }

    #[test]
    fn a_revoked_sign_in_stops_working() {
        let (_d, st) = state();
        let cookie = sign_in(&st);
        let sid = resolve(&st, &facts(Some(&cookie)), NOW + 1)
            .identity
            .unwrap()
            .sid;
        st.sessions.revoke(&sid).unwrap();
        let got = resolve(&st, &facts(Some(&cookie)), NOW + 2);
        assert!(got.identity.is_none());
        assert_eq!(got.set_cookie.unwrap(), token::clear_cookie());
    }

    #[test]
    fn a_token_from_before_sessions_gets_a_record_and_a_new_cookie() {
        let (_d, st) = state();
        let user = st.users_read().get_by_username("ann").unwrap();
        let legacy = token::sign(
            &SignClaims {
                sub: user.id.clone(),
                u: user.username.clone(),
                role: user.role.clone(),
                sv: user.session_version,
                sid: None,
            },
            &st.secrets.jwt_secret,
            NOW / 1000,
            3600,
        );
        let cookie = format!("gp_session={legacy}");
        let got = resolve(&st, &facts(Some(&cookie)), NOW + 1000);
        let id = got.identity.unwrap();
        assert!(st.sessions.find(&id.sid, NOW + 1000).is_some());
        let set = got.set_cookie.unwrap();
        assert!(set.starts_with("gp_session="));
        assert!(set.contains("Max-Age=3599"), "{set}");
        let again = resolve(&st, &facts(Some(&cookie_pair(&set))), NOW + 2000);
        assert!(again.identity.is_some() && again.set_cookie.is_none());
    }

    #[test]
    fn header_json_has_the_fields_node_reads() {
        let id = Identity {
            id: "u".into(),
            username: "ann".into(),
            role: "moderator".into(),
            servers: Some(vec!["a".into()]),
            server_roles: None,
            sid: "s".into(),
        };
        let v: Value = serde_json::from_str(&id.header_json()).unwrap();
        assert_eq!(v["servers"][0], "a");
        assert!(v["serverRoles"].is_null());
        assert_eq!(v["sid"], "s");
    }
}
