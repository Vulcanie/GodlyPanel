//! A backtracking matcher for the JavaScript regular expressions the `regex` crate cannot compile: lookaround of any
//! length (`fancy-regex` refuses a variable-length lookbehind, which `survivethenights.toml` uses) and backreferences.
//! It reads the JavaScript source directly, so its results are JavaScript's: leftmost match, greedy and lazy
//! quantifiers that skip empty repeats, captures reset on each repeat, and ASCII word boundaries.
//!
//! Matching works on chars; [`Program::captures_at`] takes and returns byte offsets like the `regex` crate.

use crate::pattern::{complement, DIGIT, SPACE, WORD};

/// A compiled pattern.
#[derive(Debug)]
pub struct Program {
    root: Node,
    /// Number of capturing groups (not counting the whole match).
    pub groups: usize,
    /// The name of each capturing group, index 0 (the whole match) first.
    pub names: Vec<Option<String>>,
    ignore_case: bool,
}

#[derive(Debug)]
enum Node {
    Empty,
    Char(char),
    Class(Class),
    Any,
    Start,
    End,
    WordBoundary(bool),
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Rep>),
    Look {
        node: Box<Node>,
        ahead: bool,
        negate: bool,
    },
    BackRef(usize),
    NamedRef(String),
}

#[derive(Debug)]
struct Rep {
    node: Node,
    min: u32,
    max: Option<u32>,
    greedy: bool,
    /// The capturing groups inside the repeated atom (`first..=last`), reset on every iteration.
    first: usize,
    last: usize,
}

#[derive(Debug)]
struct Class {
    items: Vec<(u32, u32)>,
    negate: bool,
}

type Caps = Vec<Option<(usize, usize)>>;

/// Compile a JavaScript pattern. `ignore_case` is the `i` flag.
pub fn compile(source: &str, ignore_case: bool) -> Result<Program, String> {
    let cs: Vec<char> = source.chars().collect();
    let total = count_groups(&cs);
    let mut p = Parser {
        cs: &cs,
        i: 0,
        next_group: 0,
        total,
        names: vec![None; total + 1],
    };
    let root = p.alt()?;
    if p.i != cs.len() {
        return Err("Unmatched ')'".to_string());
    }
    Ok(Program {
        root,
        groups: total,
        names: p.names,
        ignore_case,
    })
}

/// The number of capturing groups: `(` not followed by `?`, or by `?<name>`.
fn count_groups(cs: &[char]) -> usize {
    let mut n = 0;
    let mut i = 0;
    let mut in_class = false;
    while i < cs.len() {
        match cs[i] {
            '\\' => i += 1,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => match (cs.get(i + 1), cs.get(i + 2), cs.get(i + 3)) {
                (Some('?'), Some('<'), Some(c)) if *c != '=' && *c != '!' => n += 1,
                (Some('?'), _, _) => {}
                _ => n += 1,
            },
            _ => {}
        }
        i += 1;
    }
    n
}

struct Parser<'a> {
    cs: &'a [char],
    i: usize,
    next_group: usize,
    total: usize,
    names: Vec<Option<String>>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect_close(&mut self) -> Result<(), String> {
        if self.eat(')') {
            Ok(())
        } else {
            Err("Unterminated group".to_string())
        }
    }

    fn alt(&mut self) -> Result<Node, String> {
        let mut alts = vec![self.seq()?];
        while self.eat('|') {
            alts.push(self.seq()?);
        }
        if alts.len() == 1 {
            Ok(alts.pop().unwrap_or(Node::Empty))
        } else {
            Ok(Node::Alt(alts))
        }
    }

    fn seq(&mut self) -> Result<Node, String> {
        let mut nodes = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let before = self.next_group;
            let atom = self.atom()?;
            nodes.push(self.quantified(atom, before)?);
        }
        Ok(match nodes.len() {
            0 => Node::Empty,
            1 => nodes.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(nodes),
        })
    }

    /// A `{n}`, `{n,}` or `{n,m}` quantifier starting at `at`: (min, max, index after it).
    fn brace_at(&self, at: usize) -> Option<(u32, Option<u32>, usize)> {
        if self.cs.get(at) != Some(&'{') {
            return None;
        }
        let mut j = at + 1;
        let (min, after) = read_number(self.cs, j)?;
        j = after;
        let max = if self.cs.get(j) == Some(&',') {
            j += 1;
            match read_number(self.cs, j) {
                Some((m, after)) => {
                    j = after;
                    Some(Some(m))
                }
                None => Some(None),
            }
        } else {
            None
        };
        if self.cs.get(j) != Some(&'}') {
            return None;
        }
        let max = match max {
            None => Some(min),
            Some(m) => m,
        };
        Some((min, max, j + 1))
    }

    fn quantified(&mut self, atom: Node, before: usize) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.i += 1;
                (0, None)
            }
            Some('+') => {
                self.i += 1;
                (1, None)
            }
            Some('?') => {
                self.i += 1;
                (0, Some(1))
            }
            Some('{') => match self.brace_at(self.i) {
                Some((min, max, end)) => {
                    self.i = end;
                    (min, max)
                }
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        if !quantifiable(&atom) {
            return Err("Nothing to repeat".to_string());
        }
        if max.is_some_and(|m| m < min) {
            return Err("numbers out of order in {} quantifier".to_string());
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat(Box::new(Rep {
            node: atom,
            min,
            max,
            greedy,
            first: before + 1,
            last: self.next_group,
        })))
    }

    fn atom(&mut self) -> Result<Node, String> {
        let c = self
            .peek()
            .ok_or_else(|| "unexpected end of pattern".to_string())?;
        self.i += 1;
        match c {
            '(' => self.group(),
            '[' => self.class(),
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '\\' => self.escape_atom(),
            '*' | '+' | '?' => Err("Nothing to repeat".to_string()),
            '{' => {
                if self.brace_at(self.i - 1).is_some() {
                    Err("Nothing to repeat".to_string())
                } else {
                    Ok(Node::Char('{'))
                }
            }
            other => Ok(Node::Char(other)),
        }
    }

    fn group(&mut self) -> Result<Node, String> {
        if self.eat('?') {
            if self.eat(':') {
                let inner = self.alt()?;
                self.expect_close()?;
                return Ok(Node::Group(Box::new(inner), None));
            }
            let (ahead, negate) = if self.eat('=') {
                (true, false)
            } else if self.eat('!') {
                (true, true)
            } else if self.peek() == Some('<') {
                match self.cs.get(self.i + 1) {
                    Some('=') => {
                        self.i += 2;
                        (false, false)
                    }
                    Some('!') => {
                        self.i += 2;
                        (false, true)
                    }
                    _ => {
                        self.i += 1;
                        return self.named_group();
                    }
                }
            } else {
                return Err("Invalid group".to_string());
            };
            let inner = self.alt()?;
            self.expect_close()?;
            return Ok(Node::Look {
                node: Box::new(inner),
                ahead,
                negate,
            });
        }
        self.next_group += 1;
        let index = self.next_group;
        let inner = self.alt()?;
        self.expect_close()?;
        Ok(Node::Group(Box::new(inner), Some(index)))
    }

    /// `(?<name>` after the `<` has been read.
    fn named_group(&mut self) -> Result<Node, String> {
        let start = self.i;
        while self.peek().is_some_and(|c| c != '>') {
            self.i += 1;
        }
        if self.peek() != Some('>') {
            return Err("Invalid capture group name".to_string());
        }
        let name: String = self.cs[start..self.i].iter().collect();
        self.i += 1;
        self.next_group += 1;
        let index = self.next_group;
        if let Some(slot) = self.names.get_mut(index) {
            *slot = Some(name);
        }
        let inner = self.alt()?;
        self.expect_close()?;
        Ok(Node::Group(Box::new(inner), Some(index)))
    }

    fn escape_atom(&mut self) -> Result<Node, String> {
        let c = self
            .peek()
            .ok_or_else(|| "\\ at end of pattern".to_string())?;
        self.i += 1;
        let class = |items: Vec<(u32, u32)>| {
            Node::Class(Class {
                items,
                negate: false,
            })
        };
        if c == 'k' && self.eat('<') {
            let start = self.i;
            while self.peek().is_some_and(|c| c != '>') {
                self.i += 1;
            }
            let name: String = self.cs[start..self.i].iter().collect();
            self.expect_close_name()?;
            return Ok(Node::NamedRef(name));
        }
        Ok(match c {
            'd' => class(DIGIT.to_vec()),
            'D' => class(complement(DIGIT)),
            's' => class(SPACE.to_vec()),
            'S' => class(complement(SPACE)),
            'w' => class(WORD.to_vec()),
            'W' => class(complement(WORD)),
            'b' => Node::WordBoundary(true),
            'B' => Node::WordBoundary(false),
            '1'..='9' => {
                let start = self.i - 1;
                let mut end = self.i;
                while self.cs.get(end).is_some_and(char::is_ascii_digit) {
                    end += 1;
                }
                let digits: String = self.cs[start..end].iter().collect();
                self.i = end;
                match digits.parse::<usize>() {
                    Ok(n) if n <= self.total => Node::BackRef(n),
                    _ => Node::Concat(digits.chars().map(Node::Char).collect()),
                }
            }
            _ => match self.char_escape(c)? {
                Some(ch) => Node::Char(ch),
                None => Node::Char('\\'),
            },
        })
    }

    /// After a `\k<name` the closing `>`.
    fn expect_close_name(&mut self) -> Result<(), String> {
        if self.eat('>') {
            Ok(())
        } else {
            Err("Invalid named reference".to_string())
        }
    }

    /// The character an escape letter stands for (`c` already read). `None` means the backslash is literal and the
    /// letter is left unread (`\c` with no control letter after it).
    fn char_escape(&mut self, c: char) -> Result<Option<char>, String> {
        Ok(Some(match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'f' => '\u{c}',
            'v' => '\u{b}',
            '0' => '\0',
            'c' => match self.peek() {
                Some(l) if l.is_ascii_alphabetic() => {
                    self.i += 1;
                    char::from_u32((l as u32) % 32).unwrap_or('\0')
                }
                _ => {
                    self.i -= 1;
                    return Ok(None);
                }
            },
            'x' => match self.hex(2) {
                Some(v) => char::from_u32(v).unwrap_or('x'),
                None => 'x',
            },
            'u' => match self.hex(4) {
                Some(v) => char::from_u32(v).unwrap_or('u'),
                None => 'u',
            },
            other => other,
        }))
    }

    /// `len` hex digits at the cursor, consumed when they are all there.
    fn hex(&mut self, len: usize) -> Option<u32> {
        let digits = self.cs.get(self.i..self.i + len)?;
        let mut value = 0u32;
        for d in digits {
            value = value * 16 + d.to_digit(16)?;
        }
        self.i += len;
        Some(value)
    }

    fn class(&mut self) -> Result<Node, String> {
        let negate = self.eat('^');
        let mut items: Vec<(u32, u32)> = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("Unterminated character class".to_string());
            };
            if c == ']' {
                self.i += 1;
                break;
            }
            let lo = self.class_atom()?;
            let is_range = matches!(lo, ClassAtom::Char(_))
                && self.peek() == Some('-')
                && self.cs.get(self.i + 1).is_some_and(|c| *c != ']');
            if is_range {
                self.i += 1;
                let hi = self.class_atom()?;
                match (lo, hi) {
                    (ClassAtom::Char(a), ClassAtom::Char(b)) => {
                        if a > b {
                            return Err("Range out of order in character class".to_string());
                        }
                        items.push((a as u32, b as u32));
                    }
                    (lo, hi) => {
                        push_atom(&mut items, lo);
                        items.push(('-' as u32, '-' as u32));
                        push_atom(&mut items, hi);
                    }
                }
            } else {
                push_atom(&mut items, lo);
            }
        }
        Ok(Node::Class(Class { items, negate }))
    }

    fn class_atom(&mut self) -> Result<ClassAtom, String> {
        let c = self
            .peek()
            .ok_or_else(|| "Unterminated character class".to_string())?;
        self.i += 1;
        if c != '\\' {
            return Ok(ClassAtom::Char(c));
        }
        let e = self
            .peek()
            .ok_or_else(|| "\\ at end of pattern".to_string())?;
        self.i += 1;
        Ok(match e {
            'd' => ClassAtom::Set(DIGIT.to_vec()),
            'D' => ClassAtom::Set(complement(DIGIT)),
            's' => ClassAtom::Set(SPACE.to_vec()),
            'S' => ClassAtom::Set(complement(SPACE)),
            'w' => ClassAtom::Set(WORD.to_vec()),
            'W' => ClassAtom::Set(complement(WORD)),
            'b' => ClassAtom::Char('\u{8}'),
            _ => match self.char_escape(e)? {
                Some(ch) => ClassAtom::Char(ch),
                None => ClassAtom::Char('\\'),
            },
        })
    }
}

/// One item of a character class: a single char, or a set (a class escape such as `\d`).
enum ClassAtom {
    Char(char),
    Set(Vec<(u32, u32)>),
}

fn push_atom(items: &mut Vec<(u32, u32)>, atom: ClassAtom) {
    match atom {
        ClassAtom::Char(c) => items.push((c as u32, c as u32)),
        ClassAtom::Set(ranges) => items.extend(ranges),
    }
}

/// A decimal number at `at`: (value, index after it).
fn read_number(cs: &[char], at: usize) -> Option<(u32, usize)> {
    let mut end = at;
    while cs.get(end).is_some_and(char::is_ascii_digit) {
        end += 1;
    }
    if end == at {
        return None;
    }
    let text: String = cs[at..end].iter().collect();
    text.parse::<u32>().ok().map(|n| (n, end))
}

/// Lookbehind and assertions cannot be quantified (as in JavaScript).
fn quantifiable(n: &Node) -> bool {
    match n {
        Node::Start | Node::End | Node::WordBoundary(_) => false,
        Node::Look { ahead, .. } => *ahead,
        _ => true,
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// The case-folded form JavaScript compares under the `i` flag (non-unicode mode).
fn canon(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) if !((c as u32) >= 128 && (u as u32) < 128) => u,
        _ => c,
    }
}

/// The most work one search may do (S9 hardening): a pattern like `(a+)+$` on a long line would otherwise run for
/// years, and a long line under `.*` would nest deeper than the thread's stack. Past either limit the search ends as
/// "no match", the same answer a pattern that does not apply gives.
const MAX_STEPS: u64 = 4_000_000;
const MAX_DEPTH: u32 = 1_500;

struct Matcher<'a> {
    prog: &'a Program,
    text: &'a [char],
    steps: std::cell::Cell<u64>,
    depth: std::cell::Cell<u32>,
}

type Cont<'k> = &'k mut dyn FnMut(usize, &mut Caps) -> bool;

impl Matcher<'_> {
    fn same(&self, a: char, b: char) -> bool {
        a == b || (self.prog.ignore_case && canon(a) == canon(b))
    }

    fn class_hit(&self, cls: &Class, c: char) -> bool {
        let hit = |ch: char| {
            cls.items
                .iter()
                .any(|&(lo, hi)| (lo..=hi).contains(&(ch as u32)))
        };
        let mut found = hit(c);
        if !found && self.prog.ignore_case {
            found = c.to_lowercase().any(hit) || c.to_uppercase().any(hit);
        }
        found != cls.negate
    }

    fn node(&self, n: &Node, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        let steps = self.steps.get() + 1;
        self.steps.set(steps);
        let depth = self.depth.get();
        if steps > MAX_STEPS || depth >= MAX_DEPTH {
            // Make every later attempt stop at once too.
            self.steps.set(MAX_STEPS + 1);
            return false;
        }
        self.depth.set(depth + 1);
        let found = self.node_inner(n, pos, caps, k);
        self.depth.set(depth);
        found
    }

    fn node_inner(&self, n: &Node, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        let text = self.text;
        match n {
            Node::Empty => k(pos, caps),
            Node::Char(c) => pos < text.len() && self.same(text[pos], *c) && k(pos + 1, caps),
            Node::Class(cls) => {
                pos < text.len() && self.class_hit(cls, text[pos]) && k(pos + 1, caps)
            }
            Node::Any => pos < text.len() && !is_line_end(text[pos]) && k(pos + 1, caps),
            Node::Start => pos == 0 && k(pos, caps),
            Node::End => pos == text.len() && k(pos, caps),
            Node::WordBoundary(want) => {
                let before = pos > 0 && is_word(text[pos - 1]);
                let after = pos < text.len() && is_word(text[pos]);
                (before != after) == *want && k(pos, caps)
            }
            Node::Group(inner, None) => self.node(inner, pos, caps, k),
            Node::Group(inner, Some(index)) => {
                let index = *index;
                self.node(inner, pos, caps, &mut |p, c: &mut Caps| {
                    let prev = c[index];
                    c[index] = Some((pos, p));
                    if k(p, c) {
                        return true;
                    }
                    c[index] = prev;
                    false
                })
            }
            Node::Concat(nodes) => self.seq(nodes, 0, pos, caps, k),
            Node::Alt(alts) => alts.iter().any(|a| self.node(a, pos, caps, &mut *k)),
            Node::Repeat(rep) => self.repeat(rep, 0, pos, caps, k),
            Node::Look {
                node,
                ahead,
                negate,
            } => self.look(node, *ahead, *negate, pos, caps, k),
            Node::BackRef(index) => self.backref(*index, pos, caps, k),
            Node::NamedRef(name) => {
                let index = self
                    .prog
                    .names
                    .iter()
                    .position(|n| n.as_deref() == Some(name.as_str()));
                match index {
                    Some(index) => self.backref(index, pos, caps, k),
                    None => false,
                }
            }
        }
    }

    fn seq(&self, nodes: &[Node], idx: usize, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        if idx == nodes.len() {
            return k(pos, caps);
        }
        self.node(&nodes[idx], pos, caps, &mut |p, c: &mut Caps| {
            self.seq(nodes, idx + 1, p, c, &mut *k)
        })
    }

    fn backref(&self, index: usize, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        let text = self.text;
        match caps.get(index).copied().flatten() {
            // A group that has not matched matches the empty string.
            None => k(pos, caps),
            Some((s, e)) => {
                let len = e - s;
                let matches = pos + len <= text.len()
                    && (0..len).all(|j| self.same(text[s + j], text[pos + j]));
                matches && k(pos + len, caps)
            }
        }
    }

    /// One repetition of `rep` at `pos`, with `count` iterations done so far.
    fn iterate(&self, rep: &Rep, count: u32, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        let saved: Vec<(usize, Option<(usize, usize)>)> =
            (rep.first..=rep.last).map(|g| (g, caps[g])).collect();
        for slot in caps.iter_mut().take(rep.last + 1).skip(rep.first) {
            *slot = None;
        }
        let ok = self.node(&rep.node, pos, caps, &mut |p, c: &mut Caps| {
            // An iteration that matches nothing does not count once the minimum is reached.
            if p == pos && count >= rep.min {
                return false;
            }
            self.repeat(rep, count + 1, p, c, &mut *k)
        });
        if !ok {
            for (g, v) in saved {
                caps[g] = v;
            }
        }
        ok
    }

    fn repeat(&self, rep: &Rep, count: u32, pos: usize, caps: &mut Caps, k: Cont<'_>) -> bool {
        let can_more = rep.max.is_none_or(|m| count < m);
        if count < rep.min {
            return self.iterate(rep, count, pos, caps, k);
        }
        if rep.greedy {
            if can_more && self.iterate(rep, count, pos, caps, &mut *k) {
                return true;
            }
            k(pos, caps)
        } else {
            if k(pos, caps) {
                return true;
            }
            can_more && self.iterate(rep, count, pos, caps, k)
        }
    }

    fn look(
        &self,
        node: &Node,
        ahead: bool,
        negate: bool,
        pos: usize,
        caps: &mut Caps,
        k: Cont<'_>,
    ) -> bool {
        let found: Option<Caps> = if ahead {
            let mut inner = caps.clone();
            self.node(node, pos, &mut inner, &mut |_, _| true)
                .then_some(inner)
        } else {
            (0..=pos).rev().find_map(|start| {
                let mut inner = caps.clone();
                self.node(node, start, &mut inner, &mut |p, _| p == pos)
                    .then_some(inner)
            })
        };
        match (found, negate) {
            (Some(_), true) | (None, false) => false,
            (None, true) => k(pos, caps),
            (Some(inner), false) => {
                let saved = std::mem::replace(caps, inner);
                if k(pos, caps) {
                    true
                } else {
                    *caps = saved;
                    false
                }
            }
        }
    }
}

impl Program {
    /// The first match at or after byte offset `pos`: the byte span of the whole match and of each group.
    pub fn captures_at(&self, text: &str, pos: usize) -> Option<Vec<Option<(usize, usize)>>> {
        let chars: Vec<char> = text.chars().collect();
        let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        offsets.push(text.len());
        let start_char = offsets.partition_point(|&o| o < pos);
        let matcher = Matcher {
            prog: self,
            text: &chars,
            steps: std::cell::Cell::new(0),
            depth: std::cell::Cell::new(0),
        };
        for s in start_char..=chars.len() {
            let mut caps: Caps = vec![None; self.groups + 1];
            let mut end = None;
            if matcher.node(&self.root, s, &mut caps, &mut |p, _: &mut Caps| {
                end = Some(p);
                true
            }) {
                let e = end.unwrap_or(s);
                caps[0] = Some((s, e));
                return Some(
                    caps.into_iter()
                        .map(|span| span.map(|(a, b)| (offsets[a], offsets[b])))
                        .collect(),
                );
            }
        }
        None
    }
}
