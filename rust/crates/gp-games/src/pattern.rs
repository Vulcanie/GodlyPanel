//! JavaScript regular expressions, as the pack fields `pattern`, `strip`, `replace.pattern` and `pick` mean them.
//!
//! The source is rewritten first so that `\s`, `\d`, `\w`, `.` and `\b` match what they match in JavaScript (the
//! `regex` crate's are Unicode-wide), and so that JavaScript-only literal forms (`[]`, a lone `{`) compile. The result
//! goes to the `regex` crate; a pattern that crate rejects (lookaround, backreferences) goes to the backtracking
//! matcher in `backtrack`, which reads the JavaScript source itself.

use regex::Regex;

use crate::backtrack;

type Ranges = &'static [(u32, u32)];
/// The byte span of the whole match (index 0) and of each capturing group; `None` for a group that did not match.
pub(crate) type Spans = Vec<Option<(usize, usize)>>;

/// JavaScript's `\s`: WhiteSpace and LineTerminator.
pub(crate) const SPACE: Ranges = &[
    (0x09, 0x0d),
    (0x20, 0x20),
    (0xa0, 0xa0),
    (0x1680, 0x1680),
    (0x2000, 0x200a),
    (0x2028, 0x2029),
    (0x202f, 0x202f),
    (0x205f, 0x205f),
    (0x3000, 0x3000),
    (0xfeff, 0xfeff),
];
pub(crate) const DIGIT: Ranges = &[(0x30, 0x39)];
pub(crate) const WORD: Ranges = &[(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)];
/// What JavaScript's `.` does not match (without the `s` flag).
const LINE_END: Ranges = &[(0x0a, 0x0a), (0x0d, 0x0d), (0x2028, 0x2029)];

/// A compiled JavaScript regular expression. Spans are byte offsets into the searched text.
#[derive(Debug)]
pub struct JsRegex {
    engine: Engine,
    /// The name of each group, index 0 (the whole match) first.
    names: Vec<Option<String>>,
    groups: usize,
}

#[derive(Debug)]
enum Engine {
    Plain(Regex),
    Backtrack(backtrack::Program),
}

impl JsRegex {
    /// Compile a JavaScript pattern. `ignore_case` is the `i` flag. The error is only a yes-or-no for the validator.
    pub fn new(source: &str, ignore_case: bool) -> Result<Self, String> {
        let body = translate(source)?;
        let full = if ignore_case {
            format!("(?i){body}")
        } else {
            body
        };
        if let Ok(re) = Regex::new(&full) {
            let names = re.capture_names().map(|n| n.map(str::to_owned)).collect();
            let groups = re.captures_len() - 1;
            return Ok(Self {
                engine: Engine::Plain(re),
                names,
                groups,
            });
        }
        let prog = backtrack::compile(source, ignore_case)?;
        let names = prog.names.clone();
        let groups = prog.groups;
        Ok(Self {
            engine: Engine::Backtrack(prog),
            names,
            groups,
        })
    }

    /// `regex.test(text)`.
    pub fn is_match(&self, text: &str) -> Result<bool, String> {
        match &self.engine {
            Engine::Plain(re) => Ok(re.is_match(text)),
            Engine::Backtrack(prog) => Ok(prog.captures_at(text, 0).is_some()),
        }
    }

    /// `text.replace(regex_with_g_flag, with)`, with JavaScript's empty-match stepping and `$` substitutions.
    pub fn replace_all(&self, text: &str, with: &str) -> Result<String, String> {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        let mut pos = 0;
        while pos <= text.len() {
            let Some(spans) = self.captures_at(text, pos)? else {
                break;
            };
            let (start, end) = spans[0].unwrap_or((pos, pos));
            out.push_str(&text[last..start]);
            out.push_str(&substitute(with, text, &spans, &self.names));
            last = end;
            pos = if end == start {
                end + text[end..].chars().next().map_or(1, char::len_utf8)
            } else {
                end
            };
        }
        out.push_str(&text[last..]);
        Ok(out)
    }

    fn captures_at(&self, text: &str, pos: usize) -> Result<Option<Spans>, String> {
        match &self.engine {
            Engine::Plain(re) => Ok(re.captures_at(text, pos).map(|caps| {
                (0..=self.groups)
                    .map(|i| caps.get(i).map(|m| (m.start(), m.end())))
                    .collect()
            })),
            Engine::Backtrack(prog) => Ok(prog.captures_at(text, pos)),
        }
    }
}

/// The text of group `k` of a match (empty when the group did not take part).
fn group_text<'a>(text: &'a str, spans: &[Option<(usize, usize)>], k: usize) -> &'a str {
    match spans.get(k).copied().flatten() {
        Some((s, e)) => &text[s..e],
        None => "",
    }
}

/// ECMAScript GetSubstitution for one match.
fn substitute(
    with: &str,
    text: &str,
    spans: &[Option<(usize, usize)>],
    names: &[Option<String>],
) -> String {
    let cs: Vec<char> = with.chars().collect();
    let groups = spans.len() - 1;
    let (start, end) = spans[0].unwrap_or((0, 0));
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c != '$' || i + 1 >= cs.len() {
            out.push(c);
            i += 1;
            continue;
        }
        let d = cs[i + 1];
        match d {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                out.push_str(&text[start..end]);
                i += 2;
            }
            '`' => {
                out.push_str(&text[..start]);
                i += 2;
            }
            '\'' => {
                out.push_str(&text[end..]);
                i += 2;
            }
            '0'..='9' => {
                let first = d.to_digit(10).map_or(0, |v| v as usize);
                let two = cs
                    .get(i + 2)
                    .and_then(|c| c.to_digit(10))
                    .map(|second| first * 10 + second as usize)
                    .filter(|n| (1..=groups).contains(n));
                if let Some(n) = two {
                    out.push_str(group_text(text, spans, n));
                    i += 3;
                } else if (1..=groups).contains(&first) {
                    out.push_str(group_text(text, spans, first));
                    i += 2;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            '<' => {
                if names.iter().all(Option::is_none) {
                    out.push_str("$<");
                    i += 2;
                } else if let Some(rel) = cs[i + 2..].iter().position(|&x| x == '>') {
                    let name: String = cs[i + 2..i + 2 + rel].iter().collect();
                    if let Some(k) = names
                        .iter()
                        .position(|n| n.as_deref() == Some(name.as_str()))
                    {
                        out.push_str(group_text(text, spans, k));
                    }
                    i += rel + 3;
                } else {
                    out.push_str("$<");
                    i += 2;
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// The `[...]` body for a set of code point ranges (no brackets).
fn body(ranges: &[(u32, u32)]) -> String {
    let mut s = String::new();
    for &(lo, hi) in ranges {
        push_code(&mut s, lo);
        if hi != lo {
            s.push('-');
            push_code(&mut s, hi);
        }
    }
    s
}

/// The complement of a range set over the code points that are chars (surrogates excluded).
pub(crate) fn complement(ranges: Ranges) -> Vec<(u32, u32)> {
    let mut gaps = Vec::new();
    let mut next = 0u32;
    for &(lo, hi) in ranges {
        if lo > next {
            gaps.push((next, lo - 1));
        }
        next = hi + 1;
    }
    if next <= 0x10ffff {
        gaps.push((next, 0x10ffff));
    }
    let mut out = Vec::new();
    for (lo, hi) in gaps {
        if lo <= 0xd7ff {
            out.push((lo, hi.min(0xd7ff)));
        }
        if hi >= 0xe000 {
            out.push((lo.max(0xe000), hi));
        }
    }
    out
}

fn push_code(out: &mut String, code: u32) {
    out.push_str(&format!("\\x{{{code:x}}}"));
}

fn push_set(out: &mut String, ranges: &[(u32, u32)], in_class: bool) {
    if in_class {
        out.push_str(&body(ranges));
    } else {
        out.push('[');
        out.push_str(&body(ranges));
        out.push(']');
    }
}

/// The value of `len` hex digits at `at`, if they are all there.
fn hex_at(cs: &[char], at: usize, len: usize) -> Option<u32> {
    let digits = cs.get(at..at + len)?;
    let mut value = 0u32;
    for c in digits {
        value = value * 16 + c.to_digit(16)?;
    }
    Some(value)
}

/// The escape `\n` (the letter `n` is at `at - 1`). Returns the index after what it consumed.
fn escape(cs: &[char], mut at: usize, n: char, in_class: bool, out: &mut String) -> usize {
    match n {
        'd' => push_set(out, DIGIT, in_class),
        'D' => push_set(out, &complement(DIGIT), in_class),
        's' => push_set(out, SPACE, in_class),
        'S' => push_set(out, &complement(SPACE), in_class),
        'w' => push_set(out, WORD, in_class),
        'W' => push_set(out, &complement(WORD), in_class),
        'b' if in_class => push_code(out, 0x08),
        'b' => out.push_str("(?-u:\\b)"),
        'B' if !in_class => out.push_str("(?-u:\\B)"),
        'n' => push_code(out, 0x0a),
        'r' => push_code(out, 0x0d),
        't' => push_code(out, 0x09),
        'f' => push_code(out, 0x0c),
        'v' => push_code(out, 0x0b),
        '0' => push_code(out, 0),
        'x' => match hex_at(cs, at, 2) {
            Some(v) => {
                push_code(out, v);
                at += 2;
            }
            None => push_code(out, 'x' as u32),
        },
        'u' => match hex_at(cs, at, 4) {
            Some(v) => {
                push_code(out, v);
                at += 4;
            }
            None => push_code(out, 'u' as u32),
        },
        'c' => match cs.get(at) {
            Some(l) if l.is_ascii_alphabetic() => {
                push_code(out, (*l as u32) % 32);
                at += 1;
            }
            _ => {
                push_code(out, '\\' as u32);
                push_code(out, 'c' as u32);
            }
        },
        '1'..='9' if !in_class => {
            out.push('\\');
            out.push(n);
            while let Some(d) = cs.get(at).filter(|d| d.is_ascii_digit()) {
                out.push(*d);
                at += 1;
            }
        }
        'k' if !in_class && cs.get(at) == Some(&'<') => {
            match cs[at..].iter().position(|&x| x == '>') {
                Some(rel) => {
                    let name: String = cs[at..=at + rel].iter().collect();
                    out.push_str("\\k");
                    out.push_str(&name);
                    at += rel + 1;
                }
                None => push_code(out, 'k' as u32),
            }
        }
        other => push_code(out, other as u32),
    }
    at
}

/// The end (exclusive) of a JavaScript quantifier `{n}`, `{n,}` or `{n,m}` starting at `start`.
fn quantifier_end(cs: &[char], start: usize) -> Option<usize> {
    let mut j = start + 1;
    let first = j;
    while cs.get(j).is_some_and(char::is_ascii_digit) {
        j += 1;
    }
    if j == first {
        return None;
    }
    if cs.get(j) == Some(&',') {
        j += 1;
        while cs.get(j).is_some_and(char::is_ascii_digit) {
            j += 1;
        }
    }
    (cs.get(j) == Some(&'}')).then_some(j + 1)
}

/// Rewrite a JavaScript pattern into the syntax the Rust engines read.
fn translate(source: &str) -> Result<String, String> {
    let cs: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len() + 16);
    let mut in_class = false;
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '\\' {
            let Some(&n) = cs.get(i + 1) else {
                return Err("\\ at end of pattern".to_string());
            };
            i = escape(&cs, i + 2, n, in_class, &mut out);
            continue;
        }
        if in_class {
            match c {
                ']' => {
                    in_class = false;
                    out.push(']');
                }
                '[' | '&' | '~' => push_code(&mut out, c as u32),
                _ => out.push(c),
            }
            i += 1;
            continue;
        }
        match c {
            '[' => {
                if cs.get(i + 1) == Some(&']') {
                    out.push_str("[^\\x{0}-\\x{10ffff}]");
                    i += 2;
                } else if cs.get(i + 1) == Some(&'^') && cs.get(i + 2) == Some(&']') {
                    out.push_str("[\\x{0}-\\x{10ffff}]");
                    i += 3;
                } else {
                    in_class = true;
                    out.push('[');
                    i += 1;
                    if cs.get(i) == Some(&'^') {
                        out.push('^');
                        i += 1;
                    }
                }
            }
            '.' => {
                out.push_str("[^");
                out.push_str(&body(LINE_END));
                out.push(']');
                i += 1;
            }
            '{' => match quantifier_end(&cs, i) {
                Some(end) => {
                    out.extend(cs[i..end].iter());
                    i = end;
                }
                None => {
                    push_code(&mut out, '{' as u32);
                    i += 1;
                }
            },
            '}' => {
                push_code(&mut out, '}' as u32);
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn js_space_and_dot_match_javascript() {
        let re = JsRegex::new("^\\s+|\\s+$", false).unwrap();
        assert_eq!(re.replace_all("  a b \u{a0}", "").unwrap(), "a b");
        // U+0085 is Unicode White_Space but not JavaScript's \s.
        let nel = JsRegex::new("\\s", false).unwrap();
        assert!(!nel.is_match("\u{85}").unwrap());
        let dot = JsRegex::new("^.$", false).unwrap();
        assert!(!dot.is_match("\n").unwrap());
    }

    #[test]
    fn lookahead_goes_to_fancy_regex() {
        let re = JsRegex::new("^(?!.*//)[^\\u0000-\\u001f\"\\\\;]*$", false).unwrap();
        assert!(re.is_match("a/b").unwrap());
        assert!(!re.is_match("a//b").unwrap());
    }

    #[test]
    fn dollar_substitutions_follow_javascript() {
        let re = JsRegex::new("^([\\s\\S]{2})[\\s\\S]*$", false).unwrap();
        assert_eq!(
            re.replace_all("abcdef", "$1|$$|$&|$0|$9").unwrap(),
            "ab|$|abcdef|$0|$9"
        );
        let empty = JsRegex::new("", false).unwrap();
        assert_eq!(empty.replace_all("ab", "-").unwrap(), "-a-b-");
    }

    #[test]
    fn a_pattern_that_explodes_ends_as_no_match_instead_of_hanging() {
        // A backreference keeps the pattern on the backtracking matcher, and (a+)+ is the classic exponential case.
        let re = JsRegex::new("^(a+)+\\1$", false).unwrap();
        let line = format!("{}b", "a".repeat(60));
        let started = std::time::Instant::now();
        assert!(!re.is_match(&line).unwrap());
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn a_long_line_under_a_greedy_group_does_not_overflow_the_stack() {
        let re = JsRegex::new("^(?:(a)|b)*\\1$", false).unwrap();
        let line = "a".repeat(200_000);
        // Past the depth limit the answer is "no match"; the point is that it answers.
        let _ = re.is_match(&line).unwrap();
    }
}
