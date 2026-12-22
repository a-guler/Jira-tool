//! JSON as models write it. Strict JSON is read by serde; this reads the rest: names without
//! quotes, single or curly quotes, a comma too many or missing, comments, line breaks and quotes
//! inside a text, Python's True / None, and an answer that ends in the middle.
use std::collections::BTreeSet;

use serde_json::{Map, Number, Value};

/// A step on the way to a value.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Key(String),
    Index(usize),
}

/// What was read.
#[derive(Clone, Debug, PartialEq)]
pub struct Loose {
    pub value: Value,
    /// Characters read
    pub end: usize,
    /// The text ended before the value did: the way to what was being written
    pub cut: Option<Vec<Step>>,
}

/// Deeper than any answer; a text like "[[[[[…" must not use up the stack.
const MAX_DEPTH: usize = 60;

/// Read the object or list at the start of `ch`. `keys` are the names an answer can have: they
/// tell a new field from a text that only looks like one (empty: any name counts).
pub fn parse(ch: &[char], keys: &BTreeSet<String>) -> Option<Loose> {
    if !matches!(ch.first(), Some('{' | '[')) {
        return None;
    }
    let mut p = Parser {
        ch,
        i: 0,
        keys,
        cut: None,
        depth: 0,
        objects: 0,
        lists: 0,
    };
    let value = p.value(In::List)?;
    let cut = p.cut.map(|mut c| {
        c.reverse();
        c
    });
    Some(Loose {
        value,
        end: p.i,
        cut,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum In {
    /// The name of a field
    Name,
    /// The value of a field
    Object,
    List,
}

struct Parser<'a> {
    ch: &'a [char],
    i: usize,
    keys: &'a BTreeSet<String>,
    /// Set when the text ends inside a value; each level adds its step on the way out.
    cut: Option<Vec<Step>>,
    depth: usize,
    objects: usize,
    lists: usize,
}

fn is_quote(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | '“' | '”' | '„' | '‘' | '’' | '`' | '«' | '»'
    )
}

/// Whether `c` can end a text that began with `open`.
fn closes(open: char, c: char) -> bool {
    match open {
        '"' | '“' | '”' | '„' => matches!(c, '"' | '”' | '“'),
        '\'' | '‘' | '’' => matches!(c, '\'' | '’'),
        '«' | '»' => matches!(c, '»' | '«'),
        o => c == o,
    }
}

impl Parser<'_> {
    fn at(&self, i: usize) -> Option<char> {
        self.ch.get(i).copied()
    }

    /// The first place from `i` that is no space, and whether a line ended before it.
    fn skip(&self, mut i: usize) -> (usize, bool) {
        let mut line = false;
        while let Some(c) = self.at(i).filter(|c| c.is_whitespace() || *c == '\u{feff}') {
            line |= c == '\n';
            i += 1;
        }
        (i, line)
    }

    /// Skip spaces and comments.
    fn space(&mut self) {
        loop {
            self.i = self.skip(self.i).0;
            match (self.at(self.i), self.at(self.i + 1)) {
                (Some('/'), Some('/')) | (Some('#'), Some(' ')) => {
                    while self.at(self.i).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                (Some('/'), Some('*')) => {
                    self.i += 2;
                    while self.at(self.i).is_some()
                        && !(self.at(self.i) == Some('*') && self.at(self.i + 1) == Some('/'))
                    {
                        self.i += 1;
                    }
                    self.i += 2;
                }
                _ => return,
            }
        }
    }

    fn ended(&mut self) {
        self.cut.get_or_insert_with(Vec::new);
    }

    fn value(&mut self, place: In) -> Option<Value> {
        self.space();
        let c = self.at(self.i)?;
        if c == '{' || c == '[' {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            let v = if c == '{' { self.object() } else { self.list() };
            self.depth -= 1;
            return Some(v);
        }
        if is_quote(c) {
            let mut s = self.text(place);
            // "a" + "b"
            loop {
                let (n, _) = self.skip(self.i);
                let (m, _) = self.skip(n + 1);
                if self.at(n) != Some('+') || !self.at(m).is_some_and(is_quote) {
                    break;
                }
                self.i = m;
                s.push_str(&self.text(place));
            }
            return Some(Value::String(s));
        }
        Some(self.bare())
    }

    fn object(&mut self) -> Value {
        self.i += 1;
        self.objects += 1;
        let mut out = Map::new();
        loop {
            self.space();
            let Some(c) = self.at(self.i) else {
                self.ended();
                break;
            };
            match c {
                '}' => {
                    self.i += 1;
                    break;
                }
                // closed with the wrong bracket: the list around it goes on
                ']' if self.lists > 0 => break,
                ',' | ';' | ']' => {
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            let name = if is_quote(c) {
                self.text(In::Name)
            } else {
                self.bare_name()
            };
            if self.cut.is_some() {
                break;
            }
            self.space();
            match self.at(self.i) {
                Some(':') => self.i += 1,
                Some('=') => {
                    self.i += 1;
                    if self.at(self.i) == Some('>') {
                        self.i += 1;
                    }
                }
                None => {
                    self.ended();
                    break;
                }
                // no value: "…", or a word that is no field
                Some(_) => {
                    if name.is_empty() {
                        self.i += 1;
                    }
                    continue;
                }
            }
            self.space();
            let v = match self.at(self.i) {
                None => {
                    self.ended();
                    break;
                }
                Some(',' | '}' | ']') => Value::Null,
                Some(_) => match self.value(In::Object) {
                    Some(v) => v,
                    None => {
                        self.ended();
                        break;
                    }
                },
            };
            if let Some(c) = &mut self.cut {
                c.push(Step::Key(name.clone()));
                out.insert(name, v);
                break;
            }
            out.insert(name, v);
        }
        self.objects -= 1;
        Value::Object(out)
    }

    fn list(&mut self) -> Value {
        self.i += 1;
        self.lists += 1;
        let mut out: Vec<Value> = vec![];
        loop {
            self.space();
            let Some(c) = self.at(self.i) else {
                self.ended();
                break;
            };
            match c {
                ']' => {
                    self.i += 1;
                    break;
                }
                '}' if self.objects > 0 => break,
                ',' | ';' | '}' => {
                    self.i += 1;
                    continue;
                }
                // "…" for "and so on"
                '.' if self.at(self.i + 1) == Some('.') => {
                    while self.at(self.i) == Some('.') {
                        self.i += 1;
                    }
                    continue;
                }
                '…' => {
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            let from = self.i;
            let Some(v) = self.value(In::List) else {
                self.ended();
                break;
            };
            if self.i == from {
                self.i += 1;
                continue;
            }
            if let Some(c) = &mut self.cut {
                c.push(Step::Index(out.len()));
                out.push(v);
                break;
            }
            out.push(v);
        }
        self.lists -= 1;
        Value::Array(out)
    }

    /// A field's name without quotes.
    fn bare_name(&mut self) -> String {
        let from = self.i;
        while let Some(c) = self.at(self.i) {
            if matches!(c, ':' | '=' | ',' | '{' | '}' | '[' | ']' | '\n') || is_quote(c) {
                break;
            }
            self.i += 1;
        }
        if self.at(self.i).is_none() {
            self.ended();
        }
        let s: String = self.ch[from..self.i].iter().collect();
        s.trim().to_string()
    }

    /// A value without quotes: a number, true, null, or a few words.
    fn bare(&mut self) -> Value {
        let from = self.i;
        while let Some(c) = self.at(self.i) {
            if matches!(c, ',' | '}' | ']' | '\n')
                || (c == '/' && matches!(self.at(self.i + 1), Some('/' | '*')))
            {
                break;
            }
            self.i += 1;
        }
        if self.at(self.i).is_none() {
            self.ended();
        }
        let s: String = self.ch[from..self.i].iter().collect();
        let s = s.trim();
        if let Some(n) = number(s) {
            return Value::Number(n);
        }
        match s.to_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "null" | "none" | "nil" | "undefined" | "nan" | "" => Value::Null,
            _ => Value::String(s.to_string()),
        }
    }

    /// A text in quotes.
    fn text(&mut self, place: In) -> String {
        let open = self.ch[self.i];
        self.i += 1;
        let mut out = String::new();
        while let Some(c) = self.at(self.i) {
            if c == '\\' {
                self.escape(&mut out);
                continue;
            }
            if closes(open, c) && self.ends(self.i, place) {
                self.i += 1;
                return out;
            }
            // the closing quote is missing: the next line begins another field
            if c == '\n' && place == In::Object && self.field_at(self.skip(self.i).0, true) {
                return out.trim_end().trim_end_matches(',').to_string();
            }
            out.push(c);
            self.i += 1;
        }
        self.ended();
        out
    }

    fn escape(&mut self, out: &mut String) {
        self.i += 1;
        let Some(c) = self.at(self.i) else {
            return;
        };
        self.i += 1;
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => {}
            'b' | 'f' => out.push(' '),
            'u' => {
                let hex = |p: &Self, i: usize| -> Option<u32> {
                    let s: String = p.ch.get(i..i + 4)?.iter().collect();
                    u32::from_str_radix(&s, 16).ok()
                };
                let Some(mut code) = hex(self, self.i) else {
                    out.push_str("\\u");
                    return;
                };
                self.i += 4;
                if (0xD800..0xDC00).contains(&code)
                    && self.at(self.i) == Some('\\')
                    && self.at(self.i + 1) == Some('u')
                {
                    if let Some(low) =
                        hex(self, self.i + 2).filter(|l| (0xDC00..0xE000).contains(l))
                    {
                        code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        self.i += 6;
                    }
                }
                out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            }
            '\n' => {}
            // "\d" in a pattern keeps its backslash, "\_" of Markdown loses it
            c if c.is_alphanumeric() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }

    /// Whether a field begins at `i`: a name and a colon. `known`: only a name an answer can have.
    fn field_at(&self, i: usize, known: bool) -> bool {
        let Some(c) = self.at(i) else {
            return false;
        };
        let quoted = is_quote(c);
        let from = if quoted { i + 1 } else { i };
        let mut j = from;
        while let Some(d) = self.at(j) {
            let stop = if quoted {
                closes(c, d)
            } else {
                !(d.is_alphanumeric() || d == '_')
            };
            if stop {
                break;
            }
            if d == '\n' || j - from > 60 {
                return false;
            }
            j += 1;
        }
        if j == from {
            return false;
        }
        let name: String = self.ch[from..j].iter().collect();
        let after = self.skip(if quoted { j + 1 } else { j }).0;
        self.at(after) == Some(':')
            && (!known || self.keys.is_empty() || self.keys.contains(name.trim()))
    }

    /// Whether the quote at `i` ends the text, judged by what follows it. A quote in the middle
    /// of a sentence ("press "Save" twice", "Jira'da") does not.
    fn ends(&self, i: usize, place: In) -> bool {
        let (n, line) = self.skip(i + 1);
        let Some(c) = self.at(n) else {
            return true;
        };
        if place == In::Name {
            return matches!(c, ':' | '=' | ',' | '}');
        }
        match c {
            '}' | ']' => true,
            ',' => {
                let (m, new_line) = self.skip(n + 1);
                let Some(d) = self.at(m) else {
                    return true;
                };
                if new_line || matches!(d, '}' | ']' | '/') {
                    return true;
                }
                match place {
                    In::List => {
                        is_quote(d)
                            || matches!(d, '{' | '[' | '-')
                            || d.is_ascii_digit()
                            || ["true", "false", "null", "None", "True", "False"]
                                .iter()
                                .any(|w| self.ch[m..].iter().take(w.len()).copied().eq(w.chars()))
                    }
                    _ => self.field_at(m, false),
                }
            }
            '/' => matches!(self.at(n + 1), Some('/' | '*')),
            '+' => self.at(self.skip(n + 1).0).is_some_and(is_quote),
            c if is_quote(c) => line || place == In::List || self.field_at(n, false),
            '{' | '[' => line && place == In::List,
            _ => line && place == In::Object && self.field_at(n, true),
        }
    }
}

/// "85", "0.9", "1_000"; None for "3.1.1" or "85 %".
fn number(s: &str) -> Option<Number> {
    let s = s.trim_start_matches('+');
    if !s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
        return None;
    }
    let s = s.replace('_', "");
    s.parse::<i64>()
        .ok()
        .map(Number::from)
        .or_else(|| s.parse::<f64>().ok().and_then(Number::from_f64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(s: &str) -> Value {
        let ch: Vec<char> = s.chars().collect();
        parse(&ch, &BTreeSet::new()).unwrap().value
    }

    #[test]
    fn careless_json_is_read() {
        for (text, want) in [
            // names without quotes, comments, a comma too many
            (
                "{a: 1, // one\n b: [1, 2,], /* two */ c: true,}",
                json!({"a": 1, "b": [1, 2], "c": true}),
            ),
            // a comma that is missing
            (
                "{\"a\": \"x\"\n \"b\": [\"p\" \"q\"] \"c\": {\"d\": 1} \"e\": 2}",
                json!({"a": "x", "b": ["p", "q"], "c": {"d": 1}, "e": 2}),
            ),
            // quotes inside a text
            (
                r#"{"a": "press "Save", then "Close" twice", "b": ["the "best" one", "two"]}"#,
                json!({"a": "press \"Save\", then \"Close\" twice", "b": ["the \"best\" one", "two"]}),
            ),
            // line breaks in a text, wrong escapes
            (
                "{\"a\": \"one\ntwo\", \"b\": \"snake\\_case \\d+ \\u00fc \\ud83d\\ude00\"}",
                json!({"a": "one\ntwo", "b": "snake_case \\d+ ü 😀"}),
            ),
            // Python, curly quotes, a joined text
            (
                "{'a': 'Jira'da kaldır', 'b': None, 'c': True}",
                json!({"a": "Jira'da kaldır", "b": null, "c": true}),
            ),
            ("{“a”: “x”, ”b”: ”y”}", json!({"a": "x", "b": "y"})),
            ("{\"a\": \"x\" + \"y\"}", json!({"a": "xy"})),
            // values without quotes
            (
                "{a: 85%, b: not ready, c: 3.1.1, d: 0.85, e: , f: 7}",
                json!({"a": "85%", "b": "not ready", "c": "3.1.1", "d": 0.85, "e": null, "f": 7}),
            ),
            // the wrong bracket, "and so on"
            (
                "{\"a\": [{\"b\": 1], \"c\": [1, 2, ...]}",
                json!({"a": [{"b": 1}], "c": [1, 2]}),
            ),
            ("[{\"a\": 1} {\"a\": 2}]", json!([{"a": 1}, {"a": 2}])),
        ] {
            assert_eq!(read(text), want, "{text}");
        }
    }

    #[test]
    fn a_missing_closing_quote_ends_at_the_next_field() {
        let keys: BTreeSet<String> = ["title", "why"].iter().map(|s| s.to_string()).collect();
        let ch: Vec<char> = "{\"title\": \"Search,\n  \"why\": \"see \"note\": x\"}"
            .chars()
            .collect();
        assert_eq!(
            parse(&ch, &keys).unwrap().value,
            json!({"title": "Search", "why": "see \"note\": x"})
        );
    }

    #[test]
    fn a_missing_comma_before_a_name_without_quotes() {
        let keys: BTreeSet<String> = ["action", "data", "expected"].map(String::from).into();
        for text in [
            "{\"action\": \"Do this: pay\"\n  data: \"\",\n  \"expected\": \"paid\"}",
            "{action: \"Do this: pay\"\n  data: \"\"\n  expected: \"paid\"}",
        ] {
            let ch: Vec<char> = text.chars().collect();
            assert_eq!(
                parse(&ch, &keys).unwrap().value,
                json!({"action": "Do this: pay", "data": "", "expected": "paid"}),
                "{text}"
            );
        }
    }

    #[test]
    fn a_text_that_ends_says_where() {
        let cut = |s: &str| {
            let ch: Vec<char> = s.chars().collect();
            let l = parse(&ch, &BTreeSet::new()).unwrap();
            (l.value, l.cut)
        };
        let way = |w: &[&str]| {
            Some(
                w.iter()
                    .map(|s| match s.parse() {
                        Ok(i) => Step::Index(i),
                        Err(_) => Step::Key(s.to_string()),
                    })
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            cut(r#"{"l": [{"k": 1, "t": ["a"]}, {"k": 2, "t": ["b", "hal"#),
            (
                json!({"l": [{"k": 1, "t": ["a"]}, {"k": 2, "t": ["b", "hal"]}]}),
                way(&["l", "1", "t", "1"])
            )
        );
        assert_eq!(cut(r#"{"l": [{"k": 1}, "#).1, way(&["l"]));
        assert_eq!(cut(r#"{"a": 1, "b"#).1, way(&[]));
        assert_eq!(cut(r#"{"a": 1, "b": "#), (json!({"a": 1}), way(&[])));
        assert_eq!(cut(r#"{"a": 1}"#).1, None);
        // no end to the nesting
        assert!(parse(&vec!['['; 5000], &BTreeSet::new()).is_some());
    }
}
