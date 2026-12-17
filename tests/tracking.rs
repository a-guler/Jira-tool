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
    let c = reqwest::Client::new();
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
