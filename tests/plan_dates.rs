//! Dates of test plans and executions: Jira's due date, a planned end date field, the lead's own
//! date (kept in the app), else the release date.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::jira::end_date_of;
use jira_test_assistant::lead::{days_after_release, release_of, retarget, target_date};
use jira_test_assistant::models::{Issue, Version};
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
    let c = jira_test_assistant::http::client();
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

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

#[test]
fn testing_that_ends_after_the_release() {
    let after = |end, source| days_after_release(end, source, "2026-12-20");
    assert_eq!(after("2026-12-22T17:00:00.000+0300", "end"), Some(2));
    assert_eq!(after("2026-12-20", "jira"), None, "on the day itself");
    assert_eq!(after("2026-12-22", "release"), None);
    assert_eq!(days_after_release("2026-12-22", "mine", ""), None);

    let version = |name: &str, date: &str, released| Version {
        name: name.into(),
        released,
        release_date: date.into(),
        ..Default::default()
    };
    let all = [
        version("2.3", "2026-09-30", true),
        version("2.4", "2026-12-20", false),
        version("3.0", "2027-02-01", false),
        version("4.0", "", false),
    ];
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut i = Issue {
        fix_versions: names(&["3.0", "2.3", "2.4", "4.0"]),
        ..Default::default()
    };
    // the next release it is for; one that is out does not count for a warning
    assert_eq!(release_of(&i, &all, false), Some(("2026-09-30", "2.3")));
    assert_eq!(release_of(&i, &all, true), Some(("2026-12-20", "2.4")));
    i.fix_versions = names(&["2.3"]);
    assert_eq!(release_of(&i, &all, true), None);
    // recorded in Affects Version/s
    i.fix_versions = vec![];
    i.affects_versions = names(&["2.4"]);
    assert_eq!(release_of(&i, &all, true), Some(("2026-12-20", "2.4")));

    // your own date, set and removed again
    let today = jira_test_assistant::dates::day("2026-12-10").unwrap();
    let mut item = json!({"release_date": "2026-12-20", "release_name": "2.4", "done": false,
                          "next_release_date": "2026-12-20", "next_release_name": "2.4"});
    retarget(&mut item, Some("2026-12-23"), today);
    assert_eq!(item["days_after_release"], 3);
    retarget(&mut item, None, today);
    assert!(item["days_after_release"].is_null());
    item["done"] = json!(true);
    retarget(&mut item, Some("2026-12-23"), today);
    assert!(item["days_after_release"].is_null());
}

#[tokio::test]
async fn the_warning_is_shown_where_dates_are() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let pin = json!({"pin": {"key": "SHOP", "name": "", "pinned": true}});
    let r = c.put(format!("{base}/api/prefs")).json(&pin).send().await;
    assert_eq!(r.unwrap().status(), 200);
    // SHOP-402 ends in 4 days, release 2.4 is in 3
    let plans = get(&c, format!("{base}/api/lead/plans")).await;
    let i = item(&plans, "SHOP-402");
    assert_eq!(i["days_after_release"], 1, "{i}");
    assert_eq!(i["next_release_name"], "2.4");
    assert!(item(&plans, "SHOP-400")["days_after_release"].is_null());
    let one = get(&c, format!("{base}/api/projects/SHOP/executions/SHOP-402")).await;
    assert_eq!(one["days_after_release"], 1);
    let rel = get(&c, format!("{base}/api/lead/releases")).await;
    let r24 = rel["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["version"] == "2.4")
        .unwrap();
    let why = r24["reasons"].to_string();
    assert!(
        why.contains("1 test execution ends after the release date: SHOP-402"),
        "{why}"
    );
    let md = c.get(format!("{base}/api/lead/report")).send().await;
    let md = md.unwrap().text().await.unwrap();
    assert!(
        md.contains("SHOP-402 2.4 smoke test on staging: ends 1 day after the release 2.4"),
        "{md}"
    );
}
