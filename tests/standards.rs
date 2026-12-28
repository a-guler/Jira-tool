//! Standards: import, what applies, designed tests, what may be sent to the AI server, creation in
//! Jira, conformance, and a newer edition. The documents are made up (`scripts/sample-standard.py`).
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira, NEXT_STANDARD, SAMPLE_STANDARD};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// A document with a marking on both pages; the second page is turned.
const MARKED: &[u8] = include_bytes!("files/XS-7700.pdf");

type Asked = Arc<Mutex<Vec<String>>>;

/// The demo AI; keeps what it was asked.
struct Model(Asked);
#[async_trait]
impl Ai for Model {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        self.0.lock().unwrap().push(user.to_string());
        DemoAi.complete(system, user, schema).await
    }
}

struct Up {
    base: String,
    c: reqwest::Client,
    asked: Asked,
    jira: Arc<DemoJira>,
    app: Arc<App>,
    dir: std::path::PathBuf,
}

/// The documents are kept beside the database: each test has a folder of its own.
impl Drop for Up {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Up {
    async fn new() -> Up {
        let (asked, jira) = (Asked::default(), Arc::new(DemoJira::default()));
        static TESTS: AtomicUsize = AtomicUsize::new(0);
        let n = TESTS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jta-standards-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(dir.join("t.db").to_str().unwrap()).unwrap());
        let app = Arc::new(App::new(Settings::demo(), store.clone(), None).unwrap());
        app.set_analyzer(Analyzer {
            s: Settings {
                dry_run: false,
                ..Settings::demo()
            },
            jira: jira.clone(),
            ai: Arc::new(Model(asked.clone())),
            store,
            embedder: None,
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let served = router(app.clone());
        tokio::spawn(async move { axum::serve(l, served).await.unwrap() });
        Up {
            base,
            c: jira_test_assistant::http::client(),
            asked,
            jira,
            app,
            dir,
        }
    }

    async fn get(&self, path: &str) -> Value {
        let r = self
            .c
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
        r.json().await.unwrap()
    }

    async fn bytes(&self, path: &str) -> Vec<u8> {
        let r = self
            .c
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
        r.bytes().await.unwrap().to_vec()
    }

    async fn remove(&self, path: &str) -> Value {
        let r = self.c.delete(format!("{}{path}", self.base));
        r.send().await.unwrap().json().await.unwrap()
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .c
            .post(format!("{}{path}", self.base))
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn ok(&self, path: &str, body: Value) -> Value {
        let (status, v) = self.post(path, body).await;
        assert!(status < 300, "{path}: {status} {v}");
        v
    }

    async fn done(&self, progress: &str) -> Value {
        for _ in 0..600 {
            let p = self.get(progress).await;
            if p["state"] != "running" {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{progress} did not finish");
    }

    /// Import a document; returns its id.
    async fn import(&self, name: &str, body: &[u8], more: &str) -> String {
        let url = format!("{}/api/standards?name={name}{more}", self.base);
        let r = self.c.post(url).body(body.to_vec()).send().await.unwrap();
        assert_eq!(r.status(), 202);
        let p = self.done("/api/standards/progress").await;
        assert_eq!(p["state"], "done", "{p}");
        let all = self.get("/api/standards?project=SHOP").await;
        let its = all["standards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["file"] == name)
            .unwrap();
        its["id"].as_str().unwrap().to_string()
    }

    /// Everything of the standard applies.
    async fn all_apply(&self, id: &str) {
        let v = self.get(&format!("/api/standards/{id}?project=SHOP")).await;
        let all: Vec<&Value> = v["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["id"])
            .collect();
        self.ok(
            &format!("/api/projects/SHOP/standards/{id}/scope"),
            json!({"chapters": all, "on": true}),
        )
        .await;
    }

    async fn design(&self, id: &str, body: Value) -> Value {
        self.ok(&format!("/api/projects/SHOP/standards/{id}/design"), body)
            .await;
        let p = self.done("/api/projects/SHOP/standards/progress").await;
        assert_eq!(p["state"], "done", "{p}");
        p
    }

    async fn chapter(&self, id: &str, number: &str) -> Value {
        let v = self.get(&format!("/api/standards/{id}?project=SHOP")).await;
        let c = v["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["number"] == number)
            .unwrap_or_else(|| panic!("no {number}"));
        self.get(&format!(
            "/api/standards/{id}/chapter?id={}&project=SHOP",
            c["id"].as_str().unwrap()
        ))
        .await
    }

    fn drafts(&self) -> Vec<jira_test_assistant::store::Draft> {
        self.app.get().store.list_drafts("SHOP", None).unwrap()
    }
}

async fn sample(up: &Up) -> String {
    up.import(
        SAMPLE_STANDARD.0,
        SAMPLE_STANDARD.1,
        "&project=SHOP&ways=shows,reads",
    )
    .await
}

fn titles(items: &Value) -> Vec<String> {
    let name = |i: &Value| {
        format!(
            "{} {}",
            i["number"].as_str().unwrap_or_default(),
            i["title"].as_str().unwrap_or_default()
        )
    };
    items.as_array().unwrap().iter().map(name).collect()
}

#[tokio::test]
async fn a_standard_is_read_by_chapter_and_can_be_corrected() {
    let up = Up::new().await;
    let id = sample(&up).await;
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    assert_eq!(
        (&v["name"], &v["edition"], &v["pages"]),
        (&json!("XS-4100A"), &json!("1 June 2024"), &json!(7))
    );
    assert_eq!(v["notices"], json!([]));
    assert_eq!(v["use"]["ways"], json!(["shows", "reads"]));

    // codes with their columns, in the chapter they belong to
    let c = up.chapter(&id, "5.1").await;
    assert_eq!(
        titles(&c["items"]),
        ["5.1 Status codes", "TABLE I Status codes"]
    );
    let (clause, table) = (&c["items"][0], &c["items"][1]);
    assert_eq!(clause["page"], 4);
    assert_eq!(clause["rules"].as_array().unwrap().len(), 2);
    let columns: Vec<&Value> = table["table"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["role"])
        .collect();
    assert_eq!(
        columns,
        [&json!("code"), &json!("name"), &json!("description")]
    );
    assert_eq!(
        table["table"]["rows"][0]["cells"],
        json!(["NEW", "New", "The order was received and not checked yet"])
    );
    // a table that goes on on the next page is one table
    let c = up.chapter(&id, "A.1").await;
    let reasons = &c["items"][1]["id"];
    let whole = up
        .get(&format!("/api/standards/{id}/items/{reasons}?project=SHOP"))
        .await;
    assert_eq!(whole["table"]["rows"].as_array().unwrap().len(), 60);

    // the page, a part of it, search, and a report without any text of the document
    assert!(up
        .bytes(&format!("/api/standards/{id}/page/4?scale=1"))
        .await
        .starts_with(b"\x89PNG"));
    assert!(up
        .bytes(&format!("/api/standards/{id}/page/4?part=70,280,400,420"))
        .await
        .starts_with(b"\x89PNG"));
    for wrong in ["page/0", "page/8", "items/999"] {
        let r =
            up.c.get(format!("{}/api/standards/{id}/{wrong}", up.base))
                .send()
                .await
                .unwrap();
        assert_eq!(r.status(), 404, "{wrong}");
    }
    let hits = up
        .get(&format!("/api/standards/{id}/search?q=carrier"))
        .await;
    assert!(
        hits.to_string()
            .contains("The parcel was given to the carrier"),
        "{hits}"
    );
    let shape = up.get(&format!("/api/standards/{id}/shape")).await;
    assert!(
        !shape["text"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("parcel"),
        "{shape}"
    );

    // a correction stays when the document is read again
    let item = &table["id"];
    let r =
        up.c.patch(format!("{}/api/standards/{id}/items/{item}", up.base));
    let r = r
        .json(&json!({"rows": [[0, ["NEU", "New", "Corrected by hand"]]]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // rows from a file: only what is missing is added
    let csv = "CODE;NAME;DESCRIPTION\nNEU;New;no\nXTR;Extra;Added from a file\n";
    let url = format!(
        "{}/api/standards/{id}/items/{item}/table?name=codes.csv&fill=true",
        up.base
    );
    let r: Value =
        up.c.post(url)
            .body(csv)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(r["rows"], 1);
    up.ok(&format!("/api/standards/{id}/reread"), json!({}))
        .await;
    assert_eq!(up.done("/api/standards/progress").await["state"], "done");
    let again = up
        .get(&format!("/api/standards/{id}/items/{item}?project=SHOP"))
        .await;
    let rows = again["table"]["rows"].to_string();
    assert!(
        rows.contains("Corrected by hand")
            && rows.contains("Added from a file")
            && !rows.contains("\"NEW\""),
        "{rows}"
    );

    // the same document twice, and a file that is none
    let url = format!("{}/api/standards?name=copy.pdf", up.base);
    up.c.post(url)
        .body(SAMPLE_STANDARD.1.to_vec())
        .send()
        .await
        .unwrap();
    let p = up.done("/api/standards/progress").await;
    assert_eq!(p["state"], "failed", "{p}");
    assert!(
        p["error"]
            .as_str()
            .unwrap()
            .contains("already imported as \"XS-4100A\""),
        "{p}"
    );
    up.c.post(format!("{}/api/standards?name=x.pdf", up.base))
        .body("no pdf")
        .send()
        .await
        .unwrap();
    assert_eq!(up.done("/api/standards/progress").await["state"], "failed");

    // another file in its place: a correction stays where the document says the same
    let c = up.chapter(&id, "4.2").await;
    let one = &c["items"][0]["id"];
    let r =
        up.c.patch(format!("{}/api/standards/{id}/items/{one}", up.base));
    r.json(&json!({"title": "Languages"})).send().await.unwrap();
    up.ok(
        &format!("/api/standards/{id}/checked"),
        json!({"chapters": ["5.2", "5.4"], "on": true}),
    )
    .await;
    let url = format!("{}/api/standards?name=new.pdf&over={id}", up.base);
    up.c.post(url)
        .body(NEXT_STANDARD.1.to_vec())
        .send()
        .await
        .unwrap();
    let p = up.done("/api/standards/progress").await;
    assert!(
        p["note"]
            .as_str()
            .unwrap()
            .ends_with("Corrections not kept, as the text is different in this file: 1."),
        "{p}"
    );
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    assert_eq!(
        (&v["name"], &v["corrected"]),
        (&json!("XS-4100B"), &json!(1))
    );
    assert_eq!(
        titles(&up.chapter(&id, "4.2").await["items"]),
        ["4.2 Languages"]
    );
    assert!(up.chapter(&id, "5.1").await.to_string().contains("LST"));
    let checked: Vec<&Value> = v["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["checked"] == true)
        .map(|c| &c["number"])
        .collect();
    assert_eq!(checked, ["5.2"], "5.4 has another limit now");
}

#[tokio::test]
async fn tests_are_designed_for_what_applies_and_cite_their_clause() {
    let up = Up::new().await;
    let id = sample(&up).await;
    let design = format!("/api/projects/SHOP/standards/{id}/design");
    up.post(&design, json!({"ai": true})).await;
    let p = up.done("/api/projects/SHOP/standards/progress").await;
    assert!(
        p["error"].as_str().unwrap().starts_with("Choose first"),
        "{p}"
    );

    up.all_apply(&id).await;
    let v = up.get(&design).await;
    assert_eq!(v["written"]["clauses"], 9, "{v}");
    assert!(
        up.drafts().is_empty() && up.asked.lock().unwrap().is_empty(),
        "a preview changes and asks nothing"
    );
    up.design(&id, json!({"ai": true})).await;
    let drafts = up.drafts();
    let by = |what: &str| {
        drafts
            .iter()
            .find(|d| d.test.title.contains(what))
            .unwrap_or_else(|| panic!("no {what}"))
            .test
            .clone()
    };

    let all = by("TABLE I: every value");
    let cases = all.cases.unwrap();
    assert_eq!((cases.rows.len(), cases.rows[0][0].as_str()), (8, "NEW"));
    let of = all.source.unwrap();
    assert_eq!(
        (of.name.as_str(), of.clause.as_str(), of.page),
        ("XS-4100A", "TABLE I", 4)
    );
    assert!(all.covers.is_empty());
    // "Order number | Numeric | 6-10 | M"
    let bad = by("TABLE III: fields of \"Fields of the order message\" reject")
        .cases
        .unwrap();
    let of_number: Vec<&str> = bad
        .rows
        .iter()
        .filter(|r| r[0] == "Order number")
        .map(|r| r[1].as_str())
        .collect();
    assert!(
        of_number.contains(&"12345")
            && of_number.contains(&"12345678901")
            && of_number.contains(&"(empty)"),
        "{of_number:?}"
    );
    // "within 5 seconds", "at least 20 orders"
    let limits = by("5.4: limits").cases.unwrap();
    assert_eq!(limits.rows.len(), 6, "{:?}", limits.rows);
    assert_eq!(
        by("TABLE II: \"Status signs\"")
            .source
            .unwrap()
            .pictures
            .len(),
        1
    );
    // written rules: by the AI, with the clause it was asked about
    let ai = by("5.1: An order without a status");
    assert_eq!(ai.source.unwrap().clause, "5.1");

    // a second run adds nothing; a rejected draft does not come back
    let one = drafts
        .iter()
        .find(|d| d.test.title.contains("TABLE II:"))
        .unwrap()
        .id;
    up.app
        .get()
        .store
        .set_status(one, "rejected", None, None)
        .unwrap();
    let p = up.design(&id, json!({"ai": true})).await;
    assert!(
        p["message"].to_string().contains("No new tests") || p.to_string().contains("No new tests"),
        "{p}"
    );
    assert_eq!(up.drafts().len(), drafts.len());

    // what the standard leaves open is a question; the answer is used the next time
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    let q = v["use"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["at"] == "TABLE I")
        .unwrap()
        .clone();
    let at = format!("/api/projects/SHOP/standards/{id}/answer");
    up.ok(
        &at,
        json!({"question": q["id"], "answer": "Unknown codes are shown as New"}),
    )
    .await;
    up.design(&id, json!({"only": [q["item"]], "ai": false}))
        .await;
    let again = up.drafts();
    let t = again
        .iter()
        .find(|d| d.test.title.contains("not listed in \"Status codes\"") && d.status == "draft")
        .unwrap();
    assert!(
        t.test.steps[0]
            .expected
            .contains("Unknown codes are shown as New"),
        "{:?}",
        t.test.steps
    );

    // the case tables for automation, and the matrix as a file
    let cases = up
        .get(&format!("/api/projects/SHOP/standards/{id}/cases.json"))
        .await;
    assert!(cases["tests"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["cases"].as_array().is_some_and(|c| c.len() == 8)));
    assert!(up
        .bytes(&format!("/api/projects/SHOP/standards/{id}/matrix.xlsx"))
        .await
        .starts_with(b"PK"));
}

#[tokio::test]
async fn tests_across_clauses_show_the_standard_as_a_whole() {
    let up = Up::new().await;
    let id = sample(&up).await;
    let at = format!("/api/projects/SHOP/standards/{id}");
    up.all_apply(&id).await;
    let v = up.get(&format!("{at}/design")).await;
    assert_eq!(v["whole"]["ask"], true, "{}", v["whole"]);
    // which parts there are
    assert_eq!(v["whole"]["kinds"], json!({"scope": 1}));
    let scope = v["whole"]["texts"].to_string();
    assert!(scope.contains("show and exchange the status"), "{scope}");

    let p = up.design(&id, json!({"ai": true})).await;
    assert!(
        p.to_string()
            .contains("4 of them for the standard as a whole"),
        "{p}"
    );
    let asked = up.asked.lock().unwrap().clone();
    let first = &asked[0];
    assert!(
        first.contains("OUTLINE")
            && first.contains("H1 1 SCOPE")
            && first.contains("5.3 Order message *"),
        "{first}"
    );
    // the tests of the clauses are written with what is known about the whole
    let clauses = asked.iter().find(|a| a.contains("\nCLAUSES")).unwrap();
    assert!(clauses.contains("Codes are never translated"), "{clauses}");
    assert!(clauses.contains("Mentioned in it:\nTABLE I Status codes"));

    let drafts = up.drafts();
    let by = |what: &str| {
        let d = drafts.iter().find(|d| d.test.title.contains(what));
        d.unwrap_or_else(|| panic!("no {what}")).clone()
    };
    let way = by("Order keeps its status from the sending system");
    let of = way.test.source.clone().unwrap();
    assert!(
        of.clause.contains("5.1") && of.clause.contains("5.3"),
        "{of:?}"
    );
    assert!(!of.also.is_empty() && way.test.labels == ["XS-4100A"]);
    let parts = by("every part of the standard").test.cases.unwrap();
    assert!(
        parts.rows.iter().any(|r| r[0] == "5.5 Sending an order"),
        "{:?}",
        parts.rows
    );

    // the page says what the standard is about; the matrix shows these tests on their own
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    let o = &v["use"]["overview"];
    assert!(o["purpose"]
        .as_str()
        .unwrap()
        .starts_with("Systems of different"));
    assert_eq!(o["aspects"].as_array().unwrap().len(), 3, "{o}");
    let m = up.get(&format!("{at}/matrix")).await;
    let whole = m["whole"].as_array().unwrap();
    assert_eq!(whole.len(), 4, "{whole:?}");
    // a clause is not tested by a test that only touches it
    assert!(!m["rows"]
        .to_string()
        .contains("Order keeps its status from"));
    let sheets = up.bytes(&format!("{at}/matrix.xlsx")).await;
    use calamine::Reader;
    let mut wb = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(sheets)).unwrap();
    let all: Vec<_> = wb.worksheets().into_iter().map(|(_, r)| r).collect();
    let said = |t: &str| {
        all.iter()
            .any(|r| r.cells().any(|c| c.2.to_string().contains(t)))
    };
    assert!(said("The whole standard") && said("Order keeps its status from"));
    assert!(
        whole
            .iter()
            .all(|r| r["state"] == "drafts" && r["changed"] == false),
        "{whole:?}"
    );

    // nothing is asked twice, and tests of a single clause made again leave these alone
    let n = up.asked.lock().unwrap().len();
    up.design(&id, json!({"ai": true})).await;
    assert_eq!(
        (up.asked.lock().unwrap().len(), up.drafts().len()),
        (n, drafts.len())
    );
    let c = up.chapter(&id, "5.1").await;
    up.design(&id, json!({"ai": true, "only": [c["items"][0]["id"]]}))
        .await;
    assert!(up.drafts().iter().any(|d| d.id == way.id));

    // made again: only these; what was edited or approved stays
    up.app
        .get()
        .store
        .set_status(way.id, "approved", None, None)
        .unwrap();
    let single = by("5.1: An order without a status").test.title;
    up.design(&id, json!({"ai": true, "whole": "again"})).await;
    let again = up.drafts();
    assert_eq!(again.len(), drafts.len());
    assert!(again.iter().any(|d| d.id == way.id) && again.iter().any(|d| d.test.title == single));
    assert!(!again
        .iter()
        .any(|d| d.id == by("every part of the standard").id));

    // without them
    let up = Up::new().await;
    let id = sample(&up).await;
    up.all_apply(&id).await;
    up.design(&id, json!({"ai": true, "whole": "not"})).await;
    assert!(!up
        .drafts()
        .iter()
        .any(|d| d.test.title.contains("every part")));
    assert!(!up
        .asked
        .lock()
        .unwrap()
        .iter()
        .any(|a| a.contains("OUTLINE")));
}

#[tokio::test]
async fn the_general_rules_of_a_standard_get_tests_without_the_ai() {
    let up = Up::new().await;
    let id = sample(&up).await;
    up.all_apply(&id).await;
    up.ok(
        &format!("/api/standards/{id}/sending"),
        json!({"sending": "none"}),
    )
    .await;
    up.design(&id, json!({"ai": true})).await;
    assert!(up.asked.lock().unwrap().is_empty());
    let drafts = up.drafts();
    let by = |what: &str| {
        let d = drafts.iter().find(|d| d.test.title.contains(what));
        d.unwrap_or_else(|| panic!("no {what}")).test.clone()
    };
    let general = by("general rules hold in every part").cases.unwrap();
    let said: Vec<&str> = general.rows.iter().map(|r| r[1].as_str()).collect();
    assert_eq!(said, ["4.1", "4.1", "4.2"]);
    // no field uses two of its tables: nothing to combine
    assert!(!drafts
        .iter()
        .any(|d| d.test.title.contains("keep their meaning")));
    let way = by("an item keeps its content on its whole way");
    assert_eq!(way.steps.len(), 3, "read, shown, compared: {:?}", way.steps);
}

#[tokio::test]
async fn nothing_is_sent_of_a_document_with_a_marking() {
    let up = Up::new().await;
    let id = up
        .import("XS-7700.pdf", MARKED, "&project=SHOP&ways=shows")
        .await;
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    assert_eq!(v["markings"][0]["text"], "RESTRICTED", "{v}");
    // the turned page is read as it is meant
    let c = up.chapter(&id, "5.2").await;
    let rows = &c["items"][1]["table"]["rows"];
    assert_eq!(rows[0]["cells"], json!(["RD", "Red", "Danger"]), "{c}");

    up.all_apply(&id).await;
    let p = up.design(&id, json!({"ai": true})).await;
    assert!(
        p.to_string()
            .contains("got templates instead of concrete steps"),
        "{p}"
    );
    assert!(up.asked.lock().unwrap().is_empty(), "the AI was asked");
    let drafts = up.drafts();
    assert!(drafts
        .iter()
        .any(|d| d.test.scenario.starts_with("Template")));

    // the chat on such a draft and the prompts of the project say nothing of it either
    let a = up.app.get();
    let told = a.store.clauses_of("SHOP").unwrap();
    assert!(told.text_for("the colour of an alarm, 5.2").is_empty());
    let (status, v) = up
        .post(
            &format!("/api/feedback?on=test:{}", drafts[0].id),
            json!({"text": "shorter"}),
        )
        .await;
    assert!(status >= 400 || up.asked.lock().unwrap().is_empty(), "{v}");

    // someone has to say that they allow it
    let at = format!("/api/standards/{id}/sending");
    let (status, _) = up.post(&at, json!({"allow": true, "by": " "})).await;
    assert_eq!(status, 400);
    up.ok(&at, json!({"allow": true, "by": "Test lead"})).await;
    up.design(&id, json!({"ai": true, "only": [c["items"][0]["id"]]}))
        .await;
    let asked = up.asked.lock().unwrap().join("\n");
    assert!(
        asked.contains("The colour of an alarm shall be one of the colours in TABLE I."),
        "{asked}"
    );
}

#[tokio::test]
async fn only_released_chapters_are_sent() {
    let up = Up::new().await;
    let id = up
        .import(
            SAMPLE_STANDARD.0,
            SAMPLE_STANDARD.1,
            "&project=SHOP&ways=shows&sending=chapters",
        )
        .await;
    up.all_apply(&id).await;
    let v = up.get(&format!("/api/standards/{id}?project=SHOP")).await;
    let free = v["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["number"] == "4")
        .unwrap()["id"]
        .clone();
    up.ok(
        &format!("/api/standards/{id}/sending"),
        json!({"chapters": [free], "on": true}),
    )
    .await;
    up.design(&id, json!({"ai": true})).await;
    let asked = up.asked.lock().unwrap().join("\n");
    assert!(
        asked.contains("4.1 Display") && asked.contains("4.2 Language"),
        "with the chapters below: {asked}"
    );
    assert!(
        !asked.contains("5.1 Status codes")
            && !asked.contains("receives an order without a status"),
        "{asked}"
    );
    // stories get only those clauses
    let told = up.app.get().store.clauses_of("SHOP").unwrap();
    assert!(told
        .text_for("The text of a status may be translated, the code of a status not")
        .contains("4.2"));
    let other = told.text_for("An order without a status is shown as new, see 5.1");
    assert!(
        !other.contains("5.1 ") && !other.contains("receives an order"),
        "{other}"
    );
}

#[tokio::test]
async fn created_tests_carry_their_cases_and_pictures_and_give_the_matrix_results() {
    let up = Up::new().await;
    let id = sample(&up).await;
    up.all_apply(&id).await;
    up.design(&id, json!({"ai": false})).await;
    let a = up.app.get();
    let drafts = up.drafts();
    let find = |what: &str| {
        drafts
            .iter()
            .find(|d| d.test.title.contains(what))
            .unwrap()
            .id
    };
    let ids = [
        find("TABLE I: every value"),
        find("TABLE II:"),
        find("TABLE A-I: every value"),
    ];
    for i in ids {
        a.store.set_status(i, "approved", None, None).unwrap();
    }
    let r = jira_test_assistant::publisher::publish("SHOP", &a.s, up.jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    assert_eq!(r.created.len(), 3);
    for c in &r.created {
        assert!(
            c.jira_key.is_some() && c.warnings.is_empty(),
            "{:?}",
            c.warnings
        );
        assert!(c.fix_versions.is_empty(), "no story, no version");
    }
    // they check clauses, so they are not missing a story
    let suite = up.get("/api/projects/SHOP/suite").await;
    let checks = suite["checks"].as_array().unwrap();
    let loose = checks.iter().find(|c| c["id"] == "unlinked").unwrap();
    for c in &r.created {
        let key = c.jira_key.as_deref().unwrap();
        let all = suite["all"].as_array().unwrap();
        assert!(all.iter().any(|t| t["key"] == key), "{key} is listed");
        let items = loose["items"].as_array().unwrap();
        assert!(!items.iter().any(|t| t["key"] == key), "{loose}");
    }
    // finding out that the model reads no pictures is not a failed request
    let runs = up.get("/api/diagnostics").await;
    let run = runs["runs"].as_array().unwrap();
    let run = run.iter().find(|r| r["job"] == "standards").unwrap();
    assert_eq!(run["tokens"]["failed_requests"], 0, "{run}");
    let key = |what: &str| {
        r.created
            .iter()
            .find(|c| c.draft == find(what))
            .unwrap()
            .jira_key
            .clone()
            .unwrap()
    };
    let text = |k: &str| {
        up.jira
            .issues
            .lock()
            .unwrap()
            .iter()
            .find(|i| i.key == k)
            .unwrap()
            .description
            .clone()
    };
    let codes = text(&key("TABLE I:"));
    assert!(
        codes.contains("*Checks:* XS-4100A, TABLE I, page 4") && codes.contains("|1|NEW|New|"),
        "{codes}"
    );
    assert!(
        !codes.contains("*Covers:*") && !codes.contains("(AI)"),
        "{codes}"
    );
    let files: Vec<(String, String)> = up
        .jira
        .files
        .lock()
        .unwrap()
        .iter()
        .map(|(k, f)| (k.clone(), f.name.clone()))
        .collect();
    assert!(
        files
            .iter()
            .any(|(k, f)| *k == key("TABLE II:") && f.ends_with(".png")),
        "{files:?}"
    );
    // 50 short cases have room in the description
    assert!(
        text(&key("TABLE A-I: every value")).contains("|50|"),
        "{files:?}"
    );

    // the matrix: in Jira but not run, drafts, and a test that was there before
    let at = format!("/api/projects/SHOP/standards/{id}");
    let m = up.get(&format!("{at}/matrix")).await;
    let state = |m: &Value, clause: &str| {
        m["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["clause"] == clause)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state(&m, "TABLE II"), "not_run", "{m}");
    assert_eq!(state(&m, "5.4"), "drafts", "{m}");
    let item = m["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["clause"] == "5.4")
        .unwrap()["item"]
        .clone();
    up.ok(
        &format!("{at}/link"),
        json!({"item": item, "key": "shop-101", "on": true}),
    )
    .await;
    let m = up.get(&format!("{at}/matrix")).await;
    let row = m["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["clause"] == "5.4")
        .unwrap();
    assert!(
        row["tests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["key"] == "SHOP-101" && t["result"].is_string()),
        "{row}"
    );
}

#[tokio::test]
async fn a_newer_edition_is_compared_and_takes_over_the_tests() {
    let up = Up::new().await;
    let old = sample(&up).await;
    up.all_apply(&old).await;
    up.design(&old, json!({"ai": false})).await;
    let new = up.import(NEXT_STANDARD.0, NEXT_STANDARD.1, "").await;
    let c = up
        .get(&format!("/api/standards/{old}/compare/{new}?project=SHOP"))
        .await;
    let clauses = |k: &str| {
        c[k].as_array()
            .unwrap()
            .iter()
            .map(|i| {
                format!(
                    "{} {}",
                    i["clause"].as_str().unwrap(),
                    i["title"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        clauses("changed"),
        [
            "TABLE I Status codes",
            "TABLE III Fields of the order message",
            "5.4 Times",
            "TABLE A-I Reason codes"
        ],
        "{c}"
    );
    assert_eq!(clauses("removed"), ["5.6 Printing"]);
    assert_eq!(
        (&c["counts"]["added"], &c["counts"]["moved"]),
        (&json!(0), &json!(1)),
        "{}",
        c["counts"]
    );
    let codes = &c["changed"][0]["rows"];
    assert_eq!(
        codes["added"][0], "LST | Lost | The carrier cannot find the parcel",
        "{codes}"
    );

    let r = up
        .ok(
            &format!("/api/projects/SHOP/standards/{new}/takeover"),
            json!({"from": old}),
        )
        .await;
    assert!(r["tests"].as_u64().unwrap() > 3, "{r}");
    let m = up
        .get(&format!("/api/projects/SHOP/standards/{new}/matrix"))
        .await;
    let row = |clause: &str| {
        m["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["clause"] == clause)
            .unwrap()
            .clone()
    };
    assert_eq!(
        row("TABLE II")["tests"].as_array().unwrap().len(),
        1,
        "unchanged: its test counts"
    );
    assert_eq!(row("5.4")["tests"], json!([]), "changed: to be designed");
    // only what changed goes through the steps again, and the old edition is out of work
    let v = up.get("/api/projects/SHOP/work/documents").await;
    let docs = v["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 1, "{v}");
    let (w, kept) = (&docs[0], r["tests"].as_u64().unwrap());
    assert_eq!(
        (&w["id"], &w["news"]["before"]),
        (&json!(new), &json!("XS-4100A"))
    );
    assert_eq!(w["now"][0]["what"], "design", "{w}");
    assert!(w["news"]["kept"].as_u64().unwrap() > 3 && kept > 3, "{w}");
    // a run for the new edition makes only what is missing
    let before = up.drafts().len();
    up.design(&new, json!({"ai": false})).await;
    let made: Vec<String> = up
        .drafts()
        .iter()
        .filter(|d| d.test.title.starts_with("XS-4100B"))
        .map(|d| d.test.title.clone())
        .collect();
    assert!(
        up.drafts().len() > before && made.iter().any(|t| t.contains("5.4: limits")),
        "{made:?}"
    );
    assert!(!made.iter().any(|t| t.contains("TABLE II:")), "{made:?}");

    // removed from the app: its tests stay
    let n = up.drafts().len();
    let r =
        up.c.delete(format!("{}/api/standards/{old}", up.base))
            .send()
            .await
            .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(up.drafts().len(), n);
}

#[tokio::test]
async fn a_removed_standard_takes_its_drafts_with_it() {
    let up = Up::new().await;
    let id = sample(&up).await;
    up.all_apply(&id).await;
    up.design(&id, json!({"ai": false})).await;
    let a = up.app.get();
    let own = jira_test_assistant::models::SuggestedTest {
        title: "Not from a standard".into(),
        ..Default::default()
    };
    a.store.add_draft("SHOP", &own).unwrap();
    let all: Vec<i64> = up.drafts().iter().map(|d| d.id).collect();
    let n = all.len() as u64 - 1;
    assert!(n > 5);
    // one is approved, one is in Jira
    a.store.set_status(all[0], "approved", None, None).unwrap();
    a.store.mark_published(all[1], "SHOP-900").unwrap();
    let its = up.get(&format!("/api/standards/{id}/drafts")).await;
    assert_eq!(its, json!({"drafts": n - 1, "worked_on": 1}));
    let left = "/api/projects/SHOP/standards/leftover-drafts";
    assert_eq!(up.get(left).await["drafts"], 0, "its standard is there");

    // removed without its drafts, as before this was asked: they are offered for deletion
    a.store.remove_standard(&id).unwrap();
    let v = up.get(left).await;
    assert_eq!((&v["drafts"], &v["worked_on"]), (&json!(n - 1), &json!(1)));
    assert_eq!(v["standards"][0]["name"], "XS-4100A");
    // not while the project writes to Jira
    let busy = a.store.begin_write("SHOP", "creating tests").unwrap();
    assert_eq!(up.post(left, json!({"drafts": "untouched"})).await.0, 409);
    drop(busy);
    assert_eq!(
        up.ok(left, json!({"drafts": "untouched"})).await["deleted"],
        n - 2
    );
    let stay: Vec<i64> = up.drafts().iter().map(|d| d.id).collect();
    assert_eq!(stay.len(), 3);
    assert!(stay.contains(&all[0]) && stay.contains(&all[1]));
    // the approved one stays on purpose: not named again
    assert_eq!(up.get(left).await["drafts"], 0);

    // another one, removed with its drafts
    let next = jira_test_assistant::demo::NEXT_STANDARD;
    let id = up.import(next.0, next.1, "").await;
    up.all_apply(&id).await;
    up.design(&id, json!({"ai": false})).await;
    assert!(up.drafts().len() > 5);
    let r = up.remove(&format!("/api/standards/{id}?drafts=all")).await;
    assert!(r["deleted"].as_u64().unwrap() > 3, "{r}");
    let titles: Vec<String> = up.drafts().iter().map(|d| d.test.title.clone()).collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
}

#[tokio::test]
async fn tests_taken_over_by_a_newer_edition_stay_when_the_old_one_is_removed() {
    let up = Up::new().await;
    let old = sample(&up).await;
    up.all_apply(&old).await;
    up.design(&old, json!({"ai": false})).await;
    let new = up
        .import(
            jira_test_assistant::demo::NEXT_STANDARD.0,
            jira_test_assistant::demo::NEXT_STANDARD.1,
            "",
        )
        .await;
    let all = up.drafts().len();
    let at = format!("/api/projects/SHOP/standards/{new}/takeover");
    let r = up.ok(&at, json!({"from": old})).await;
    let taken = r["tests"].as_u64().unwrap() as usize;
    assert!(taken > 0 && taken < all, "{r}");
    let r = up.remove(&format!("/api/standards/{old}?drafts=all")).await;
    assert_eq!(r["deleted"], all - taken);
    assert_eq!(up.drafts().len(), taken);
    let left = "/api/projects/SHOP/standards/leftover-drafts";
    assert_eq!(up.get(left).await["drafts"], 0);
}

#[tokio::test]
async fn a_changed_clause_is_open_until_its_tests_are_said_to_fit() {
    let up = Up::new().await;
    let id = sample(&up).await;
    up.all_apply(&id).await;
    up.design(&id, json!({"ai": false})).await;
    let matrix = format!("/api/projects/SHOP/standards/{id}/matrix");
    let m = up.get(&matrix).await;
    let rows = m["rows"].as_array().unwrap();
    let row = rows.iter().find(|r| r["clause"] == "4.2").unwrap();
    let item = row["item"].as_u64().unwrap();
    let text = "The code of a status shall never be translated.";
    let r =
        up.c.patch(format!("{}/api/standards/{id}/items/{item}", up.base))
            .json(&json!({"text": text}));
    assert_eq!(r.send().await.unwrap().status(), 200);

    let at = format!("/api/projects/SHOP/documents/standard/{id}");
    let changed = |w: &Value| {
        let now = w["now"].as_array().unwrap().iter();
        now.filter(|t| t["what"] == "changed").count()
    };
    let w = up.get(&at).await;
    assert_eq!((changed(&w), &w["steps"][1]["done"]), (1, &json!(false)));
    let fits = format!("/api/projects/SHOP/standards/{id}/fits");
    up.ok(&fits, json!({"item": item})).await;
    let w = up.get(&at).await;
    assert_eq!((changed(&w), &w["steps"][1]["done"]), (0, &json!(true)));
    // a clause that is not there
    assert_eq!(up.post(&fits, json!({"item": 9999})).await.0, 404);
}
