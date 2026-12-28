//! The test repository: folders kept in the app, one test to look at and change, and tests that
//! are no longer used.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::coverage_map;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::DemoJira;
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
