//! Finds passwords, keys and tokens in a text, in the ways people and programs write them.
use std::sync::LazyLock;

use regex::Regex;

// Turkish endings: şifresi, parolanız, şifreleri
macro_rules! endings {
    () => {
        r"(?:s[iıİ](?:n[iı])?|n[iı]n|n[iı]z(?:[iı])?|n|m[iı]z|m|l[ea]r(?:[iı](?:n[iı])?)?|y[iı]|y[ea])?"
    };
}
macro_rules! password {
    () => {
        concat!(
            r"pass(?:word|wd|phrase|code)s?|pwd|(?:[şs][iıİ]fre|parola)",
            endings!()
        )
    };
}
macro_rules! key {
    () => {
        r"secrets?|tokens?|(?:api|access|private|secret|account|auth|encryption|signing|shared)[ _-]?keys?|credentials?"
    };
}

// a name of a secret, wherever it stands: "Password", "dbPassword", "client_secret"
pattern!(
    NAME,
    concat!(r"(?i)(?:(", password!(), r")|(", key!(), "))")
);
// the whole end of a field's name
pattern!(
    FIELD,
    concat!(r"(?i)(?:(", password!(), r")|(", key!(), r"))[\s_*]*$")
);
// between the name and its value; group 1: a sign that only sometimes stands for "is"
pattern!(
    IS,
    concat!(
        r#"^(?:['’]\p{L}{1,4})?(?:[ \t]*\([^()\n]{0,40}\))?(?:[ \t]+(?:for|of)[ \t]+[^\s:=]{1,40})?"#,
        r#"(?:\\?["'`”’*_\]]|\{\w{1,12}\}){0,4}[ \t]*"#,
        r#"(?::=|=>|[:=：]|(\|{1,2}|>))[ \t]*(?:[*_]{1,2}[ \t]+)?"#
    )
);
// "the password Test1234!", "password is Test1234!"
pattern!(
    BESIDE,
    r"(?i)^(?:['’]\p{L}{1,4})?[ \t]+(?:(?:is|ise|olarak|value|değeri)[ \t]+)?"
);
// "Test1234! şifresi", "Test1234! as password"
pattern!(BEFORE, r"(?i)(\S+)[ \t]+(?:as[ \t]+(?:the[ \t]+)?)?$");
pattern!(
    PIN,
    r"(?i)\bpin(?:[ -]?(?:code|kodu))?[ \t]*[:=][ \t]*(\d{4,8})\b"
);
pattern!(
    HEADER,
    r"(?i)\b(?:bearer|basic|apikey|digest)[ \t]+([A-Za-z0-9._~+/=-]{8,})"
);
// https://user:password@host
pattern!(ADDRESS, r"://[^\s/:@]+:([^\s/]+)@");
pattern!(
    BLOCK,
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z ]*PRIVATE KEY-----|\z)"
);
pattern!(
    KEY,
    r"\b(?:eyJ[\w-]{10,}\.[\w-]{10,}\.[\w-]{10,}|sk-[A-Za-z0-9_-]{16,}|[sr]k_(?:live|test)_[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16}|AIza[\w-]{35}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_\w{20,}|glpat-[\w-]{16,}|xox[abeoprs]-[A-Za-z0-9-]{10,}|ATATT3[\w=-]{16,}|npm_[A-Za-z0-9]{30,}|hf_[A-Za-z0-9]{30,})"
);
// "Password: at least 8 characters" describes a password, it is none
pattern!(
    SAYS_WHAT,
    r#"(?i)^["'(]?(?:(?:at|min|minimum|max|maximum|must|shall|should|is|are|the|an?|not|no|required|optional|mandatory|field|text|string|en|az|fazla|asgari|azami|zorunlu|gerekli|boş|alan|metin|bir|null|none|true|false|undefined|empty|yok|değil|n/?a)\b|\d+[ \t]*(?:[-–][ \t]*\d+[ \t]*)?(?:characters?|chars?|digits?|karakter|hane|basamak|days?|gün|hours?|saat|minutes?|dakika|months?|times?|kez)\b)"#
);
// a place to fill in, or a value that is hidden already
pattern!(
    FILL_IN,
    r"^(?:<[^<>\n]*>|\$?\{[^\n]*\}|\$\w+|%\w+%|\[[A-Z]+(?:_\d+[a-z]?)?\]|[*•x.…_-]+)$"
);
// SHOP-12, SHA256, v1.2, 24h: letters and digits, but no secret
pattern!(
    COMMON,
    r"(?i)^(?:[A-Z][A-Z0-9_]*-\d+|v?\d+(?:[.,]\d+)*\p{L}*|\d+[-–x]\d+\p{L}*|(?:sha|aes|rsa|md|utf|ecdsa|hs|rs|es|base|oauth|http|tls|ssl|p|w|x)[-_ ]?v?\d+(?:[-/._]\w+)*|\d{4}-\d{2}-\d{2}\S*)$"
);

const QUOTES: [(&str, &str); 7] = [
    ("\\\"", "\\\""),
    ("\"", "\""),
    ("'", "'"),
    ("`", "`"),
    ("“", "”"),
    ("‘", "’"),
    ("«", "»"),
];

/// Punctuation of the sentence around a value.
fn trimmed(v: &str) -> &str {
    let t = v.trim_end_matches([
        ',', ';', '.', ':', ')', ']', '}', '"', '\'', '`', '”', '’', '»', '*', '_',
    ]);
    if t.is_empty() {
        v
    } else {
        t
    }
}

/// Letters and digits together: what a password looks like, and few words do.
fn looks_like_one(v: &str) -> bool {
    let t = trimmed(v);
    t.chars().count() >= 6
        && t.chars().any(char::is_alphabetic)
        && t.chars().any(|c| c.is_ascii_digit())
        && !COMMON.is_match(t)
        && !t.contains("://")
}

/// A number, of tokens for example.
fn count(v: &str) -> bool {
    v.len() < 8 && v.chars().all(|c| c.is_ascii_digit() || ".,".contains(c))
}

/// The value at the start of a text: in quotes, or up to the next space.
fn value(rest: &str) -> Option<(usize, usize)> {
    let line = rest.split('\n').next().unwrap_or_default();
    for (open, close) in QUOTES {
        if let Some(inside) = line.strip_prefix(open) {
            if let Some(n) = inside.find(close).filter(|n| *n > 0) {
                return Some((open.len(), open.len() + n));
            }
        }
    }
    // a place to fill in: <your password>
    for (open, close) in [("<", ">"), ("${", "}"), ("{{", "}}"), ("[", "]")] {
        let end = line.find(close).filter(|_| line.starts_with(open));
        if let Some(n) = end.filter(|n| FILL_IN.is_match(&line[..n + close.len()])) {
            return Some((0, n + close.len()));
        }
    }
    let mut end = line.find(char::is_whitespace).unwrap_or(line.len());
    // the marks of a page, and of JSON that is not complete
    let marks = [
        "</",
        "<br",
        "{code",
        "{color",
        "{noformat",
        "{quote",
        "{*}",
        "\\n",
        "\\r",
        "\\t",
        "\\\"",
        "\",",
        "\"}",
        "\"]",
    ];
    for m in marks {
        end = line[..end].find(m).unwrap_or(end);
    }
    let v = trimmed(&line[..end]);
    (!v.is_empty()).then_some((0, v.len()))
}

/// Whether what follows is no secret but says something about it, or is a place to fill in.
fn says_what(rest: &str, v: &str) -> bool {
    SAYS_WHAT.is_match(rest) || FILL_IN.is_match(v)
}

/// Whether a field of this name holds a secret; Some(true): a password, whatever it looks like.
fn field(name: &str) -> Option<bool> {
    FIELD.captures(name).map(|c| c.get(1).is_some())
}

/// Whether the value of a JSON field is a secret, from the name of the field.
pub(super) fn in_field(name: &str, value: &str) -> bool {
    let v = value.trim();
    !v.is_empty()
        && !v.contains('\n')
        && !says_what(v, v)
        && field(name).is_some_and(|password| {
            // a sentence about it is none
            let words = v.split_whitespace().count();
            (password && words < 4) || (words == 1 && !count(v)) || looks_like_one(v)
        })
}

/// Columns of tables whose heading names a secret: `||User||Password||` or `| User | Password |`.
fn in_tables(text: &str, add: &mut impl FnMut(usize, usize)) {
    let mut columns: Vec<(usize, bool)> = vec![];
    let mut at = 0;
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        let start = at;
        at += line.len() + 1;
        let t = line.trim();
        if !t.starts_with('|') {
            columns.clear();
            continue;
        }
        let rule = |l: &&&str| {
            let l = l.trim();
            l.starts_with('|') && l.contains('-') && l.chars().all(|c| " |-:".contains(c))
        };
        let sign = if t.starts_with("||") { "||" } else { "|" };
        if sign == "||" || lines.get(i + 1).as_ref().is_some_and(rule) {
            let heads = t.trim_matches('|').split(sign).enumerate();
            let named = heads.filter(|(_, h)| !h.contains('|'));
            columns = named.filter_map(|(n, h)| Some((n, field(h)?))).collect();
            continue;
        }
        if columns.is_empty() || rule(&line) {
            continue;
        }
        // the first cell begins after the first line
        let mut cell = start + line.find('|').unwrap_or(0) + 1;
        for (n, c) in line[cell - start..].split('|').enumerate() {
            let v = c.trim();
            let known = columns.iter().find(|(k, _)| *k == n);
            if let Some((_, password)) = known.filter(|_| !v.is_empty() && !says_what(v, v)) {
                if *password || looks_like_one(v) {
                    let from = cell + (c.len() - c.trim_start().len());
                    add(from, from + v.len());
                }
            }
            cell += c.len() + 1;
        }
    }
}

/// The places of the secrets in a text, some of them maybe twice.
pub(super) fn secrets(text: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    for m in BLOCK.find_iter(text) {
        out.push((m.start(), m.end()));
    }
    in_tables(text, &mut |a, b| out.push((a, b)));
    for c in NAME.captures_iter(text) {
        let (from, to) = c.get(0).map_or((0, 0), |m| (m.start(), m.end()));
        let password = c.get(1).is_some();
        let rest = &text[to..];
        if let Some(is) = IS.captures(rest) {
            let skip = is.get(0).map_or(0, |m| m.end());
            // the next cell of a table may be anything
            let sure = is.get(1).is_none();
            let found = value(&rest[skip..]).filter(|(a, b)| {
                let v = &rest[skip + a..skip + b];
                !says_what(&rest[skip..], v)
                    && (looks_like_one(v) || (sure && (password || !count(v))))
            });
            if let Some((a, b)) = found {
                out.push((to + skip + a, to + skip + b));
            }
            continue;
        }
        if let Some(b) = BESIDE.find(rest) {
            let after = &rest[b.end()..];
            if let Some((x, y)) = value(after).filter(|(x, y)| looks_like_one(&after[*x..*y])) {
                out.push((to + b.end() + x, to + b.end() + y));
                continue;
            }
        }
        let start = text[..from].rfind('\n').map_or(0, |i| i + 1);
        if let Some(v) = BEFORE.captures(&text[start..from]).and_then(|c| c.get(1)) {
            let word = v.as_str();
            let inner = word.trim_start_matches(['"', '\'', '`', '“', '‘', '«', '(', '*']);
            let v_at = start + v.start() + (word.len() - inner.len());
            let inner = trimmed(inner);
            if password && looks_like_one(inner) {
                out.push((v_at, v_at + inner.len()));
            }
        }
    }
    let groups = [&*PIN, &*ADDRESS];
    for m in groups
        .iter()
        .flat_map(|p| p.captures_iter(text))
        .filter_map(|c| c.get(1))
    {
        out.push((m.start(), m.end()));
    }
    for m in HEADER.captures_iter(text).filter_map(|c| c.get(1)) {
        if looks_like_one(m.as_str()) {
            out.push((m.start(), m.end()));
        }
    }
    out.extend(KEY.find_iter(text).map(|m| (m.start(), m.end())));
    out
}
