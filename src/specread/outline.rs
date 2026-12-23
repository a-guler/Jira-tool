//! A document with its structure as its author wrote it: headings with their level and whole
//! tables ([`Block::Level`], [`Block::Table`]). For readers that need the chapters; the
//! requirements of a specification are read from the flat blocks of [`extract`].
use super::*;

/// Read a Word, web page or text file with its headings and tables.
pub fn outline(name: &str, bytes: &[u8]) -> Result<Vec<Block>> {
    let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    Ok(match kind_of(name) {
        Some("word") => word::outline(bytes)?,
        Some("html") => crate::confluence::html_outline(&decoded(bytes)),
        Some("text") => {
            let t = decoded(bytes);
            match (ext == "md", memo(&t)) {
                (false, Some(b)) => b,
                (md, _) if md || HASH.is_match(&t) => markdown(&t),
                _ => text_blocks(&t),
            }
        }
        _ => extract(name, bytes)?,
    })
}

/// What stands at the edges of the pages of a Word document.
pub fn margins(name: &str, bytes: &[u8]) -> Vec<String> {
    match kind_of(name) {
        Some("word") => word::margins(bytes),
        _ => vec![],
    }
}

pattern!(HASH, r"(?m)^#{1,4} \S");
pattern!(
    LINK,
    r"!?\[((?:[^\[\]]|\[[^\[\]]*\])*)\]\([^()\s]*(?:\([^()]*\)[^()]*)*(?:\s+[^()]*)?\)"
);
pattern!(REFERENCE, r"\[([^\[\]]+)\]\[[^\[\]]*\]");
pattern!(PICTURE, r"!\[[^\]]*\]\([^)]*\)");
pattern!(TAG, r"(?i)</?[a-z][a-z0-9-]*(?:\s[^<>]*)?/?>|<!--.*?-->");
pattern!(BREAK, r"(?i)<br\s*/?>|</p>|</li>");
pattern!(
    STRONG,
    r"(\*\*\*|\*\*|\*|___|__|_)(\S(?:.*?\S)?)(\*\*\*|\*\*|\*|___|__|_)"
);
pattern!(ESCAPED, r"\\([\\`*_{}\[\]()#+\-.!|<>~$])");

/// A text of a markdown file without its marks.
fn plain(t: &str) -> String {
    let t = PICTURE.replace_all(t, " ");
    let t = BREAK.replace_all(&t, " ");
    let t = LINK.replace_all(&t, "$1");
    let t = REFERENCE.replace_all(&t, "$1");
    let t = TAG.replace_all(&t, "");
    // the marks around words; those inside a word ("stop_id") belong to it
    let mut out = String::new();
    let mut rest: &str = &t;
    while let Some(c) = STRONG.captures(rest) {
        let all = c.get(0).expect("the match");
        let inner = |a: Option<char>, b: Option<char>| {
            a.is_some_and(|c| c.is_alphanumeric() || c == '\\')
                || b.is_some_and(char::is_alphanumeric)
        };
        let marks = c[1] == c[3]
            && !inner(
                rest[..all.start()].chars().next_back(),
                rest[all.end()..].chars().next(),
            );
        match marks {
            true => {
                out.push_str(&rest[..all.start()]);
                out.push_str(&c[2]);
                rest = &rest[all.end()..];
            }
            false => {
                let on = all.start() + c[1].len();
                out.push_str(&rest[..on]);
                rest = &rest[on..];
            }
        }
    }
    out.push_str(rest);
    let t = ESCAPED.replace_all(&out, "$1").replace('`', "");
    squash(&html_escape::decode_html_entities(&t))
}

/// The cells of a row of a table: a "\|" is no border.
fn cells(l: &str) -> Vec<String> {
    let l = l.trim().replace("\\|", "\u{1}");
    let l = l.strip_prefix('|').unwrap_or(&l);
    let l = l.strip_suffix('|').unwrap_or(l);
    l.split('|')
        .map(|c| plain(&c.replace('\u{1}', "|")))
        .collect()
}

/// Long examples in code say little that a sentence does not.
const CODE: usize = 1200;

fn markdown(text: &str) -> Vec<Block> {
    pattern!(
        RULER,
        r"^\s*\|?\s*:?-{2,}:?\s*(?:\|\s*:?-{2,}:?\s*)*\|?\s*$"
    );
    pattern!(HEAD, r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*(?:\{[^}]*\})?$");
    pattern!(ITEM, r"^\s*(?:[-*+]|\d{1,3}[.)])\s+(\S.*)$");
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<Block> = vec![];
    // the paragraph so far, and whether it is an item of a list
    let mut cur = (String::new(), false);
    let flush = |cur: &mut (String, bool), out: &mut Vec<Block>| {
        let t = plain(&std::mem::take(&mut cur.0));
        if !t.is_empty() {
            out.push(match cur.1 {
                true => Block::Item(t),
                false => Block::Para(t),
            });
        }
        cur.1 = false;
    };
    let mut i = 0;
    // what the file says about itself before its text
    if lines.first().is_some_and(|l| l.trim() == "---") {
        if let Some(end) = lines
            .iter()
            .skip(1)
            .take(60)
            .position(|l| l.trim() == "---")
        {
            i = end + 2;
        }
    }
    while i < lines.len() {
        let l = lines[i];
        let t = l.trim_start().trim_start_matches("> ").trim_end();
        i += 1;
        if let Some(fence) = ["```", "~~~"].into_iter().find(|f| t.starts_with(f)) {
            flush(&mut cur, &mut out);
            let end = lines[i..]
                .iter()
                .position(|l| l.trim_start().starts_with(fence));
            let end = end.map_or(lines.len(), |n| i + n);
            let code: String = squash(&lines[i..end].join(" "))
                .chars()
                .take(CODE)
                .collect();
            if !code.is_empty() {
                out.push(Block::Para(format!("Example: {code}")));
            }
            i = end + 1;
            continue;
        }
        if t.is_empty() {
            flush(&mut cur, &mut out);
            continue;
        }
        if let Some(c) = HEAD.captures(l) {
            flush(&mut cur, &mut out);
            out.push(Block::Level(c[1].len() as u8, plain(&c[2])));
            continue;
        }
        let next = lines.get(i).map_or("", |l| l.trim());
        if t.contains('|') && RULER.is_match(next) && next.contains('|') {
            flush(&mut cur, &mut out);
            let mut rows = vec![cells(t)];
            i += 1;
            while let Some(l) = lines.get(i).filter(|l| l.contains('|')) {
                rows.push(cells(l));
                i += 1;
            }
            out.push(Block::Table {
                rows,
                head: Some(true),
            });
            continue;
        }
        // a heading with a line below it
        let under = |c: char| next.len() > 2 && next.chars().all(|x| x == c);
        if cur.0.is_empty() && (under('=') || under('-')) && !t.starts_with(['-', '*', '|']) {
            out.push(Block::Level(if under('=') { 1 } else { 2 }, plain(t)));
            i += 1;
            continue;
        }
        if t.len() > 2 && t.chars().all(|c| "-*_ ".contains(c)) {
            flush(&mut cur, &mut out);
            continue;
        }
        if let Some(c) = ITEM.captures(l) {
            flush(&mut cur, &mut out);
            cur = (c[1].to_string(), true);
            continue;
        }
        if !cur.0.is_empty() {
            cur.0.push(' ');
        }
        cur.0.push_str(t);
    }
    flush(&mut cur, &mut out);
    out
}

/// A memo as the internet standards are written: headings at the left edge, the text a little
/// further in, pages with a head and a foot. None: the text is not written so.
fn memo(text: &str) -> Option<Vec<Block>> {
    pattern!(
        HEAD,
        r"^(?:(?:Appendix )?[A-Z]\.(?:\d+\.?)*|\d{1,3}(?:\.\d{1,3})*\.?)\s+\S"
    );
    pattern!(FOOT, r"\[Page \d+\]\s*$");
    pattern!(ITEM, r"^(?:[o*+•-]|\d{1,2}[.)]|\(?[a-z]\))\s+(\S.*)$");
    let lines: Vec<&str> = text.lines().collect();
    let filled = lines.iter().filter(|l| !l.trim().is_empty()).count();
    let inside = lines
        .iter()
        .filter(|l| l.starts_with("   ") && !l.trim().is_empty())
        .count();
    let heads = lines.iter().filter(|l| HEAD.is_match(l)).count();
    if heads < 4 || inside * 2 < filled {
        return None;
    }
    // without the feet and heads of the pages
    let mut kept: Vec<&str> = vec![];
    let mut head = false;
    for l in lines {
        if FOOT.is_match(l) {
            while kept.last().is_some_and(|l| l.trim().is_empty()) {
                kept.pop();
            }
            head = true;
            continue;
        }
        let l = l.trim_start_matches('\u{c}');
        if head {
            if l.trim().is_empty() {
                continue;
            }
            head = false;
            // the head of the page, then the text goes on
            if !l.starts_with(' ') && l.trim_end().ends_with(|c: char| c.is_ascii_digit()) {
                kept.push("");
                continue;
            }
            kept.push("");
        }
        kept.push(l);
    }
    let mut out: Vec<Block> = vec![];
    let mut contents = false;
    let mut titled = false;
    let mut i = 0;
    while i < kept.len() {
        if kept[i].trim().is_empty() {
            i += 1;
            continue;
        }
        let from = i;
        while i < kept.len() && !kept[i].trim().is_empty() {
            i += 1;
        }
        let para = &kept[from..i];
        let indent = para
            .iter()
            .map(|l| l.len() - l.trim_start().len())
            .min()
            .unwrap_or(0);
        let own = squash(&para.join(" "));
        if !para[0].starts_with(' ') && para.len() < 4 && from > 0 {
            let head = HEAD.is_match(para[0]) || own.len() < 60 && !own.ends_with(['.', ',', ':']);
            if head {
                contents = own.eq_ignore_ascii_case("table of contents");
                if !contents {
                    let number = own.split(' ').next().unwrap_or_default();
                    let deep = number.trim_end_matches('.').matches('.').count() as u8;
                    let deep = if HEAD.is_match(&own) { deep } else { 0 };
                    out.push(Block::Level(deep + 1, own));
                }
                continue;
            }
        }
        if contents {
            continue;
        }
        // the title stands in the middle, before the first heading
        if !titled && !out.iter().any(|b| matches!(b, Block::Level(..))) && para.len() < 4 {
            let middle = para.iter().all(|l| {
                let left = l.len() - l.trim_start().len();
                let right = 72usize.saturating_sub(l.trim_end().len());
                left >= 6 && left.abs_diff(right) < 6
            });
            if middle {
                titled = true;
                out.push(Block::Level(0, own));
                continue;
            }
        }
        // the items of a list can stand close to each other
        let mut cur: Option<(String, bool)> = None;
        for l in para {
            let t = l.trim();
            let left = l.len() - l.trim_start().len();
            match ITEM.captures(t).filter(|_| left <= indent + 3) {
                Some(c) => {
                    push(&mut out, cur.take());
                    cur = Some((c[1].to_string(), true));
                }
                None => {
                    let c = cur.get_or_insert_with(Default::default);
                    c.0.push(' ');
                    c.0.push_str(t);
                }
            }
        }
        push(&mut out, cur);
    }
    Some(out)
}

/// A paragraph or an item; the rest of one that was cut by the end of a page is put to it.
fn push(out: &mut Vec<Block>, cur: Option<(String, bool)>) {
    let Some((t, item)) = cur else { return };
    let t = squash(&t);
    if t.is_empty() {
        return;
    }
    if !item && t.starts_with(char::is_lowercase) {
        if let Some(Block::Para(p) | Block::Item(p)) = out.last_mut() {
            if !p.ends_with(['.', ':', ';', '!', '?']) {
                p.push(' ');
                p.push_str(&t);
                return;
            }
        }
    }
    out.push(match item {
        true => Block::Item(t),
        false => Block::Para(t),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_markdown_file_keeps_its_headings_and_tables() {
        let t = "---\nlayout: page\n---\n# Bus data\n\nText with a **[link](https://x.y/a_(b))** and `stop_id`.\n\n## Fields\n\n| Name | Rule |\n|---|---|\n| `stop\\_id` | **Required** if<br>a \\| b |\n\n```json\n{\"a\": 1}\n```\n- one\n  more\n- two\n";
        let b = outline("a.md", t.as_bytes()).unwrap();
        let level = |n, t: &str| Block::Level(n, t.into());
        assert_eq!(b[0], level(1, "Bus data"));
        assert_eq!(b[1], Block::Para("Text with a link and stop_id.".into()));
        assert_eq!(b[2], level(2, "Fields"));
        let rows = vec![
            vec!["Name".to_string(), "Rule".into()],
            vec!["stop_id".into(), "Required if a | b".into()],
        ];
        assert_eq!(
            b[3],
            Block::Table {
                rows,
                head: Some(true)
            }
        );
        assert_eq!(b[4], Block::Para("Example: {\"a\": 1}".into()));
        assert_eq!(b[5], Block::Item("one more".into()));
        assert_eq!(b[6], Block::Item("two".into()));
    }

    #[test]
    fn a_memo_is_read_without_the_heads_and_feet_of_its_pages() {
        let t = "Some Group                                                    A. Writer\nRequest: 1                                                    May 2020\n\n\n                        The Pigeon Transfer Protocol\n\nAbstract\n\n   This memo describes pigeons.\n\nTable of Contents\n\n   1. Introduction ....... 1\n   2. Birds .............. 2\n\n1.  Introduction\n\n   A pigeon MUST carry one\n\nWriter                      Standards Track                     [Page 1]\n\u{c}\nRFC 1                         Pigeons                         May 2020\n\n\n   letter only.\n\n2.  Birds\n\n2.1.  Colours\n\n   Allowed are:\n\n   o  grey\n   o  white, which\n      is rare\n\nAppendix A.  Food\n\n   Corn.\n";
        let b = outline("rfc1.txt", t.as_bytes()).unwrap();
        let heads: Vec<(u8, &str)> = (b.iter())
            .filter_map(|b| match b {
                Block::Level(n, t) => Some((*n, t.as_str())),
                _ => None,
            })
            .collect();
        let want = [
            (0, "The Pigeon Transfer Protocol"),
            (1, "Abstract"),
            (1, "1. Introduction"),
            (1, "2. Birds"),
            (2, "2.1. Colours"),
            (1, "Appendix A. Food"),
        ];
        assert_eq!(heads, want);
        assert!(
            b.contains(&Block::Para("A pigeon MUST carry one letter only.".into())),
            "{b:?}"
        );
        assert!(
            b.contains(&Block::Item("white, which is rare".into())),
            "{b:?}"
        );
        assert!(
            !b.iter().any(|b| format!("{b:?}").contains("Page")),
            "{b:?}"
        );
    }
}
