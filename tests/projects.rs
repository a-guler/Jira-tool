//! "My projects": pinning, overview, history, changes since the last run, automatic analysis.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::changes_since;
use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, scheduler_pass, App};
use jira_test_assistant::store::Store;

fn report(cov: i64, rows: Value) -> Value {
    json!({
        "generated_at": "2026-01-01T00:00:00Z",
        "totals": {"coverage_pct": cov, "avg_coverage_score": cov, "requirements": 1, "tests": 1},
        "categories": {"no_tests": {"count": 1}},
        "changes": {"new": [1, 2], "worse": [], "better": [3], "removed": []},
        "requirements": rows,
    })
}

#[test]
fn history_keeps_every_summary_but_only_recent_full_reports() {
    let store = Store::open(":memory:").unwrap();
    for i in 0..25 {
        store.save_report("SHOP", &report(i, json!([]))).unwrap();
    }
    store.save_report("OTHER", &report(5, json!([]))).unwrap();
    let h = store.history("SHOP", 1000).unwrap();
    assert_eq!(h.len(), 25);
    assert_eq!(h[0]["totals"]["coverage_pct"], 0); // oldest first
    assert_eq!(h[24]["totals"]["coverage_pct"], 24);
    assert_eq!(
        h[24]["changes"],
        json!({"new": 2, "worse": 0, "better": 1, "removed": 0})
    );
    assert!(h[24]["created_at"].is_string());
    assert_eq!(
        store.history("SHOP", 2).unwrap()[1]["totals"]["coverage_pct"],
        24
    );
    assert_eq!(
        store.latest_report("SHOP").unwrap().unwrap()["totals"]["coverage_pct"],
        24
    );
    assert_eq!(store.history("OTHER", 10).unwrap().len(), 1);
    let last = store.last_analysed().unwrap();
    assert!(last.contains_key("SHOP") && last.contains_key("OTHER"));
}

#[test]
fn changes_since_the_previous_report() {
    let row = |k: &str, cat: &str, score: i64| json!({"key": k, "summary": k, "category": cat, "coverage_score": score});
    assert!(changes_since(None, &[]).is_null());
    let prev = report(
        50,
        json!([
            row("A-1", "good", 90),
            row("A-2", "no_tests", 0),
            row("A-3", "improvable", 60),
            row("A-4", "improvable", 60),
            row("A-5", "good", 80),
            row("A-6", "weak", 30),
        ]),
    );
    let now = [
        row("A-1", "weak", 30),        // worse group
        row("A-2", "good", 85),        // better group
        row("A-3", "improvable", 45),  // same group, -15
        row("A-4", "improvable", 64),  // same group, small change: not reported
        row("A-6", "not_analysed", 0), // failed this time: not reported
        row("A-7", "no_tests", 0),     // new
    ];
    let c = changes_since(Some(&prev), &now);
    let keys = |k: &str| {
        c[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x["key"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys("worse"), ["A-1", "A-3"]);
    assert_eq!(keys("better"), ["A-2"]);
    assert_eq!(keys("new"), ["A-7"]);
    assert_eq!(keys("removed"), ["A-5"]);
    assert_eq!(c["worse"][0]["from_category"], "good");
    assert_eq!(c["coverage_pct_before"], 50);
}

async fn serve(s: Settings) -> (Arc<App>, String) {
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let r = router(app.clone());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    (app, base)
}

#[tokio::test]
async fn pin_projects_and_see_them_in_the_overview() {
    let (_app, base) = serve(Settings::demo()).await;
    let c = jira_test_assistant::http::client();
    let put = |body: Value| {
        let c = c.clone();
        let url = format!("{base}/api/prefs");
        async move {
            c.put(url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    let get = |p: &str| {
        let c = c.clone();
        let url = format!("{base}{p}");
        async move {
            c.get(url)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    assert_eq!(get("/api/prefs").await["pinned"], json!([]));
    assert_eq!(get("/api/prefs").await["theme"], "system");
    assert_eq!(put(json!({"theme": "dark"})).await["theme"], "dark");
    let bad = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"theme": "pink"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let p = put(json!({"pin": {"key": "SHOP", "name": "Webshop", "pinned": true}})).await;
    assert_eq!(p["pinned"][0]["key"], "SHOP");
    put(json!({"pin": {"key": "SHOP", "name": "Webshop", "pinned": true}})).await; // no duplicate
    let p = put(json!({"last": "SHOP"})).await;
    assert_eq!(
        (p["pinned"].as_array().unwrap().len(), p["last"].as_str()),
        (1, Some("SHOP"))
    );

    let projects = get("/api/projects").await;
    let shop = projects
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["key"] == "SHOP")
        .unwrap()
        .clone();
    assert_eq!(shop["pinned"], true);
    assert!(shop["last_analysed"].is_null());

    let o = get("/api/overview").await;
    assert_eq!(o["projects"][0]["key"], "SHOP");
    assert!(o["projects"][0]["latest"].is_null());

    // analyse twice: the overview shows the latest and the one before, the history both
    for _ in 0..2 {
        let r = c
            .post(format!("{base}/api/projects/SHOP/analyze"))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    }
    let o = get("/api/overview").await;
    let s = &o["projects"][0];
    assert!(s["latest"]["totals"]["coverage_pct"].is_number(), "{o}");
    assert!(s["previous"]["totals"].is_object());
    assert_eq!(s["latest"]["changes"]["new"], 0);
    assert!(s["drafts"]["draft"].as_i64().unwrap() > 0);
    assert_eq!(
        get("/api/projects/SHOP/history")
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(get("/api/projects")
        .await
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["key"] == "SHOP" && x["last_analysed"].is_string()));

    let p = put(json!({"pin": {"key": "SHOP", "name": "", "pinned": false}})).await;
    assert_eq!(p["pinned"], json!([]));
    assert_eq!(get("/api/overview").await["projects"], json!([]));

    // the start page of a project asks for one, also when it is not pinned
    let o = get("/api/overview?project=SHOP").await;
    assert_eq!(o["projects"].as_array().unwrap().len(), 1);
    assert_eq!(o["projects"][0]["key"], "SHOP");
    assert!(o["projects"][0]["latest"]["totals"]["coverage_pct"].is_number());
    assert!(o["projects"][0]["attention"].is_object(), "{o}");
}

#[tokio::test]
async fn pinned_projects_are_analysed_when_due() {
    let mut s = Settings::demo();
    s.auto_analyze_hours = 24;
    let (app, base) = serve(s).await;
    let c = jira_test_assistant::http::client();
    // nothing pinned: nothing happens
    scheduler_pass(&app).await.unwrap();
    assert!(app_history(&c, &base).await.is_empty());

    c.put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "SHOP", "name": "Webshop", "pinned": true}}))
        .send()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), scheduler_pass(&app))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app_history(&c, &base).await.len(), 1);
    // analysed just now: not due again
    scheduler_pass(&app).await.unwrap();
    assert_eq!(app_history(&c, &base).await.len(), 1);
}

async fn app_history(c: &reqwest::Client, base: &str) -> Vec<Value> {
    c.get(format!("{base}/api/projects/SHOP/history"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn automatic_analysis_waits_for_its_window() {
    // a window that is closed right now: one that ended a minute ago and starts in an hour
    let now = jiff::ZonedDateTime::now();
    let mut s = Settings::demo();
    s.auto_analyze_hours = 24;
    s.auto_analyze_from = (&now + jiff::SignedDuration::from_hours(1))
        .strftime("%H:%M")
        .to_string();
    s.auto_analyze_to = (&now - jiff::SignedDuration::from_mins(1))
        .strftime("%H:%M")
        .to_string();
    let (app, base) = serve(s).await;
    let c = jira_test_assistant::http::client();
    c.put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "SHOP", "name": "Webshop", "pinned": true}}))
        .send()
        .await
        .unwrap();
    scheduler_pass(&app).await.unwrap();
    assert!(
        app_history(&c, &base).await.is_empty(),
        "outside the window: nothing runs"
    );
    let o: Value = c
        .get(format!("{base}/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(o["next_window"].is_string(), "{o}");

    // open the window (started a minute ago, ends in an hour): it runs
    let patch = json!({
        "auto_analyze_from": (&now - jiff::SignedDuration::from_mins(1)).strftime("%H:%M").to_string(),
        "auto_analyze_to": (&now + jiff::SignedDuration::from_hours(1)).strftime("%H:%M").to_string(),
    });
    let r = c
        .put(format!("{base}/api/settings"))
        .json(&patch)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    tokio::time::timeout(Duration::from_secs(30), scheduler_pass(&app))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app_history(&c, &base).await.len(), 1);

    // settings are checked
    for bad in [
        json!({"auto_analyze_from": "25:00"}),
        json!({"auto_analyze_from": "", "auto_analyze_to": "06:00"}),
    ] {
        let r = c
            .put(format!("{base}/api/settings"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{bad}");
    }
}
