//! Release version order.

use std::cmp::Ordering;

/// Semver order with pre-releases: `0.1.0-alpha.2 < 0.1.0-alpha.10 < 0.1.0`. A version that does not parse compares equal.
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let (Some((x_core, x_pre)), Some((y_core, y_pre))) = (parse_version(a), parse_version(b))
    else {
        return 0;
    };
    for (p, q) in x_core.iter().zip(y_core.iter()) {
        if p != q {
            return if p < q { -1 } else { 1 };
        }
    }
    match (x_pre, y_pre) {
        (None, None) => 0,
        (None, Some(_)) => 1,
        (Some(_), None) => -1,
        (Some(x), Some(y)) => compare_pre(&x, &y),
    }
}

type Parsed = ([u64; 3], Option<Vec<String>>);

fn parse_version(text: &str) -> Option<Parsed> {
    let trimmed = text.trim();
    let mut rest = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let mut core = [0u64; 3];
    for (i, slot) in core.iter_mut().enumerate() {
        if i > 0 {
            rest = rest.strip_prefix('.')?;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        *slot = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
    }
    let pre = rest.strip_prefix('-').and_then(|after| {
        let n = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-')
            .count();
        (n > 0).then(|| after[..n].split('.').map(str::to_owned).collect())
    });
    Some((core, pre))
}

fn compare_pre(x: &[String], y: &[String]) -> i32 {
    for i in 0..x.len().max(y.len()) {
        let (p, q) = match (x.get(i), y.get(i)) {
            (None, _) => return -1,
            (_, None) => return 1,
            (Some(p), Some(q)) => (p, q),
        };
        let (pn, qn) = (is_digits(p), is_digits(q));
        if pn && qn {
            match compare_numbers(p, q) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => {}
            }
        } else if pn != qn {
            return if pn { -1 } else { 1 };
        } else if p != q {
            return if p < q { -1 } else { 1 };
        }
    }
    0
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Numeric order of two digit strings of any length.
fn compare_numbers(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}
