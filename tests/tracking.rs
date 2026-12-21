//! Execution & NCR tracking of the engineer view over the demo project.
use std::sync::Arc;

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
    let r = c.get(url).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    r.json().await.unwrap()
}

#[tokio::test]
async fn execution_and_ncr_tracking() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let t = get(&c, format!("{base}/api/projects/SHOP/tracking")).await;
    assert_eq!(t["days"], 30);

    // executions of release 2.4: SHOP-401 ran 2 passed, 1 failed, 1 to do; SHOP-402 not yet
    let x = &t["execution"];
    assert_eq!(x["executions"], 2);
    assert_eq!(x["plans"], 1);
    assert_eq!(x["overdue"], 1);
    assert_eq!(x["runs"]["pass"], 2);
    assert_eq!(x["runs"]["fail"], 1);
    assert_eq!(x["runs"]["total"], 6);
    assert_eq!(x["pass_rate"], 67);
    assert_eq!(x["executed_pct"], 50);
    assert_eq!(x["failing"][0]["test"], "SHOP-103");
    assert_eq!(x["failing"][0]["summary"], "Logout clears session");
    assert_eq!(x["failing"][0]["executions"], json!(["SHOP-401"]));

    // NCRs: SHOP-7 opened 19 days ago, SHOP-10 closed 12 days ago; SHOP-9 and SHOP-7 open
    let n = &t["ncrs"];
    assert_eq!(n["total"], 5);
    assert_eq!(n["open"], 2);
    assert_eq!(n["resolved"], 3);
    assert_eq!(n["opened"], 1);
    assert_eq!(n["closed"], 1);
    assert_eq!(n["avg_days_to_close"], 28);
    assert_eq!(n["oldest_open"][0]["key"], "SHOP-9");
    assert_eq!(n["open_by_severity"]["Critical"], 1);
    assert_eq!(n["verification"]["verified"], 0);
    assert!(n["verification"]["counts"].is_null());
    assert_eq!(n["verification"]["not_checked"], 3);

    // a manual mark counts as verified at once, and in the period
    c.post(format!("{base}/api/projects/SHOP/verify/SHOP-10/mark"))
        .json(&json!({"note": "SHOP-106 passed"}))
        .send()
        .await
        .unwrap();
    let t = get(&c, format!("{base}/api/projects/SHOP/tracking?days=90")).await;
    let v = &t["ncrs"]["verification"];
    assert_eq!(v["verified"], 1);
    assert_eq!(v["verified_in_period"], 1);
    assert_eq!(v["verified_pct"], 33);
    // 90 days: SHOP-9 and SHOP-10 were opened too
    assert_eq!(t["ncrs"]["opened"], 3);
    assert_eq!(t["ncrs"]["trend"].as_array().unwrap().len(), 13);

    // a release filter keeps its executions only
    let t = get(&c, format!("{base}/api/projects/SHOP/tracking?version=2.3")).await;
    assert_eq!(t["execution"]["executions"], 0);
    assert_eq!(t["version"], "2.3");

    // the period must be sensible
    for bad in ["0", "400"] {
        let r = c
            .get(format!("{base}/api/projects/SHOP/tracking?days={bad}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
    }
}

#[tokio::test]
async fn one_execution_in_detail() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    // SHOP-401: 2 passed, 1 failed, 1 to do, in test order, with the tests' names
    let x = get(&c, format!("{base}/api/projects/SHOP/executions/SHOP-401")).await;
    assert_eq!(x["key"], "SHOP-401");
    assert_eq!(x["summary"], "2.4 regression run");
    assert_eq!(x["results"], true);
    assert_eq!(x["overdue"], true);
    assert_eq!(x["fix_versions"], json!(["2.4"]));
    assert_eq!(x["runs"]["total"], 4);
    assert_eq!(x["runs"]["fail"], 1);
    assert_eq!(x["pass_rate"], 67);
    assert_eq!(x["executed_pct"], 75);
    let tests = x["tests"].as_array().unwrap();
    let keys: Vec<&str> = tests.iter().map(|t| t["test"].as_str().unwrap()).collect();
    assert_eq!(keys, ["SHOP-101", "SHOP-102", "SHOP-103", "SHOP-104"]);
    assert_eq!(tests[2]["result"], "fail");
    assert_eq!(tests[2]["summary"], "Logout clears session");
    assert_eq!(tests[3]["result"], "todo");

    // SHOP-402 has not run yet; SHOP-102 passed in SHOP-401, the execution before
    let x = get(&c, format!("{base}/api/projects/SHOP/executions/shop-402")).await;
    assert_eq!(x["key"], "SHOP-402");
    assert_eq!(x["runs"]["todo"], 2);
    assert!(x["pass_rate"].is_null());
    let t102 = x["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["test"] == "SHOP-102")
        .unwrap();
    assert_eq!(t102["previous"]["execution"], "SHOP-401");
    assert_eq!(t102["previous"]["result"], "pass");

    // a test plan, a missing issue and another project's issue are refused
    for (path, status) in [
        ("SHOP/executions/SHOP-400", 400),
        ("SHOP/executions/SHOP-999", 404),
        ("SHOP/executions/PORTAL-200", 400),
        ("SHOP/executions/x", 400),
    ] {
        let r = c
            .get(format!("{base}/api/projects/{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), status, "{path}");
    }

    // re-test the failed test: a new execution in the same fix version, with that test only
    let r: Value = c
        .post(format!(
            "{base}/api/projects/SHOP/executions/SHOP-401/retest"
        ))
        .json(&json!({"tests": ["SHOP-103"], "summary": "Re-test: logout"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new = r["key"].as_str().unwrap().to_string();
    assert_eq!(r["tests"], 1);
    assert_eq!(r["fix_version"], "2.4");
    let x = get(&c, format!("{base}/api/projects/SHOP/executions/{new}")).await;
    assert_eq!(x["summary"], "Re-test: logout");
    assert_eq!(x["fix_versions"], json!(["2.4"]));
    let keys: Vec<&str> = x["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["test"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["SHOP-103"]);
    // it was failing last time
    assert_eq!(x["tests"][0]["previous"]["result"], "fail");
    // the change is in the Jira changes log
    let log = get(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    assert!(log
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["issue"] == new.as_str() && l["action"] == "created"));

    // no tests, or tests of another project: refused
    for body in [json!({"tests": []}), json!({"tests": ["PORTAL-101"]})] {
        let r = c
            .post(format!(
                "{base}/api/projects/SHOP/executions/SHOP-401/retest"
            ))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
    }
}

#[tokio::test]
async fn ncrs_to_verify_and_open() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let t = get(&c, format!("{base}/api/projects/SHOP/tracking")).await;
    let n = &t["ncrs"];
    // every open NCR, oldest first; SHOP-7 was opened in the period
    let open: Vec<&str> = n["open_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(open, ["SHOP-9", "SHOP-7"]);
    assert_eq!(n["open_list"][1]["in_period"], true);
    // resolved and not verified, newest resolved first
    let wait: Vec<&str> = n["to_verify"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(wait, ["SHOP-10", "SHOP-8", "SHOP-11"]);
    assert_eq!(n["to_verify"][0]["days_since"], 12);
    // marked verified: off the list
    c.post(format!("{base}/api/projects/SHOP/verify/SHOP-10/mark"))
        .json(&json!({"note": "SHOP-106 passed"}))
        .send()
        .await
        .unwrap();
    let t = get(&c, format!("{base}/api/projects/SHOP/tracking")).await;
    assert_eq!(t["ncrs"]["to_verify"].as_array().unwrap().len(), 2);
}
