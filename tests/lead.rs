//! Test lead view: portfolio, releases, test plans and the status report over the demo projects.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve() -> String {
    let app = Arc::new(
        App::new(
            Settings::demo(),
            Arc::new(Store::open(":memory:").unwrap()),
            None,
        )
        .unwrap(),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn analyse(c: &reqwest::Client, base: &str, key: &str) {
    c.post(format!("{base}/api/projects/{key}/analyze"))
        .send()
        .await
        .unwrap();
    for _ in 0..200 {
        let p = get(c, format!("{base}/api/projects/{key}/progress")).await;
        if p["state"] != "running" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("analysis of {key} did not finish");
}

#[tokio::test]
async fn lead_view() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();

    // the mode is remembered; a wrong one is refused
    let r = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"mode": "manager"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let p: Value = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"mode": "lead"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["mode"], "lead");

    // nothing pinned: an empty portfolio
    let v = get(&c, format!("{base}/api/lead/portfolio")).await;
    assert_eq!(v["projects"].as_array().unwrap().len(), 0);

    for (key, name) in [
        ("SHOP", "Demo Web Shop"),
        ("PORTAL", "Demo Customer Portal"),
    ] {
        c.put(format!("{base}/api/prefs"))
            .json(&json!({"pin": {"key": key, "name": name, "pinned": true}}))
            .send()
            .await
            .unwrap();
    }
    analyse(&c, &base, "SHOP").await;

    let v = get(&c, format!("{base}/api/lead/portfolio")).await;
    let projects = v["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    let shop = &projects[0];
    assert_eq!(shop["key"], "SHOP");
    // three of the shop's five stories have a test; its bug without one is no story
    assert_eq!(shop["health"]["level"], "watch", "{shop}");
    let why = shop["health"]["reasons"][0].as_str().unwrap();
    assert_eq!(why, "60% of stories have a test (2 without)");
    assert!(shop["drafts_pending"].as_i64().unwrap() > 0);
    assert_eq!(shop["trend"].as_array().unwrap().len(), 1);
    // the portal was never analysed
    assert_eq!(projects[1]["health"]["level"], "unknown");

    // releases due soon in both projects, nearest first
    let v = get(&c, format!("{base}/api/lead/releases")).await;
    let rels = v["releases"].as_array().unwrap();
    assert_eq!(rels.len(), 2, "{v}");
    assert_eq!(rels[0]["project"], "SHOP");
    assert_eq!(rels[0]["version"], "2.4");
    assert_eq!(rels[0]["days_left"], 3);
    // stories SHOP-2..4; plans and executions are not counted as stories
    assert_eq!(rels[0]["stories"], 3, "{}", rels[0]);
    assert_eq!(rels[0]["with_tests"], 1);
    assert_eq!(rels[0]["executions"].as_array().unwrap().len(), 2);
    assert_eq!(rels[0]["plans"].as_array().unwrap().len(), 1);
    assert_eq!(rels[0]["level"], "risk");
    // its tests, each once: 3 of 5 run, 1 failed; one is in the test plan only
    assert_eq!(rels[0]["runs"]["total"], 5, "{}", rels[0]);
    assert_eq!(rels[0]["runs"]["fail"], 1);
    assert!(rels[0]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "1 of 5 tests failed"));
    let portal = &rels[1];
    assert_eq!(portal["version"], "1.0");
    assert_eq!(portal["open_bugs"].as_array().unwrap().len(), 1);
    assert_eq!(portal["analysed"], false);

    // test plans and executions with run counts and workload
    let v = get(&c, format!("{base}/api/lead/plans")).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{v}");
    let exec = items.iter().find(|i| i["key"] == "SHOP-401").unwrap();
    assert_eq!(exec["kind"], "execution");
    assert_eq!(exec["overdue"], true);
    assert_eq!(exec["runs"]["pass"], 2);
    assert_eq!(exec["runs"]["fail"], 1);
    // newest created first
    let keys: Vec<&str> = items.iter().map(|i| i["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["SHOP-402", "PORTAL-200", "SHOP-401", "SHOP-400"]);
    assert_eq!(items[0]["created"], "2026-12-07T09:00:00.000+0000");
    let wl = v["workload"].as_array().unwrap();
    let ayse = wl.iter().find(|w| w["assignee"] == "Ayşe Demir").unwrap();
    assert_eq!(ayse["open"], 2);
    assert!(wl.iter().any(|w| w["assignee"] == "Demo Tester"));

    // the status report, as Markdown and Excel
    let md = c
        .get(format!("{base}/api/lead/report"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(md.starts_with("# Test status"), "{md}");
    assert!(md.contains("| Demo Web Shop | 🟠 Watch"));
    assert!(md.contains("Demo Web Shop 2.4 release on"));
    assert!(md.contains("SHOP-401"));
    assert!(md.contains("| Ayşe Demir | 2 |"), "{md}");
    assert!(md.contains("## Needs attention"));
    assert!(md.contains("| Demo Web Shop 2.4 |"));
    let brief = c.get(format!("{base}/api/lead/report?brief=1")).send();
    let brief = brief.await.unwrap().text().await.unwrap();
    assert!(brief.contains("| Demo Web Shop | 🟠 Watch"));
    assert!(!brief.contains("## Test plans and executions"), "{brief}");
    assert!(brief.len() < md.len());
    let x = c
        .get(format!("{base}/api/lead/report?format=xlsx"))
        .send()
        .await
        .unwrap();
    assert_eq!(x.status(), 200);
    assert!(x.bytes().await.unwrap().starts_with(b"PK"));
    let r = c
        .get(format!("{base}/api/lead/report?format=rtf"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn interface_language() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    // not chosen yet: the page follows the browser
    let p = get(&c, format!("{base}/api/prefs")).await;
    assert_eq!(p["lang"], "");
    let r = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"lang": "de"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let p: Value = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"lang": "tr"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["lang"], "tr");
    // other preferences are kept
    assert_eq!(p["theme"], "system");

    // the page loads the Turkish dictionary
    let page = c.get(&base).send().await.unwrap().text().await.unwrap();
    assert!(page.contains(r#"<script src="/i18n/tr.js"></script>"#));
    let r = c.get(format!("{base}/i18n/tr.js")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));
    let js = r.text().await.unwrap();
    assert!(js.contains("window.I18N_TR"));
    assert!(js.contains(r#""Analyze project": "Projeyi analiz et""#));
}
