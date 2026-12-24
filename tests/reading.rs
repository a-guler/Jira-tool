//! How statuses and versions are read (`crate::reading`): a choice is tried first, kept once it is
//! saved, and followed by all pages.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

struct Client(reqwest::Client, String);

impl Client {
    async fn start(follow: &[(&str, &str)]) -> Client {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(Settings::demo(), store, None).unwrap());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let served = router(app);
        tokio::spawn(async move { axum::serve(l, served).await.unwrap() });
        let c = Client(jira_test_assistant::http::client(), base);
        for (key, name) in follow {
            let pin = json!({"pin": {"key": key, "name": name, "pinned": true}});
            c.send("PUT", "/api/prefs", pin).await;
        }
        c
    }
    async fn get(&self, path: &str) -> Value {
        self.send("GET", path, Value::Null).await
    }
    async fn try_send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let m = method.parse().unwrap();
        let r = self.0.request(m, format!("{}{path}", self.1)).json(&body);
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.try_send(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {v}");
        v
    }
    /// Read (and compare) the Portfolio.
    async fn run(&self, body: Value) {
        self.send("POST", "/api/portfolio/run", body).await;
        for _ in 0..400 {
            let p = self.get("/api/portfolio/progress").await;
            if p["state"] != "running" {
                assert_eq!(p["state"], "done", "{p}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the job did not finish");
    }
    async fn open_ncrs(&self) -> Value {
        let v = self.get("/api/projects/SHOP/tracking").await;
        v["ncrs"]["open"].clone()
    }
}

fn with<'a>(all: &'a Value, field: &str, value: &str) -> &'a Value {
    let mut of = all.as_array().unwrap().iter();
    of.find(|x| x[field] == value)
        .unwrap_or_else(|| panic!("no {value} in {all}"))
}

#[tokio::test]
async fn closed_ncrs_and_cancelled_issues_by_the_statuses_that_were_chosen() {
    // without the Portfolio: the open project is read when it is asked for
    let c = Client::start(&[]).await;
    let page = "/api/reading?projects=shop";
    let v = c.get(page).await;
    assert_eq!(
        (&v["missing"], &v["projects"]),
        (&json!(["SHOP"]), &json!({}))
    );
    c.send("POST", "/api/reading/projects/SHOP", json!({}))
        .await;
    let v = c.get(page).await;
    assert_eq!(v["missing"], json!([]));
    let rows = &v["projects"]["SHOP"]["rows"];
    let going = |r: &&Value| r["kind"] == "ncr" && r["status"] == "In Progress";
    let going = rows.as_array().unwrap().iter().find(going).unwrap();
    assert_eq!(
        (&going["issues"], &going["done"]),
        (&json!(1), &json!(false))
    );
    assert_eq!(v["usual"]["closed"], json!(["Closed"]), "{v}");
    assert_eq!(v["now"]["SHOP"]["open_ncrs"], 2);
    assert_eq!(c.open_ncrs().await, 2);

    // tried first: nothing is kept
    let rules = json!({"closed": {"by": "status", "statuses": ["Closed", "In Progress"]}});
    let try_it = "/api/reading/preview?projects=SHOP";
    let now = c.send("POST", try_it, rules.clone()).await;
    assert_eq!(now["SHOP"]["open_ncrs"], 1);
    assert_eq!(c.open_ncrs().await, 2);

    let v = c.send("PUT", "/api/reading", rules).await;
    assert_eq!(v["read_again"], true);
    assert_eq!(c.open_ncrs().await, 1);
    // a status that Jira counts as done can be left out, too
    let strict = json!({"closed": {"by": "status", "statuses": ["Verified"]}});
    let all = c.send("POST", try_it, strict.clone()).await;
    c.send("PUT", "/api/reading", strict).await;
    assert_eq!(c.open_ncrs().await, all["SHOP"]["open_ncrs"]);
    assert!(c.open_ncrs().await.as_u64() > Some(2));
    // the figures are still those of Jira, read by the rules
    c.send("POST", "/api/reading/projects/SHOP", json!({}))
        .await;
    let v = c.get(page).await;
    assert_eq!(&v["projects"]["SHOP"]["rows"], rows);
    assert_eq!(v["now"], all);

    // the other settings are kept, and saving them keeps the rules
    let mut s = c.get("/api/settings").await;
    assert_eq!(s["reading"]["closed"]["statuses"], json!(["Verified"]));
    s = json!({"use_ncrs": !s["use_ncrs"].as_bool().unwrap()});
    c.send("PUT", "/api/settings", s).await;
    let s = c.get("/api/settings").await;
    assert_eq!(s["reading"]["closed"]["statuses"], json!(["Verified"]));

    // a choice of nothing is refused
    let none = json!({"closed": {"by": "status", "statuses": []}});
    let (status, _) = c.try_send("PUT", "/api/reading", none).await;
    assert_eq!(status, 400);
    c.send("PUT", "/api/reading", json!({})).await;
    assert_eq!(c.open_ncrs().await, 2);
}

#[tokio::test]
async fn releases_and_the_order_of_versions_as_they_were_chosen() {
    let c = Client::start(&[
        ("SHOP", "Demo Web Shop"),
        ("PAY", "Demo Payment Service"),
        ("KIOSK", "Demo Store Kiosk"),
    ])
    .await;
    let map = json!({
        "items": [
            {"id": "SHOP", "project": "SHOP", "name": "Demo Web Shop", "kind": "product"},
            {"id": "PAY", "project": "PAY", "name": "Demo Payment Service", "kind": "product"},
            {"id": "KIOSK", "project": "KIOSK", "name": "Demo Store Kiosk", "kind": "project"}],
        "relations": [{"from": "KIOSK", "to": "SHOP", "kind": "uses", "version": "2.3"}]});
    c.send("PUT", "/api/portfolio", map).await;
    c.run(json!({})).await;
    c.run(json!({"compare": true})).await;
    // the reading for the Portfolio counts the statuses and versions as well
    let v = c.get("/api/reading").await;
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["names"]["SHOP"], "Demo Web Shop");
    let now = &v["now"]["SHOP"];
    assert_eq!(now["order"], json!(["2.3", "2.4"]));
    assert_eq!((&now["ahead"], &now["overdue"]), (&json!(1), &json!(0)));
    let hints = c.get("/api/portfolio").await["reading"].clone();
    assert_eq!(hints, json!({"finished": [], "forgotten": []}));

    // every story counts as finished: what came with 2.4 is only in a later version than 2.3
    let every = json!({"all": {"by": "version", "versions": []}, "items": {}});
    let (status, _) = c.try_send("PUT", "/api/portfolio/available", every).await;
    assert_eq!(status, 400);
    let by = json!({"all": {"by": "jira"}, "items": {"SHOP": {"by": "version", "versions": ["2.3", "2.4"]}}});
    c.send("PUT", "/api/portfolio/available", by).await;
    let later = c.get("/api/reading").await["now"]["SHOP"]["later"].clone();
    assert!(later.as_u64() > Some(0), "{later}");
    let own = json!({"order": {"own": {"SHOP": ["2.4", "2.3"]}}, "released": {"single": {"SHOP": {"2.4": true}}}});
    let tried = c.send("POST", "/api/reading/preview", own.clone()).await;
    assert_eq!(tried["SHOP"]["later"], 0);
    assert_eq!(tried["SHOP"]["order"], json!(["2.4", "2.3"]));
    assert_eq!(tried["SHOP"]["ahead"], 0);

    let releases = |v: Value| -> Vec<String> {
        let of = v["releases"].as_array().unwrap().iter();
        of.filter(|r| r["project"] == "SHOP")
            .map(|r| r["version"].as_str().unwrap().to_string())
            .collect()
    };
    let path = "/api/lead/releases";
    assert_eq!(releases(c.get(path).await), ["2.4"]);
    let v = c.send("PUT", "/api/reading", own).await;
    // versions are read by the rules at once
    assert_eq!(v["read_again"], false);
    assert!(releases(c.get(path).await).is_empty());
    let shop = c.get("/api/portfolio").await;
    assert_eq!(with(&shop["items"], "id", "SHOP")["usage"]["later"], 0);
    let versions = c.get("/api/projects/SHOP/versions").await;
    assert_eq!(with(&versions, "name", "2.4")["released"], true);
}
