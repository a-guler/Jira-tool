//! Results of automated tests: read from a JUnit file, matched to the tests of an execution,
//! recorded in the app after the user's review and sent to Xray like results by hand.
use std::sync::Arc;

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

const EXEC: &str = "/api/projects/SHOP/executions/SHOP-401";

struct Up {
    base: String,
    jira: Arc<DemoJira>,
}

async fn serve() -> Up {
    let s = Settings::demo();
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let jira = Arc::new(DemoJira::default());
    app.set_analyzer(Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store,
        embedder: None,
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    Up { base, jira }
}

impl Up {
    async fn send(&self, m: &str, path: &str, body: String) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{EXEC}{path}", self.base))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn automated_results_are_reviewed_recorded_and_sent() {
    let up = serve().await;
    let xml = r#"<testsuite name="shop">
        <testcase name="test_SHOP_103_logout[chrome]" classname="shop"/>
        <testcase name="test_SHOP_103_logout[firefox]" classname="shop"><failure message="still signed in"/></testcase>
        <testcase name="Search returns matching products" classname="shop"/>
        <testcase name="SHOP-999 from another run"/>
        <testcase name="something new"/>
    </testsuite>"#;
    let (code, v) = up
        .send(
            "POST",
            "/results-file?name=..%2Fout%2Fjunit.xml",
            xml.into(),
        )
        .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["file"], "junit.xml");
    assert_eq!((&v["passed"], &v["failed"]), (&json!(4), &json!(1)));
    let tests = v["tests"].as_array().unwrap();
    let logout = tests.iter().find(|t| t["test"] == "SHOP-103").unwrap();
    assert_eq!(
        (&logout["result"], &logout["how"]),
        (&json!("fail"), &json!("key"))
    );
    assert_eq!(logout["cases"].as_array().unwrap().len(), 2);
    let rest: Vec<&str> = v["rest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(
        rest.contains(&"SHOP-999 from another run") && rest.contains(&"something new"),
        "{rest:?}"
    );
    // reading a file records nothing
    let (_, o) = up.send("GET", "/run", String::new()).await;
    assert_eq!(o["recorded"], json!([]));

    let results: Vec<Value> = tests
        .iter()
        .map(|t| json!({"test": t["test"], "cases": t["cases"]}))
        .chain([json!({"test": "SHOP-101", "cases": [{"name": "x", "outcome": "skip"}]})])
        .collect();
    let body = json!({"file": "junit.xml", "results": results}).to_string();
    let (code, r) = up.send("PUT", "/results-file", body).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["recorded"], tests.len());
    assert_eq!(
        r["errors"],
        json!([{"test": "SHOP-101", "error": "none of its checks ran"}])
    );
    // still nothing in Xray
    assert!(up.jira.results.lock().unwrap().is_empty());
    let (_, t) = up.send("GET", "/run/SHOP-103", String::new()).await;
    assert_eq!(t["recorded"]["status"], "FAIL");
    assert_eq!(t["outdated"], false);

    let body = json!({"tests": ["SHOP-103"], "replace": []}).to_string();
    let (_, s) = up.send("POST", "/send", body).await;
    assert_eq!(s["results"][0]["ok"], true, "{s}");
    let sent = up.jira.results.lock().unwrap();
    let comment = sent[0].2.comment.clone().unwrap();
    assert!(
        comment.ends_with(
            "Automated test results (junit.xml): 1 passed, 1 failed.\n- test_SHOP_103_logout[firefox]: still signed in"
        ),
        "{comment}"
    );
}

#[tokio::test]
async fn a_wrong_file_is_refused() {
    let up = serve().await;
    let (code, v) = up
        .send("POST", "/results-file?name=a.xml", "<html/>".into())
        .await;
    assert_eq!(code, 400);
    assert!(v["detail"]
        .as_str()
        .unwrap()
        .contains("not a JUnit results file"));
    let many: Vec<Value> = (1..=51)
        .map(|n| json!({"test": format!("SHOP-{n}"), "cases": []}))
        .collect();
    let body = json!({"file": "a.xml", "results": many}).to_string();
    assert_eq!(up.send("PUT", "/results-file", body).await.0, 400);
}
