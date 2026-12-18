//! Dates of test plans and executions: Jira's due date, a planned end date field, the lead's own
//! date (kept in the app), else the release date.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::jira::end_date_of;
use jira_test_assistant::lead::target_date;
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

fn item(v: &Value, key: &str) -> Value {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
        .cloned()
        .unwrap_or_else(|| panic!("{key} missing in {v}"))
}

async fn set_date(
    c: &reqwest::Client,
    base: &str,
    project: &str,
    issue: &str,
    date: &str,
) -> reqwest::Response {
    c.put(format!("{base}/api/projects/{project}/issues/{issue}/date"))
        .json(&json!({ "date": date }))
        .send()
        .await
        .unwrap()
}

#[test]
fn which_date_counts() {
    let r = Some(("2026-12-20", "2.4"));
    assert_eq!(
        target_date("2026-12-01", "2026-12-05", "2026-12-09", r)
            .unwrap()
            .1,
        "jira"
    );
    assert_eq!(
        target_date("", "2026-12-05T10:00:00.000+0000", "2026-12-09", r).unwrap(),
        ("2026-12-05".into(), "end", None)
    );
    assert_eq!(target_date("", "", "2026-12-09", r).unwrap().1, "mine");
    assert_eq!(
        target_date("", "", "", r).unwrap(),
        ("2026-12-20".into(), "release", Some("2.4".into()))
    );
    assert!(target_date("", "", "", None).is_none());

    let f = json!({"customfield_1": null, "customfield_2": "2026-12-24T17:00:00.000+0000", "customfield_3": "nonsense"});
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        end_date_of(&f, &ids(&["customfield_1", "customfield_2"])),
        "2026-12-24"
    );
    assert_eq!(end_date_of(&f, &ids(&["customfield_3"])), "");
}

#[tokio::test]
async fn dates_from_jira_releases_and_your_own() {
    let base = serve().await;
    let c = reqwest::Client::new();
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
    let v: Value = c
        .get(format!("{base}/api/lead/plans"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(item(&v, "SHOP-401")["due_source"], "jira");
    assert_eq!(item(&v, "SHOP-401")["overdue"], true);
    assert_eq!(item(&v, "SHOP-402")["due_source"], "end");
    let s400 = item(&v, "SHOP-400");
    assert_eq!(s400["due_source"], "release");
    assert_eq!(s400["due_release"], "2.4");
    assert_eq!(s400["days_to_due"], 3);

    // your own date: kept in the app, the list read before is updated without reading Jira again
    let r = set_date(&c, &base, "SHOP", "SHOP-400", "2020-01-01").await;
    assert_eq!(r.status(), 200);
    let v: Value = c
        .get(format!("{base}/api/lead/plans"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s400 = item(&v, "SHOP-400");
    assert_eq!(s400["due_source"], "mine");
    assert_eq!(s400["my_date"], "2020-01-01");
    assert_eq!(s400["overdue"], true);
    let wl = v["workload"].as_array().unwrap();
    let ayse = wl.iter().find(|w| w["assignee"] == "Ayşe Demir").unwrap();
    assert!(ayse["overdue"].as_u64().unwrap() >= 1, "{ayse}");
    // also in the project's execution tab and after reading Jira again
    let fresh: Value = c
        .get(format!("{base}/api/lead/plans?fresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(item(&fresh, "SHOP-400")["due_source"], "mine");
    let e: Value = c
        .get(format!("{base}/api/projects/SHOP/executions/SHOP-402"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(e["due_source"], "end");

    // a Jira date wins: your date only fills a gap
    assert_eq!(
        set_date(&c, &base, "SHOP", "SHOP-401", "2030-01-01")
            .await
            .status(),
        200
    );
    let v: Value = c
        .get(format!("{base}/api/lead/plans"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(item(&v, "SHOP-401")["due_source"], "jira");

    // cleared: back to the release date
    assert_eq!(
        set_date(&c, &base, "SHOP", "SHOP-400", "").await.status(),
        200
    );
    let v: Value = c
        .get(format!("{base}/api/lead/plans"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(item(&v, "SHOP-400")["due_source"], "release");
    assert!(item(&v, "SHOP-400")["my_date"].is_null());

    // refused: not a date, another project's issue
    assert_eq!(
        set_date(&c, &base, "SHOP", "SHOP-400", "31.12.2026")
            .await
            .status(),
        400
    );
    assert_eq!(
        set_date(&c, &base, "SHOP", "SHOP-400", "2026-02-30")
            .await
            .status(),
        400
    );
    assert!(set_date(&c, &base, "SHOP", "PORTAL-200", "2026-12-30")
        .await
        .status()
        .is_client_error());
}
