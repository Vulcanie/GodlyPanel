//! Which addresses the app's window may stay on, and which it may hand to the browser
//! (`electron/main/urlRules.cjs`). Pure: no Electron, no process state.

use url::Url;

/// The origin of the panel's own window: `http://127.0.0.1:<port>`.
pub fn app_origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// True only for a page on exactly the panel's origin: same scheme, host and port.
pub fn is_our_origin(url: &str, port: u16) -> bool {
    match (Url::parse(url), Url::parse(&app_origin(port))) {
        (Ok(page), Ok(app)) => page.origin() == app.origin(),
        _ => false,
    }
}

/// The address to give the operating system's browser, or `None`. Only http and https qualify.
pub fn external_link(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    match parsed.scheme() {
        "http" | "https" => Some(parsed.to_string()),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn own_origin_includes_paths_and_queries() {
        assert!(is_our_origin("http://127.0.0.1:8765/", 8765));
        assert!(is_our_origin("http://127.0.0.1:8765/servers/a?tab=1", 8765));
    }

    #[test]
    fn other_port_scheme_or_host_is_not_ours() {
        assert!(!is_our_origin("http://127.0.0.1:8766/", 8765));
        assert!(!is_our_origin("https://127.0.0.1:8765/", 8765));
        assert!(!is_our_origin("http://localhost:8765/", 8765));
        assert!(!is_our_origin("http://127.0.0.1.evil.test:8765/", 8765));
        assert!(!is_our_origin("http://127.0.0.1:8765.evil.test/", 8765));
    }

    #[test]
    fn unparseable_is_not_ours() {
        assert!(!is_our_origin("not a url", 8765));
        assert!(!is_our_origin("", 8765));
    }

    #[test]
    fn web_links_go_to_the_browser_normalised() {
        assert_eq!(
            external_link("HTTPS://Example.com/a"),
            Some("https://example.com/a".to_string())
        );
        assert_eq!(
            external_link("http://example.com"),
            Some("http://example.com/".to_string())
        );
    }

    #[test]
    fn other_schemes_and_junk_are_refused() {
        assert_eq!(external_link("file:///C:/Windows/system32/calc.exe"), None);
        assert_eq!(external_link("javascript:alert(1)"), None);
        assert_eq!(external_link("mailto:someone@example.com"), None);
        assert_eq!(external_link("ms-settings:network"), None);
        assert_eq!(external_link("not a url"), None);
    }

    #[test]
    fn app_origin_format() {
        assert_eq!(app_origin(8765), "http://127.0.0.1:8765");
    }
}
