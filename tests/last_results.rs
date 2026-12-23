//! What the figures of a release and of a project rest on: the last run of each test, wherever it
//! was run, what the team's own results mean, and all tests of the release's test plan.
use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::Query;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::dates::{day, Day};
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::jira::JiraClient;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// SHOP 1.0 has the test plan P-1 with the tests T-1 to T-5. E-1 is the first run, with the
/// version; E-2 the retest, known by the plan only; E-3 of the plan is for another version. T-6 is
/// a test of the project QA, run there long ago. This Xray also knows "PASSED WITH REMARKS".
async fn answer(uri: Uri, Query(q): Query<HashMap<String, String>>) -> Response {
    let q = |k: &str| q.get(k).map(String::as_str).unwrap_or_default();
    let path = uri.path().strip_prefix("/rest/").unwrap_or_default();
    let xray = path.strip_prefix("raven/1.0/");
    let run = |t: &str, status: &str| json!({"key": t, "status": status});
    let on = |t: &str, day: &str| json!({"testKey": t, "finishedOnIso": format!("2026-{day}T10:00:00Z")});
    let first = q("page") != "2";
    let answer = match xray.unwrap_or(path) {
        "api/2/field" => json!([]),
        "api/2/project/SHOP" => json!({"issueTypes": [{"name": "Story"}, {"name": "Test"},
            {"name": "Test Plan"}, {"name": "Test Execution"}, {"name": "Yazılım Hatası"}]}),
        "api/2/project/SHOP/versions" => {
            json!([{"id": "1", "name": "1.0", "releaseDate": "2026-12-20"}])
        }
        "api/2/search" => {
            let jql = q("jql");
            let keys = jql.strip_prefix("key in (").and_then(|r| r.split_once(')'));
            let found: Vec<Value> = match keys {
                Some((keys, _)) => {
                    let of = |i: &Value| keys.split(", ").any(|k| i["key"] == k);
                    issues().into_iter().filter(of).collect()
                }
                None if jql.contains("fixVersion") => {
                    let of = |i: &Value| i["fields"]["fixVersions"][0]["name"] == "1.0";
                    issues().into_iter().filter(of).collect()
                }
                None => vec![],
            };
            json!({"startAt": 0, "total": found.len(), "issues": found})
        }
        "api/settings/teststatuses" => json!([
            {"id": 0, "name": "PASS", "final": true, "requirementStatusName": "OK"},
            {"id": 1000, "name": "Passed with remarks", "final": true, "requirementStatusName": "OK"},
            {"id": 1001, "name": "Blocked", "final": true, "requirementStatusName": "NOTRUN"}]),
        "api/testplan/P-1/test" if first => ["T-1", "T-2", "T-3", "T-4", "T-5"]
            .iter()
            .map(|t| run(t, "TODO"))
            .collect(),
        "api/testplan/P-1/testexecution" if first => {
            json!([{"key": "E-1"}, {"key": "E-2"}, {"key": "E-3"}])
        }
        "api/testexec/E-1/test" if first => json!([
            run("T-1", "FAIL"),
            run("T-2", "PASSED WITH REMARKS"),
            run("T-3", "FAIL"),
            run("T-4", "BLOCKED")
        ]),
        "api/testexec/E-2/test" if first => json!([run("T-1", "PASS"), run("T-3", "TODO")]),
        "api/testexec/E-3/test" if first => json!([run("T-5", "PASS")]),
        "testruns" if first => match q("testExecKey") {
            "E-1" => json!([on("T-1", "12-01"), on("T-2", "12-01"), on("T-3", "12-01")]),
            "E-2" => json!([on("T-1", "12-05")]),
            _ => json!([]),
        },
        "api/test" => q("keys")
            .split(';')
            .filter_map(|t| match t {
                // the last run of T-6 was in QA; T-5 has never been run
                "T-6" => Some(run(t, "FAIL")),
                "T-7" => Some(run(t, "PASS")),
                "T-5" => Some(run(t, "TODO")),
                _ => None,
            })
            .collect(),
        "api/test/T-6/testruns" => json!([
            {"id": 1, "status": "PASS", "testExecKey": "QA-1", "finishedOn": "2026-01-10T10:00:00Z"},
            {"id": 2, "status": "FAIL", "testExecKey": "QA-2", "finishedOn": "2026-02-10T10:00:00Z"}]),
        _ if xray.is_some() && !first => json!([]),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(answer).into_response()
}

fn issues() -> Vec<Value> {
    let issue = |key: &str, kind: &str, day: &str, version: &str, tests: &[&str]| {
        let link = |t: &&str| {
            json!({"type": {"name": "Tests", "inward": "tested by", "outward": "tests"},
                "inwardIssue": {"key": t, "fields": {"issuetype": {"name": "Test"}}}})
        };
        let versions = [version].into_iter().filter(|v| !v.is_empty());
        json!({"id": key, "key": key, "fields": {
            "summary": format!("{kind} {key}"), "issuetype": {"name": kind},
            "status": {"name": "Open", "statusCategory": {"key": "new"}},
            "created": format!("2026-{day}T08:00:00.000+0000"),
            "fixVersions": versions.map(|v| json!({"name": v})).collect::<Vec<_>>(),
            "issuelinks": tests.iter().map(link).collect::<Vec<_>>()}})
    };
    vec![
        issue("S-1", "Story", "11-01", "1.0", &["T-1"]),
        issue("S-2", "Story", "11-01", "1.0", &[]),
        issue("P-1", "Test Plan", "11-01", "1.0", &[]),
        issue("E-1", "Test Execution", "11-20", "1.0", &[]),
        issue("E-2", "Test Execution", "12-04", "", &[]),
        issue("E-3", "Test Execution", "12-06", "2.0", &[]),
        issue("B-1", "Yazılım Hatası", "12-01", "1.0", &[]),
    ]
}

async fn analyzer() -> Analyzer {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = format!("http://{}", l.local_addr().unwrap());
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    let app = Router::new().fallback(answer);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    Analyzer {
        jira: Arc::new(JiraClient::new(&s).unwrap()),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
        s,
    }
}

fn today() -> Day {
    day("2026-12-10").unwrap()
}

/// The keys `field` of these rows.
fn keys<'a>(rows: &'a Value, field: &str) -> Vec<&'a str> {
    let rows = rows.as_array().unwrap().iter();
    rows.map(|r| r[field].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_release_counts_each_test_once_with_its_last_result() {
    let a = analyzer().await;
    let r = a.signoff_report("SHOP", "1.0", today()).await.unwrap();
    let r = r.unwrap();
    // T-1 passed its retest in E-2, which only the plan knows; T-3 waits there, so its failure
    // stands. T-2 passed by what the team's own result means.
    assert_eq!(keys(&r["failing"], "test"), ["T-3"], "{r:#}");
    // blocked: Xray counts it as not run. T-5 is in the plan, but in no execution of 1.0
    assert_eq!(keys(&r["not_run"], "test"), ["T-4", "T-5"]);
    assert_eq!(r["not_run"][1]["execution"], "");
    assert_eq!(keys(&r["executions"], "key"), ["E-2", "E-1"]);
    // a bug by its type's name, also in another language
    assert_eq!(keys(&r["bugs"], "key"), ["B-1"]);
    assert_eq!(keys(&r["stories"]["without_tests"], "key"), ["S-2"]);

    // the page of releases says the same
    let l = a.upcoming_releases("SHOP", 60, today()).await.unwrap();
    let runs = &l[0]["runs"];
    let n = |k: &str| runs[k].as_u64().unwrap();
    assert_eq!((n("pass"), n("fail"), n("todo"), n("total")), (2, 1, 2, 5));
    let why = l[0]["reasons"].to_string();
    assert!(why.contains("1 of 5 tests failed"), "{why}");
}

#[tokio::test]
async fn a_test_run_in_another_project_has_a_result() {
    let a = analyzer().await;
    let wanted = ["T-5", "T-6", "T-7"].map(String::from);
    let (last, note) = a.last_results("SHOP", &wanted).await;
    assert_eq!(note, None);
    assert_eq!(last["T-6"].status, "FAIL", "its last run, not the first");
    assert_eq!(last["T-6"].execution, "QA-2");
    // passed: Xray's word is enough, its runs are not read
    assert_eq!(last["T-7"].status, "PASS");
    assert_eq!(last["T-7"].execution, "");
    assert!(!last.contains_key("T-5"), "never run");
}
