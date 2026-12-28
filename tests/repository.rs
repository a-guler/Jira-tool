//! The test repository: folders kept in the app, one test to look at and change, and tests that
//! are no longer used.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::{coverage_map, Analyzer};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{FieldChange, JiraApi};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

struct Served {
    base: String,
    c: reqwest::Client,
}

impl Served {
    async fn new(s: Settings) -> Served {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(s, store, None).unwrap());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/projects/SHOP", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
        let c = jira_test_assistant::http::client();
        Served { base, c }
    }
    async fn get(&self, path: &str) -> Value {
        let r = self.c.get(format!("{}{path}", self.base)).send().await;
        r.unwrap().json().await.unwrap()
    }
    async fn send(&self, put: bool, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let r = if put {
            self.c.put(url)
        } else {
            self.c.post(url)
        };
        let r = r.json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn folder(&self, body: Value) -> (u16, Value) {
        self.send(false, "/repository/folders", body).await
    }
}

fn row<'a>(suite: &'a Value, key: &str) -> &'a Value {
    let all = suite["all"].as_array().unwrap();
    all.iter().find(|t| t["key"] == key).unwrap()
}

#[tokio::test]
async fn folders_are_suggested_changed_and_shared() {
    let s = Served::new(Settings::demo()).await;
    let v = s.get("/suite").await;
    assert_eq!(v["all"].as_array().unwrap().len(), 9);
    assert_eq!(v["folders"]["folders"], json!([]));
    assert_eq!(row(&v, "SHOP-101")["last"]["kind"], "pass");
    assert_eq!(row(&v, "SHOP-106")["flags"][0], "unlinked");
    assert_eq!(row(&v, "SHOP-102")["stories"], json!(["SHOP-2"]));

    let places = json!({"tests": [
        {"test": "SHOP-101", "component": "Accounts"},
        {"test": "SHOP-102", "component": "Accounts"},
        {"test": "SHOP-104", "component": "Catalogue", "epic": "Search"}]});
    let (code, l) = s.send(false, "/repository/suggest", places).await;
    assert_eq!((code, l[0]["name"].as_str()), (200, Some("Accounts")));
    // a suggestion changes nothing until it is taken
    assert_eq!(s.get("/suite").await["folders"]["folders"], json!([]));
    let (code, f) = s.folder(json!({"do": "fill", "folders": l})).await;
    assert_eq!((code, f["tests"]["SHOP-102"].as_str()), (200, Some("f1")));

    let new = json!({"do": "create", "name": "Login", "parent": "f1"});
    assert_eq!(s.folder(new.clone()).await.0, 200);
    let (code, why) = s.folder(new).await;
    assert_eq!(code, 400, "{why}");
    let put = |t: &str| json!({"do": "put", "tests": [t], "folder": "f3"});
    assert_eq!(s.folder(put("shop-102")).await.0, 200);
    // only tests of the project
    assert_eq!(s.folder(put("OTHER-1")).await.0, 400);
    let kept = s.get("/suite").await["folders"].clone();
    assert_eq!(kept["tests"]["SHOP-102"], "f3");

    // the file for the team has them; a colleague gets what is not there yet
    let file = s.get("/knowledge/export").await;
    assert_eq!(file["test_folders"][0]["parts"][0]["tests"][0], "SHOP-102");
    let other = Served::new(Settings::demo()).await;
    let import = |mode: &str| json!({"data": file, "mode": mode});
    let (_, p) = other
        .send(false, "/knowledge/import", import("preview"))
        .await;
    assert_eq!(p["folders"], 6, "{p}");
    let (code, d) = other
        .send(false, "/knowledge/import", import("merge"))
        .await;
    assert_eq!((code, &d["imported"]["folders"]), (200, &json!(6)));
    let there = other.get("/suite").await["folders"].clone();
    assert_eq!(there["folders"].as_array().unwrap().len(), 3);
    let (_, p) = other
        .send(false, "/knowledge/import", import("preview"))
        .await;
    assert_eq!(p["folders"], 0);
}

#[tokio::test]
async fn a_test_is_changed_after_approval() {
    let s = Served::new(Settings::demo()).await;
    let t = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(t["steps_in"], "description");
    assert_eq!(t["runs"][0]["kind"], "pass");
    let mut now = t["fields"].clone();
    now["title"] = json!("Login works");
    now["labels"] = json!(["regression", "login"]);
    now["components"] = json!(["Accounts"]);
    let mut steps = t["steps"].clone();
    steps[0]["action"] = json!("Open the login page");
    let edit = json!({"was": t["fields"], "now": now, "steps_were": t["steps"], "steps": steps});
    let (code, r) = s
        .send(true, "/repository/tests/SHOP-102", edit.clone())
        .await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(
        r["saved"],
        json!(["steps", "title", "components", "labels"])
    );
    let after = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(after["fields"], now);
    assert_eq!(after["steps"][0]["action"], "Open the login page");
    // what somebody else changed meanwhile is not written over
    let mut second = edit.clone();
    second["now"]["title"] = json!("Another title");
    let (code, why) = s.send(true, "/repository/tests/SHOP-102", second).await;
    assert_eq!(code, 400, "{why}");
    // a title is needed, and something has to be different
    let none = json!({"was": now, "now": now});
    assert_eq!(
        s.send(true, "/repository/tests/SHOP-102", none).await.0,
        400
    );
    let empty = json!({"was": now, "now": {"title": " "}});
    assert_eq!(
        s.send(true, "/repository/tests/SHOP-102", empty).await.0,
        400
    );
    // words are found in the steps
    let found = s.get("/repository/find?q=login%20page").await;
    assert_eq!(found, json!(["SHOP-102", "SHOP-103"]));

    // each change is listed, and the title can be put back
    let log: Value = {
        let url = s.base.replace("/projects/SHOP", "/jira-log?project=SHOP");
        s.c.get(url).send().await.unwrap().json().await.unwrap()
    };
    let l = log.as_array().unwrap();
    let title = l
        .iter()
        .find(|r| r["detail"].as_str().unwrap().starts_with("Title"));
    let id = title.unwrap()["id"].as_i64().unwrap();
    let url = s
        .base
        .replace("/projects/SHOP", &format!("/jira-log/{id}/undo"));
    assert_eq!(s.c.post(url).send().await.unwrap().status(), 200);
    let after = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(after["fields"]["title"], t["fields"]["title"]);
}

#[tokio::test]
async fn nothing_is_written_in_a_dry_run() {
    let mut settings = Settings::demo();
    settings.dry_run = true;
    let s = Served::new(settings).await;
    let t = s.get("/repository/tests/SHOP-102").await;
    let mut now = t["fields"].clone();
    now["title"] = json!("Login works");
    let edit = json!({"was": t["fields"], "now": now});
    let (code, r) = s.send(true, "/repository/tests/SHOP-102", edit).await;
    assert_eq!((code, &r["dry_run"]), (200, &json!(true)));
    let after = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(after["fields"], t["fields"]);
}

#[tokio::test]
async fn obsolete_tests_are_hidden_and_cover_nothing() {
    let s = Served::new(Settings::demo()).await;
    let t = s.get("/repository/tests/SHOP-102").await;
    let mut now = t["fields"].clone();
    now["labels"] = json!(["Obsolete"]);
    let edit = json!({"was": t["fields"], "now": now});
    let (code, _) = s.send(true, "/repository/tests/SHOP-102", edit).await;
    assert_eq!(code, 200);
    let v = s.get("/suite").await;
    assert_eq!(v["tests"], 8);
    assert_eq!(row(&v, "SHOP-102")["old"], true);
    let check = |c: &Value| c["items"].to_string().contains("SHOP-102");
    assert!(!v["checks"].as_array().unwrap().iter().any(check));

    // the story of an obsolete test counts as one without it
    let j = DemoJira::default();
    let reqs = j.search("key in (SHOP-2)", 1).await.unwrap();
    let has = |tests: &[jira_test_assistant::models::Issue]| {
        let l = &coverage_map(&reqs, tests)["SHOP-2"];
        l.iter().any(|t| t.key == "SHOP-102")
    };
    assert!(has(&j.search("key in (SHOP-102)", 1).await.unwrap()));
    let old = FieldChange::Labels(vec!["obsolete".into()]);
    j.set_field("SHOP-102", &old).await.unwrap();
    assert!(!has(&j.search("key in (SHOP-102)", 1).await.unwrap()));
    // also where only the link of the story is read
    let chain = s.get("/stories/SHOP-2/chain").await;
    assert!(!chain["tests"].to_string().contains("SHOP-102"), "{chain}");
}

#[tokio::test]
async fn several_tests_are_changed_at_once() {
    let s = Served::new(Settings::demo()).await;
    let change = |v: Value| s.send(false, "/repository/change", v);
    let labels = |v: &Value, k: &str| row(v, k)["labels"].clone();
    let before = s.get("/suite").await;
    let (code, r) = change(
        json!({"tests": ["SHOP-101", "shop-102", "SHOP-999", "SHOP-2"],
        "priority": "High", "add_labels": ["smoke"], "remove_labels": ["regresion"]}),
    )
    .await;
    assert_eq!(code, 200, "{r}");
    let done: Vec<&str> = {
        let l = r["changed"].as_array().unwrap().iter();
        l.map(|c| c["test"].as_str().unwrap()).collect()
    };
    assert_eq!(done, ["SHOP-101", "SHOP-102"]);
    // what is no test, or not there, is told and does not stop the others
    let refused = r["failed"].as_array().unwrap();
    assert_eq!(refused.len(), 2, "{r}");
    assert_eq!(refused[1]["test"], "SHOP-2");
    let v = s.get("/suite").await;
    for k in ["SHOP-101", "SHOP-102"] {
        let l = labels(&v, k).to_string();
        assert!(l.contains("smoke") && !l.contains("regresion"), "{k} {l}");
        assert_eq!(row(&v, k)["priority"], "High");
        // everything else stays
        assert_eq!(row(&v, k)["summary"], row(&before, k)["summary"]);
        assert_eq!(row(&v, k)["components"], row(&before, k)["components"]);
    }
    assert_eq!(labels(&v, "SHOP-103"), labels(&before, "SHOP-103"));

    // no longer used, and used again: the other labels stay
    let set = |on: bool| json!({"tests": ["SHOP-101"], "obsolete": on});
    assert_eq!(change(set(true)).await.0, 200);
    let (_, again) = change(set(true)).await;
    assert_eq!(again["same"], json!(["SHOP-101"]));
    let v = s.get("/suite").await;
    assert_eq!(
        (&v["tests"], &row(&v, "SHOP-101")["old"]),
        (&json!(8), &json!(true))
    );
    assert_eq!(change(set(false)).await.0, 200);
    let v = s.get("/suite").await;
    assert_eq!(row(&v, "SHOP-101")["old"], false);
    assert!(labels(&v, "SHOP-101").to_string().contains("smoke"));

    let none: Vec<String> = vec![];
    assert_eq!(
        change(json!({"tests": none, "obsolete": true})).await.0,
        400
    );
    let many: Vec<String> = (1..=51).map(|n| format!("SHOP-{n}")).collect();
    assert_eq!(
        change(json!({"tests": many, "obsolete": true})).await.0,
        400
    );
}

#[tokio::test]
async fn two_tests_are_merged() {
    let s = Served::new(Settings::demo()).await;
    let kept = s.get("/repository/tests/SHOP-101").await;
    let mut steps = kept["steps"].as_array().unwrap().clone();
    let n = steps.len();
    steps.push(json!({"action": "Log in again", "data": "", "expected": "dashboard shown"}));
    let body = json!({"keep": "SHOP-101", "drop": "SHOP-102", "steps_were": kept["steps"],
        "steps": steps, "stories": ["SHOP-2"], "sets": [["SHOP-300", true]]});
    let (code, r) = s.send(false, "/repository/merge", body.clone()).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(
        r["done"],
        json!(["steps", "stories", "sets", "link", "obsolete"])
    );
    let v = s.get("/suite").await;
    let (keep, gone) = (row(&v, "SHOP-101"), row(&v, "SHOP-102"));
    assert!(keep["stories"].to_string().contains("SHOP-2"), "{keep}");
    assert_eq!(keep["sets"], json!(["SHOP-300"]));
    assert_eq!((&gone["old"], &gone["sets"]), (&json!(true), &json!([])));
    let now = s.get("/repository/tests/SHOP-101").await;
    assert_eq!(now["steps"].as_array().unwrap().len(), n + 1);
    // the other test keeps its steps and results
    let old = s.get("/repository/tests/SHOP-102").await;
    assert!(!old["steps"].as_array().unwrap().is_empty());
    // with the steps as they were before, nothing is written over
    assert_eq!(s.send(false, "/repository/merge", body).await.0, 400);
    let one = json!({"keep": "SHOP-101", "drop": "SHOP-101"});
    assert_eq!(s.send(false, "/repository/merge", one).await.0, 400);
}

#[tokio::test]
async fn the_ai_changes_a_test_and_nothing_is_written() {
    let s = Served::new(Settings::demo()).await;
    let t = s.get("/repository/tests/SHOP-102").await;
    let ask = |text: &str, steps: &Value| {
        json!({"text": text, "title": t["fields"]["title"], "steps": steps,
               "stories": ["SHOP-2"], "changed": "", "others": ["Logout clears session"], "said": []})
    };
    let path = "/repository/tests/SHOP-102/ai";
    let said = "The button is now called Sign in. Use it.";
    let (code, r) = s.send(false, path, ask(said, &t["steps"])).await;
    assert_eq!(code, 200, "{r}");
    let steps = r["draft"]["steps"].as_array().unwrap();
    let last = steps.last().unwrap()["action"].as_str().unwrap();
    assert!(last.contains("Sign in"), "{r}");
    assert_eq!(r["changes"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["changes"][0]["op"], "changed");
    assert_eq!(r["from"], json!([0, 1]));
    assert_eq!(r["remember"][0]["kind"], "application");
    // there is no field for preconditions: none are offered
    assert!(r["draft"]["preconditions"].is_null());
    // a new step has no place it comes from
    let (_, r) = s
        .send(
            false,
            path,
            ask("Compare the test with its story", &t["steps"]),
        )
        .await;
    assert_eq!(r["from"], json!([0, 1, null]));
    // a test without steps gets its first ones
    let (_, r) = s
        .send(false, path, ask("Write the steps", &json!([])))
        .await;
    assert_eq!(r["draft"]["steps"].as_array().unwrap().len(), 2, "{r}");
    // Jira still has the test as it was
    let after = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(after["steps"], t["steps"]);

    // what is not a request
    assert_eq!(s.send(false, path, ask(" ", &t["steps"])).await.0, 400);
    let other = "/repository/tests/OTHER-1/ai";
    assert_eq!(s.send(false, other, ask(said, &t["steps"])).await.0, 400);
    let step = json!({"action": "Look", "data": "", "expected": "It is there"});
    let long: Vec<Value> = std::iter::repeat_n(step, 101).collect();
    let (code, why) = s.send(false, path, ask(said, &json!(long))).await;
    assert_eq!(code, 400, "{why}");
}

#[tokio::test]
async fn preconditions_are_changed_where_jira_has_a_field() {
    let jira = Arc::new(DemoJira::default());
    let field = ("customfield_9".to_string(), "Pre-Condition".to_string());
    *jira.precondition_field.lock().unwrap() = Some(field);
    let a = Analyzer {
        s: Settings::demo(),
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let t = a.repository_test("SHOP-102").await.unwrap();
    assert_eq!(t["fields"]["preconditions"], "");
    let mut now = t["fields"].clone();
    now["preconditions"] = json!("A registered user ");
    let edit = || serde_json::from_value(json!({"was": t["fields"], "now": now})).unwrap();
    let r = a.edit_test("SHOP", "SHOP-102", edit()).await.unwrap();
    assert_eq!(r["saved"], json!(["preconditions"]));
    let after = a.repository_test("SHOP-102").await.unwrap();
    assert_eq!(after["fields"]["preconditions"], "A registered user");
    assert_eq!(after["preconditions"], json!([]));
    // somebody else changed them meanwhile
    now["preconditions"] = json!("Another user");
    let edit = serde_json::from_value(json!({"was": t["fields"], "now": now})).unwrap();
    let why = a.edit_test("SHOP", "SHOP-102", edit).await.unwrap_err();
    assert!(why.to_string().contains("meanwhile"), "{why}");
}

#[tokio::test]
async fn one_message_changes_the_tests_it_concerns() {
    let s = Served::new(Settings::demo()).await;
    let ask = |text: &str, keys: &[&str]| {
        let tests = keys
            .iter()
            .map(|k| json!({"test": k, "stories": ["SHOP-2"]}));
        json!({"text": text, "tests": tests.collect::<Vec<_>>()})
    };
    let path = "/repository/ai";
    let said = "The button is now called Sign in. Use it.";
    let keys = ["SHOP-102", "SHOP-107", "SHOP-9999"];
    let (code, r) = s.send(false, path, ask(said, &keys)).await;
    assert_eq!(code, 200, "{r}");
    let changed = r["changed"].as_array().unwrap();
    let c = changed.iter().find(|c| c["test"] == "SHOP-102").unwrap();
    assert_eq!(c["changes"].as_array().unwrap().len(), 1, "{r}");
    // every test is answered for, also the one that does not exist
    let n = |k: &str| r[k].as_array().unwrap().len();
    assert_eq!(n("changed") + n("same") + n("failed"), 3, "{r}");
    assert_eq!(r["failed"][0]["test"], "SHOP-9999");
    assert_eq!(r["remember"][0]["kind"], "application");
    // Jira still has the test as it was, and what came back can be saved
    let now = s.get("/repository/tests/SHOP-102").await;
    assert_eq!(now["steps"], c["steps_were"]);
    assert_eq!(now["fields"], c["was"]);
    let mut fields = c["was"].clone();
    fields["title"] = c["draft"]["title"].clone();
    let edit = json!({"was": c["was"], "now": fields, "steps_were": c["steps_were"],
                      "steps": c["draft"]["steps"]});
    let (code, saved) = s.send(true, "/repository/tests/SHOP-102", edit).await;
    assert_eq!(code, 200, "{saved}");
    assert_eq!(saved["saved"], json!(["steps"]));

    // what is not a request
    assert_eq!(s.send(false, path, ask(" ", &["SHOP-102"])).await.0, 400);
    assert_eq!(s.send(false, path, ask(said, &[])).await.0, 400);
    assert_eq!(s.send(false, path, ask(said, &["OTHER-1"])).await.0, 400);
    assert_eq!(
        s.send(false, path, ask(said, &["SHOP-102"; 6])).await.0,
        400
    );
}

/// Answers about one test of three: one twice, and one that nobody asked about.
struct Forgetful;

#[async_trait::async_trait]
impl Ai for Forgetful {
    async fn complete(&self, _: &str, user: &str, _: Option<&Value>) -> anyhow::Result<String> {
        assert!(user.contains("THE STORIES"));
        let one = |k: &str, a: &str| {
            json!({"test": k, "title": "", "note": "Is the page right?",
                   "steps": [{"action": a, "data": "", "expected": "It opens"}]})
        };
        // it saw what to change in SHOP-104 and then left the test out
        let seen = json!([{"test": "SHOP-102", "change": "Open it"}, {"test": "SHOP-103"},
                          {"test": "SHOP-104", "change": "the name"}]);
        let l = [
            one("shop-102", "Open it"),
            one("SHOP-102", "Close it"),
            one("SHOP-1", "No"),
        ];
        Ok(json!({"checked": seen, "tests": l}).to_string())
    }
}

#[tokio::test]
async fn a_test_the_ai_forgot_is_not_called_unchanged() {
    let a = Analyzer {
        s: Settings::demo(),
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(Forgetful),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let l = ["SHOP-102", "SHOP-103", "SHOP-104"].map(|k| {
        let stories = vec!["SHOP-2".to_string()];
        jira_test_assistant::ai_edit::Among {
            test: k.into(),
            stories,
            changed: String::new(),
        }
    });
    let r = a.ai_edit_many("SHOP", "Open it", &l).await.unwrap();
    assert_eq!(r["changed"].as_array().unwrap().len(), 1, "{r}");
    let c = &r["changed"][0];
    assert_eq!(c["test"], "SHOP-102");
    assert_eq!(c["draft"]["steps"][0]["action"], "Open it");
    assert_eq!(c["draft"]["title"], c["was"]["title"]);
    assert_eq!(c["note"], "Is the page right?");
    assert_eq!(r["same"], json!(["SHOP-103"]));
    assert_eq!(r["failed"][0]["test"], "SHOP-104");
}
