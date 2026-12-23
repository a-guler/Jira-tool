//! Standards in other forms than PDF: Markdown, web pages, plain-text memos and lists of
//! requirements, and the tests of each as a whole. The documents are made up.
use std::collections::BTreeSet;
use std::sync::Arc;

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::standards::work::{Wanted, Whole};
use jira_test_assistant::standards::{Scope, Sending, Standard, Way};
use jira_test_assistant::store::{Draft, Store};

const MARKDOWN: &str = "# Parcel Exchange Format

Version 2.1

## 1 Introduction

Carriers and shops exchange parcels in one format, so that every shop can work with every carrier. This document defines the messages and their values.

## 2 General rules

All times MUST be given in UTC. Unknown fields MUST be ignored by the receiver.

## 3 Parcel module

### 3.1 Parcel object

| Property | Type | Card. | Description |
|---|---|---|---|
| id | string(36) | 1 | Identifies the parcel |
| state | ParcelState | 1 | Where the parcel is |
| size | ParcelSize | 1 | How large the parcel is |
| remark | string(200) | ? | Free text |

### 3.2 ParcelState enum

| Value | Description |
|---|---|
| WAITING | The parcel is still in the shop |
| MOVING | The carrier has the parcel |
| ARRIVED | The parcel was handed over |

### 3.3 ParcelSize enum

| Value | Description |
|---|---|
| S | Fits in a letter box |
| M | Fits in a locker |
| L | Needs a van |

### 3.4 Life of a parcel

A parcel starts in the shop. The carrier collects it, scans it at every station and hands it over to the customer, who can follow its way at any time. When nobody is at home, the carrier brings the parcel to the next locker, and the customer gets a message with the code that opens the locker. After seven days the parcel goes back to the shop.

## 4 Errors

A receiver MUST answer a message it cannot read with the state 400. It MUST NOT store any part of it.

## 5 References

The words of this document are used as in other formats, which are listed here for the reader and are not needed to use this format in a product.
";

const PAGE: &str = "<html><head><title>Readable Signs 1.0</title></head><body><nav>Contents</nav>
<h1>Readable Signs 1.0</h1>
<h2>1. Purpose</h2><p>Signs in buildings are read by everyone, also from far away and in bad light. This document says how.</p>
<h2>2. Text</h2>
<h3>2.1 Size</h3><p>(Level A)</p><p>Letters must be at least 20 mm high.</p>
<h3>2.2 Contrast</h3><p>(Level AA)</p><p>The letters must stand out clearly from the ground of the sign.</p>
<h3>2.3 Typeface</h3><p>(Level A)</p><p>The typeface must have no serifs.</p>
<h3>2.4 Line</h3><p>(Level AAA)</p><p>A line must not have more than 30 letters.</p>
<h2>3. Place</h2>
<h3>3.1 Height</h3><p>(Level A)</p><p>Signs must hang between 1.4 m and 1.6 m above the floor.</p>
<h3>3.2 Light</h3><p>(Level AA)</p><p>Signs must be lit from the front.</p>
<h3>3.3 Free sight</h3><p>(Level A)</p><p>Nothing must stand in front of a sign.</p>
<h3>3.4 Doors</h3><p>(Level AA)</p><p>The sign of a room must be beside its door.</p>
<h2>4. Conformance</h2><p>A building conforms to a level when all its signs meet every requirement of this level and of the levels below.</p>
</body></html>";

const LIST: &str = "ID,Chapter,Requirement,Level
R-1,Doors,The door shall open within 2 seconds.,1
R-2,Doors,The door shall stay open for people in the way.,1
R-3,Cabin,The cabin shall show the floor.,1
R-4,Cabin,The cabin shall announce the floor.,2
R-5,Calls,Every call shall be confirmed with a light.,2
";

/// Two pages of a memo with their heads and feet.
fn memo() -> String {
    let mut t = String::from(
        "\n\nExample Group                                                 A. Writer
Request for Comments: 99123                                   June 2031
Category: Example


                      The Short Greeting Protocol

Abstract

   This document describes how two programs greet each other before they
   start to work together.

Table of Contents

   1. Introduction ....................................................1
   2. Greeting ........................................................2
      2.1. Words ......................................................2
   3. Security Considerations .........................................2

1.  Introduction

   Programs that work together have to know that the other side is there.
   The greeting is the first message on a connection.

",
    );
    t.push_str(
        "Writer                       Example                          [Page 1]
\u{c}
RFC 99123                  Short Greeting Protocol             June 2031


2.  Greeting

   The client MUST send the greeting before any other message.  The
   server SHOULD answer within a second.

2.1.  Words

   A greeting MUST NOT be longer than 80 characters.

3.  Security Considerations

   A server MUST NOT trust the name in a greeting.

Writer                       Example                          [Page 2]
",
    );
    t
}

struct Read {
    store: Arc<Store>,
    std: Standard,
    dir: std::path::PathBuf,
}

impl Drop for Read {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Import a document, everything of which applies.
fn read(file: &str, body: &str) -> Read {
    let dir = std::env::temp_dir().join(format!("jta-files-{}-{file}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Arc::new(Store::open(dir.join("t.db").to_str().unwrap()).unwrap());
    let quiet = Tracker::new("SHOP");
    let std = store
        .import_standard(file, body.as_bytes().to_vec(), None, Sending::All, &quiet)
        .unwrap();
    let ways: BTreeSet<Way> = [Way::Reads, Way::Shows].into();
    let scope = Scope {
        chapters: std.chapters.iter().map(|c| c.id.clone()).collect(),
        on: true,
        ways: Some(ways),
        ..Default::default()
    };
    store.change_scope("SHOP", &std.id, scope).unwrap();
    Read { store, std, dir }
}

impl Read {
    /// "2.1 Words" of every chapter.
    fn chapters(&self) -> Vec<String> {
        let name = |c: &jira_test_assistant::standards::read::Chapter| {
            format!("{} {}", c.number, c.title).trim().to_string()
        };
        self.std.chapters.iter().map(name).collect()
    }

    /// Clauses with their rules.
    fn rules(&self) -> Vec<(String, Vec<String>)> {
        let its = self.store.items_of(&self.std.id, None).unwrap();
        let its = its.iter().filter(|i| !i.rules.is_empty());
        its.map(|i| {
            let rules = i.rules.iter().map(|r| r.text.clone());
            (self.std.number_of(i), rules.collect())
        })
        .collect()
    }

    async fn design(&self, ai: bool) -> Vec<Draft> {
        let a = Analyzer {
            s: Settings {
                dry_run: false,
                ..Settings::demo()
            },
            jira: Arc::new(DemoJira::default()),
            ai: Arc::new(DemoAi),
            store: self.store.clone(),
            embedder: None,
        };
        let wanted = Wanted {
            only: &[],
            ai,
            whole: Whole::Missing,
        };
        let quiet = Tracker::new("SHOP");
        a.design_standard("SHOP", &self.std.id, wanted, &quiet)
            .await
            .unwrap();
        self.store.list_drafts("SHOP", None).unwrap()
    }
}

fn by<'a>(drafts: &'a [Draft], what: &str) -> &'a Draft {
    let d = drafts.iter().find(|d| d.test.title.contains(what));
    d.unwrap_or_else(|| {
        let all: Vec<&str> = drafts.iter().map(|d| d.test.title.as_str()).collect();
        panic!("no {what} in {all:#?}")
    })
}

#[tokio::test]
async fn markdown_gets_tests_of_its_records_and_of_what_it_only_describes() {
    let r = read("parcels.md", MARKDOWN);
    assert_eq!(r.std.title, "Parcel Exchange Format");
    let all = r.chapters();
    assert!(all.contains(&"3.2 ParcelState enum".to_string()), "{all:?}");
    let drafts = r.design(true).await;
    // the types of the fields name the tables of their values
    let of = by(&drafts, "\"Parcel object\" keep their meaning");
    let cases = of.test.cases.as_ref().unwrap();
    assert_eq!(cases.columns, ["state", "size"]);
    assert_eq!(cases.rows.len(), 3);
    assert!(cases.rows[2][0].starts_with("ARRIVED") && cases.rows[2][1].starts_with("L "));
    // the parts are the chapters below the title of the document
    let parts = by(&drafts, "every part of the standard")
        .test
        .cases
        .as_ref();
    let names: Vec<&str> = parts.unwrap().rows.iter().map(|r| r[0].as_str()).collect();
    assert!(
        names.contains(&"2 General rules") && names.contains(&"4 Errors"),
        "{names:?}"
    );
    // nothing is left of the design
    let n = drafts.len();
    assert_eq!(r.design(true).await.len(), n);

    let r = read("parcels-2.md", MARKDOWN);
    let drafts = r.design(false).await;
    let general = by(&drafts, "general rules hold in every part")
        .test
        .cases
        .clone();
    assert_eq!(general.unwrap().rows.len(), 2);
}

#[tokio::test]
async fn what_is_only_described_is_sent_to_be_tested_as_well() {
    let r = read("parcels-3.md", MARKDOWN);
    let a = Analyzer {
        s: Settings::demo(),
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(DemoAi),
        store: r.store.clone(),
        embedder: None,
    };
    let v = a.standard_design_preview("SHOP", &r.std.id).unwrap();
    assert_eq!(v["whole"]["aspects"], 1, "{}", v["whole"]);
    let sent = v["whole"]["texts"].to_string();
    assert!(sent.contains("3.4 Life of a parcel"), "{sent}");
    assert!(sent.contains("All times MUST be given in UTC"), "{sent}");
    assert!(!sent.contains("listed here for the reader"), "{sent}");
}

#[tokio::test]
async fn a_web_page_with_levels_gets_a_test_of_the_claimed_level() {
    let r = read("signs.html", PAGE);
    let its = r.store.items_of(&r.std.id, None).unwrap();
    let level = |t: &str| its.iter().find(|i| i.title == t).unwrap().level.clone();
    assert_eq!(
        (level("Size"), level("Contrast")),
        ("A".into(), "AA".into())
    );
    let drafts = r.design(false).await;
    let t = &by(&drafts, "claimed level").test;
    let rows = &t.cases.as_ref().unwrap().rows;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0], ["A", "4"]);
    let of = t.source.as_ref().unwrap();
    assert!(of.clause.contains('4'), "{of:?}");
}

#[tokio::test]
async fn a_memo_is_read_without_its_pages() {
    let r = read("greeting.txt", &memo());
    assert_eq!(r.std.name, "RFC 99123");
    assert_eq!(r.std.title, "The Short Greeting Protocol");
    let all = r.chapters();
    assert!(all.contains(&"2.1 Words".to_string()), "{all:?}");
    let rules = r.rules();
    let of: Vec<&str> = rules.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(of, ["2", "2.1", "3"], "{rules:?}");
    assert_eq!(
        rules[0].1.len(),
        2,
        "a rule goes on in the next line: {rules:?}"
    );
    assert!(!format!("{rules:?}").contains("[Page"));
}

#[tokio::test]
async fn a_list_of_requirements_is_read_row_by_row() {
    let r = read("lift.csv", LIST);
    let rules = r.rules();
    let of: Vec<&str> = rules.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(of, ["R-1", "R-2", "R-3", "R-4", "R-5"], "{rules:?}");
    let drafts = r.design(false).await;
    let rows = &by(&drafts, "claimed level")
        .test
        .cases
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(rows, &[["Level 1", "3"], ["Level 2", "2"]]);
}
