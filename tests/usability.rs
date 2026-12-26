//! The 0.21 round: test executions from a regression set, last run results, the record of
//! changes made in Jira, bulk edits of drafts, test data in steps and Xray Cloud.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::routing::{get, post};
use axum::Json;
use serde_json::{json, Value};

use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::models::{TestRun, TestStep};
use jira_test_assistant::release::{LastRun, RecentRuns};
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

async fn get_json(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn analyse(c: &reqwest::Client, base: &str) {
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    for _ in 0..400 {
        let p = get_json(c, format!("{base}/api/projects/SHOP/progress")).await;
        if p["state"] != "running" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("analysis did not finish");
}

#[test]
fn last_run_is_the_newest_result() {
    let run = |t: &str, s: &str| TestRun {
        test: t.into(),
        status: s.into(),
    };
    // newest execution first; a TODO there does not hide the older FAIL
    let mut recent = RecentRuns {
        runs: vec![
            ("E-3".into(), vec![run("T-1", "TODO"), run("T-2", "PASS")]),
            ("E-2".into(), vec![run("T-1", "FAIL"), run("T-2", "FAIL")]),
        ],
        ..Default::default()
    };
    let l = recent.last();
    assert_eq!(
        l.get("T-1"),
        Some(&LastRun {
            status: "FAIL".into(),
            execution: "E-2".into(),
            ..Default::default()
        })
    );
    assert_eq!(l["T-2"].status, "PASS");
    // the older execution was run last
    for (e, day) in [("E-3", "2026-11-02"), ("E-2", "2026-11-09")] {
        let of = (e.to_string(), "T-2".to_string());
        recent.days.insert(of, day.into());
    }
    assert_eq!(recent.last()["T-2"].status, "FAIL");
    assert!(RecentRuns::default().last().is_empty());
}

#[tokio::test]
async fn regression_execution_and_jira_log() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let set = get_json(
        &c,
        format!("{base}/api/projects/SHOP/regression?version=2.4"),
    )
    .await;
    // SHOP-103 failed in the demo's 2.4 run: it must run, first
    assert_eq!(set["runs_read"], true);
    assert_eq!(set["failed_last_time"], 1);
    let first = &set["tests"][0];
    assert_eq!(
        (first["key"].as_str(), first["tier"].as_str()),
        (Some("SHOP-103"), Some("must"))
    );
    assert_eq!(first["last_run"]["status"], "FAIL");
    assert!(first["reasons"]
        .to_string()
        .contains("Failed in its last run (SHOP-401)"));

    // a test of another project is refused
    let r = c
        .post(format!("{base}/api/projects/SHOP/regression/execution"))
        .json(&json!({"version": "2.4", "tests": ["PORTAL-1"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/regression/execution"))
        .json(&json!({"version": "2.4", "tests": ["SHOP-103", "SHOP-102"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["how"], "xray");
    assert_eq!(r["tests"], 2);
    assert_eq!(r["fix_version"], "2.4");
    let exec = r["key"].as_str().unwrap().to_string();

    let log = get_json(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    let log = log.as_array().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0]["action"], "tests added");
    assert_eq!(log[0]["issue"], exec.as_str());
    assert_eq!(log[1]["action"], "created");
    assert!(log[1]["detail"]
        .as_str()
        .unwrap()
        .contains("Regression 2.4"));
    // other projects' changes are not in this project's list
    let other = get_json(&c, format!("{base}/api/jira-log?project=PORTAL")).await;
    assert!(other.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn tests_go_into_an_execution_with_assignee_and_date() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let post = |body: Value| {
        let r = c.post(format!("{base}/api/projects/SHOP/executions"));
        r.json(&body).send()
    };
    let r = post(
        json!({"tests": ["SHOP-102"], "summary": "New tests", "version": "2.4",
        "assignee": {"id": "u-ayse", "name": "Ayşe Demir"}, "due": "2020-01-10"}),
    );
    let r = r.await.unwrap();
    assert_eq!(r.status(), 200);
    let r: Value = r.json().await.unwrap();
    assert_eq!(r["assign_error"], Value::Null);
    let key = r["key"].as_str().unwrap().to_string();
    let e = get_json(&c, format!("{base}/api/projects/SHOP/executions/{key}")).await;
    assert_eq!(e["assignee"], "Ayşe Demir");
    assert_eq!(
        (&e["due_date"], &e["due_source"]),
        (&json!("2020-01-10"), &json!("mine"))
    );
    // it is past its date: that waits now
    let w = get_json(&c, format!("{base}/api/waiting?project=SHOP")).await;
    let late = w["SHOP"]["overdue"].as_array().unwrap();
    assert!(late.iter().any(|k| k == key.as_str()), "{w}");
    // another test joins the same execution
    let r: Value = post(json!({"tests": ["SHOP-103"], "into": key}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        (r["key"].as_str(), &r["added"]),
        (Some(key.as_str()), &json!(true))
    );
    let e = get_json(&c, format!("{base}/api/projects/SHOP/executions/{key}")).await;
    assert_eq!(e["tests"].as_array().unwrap().len(), 2, "{e}");
    // a date that is none, and no tests
    for bad in [
        json!({"tests": ["SHOP-102"], "due": "soon"}),
        json!({"tests": []}),
    ] {
        assert_eq!(post(bad).await.unwrap().status(), 400);
    }
}

#[tokio::test]
async fn bulk_edit_drafts_and_create_anyway() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    analyse(&c, &base).await;
    let drafts = get_json(&c, format!("{base}/api/projects/SHOP/drafts")).await;
    let ids: Vec<i64> = drafts.as_array().unwrap()[..2]
        .iter()
        .map(|d| d["id"].as_i64().unwrap())
        .collect();
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/drafts/bulk"))
        .json(&json!({"ids": ids, "priority": "Low", "add_labels": ["smoke", " "], "components": ["Accounts"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r, json!({"changed": 2, "skipped": 0}));
    let drafts = get_json(&c, format!("{base}/api/projects/SHOP/drafts")).await;
    for d in drafts
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| ids.contains(&d["id"].as_i64().unwrap()))
    {
        assert_eq!(d["test"]["priority"], "Low");
        assert_eq!(d["test"]["labels"], json!(["smoke"]));
        assert_eq!(d["test"]["components"], json!(["Accounts"]));
    }
    // removing a label, the rest stays
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/drafts/bulk"))
        .json(&json!({"ids": ids, "remove_labels": ["smoke"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["changed"], 2);

    // the report keeps the whole skipped suggestion, so it can be added anyway
    let rep = get_json(&c, format!("{base}/api/projects/SHOP/report")).await;
    if let Some(d) = rep["skipped_duplicates"].as_array().and_then(|a| a.first()) {
        let r: Value = c
            .post(format!("{base}/api/projects/SHOP/drafts"))
            .json(&d["test"])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r["created"], true);
    }
    // the report names linked tests
    let linked = rep["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| !q["linked_test_info"].as_array().unwrap().is_empty())
        .expect("a story with a linked test");
    assert!(!linked["linked_test_info"][0]["summary"]
        .as_str()
        .unwrap()
        .is_empty());
    // a draft needs a title and a story
    let r = c
        .post(format!("{base}/api/projects/SHOP/drafts"))
        .json(&json!({"title": " ", "covers": "SHOP-1", "steps": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[test]
fn test_data_round_trips_and_is_optional() {
    let s: TestStep = serde_json::from_value(json!({"action": "a", "expected": "b"})).unwrap();
    assert_eq!(s.data, "");
    // without data the stored form is unchanged (cached AI answers stay valid)
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"action": "a", "expected": "b"})
    );
    let s: TestStep =
        serde_json::from_value(json!({"action": "a", "expected": "b", "data": "x=1"})).unwrap();
    assert_eq!(s.data, "x=1");
}

/// A fake Jira Cloud with Xray Cloud's API on the same server.
async fn fake_cloud() -> (String, Arc<Mutex<Vec<Value>>>) {
    let calls: Arc<Mutex<Vec<Value>>> = Default::default();
    let c1 = calls.clone();
    let app = axum::Router::new()
        .route(
            "/rest/api/2/issue/{key}",
            get(|Path(key): Path<String>| async move {
                let n: String = key.chars().filter(char::is_ascii_digit).collect();
                Json(json!({"id": format!("100{n}"), "key": key}))
            }),
        )
        .route(
            "/rest/api/2/search/jql",
            get(|q: axum::extract::Query<BTreeMap<String, String>>| async move {
                let jql = q.get("jql").cloned().unwrap_or_default();
                let keys: Vec<Value> = jql
                    .trim_start_matches("key in (")
                    .trim_end_matches(')')
                    .split(',')
                    .map(|k| {
                        let n: String = k.chars().filter(char::is_ascii_digit).collect();
                        json!({"key": k.trim(), "id": format!("100{n}")})
                    })
                    .collect();
                Json(json!({"issues": keys, "isLast": true}))
            }),
        )
        .route(
            "/api/v2/authenticate",
            post(|Json(b): Json<Value>| async move {
                if b["client_id"] == "id" && b["client_secret"] == "secret" {
                    (axum::http::StatusCode::OK, Json(json!("tok")))
                } else {
                    (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"error": "bad key"})))
                }
            }),
        )
        .route(
            "/api/v2/graphql",
            post(move |headers: axum::http::HeaderMap, Json(b): Json<Value>| {
                let c = c1.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer tok");
                    c.lock().unwrap().push(b.clone());
                    let q = b["query"].as_str().unwrap_or_default();
                    Json(if q.contains("getTestExecution") {
                        json!({"data": {"getTestExecution": {"testRuns": {"total": 2, "results": [
                            {"status": {"name": "PASSED"}, "test": {"jira": {"key": "P-1"}}},
                            {"status": {"name": "FAILED"}, "test": {"jira": {"key": "P-2"}}},
                        ]}}}})
                    } else if q.contains("getTestSet") {
                        json!({"data": {"getTestSet": {"tests": {"total": 1, "results": [{"jira": {"key": "P-1"}}]}}}})
                    } else {
                        json!({"data": {"ok": true}})
                    })
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, calls)
}

fn cloud_settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url.into();
    s.jira_deployment = JiraDeployment::Cloud;
    s.jira_api_token = "t".into();
    s.jira_email = "me@example.com".into();
    s.xray_client_id = "id".into();
    s.xray_client_secret = "secret".into();
    s.xray_cloud_url = url.into();
    s
}

#[tokio::test]
async fn xray_cloud() {
    let (url, calls) = fake_cloud().await;
    let j = JiraClient::new(&cloud_settings(&url)).unwrap();

    let runs = j.execution_runs("P-9").await.unwrap().unwrap();
    assert_eq!(
        runs.iter()
            .map(|r| (r.test.as_str(), r.status.as_str()))
            .collect::<Vec<_>>(),
        [("P-1", "PASSED"), ("P-2", "FAILED")]
    );
    assert_eq!(
        j.test_set_tests("P-5").await.unwrap(),
        Some(vec!["P-1".to_string()])
    );

    let how = j
        .add_tests_to_execution("P-9", &["P-1".into(), "P-2".into()], "Tests")
        .await
        .unwrap();
    assert_eq!(how, "xray");
    let steps = [TestStep {
        action: "Open".into(),
        expected: "Shown".into(),
        data: "user=a".into(),
    }];
    assert_eq!(j.add_test_steps("P-3", &steps).await.unwrap(), Some("xray"));
    j.change_test_set("P-5", &["P-2".into()], &[])
        .await
        .unwrap();

    let c = calls.lock().unwrap().clone();
    let find = |name: &str| {
        c.iter()
            .find(|b| b["query"].as_str().unwrap().contains(name))
            .unwrap_or_else(|| panic!("{name} not called"))
            .clone()
    };
    // issues are named by their Jira id
    assert_eq!(find("getTestExecution")["variables"]["id"], "1009");
    assert_eq!(
        find("addTestsToTestExecution")["variables"],
        json!({"id": "1009", "tests": ["1001", "1002"]})
    );
    assert_eq!(
        find("addTestStep")["variables"],
        json!({"id": "1003", "step": {"action": "Open", "data": "user=a", "result": "Shown"}})
    );
    assert_eq!(
        find("addTestsToTestSet")["variables"],
        json!({"id": "1005", "tests": ["1002"]})
    );

    drop(c);
    // a wrong key is reported clearly
    let mut s = cloud_settings(&url);
    s.xray_client_secret = "wrong".into();
    let j = JiraClient::new(&s).unwrap();
    let e = j.execution_runs("P-9").await.unwrap_err().to_string();
    assert!(e.contains("refused the API key"), "{e}");
}

#[test]
fn reviewer_labels_join_the_configured_ones() {
    use jira_test_assistant::publisher::labels_for;
    assert_eq!(
        labels_for(
            &["ai-generated".into()],
            &["smoke".into(), "ai-generated".into(), "sprint 42".into()]
        ),
        ["ai-generated", "smoke", "sprint_42"]
    );
}
