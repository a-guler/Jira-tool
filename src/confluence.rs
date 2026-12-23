//! Reading specifications from Confluence: a page, with its child pages when wanted, becomes the
//! headings, paragraphs and tables [`crate::specs`] looks for requirements in. Nothing is ever
//! written to Confluence.
use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::{anyhow, bail, Context, Result};
use futures::stream::{self, StreamExt, TryStreamExt};
use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};

use crate::config::{JiraDeployment, Settings};
use crate::polite::{Gate, SendVia};
use crate::specread::{table_blocks, text_blocks, Block};
use crate::trouble::{json_of, Reached};

/// Child pages read with a page.
pub const MOST_PAGES: usize = 100;

/// A page read from Confluence.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub id: String,
    pub title: String,
    pub version: u64,
    pub url: String,
    /// The page above it.
    pub parent: String,
    pub html: String,
}

/// What an address names.
#[derive(Clone, Debug, PartialEq)]
pub enum PageRef {
    Id(String),
    Title { space: String, title: String },
}

/// The page id in a short link ("/x/D4AB"): its bytes, the lowest first, in base 64 without the
/// zeros at the end.
fn tiny_id(code: &str) -> Option<u64> {
    use base64::Engine;
    let code = code.replace('-', "/").replace('_', "+");
    if code.is_empty() || code.len() > 11 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(format!("{code:A<12}"))
        .ok()?;
    let (low, high) = bytes.split_at(8);
    (high == [0]).then(|| u64::from_le_bytes(low.try_into().expect("eight bytes")))
}

/// "A+title%21" as text.
fn decoded(part: &str) -> String {
    Url::parse(&format!("http://x/?t={part}"))
        .ok()
        .and_then(|u| u.query_pairs().next().map(|(_, v)| v.into_owned()))
        .unwrap_or_default()
}

/// The page an address (or a page id) names. Only pages of the Confluence in the settings: its
/// token must not go anywhere else.
pub fn page_ref(input: &str, base: &str) -> Result<PageRef> {
    let input = input.trim();
    if !input.is_empty() && input.chars().all(|c| c.is_ascii_digit()) {
        return Ok(PageRef::Id(input.into()));
    }
    let not = || {
        anyhow!("this is not the address of a Confluence page: open the page in the browser and copy its address")
    };
    let url = Url::parse(&crate::settings::with_scheme(input)).map_err(|_| not())?;
    let base = Url::parse(base).context("the Confluence address in Settings is not valid")?;
    let place = |u: &Url| (u.host_str().map(String::from), u.port_or_known_default());
    let root = base.path().trim_end_matches('/');
    let path = url.path();
    let inside = path
        .strip_prefix(root)
        .filter(|r| r.is_empty() || r.starts_with('/'));
    let (true, Some(rest)) = (place(&url) == place(&base), inside) else {
        bail!("this page is not on the Confluence in Settings ({base})");
    };
    if let Some((_, id)) = url.query_pairs().find(|(k, _)| k == "pageId") {
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            return Ok(PageRef::Id(id.into_owned()));
        }
    }
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    if let Some(i) = parts.iter().position(|p| *p == "pages") {
        if let Some(id) = parts
            .get(i + 1)
            .filter(|p| p.chars().all(|c| c.is_ascii_digit()))
        {
            return Ok(PageRef::Id(id.to_string()));
        }
    }
    match parts[..] {
        ["x", code] => tiny_id(&decoded(code))
            .map(|id| PageRef::Id(id.to_string()))
            .ok_or_else(not),
        ["display", space, title, ..] => Ok(PageRef::Title {
            space: decoded(space),
            title: decoded(title),
        }),
        _ => Err(not()),
    }
}

pub struct Confluence {
    http: reqwest::Client,
    gate: Gate,
    base: String,
    cloud: bool,
    /// Signing in on Cloud; the token is a personal access token elsewhere.
    email: String,
    token: String,
}

impl Confluence {
    /// None: no address is set.
    pub fn new(s: &Settings) -> Result<Option<Self>> {
        let base = base_of(s);
        if base.is_empty() {
            return Ok(None);
        }
        // Jira Cloud and its Confluence take the same token
        let same_site = s.jira_deployment == JiraDeployment::Cloud
            && base == format!("{}/wiki", s.jira_base_url.trim_end_matches('/'));
        let cloud = same_site || on_cloud(&base);
        let token = if s.confluence_api_token.is_empty() && same_site {
            s.jira_api_token.clone()
        } else {
            s.confluence_api_token.clone()
        };
        Ok(Some(Self {
            http: crate::http::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            gate: Gate::default(),
            base,
            cloud,
            email: s.jira_email.clone(),
            token,
        }))
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut r = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .header("accept", "application/json");
        if !self.token.is_empty() {
            r = if self.cloud {
                r.basic_auth(&self.email, Some(&self.token))
            } else {
                r.bearer_auth(&self.token)
            };
        }
        let r = r.send_via(&self.gate).await.reached("Confluence")?;
        json_of("Confluence", r).await
    }

    /// Who the token belongs to; None: reading without signing in.
    pub async fn who(&self) -> Result<Option<String>> {
        let v = self.get("/rest/api/user/current", &[]).await?;
        let known = v["type"] != "anonymous";
        Ok(v["displayName"]
            .as_str()
            .filter(|_| known)
            .map(String::from))
    }

    fn page_of(&self, v: &Value) -> Page {
        let text = |v: &Value| match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        let above = v["ancestors"].as_array().and_then(|a| a.last());
        Page {
            id: text(&v["id"]),
            title: text(&v["title"]),
            version: v["version"]["number"].as_u64().unwrap_or(0),
            url: match v["_links"]["webui"].as_str() {
                Some(u) if u.starts_with('/') => format!("{}{u}", self.base),
                _ => String::new(),
            },
            parent: above.map_or_else(|| text(&v["parentId"]), |a| text(&a["id"])),
            html: text(&v["body"]["view"]["value"]),
        }
    }

    /// A page; `text`: with what it says.
    async fn page(&self, id: &str, text: bool) -> Result<Page> {
        let v = if self.cloud {
            let q: &[_] = if text {
                &[("body-format", "view")]
            } else {
                &[]
            };
            self.get(&format!("/api/v2/pages/{id}"), q).await?
        } else {
            let what = if text {
                "body.view,version,ancestors"
            } else {
                "version,ancestors"
            };
            self.get(&format!("/rest/api/content/{id}"), &[("expand", what)])
                .await?
        };
        Ok(self.page_of(&v))
    }

    async fn id_of(&self, r: &PageRef) -> Result<String> {
        let (space, title) = match r {
            PageRef::Id(id) => return Ok(id.clone()),
            PageRef::Title { space, title } => (space, title),
        };
        let q = [
            ("spaceKey", space.as_str()),
            ("title", title),
            ("limit", "1"),
        ];
        let v = self.get("/rest/api/content", &q).await?;
        match v["results"][0]["id"].as_str() {
            Some(id) => Ok(id.into()),
            None => bail!("Confluence has no page \"{title}\" in the space {space}"),
        }
    }

    /// The pages right below a page (Data Center); true: with none below it.
    async fn children(&self, id: &str) -> Result<Vec<(Page, bool)>> {
        let mut all = vec![];
        loop {
            let start = all.len().to_string();
            let q = [
                ("expand", "version,children.page"),
                ("limit", "100"),
                ("start", &start),
            ];
            let v = self
                .get(&format!("/rest/api/content/{id}/child/page"), &q)
                .await?;
            let found = v["results"].as_array().map_or(&[][..], Vec::as_slice);
            for p in found {
                let leaf = p["children"]["page"]["results"]
                    .as_array()
                    .is_some_and(Vec::is_empty);
                let page = Page {
                    parent: id.into(),
                    ..self.page_of(p)
                };
                all.push((page, leaf));
            }
            if found.is_empty() || !v["_links"]["next"].is_string() || all.len() > MOST_PAGES {
                return Ok(all);
            }
        }
    }

    /// The pages below a page, in the order of the page tree, without their text.
    async fn below(&self, id: &str) -> Result<(Vec<Page>, bool)> {
        let mut all: Vec<Page> = vec![];
        let mut more = false;
        if self.cloud {
            let mut cursor = String::new();
            loop {
                let mut q = vec![("limit", "100"), ("depth", "5")];
                if !cursor.is_empty() {
                    q.push(("cursor", &cursor));
                }
                let v = self
                    .get(&format!("/api/v2/pages/{id}/descendants"), &q)
                    .await?;
                let found = v["results"].as_array().into_iter().flatten();
                all.extend(
                    found
                        .filter(|p| p["type"].as_str().is_none_or(|t| t == "page"))
                        .map(|p| self.page_of(p)),
                );
                let next = v["_links"]["next"].as_str().unwrap_or_default();
                let next = Url::parse("http://x").and_then(|u| u.join(next)).ok();
                let next = next.and_then(|u| {
                    let mut q = u.query_pairs();
                    q.find(|(k, _)| k == "cursor").map(|(_, v)| v.into_owned())
                });
                match next {
                    Some(c) if all.len() <= MOST_PAGES && c != cursor => cursor = c,
                    _ => break,
                }
            }
        } else {
            // Data Center gives a page's own children only: level by level, down
            let mut level = vec![id.to_string()];
            while !level.is_empty() && all.len() <= MOST_PAGES {
                let found: Vec<Vec<(Page, bool)>> = stream::iter(level)
                    .map(|p| async move { self.children(&p).await })
                    .buffered(4)
                    .try_collect()
                    .await?;
                let found = found.into_iter().flatten();
                level = vec![];
                for (p, leaf) in found {
                    if !leaf {
                        level.push(p.id.clone());
                    }
                    all.push(p);
                }
            }
        }
        let mut all = in_order(id, all);
        if all.len() > MOST_PAGES {
            all.truncate(MOST_PAGES);
            more = true;
        }
        Ok((all, more))
    }

    /// Read a page and, with `children`, those below it. True: there are more than are read.
    pub async fn read(&self, r: &PageRef, children: bool) -> Result<(Vec<Page>, bool)> {
        let id = self.id_of(r).await?;
        let first = self.page(&id, true).await?;
        let (below, more) = if children {
            self.below(&id).await?
        } else {
            (vec![], false)
        };
        let below: Vec<Page> = stream::iter(below)
            .map(|p| async move { self.page(&p.id, true).await })
            .buffered(4)
            .try_collect()
            .await?;
        Ok((std::iter::once(first).chain(below).collect(), more))
    }

    /// The versions the pages have now, by page id.
    pub async fn versions(&self, id: &str, children: bool) -> Result<HashMap<String, u64>> {
        let first = self.page(id, false).await?;
        let mut all = HashMap::from([(first.id, first.version)]);
        if children {
            let (below, _) = self.below(id).await?;
            for p in below {
                // Cloud's list has no versions
                let v = if p.version == 0 {
                    self.page(&p.id, false).await?.version
                } else {
                    p.version
                };
                all.insert(p.id, v);
            }
        }
        Ok(all)
    }
}

/// The address of Confluence: the one set, or next to Jira on Cloud.
pub fn base_of(s: &Settings) -> String {
    let set = s.confluence_base_url.trim_end_matches('/');
    if set.is_empty() && s.jira_deployment == JiraDeployment::Cloud && !s.jira_base_url.is_empty() {
        return format!("{}/wiki", s.jira_base_url.trim_end_matches('/'));
    }
    if on_cloud(set) && !set.ends_with("/wiki") {
        return format!("{set}/wiki");
    }
    set.into()
}

fn on_cloud(base: &str) -> bool {
    let host = Url::parse(base).ok();
    host.and_then(|u| u.host_str().map(|h| h.ends_with(".atlassian.net")))
        .unwrap_or(false)
}

/// The pages below `root` as the page tree shows them: each followed by those below it.
fn in_order(root: &str, pages: Vec<Page>) -> Vec<Page> {
    let known: std::collections::HashSet<String> = pages.iter().map(|p| p.id.clone()).collect();
    let mut by: HashMap<String, Vec<Page>> = HashMap::new();
    for p in pages {
        // a page whose parent may not be read goes to the top
        let above = if known.contains(&p.parent) && p.parent != p.id {
            p.parent.clone()
        } else {
            root.to_string()
        };
        by.entry(above).or_default().push(p);
    }
    let mut out = vec![];
    let mut open: Vec<Page> = by.remove(root).unwrap_or_default();
    open.reverse();
    while let Some(p) = open.pop() {
        let below = by.remove(&p.id).unwrap_or_default();
        open.extend(below.into_iter().rev());
        out.push(p);
    }
    out
}

/// What is saved with a specification about where it came from.
pub fn source_of(pages: &[Page], children: bool) -> Value {
    let versions: serde_json::Map<String, Value> = pages
        .iter()
        .map(|p| (p.id.clone(), json!(p.version)))
        .collect();
    json!({
        "type": "confluence", "page": pages[0].id, "url": pages[0].url,
        "children": children, "pages": pages.len(), "versions": versions,
    })
}

/// The pages as one document: every page starts with its title as a heading.
pub fn blocks(pages: &[Page]) -> Vec<Block> {
    let mut out = vec![];
    for p in pages {
        out.push(Block::Heading(p.title.clone()));
        out.extend(html_blocks(&p.html));
    }
    out
}

/// The headings, paragraphs, list items and tables of a page.
pub fn html_blocks(html: &str) -> Vec<Block> {
    read_html(html, false)
}

/// A web page with the levels of its headings and with whole tables. Its title comes first.
pub fn html_outline(html: &str) -> Vec<Block> {
    let title = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap();
    let title = title.captures(html).map(|c| {
        let t = html_escape::decode_html_entities(&c[1]).into_owned();
        t.split_whitespace().collect::<Vec<_>>().join(" ")
    });
    let mut out: Vec<Block> = vec![];
    out.extend(title.filter(|t| !t.is_empty()).map(|t| Block::Level(0, t)));
    out.extend(read_html(html, true));
    out
}

fn read_html(html: &str, whole: bool) -> Vec<Block> {
    let token = Regex::new(
        r#"(?s)<!--.*?-->|<!\[CDATA\[(?P<data>.*?)\]\]>|<(?P<end>/?)(?P<name>[a-zA-Z][\w:-]*)(?P<attrs>(?:[^>"']|"[^"]*"|'[^']*')*)>"#,
    )
    .unwrap();
    let mut b = Builder {
        whole,
        ..Default::default()
    };
    let mut at = 0;
    for t in token.captures_iter(html) {
        let all = t.get(0).expect("the match");
        b.text(&html[at..all.start()]);
        at = all.end();
        if let Some(d) = t.name("data") {
            b.raw(d.as_str());
        } else if let Some(n) = t.name("name") {
            let name = n.as_str().to_lowercase();
            let attrs = &t["attrs"];
            if !t["end"].is_empty() {
                b.close(&name);
            } else {
                b.open(&name, attrs);
                if attrs.trim_end().ends_with('/') {
                    b.close(&name);
                }
            }
        }
    }
    b.text(&html[at..]);
    b.flush();
    b.out
}

/// A line break inside a paragraph (white space, so it is gone where lines do not matter).
const LINE: char = '\u{2028}';

/// Builds the blocks of a page from its tags and texts.
#[derive(Default)]
struct Builder {
    out: Vec<Block>,
    text: String,
    /// Left out until this tag closes: its name and how many of the same are open.
    skip: Option<(String, usize)>,
    /// Open tables; the cells of inner ones are part of the outer cell.
    tables: usize,
    rows: Vec<Vec<String>>,
    /// The next text is the start of a list item
    item: bool,
    /// Headings with their level, and whole tables
    whole: bool,
    /// The first row of the table has cells that are names of columns
    head: bool,
    /// The term whose explanation comes next
    term: Option<String>,
}

impl Builder {
    fn text(&mut self, t: &str) {
        if self.skip.is_none() {
            self.text.push_str(&html_escape::decode_html_entities(t));
        }
    }

    fn raw(&mut self, t: &str) {
        if self.skip.is_none() {
            self.text.push_str(t);
        }
    }

    fn take(&mut self) -> String {
        let t = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.text.clear();
        t
    }

    /// The text so far is a paragraph of its own; with line breaks in it one or several.
    fn flush(&mut self) {
        if self.text.contains(LINE) {
            let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
            let lines: Vec<String> = self.text.split(LINE).map(words).collect();
            self.out.extend(text_blocks(&lines.join("\n")));
            self.text.clear();
            return;
        }
        let t = self.take();
        if !t.is_empty() {
            if let Some(term) = self.term.take() {
                self.out.push(Block::Row {
                    id: None,
                    section: Some(term),
                    text: t,
                });
                return;
            }
            self.out.push(match std::mem::take(&mut self.item) {
                true => Block::Item(t),
                false => Block::Para(t),
            });
        }
    }

    fn open(&mut self, name: &str, attrs: &str) {
        if let Some((n, open)) = &mut self.skip {
            *open += usize::from(n == name);
            return;
        }
        const LEFT_OUT: [&str; 5] = ["script", "style", "ac:parameter", "ac:placeholder", "svg"];
        // a table of contents repeats the headings, and would count as numbered items
        let contents = attrs.contains("toc-macro") || attrs.contains("ac:name=\"toc\"");
        static LIST: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r#"(?i)(?:id|class|role)\s*=\s*["']?(?:[\w -]*\s)?(?:toc|doc-toc|table-of-contents|contents)["'\s>]"#,
            )
            .expect("a valid pattern")
        });
        let around = [
            "nav", "head", "noscript", "template", "button", "select", "footer",
        ];
        let page = self.whole
            && (around.contains(&name)
                || matches!(name, "div" | "ul" | "ol" | "section" | "details")
                    && LIST.is_match(&format!("{attrs} ")));
        if LEFT_OUT.contains(&name) || contents || page {
            self.skip = Some((name.into(), 1));
            return;
        }
        if self.tables > 0 {
            match name {
                "table" => self.tables += 1,
                "tr" if self.tables == 1 => self.rows.push(vec![]),
                "td" | "th" if self.tables == 1 => {
                    self.head |= name == "th" && self.rows.len() == 1;
                    drop(self.take());
                }
                _ => self.text.push(' '),
            }
        } else if name == "table" {
            self.flush();
            self.tables = 1;
            self.rows.clear();
            self.head = false;
        } else if name == "br" {
            self.text.push(LINE);
        } else if ends_paragraph(name) {
            self.flush();
            if name == "li" {
                self.item = true;
            }
        }
    }

    fn close(&mut self, name: &str) {
        if let Some((n, open)) = &mut self.skip {
            *open -= usize::from(n == name);
            if *open == 0 {
                self.skip = None;
            }
            return;
        }
        if self.tables > 0 {
            match name {
                "td" | "th" if self.tables == 1 => {
                    let t = self.take();
                    if let Some(r) = self.rows.last_mut() {
                        r.push(t);
                    }
                }
                // (its caption, before the first row)
                "caption" if self.tables == 1 => {
                    let t = self.take();
                    if self.whole && !t.is_empty() {
                        self.out.push(Block::Para(t));
                    }
                }
                "table" => {
                    self.tables -= 1;
                    if self.tables == 0 {
                        self.text.clear();
                        let rows = std::mem::take(&mut self.rows);
                        match self.whole {
                            true => self.out.push(Block::Table {
                                rows,
                                head: self.head.then_some(true),
                            }),
                            false => self.out.extend(table_blocks(&rows)),
                        }
                    }
                }
                _ => {}
            }
        } else if name.len() == 2 && name.starts_with('h') && name != "hr" {
            let t = self.take();
            let level = name[1..].parse().ok().filter(|_| self.whole);
            if !t.is_empty() {
                self.out.push(match level {
                    Some(n) => Block::Level(n, t),
                    None => Block::Heading(t),
                });
            }
        } else if name == "dt" && self.whole {
            let t = self.take();
            self.term = Some(t).filter(|t| !t.is_empty());
        } else if ends_paragraph(name) {
            self.flush();
        }
    }
}

/// Tags around which the text does not go on.
fn ends_paragraph(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "li"
            | "ul"
            | "ol"
            | "hr"
            | "pre"
            | "blockquote"
            | "section"
            | "dt"
            | "dd"
            | "dl"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ac:structured-macro"
            | "ac:rich-text-body"
            | "ac:plain-text-body"
            | "ac:layout-cell"
            | "ac:task"
    )
}
