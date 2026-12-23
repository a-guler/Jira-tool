//! Link rules: suggested from a project's links, followed when the app links issues, reading only
//! what counts, and the list of issues that do not follow them.
use std::sync::Arc;

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::linkrules::{LinkChange, LinkRule};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// The app as it is started, in demo mode, but writing to its Jira.
async fn up() -> (String, reqwest::Client) {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let base = Settings {
        dry_run: false,
        ..Settings::demo()
    };
    let app = Arc::new(App::new(base, store, None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    (at, jira_test_assistant::http::client())
}

async fn call(c: &reqwest::Client, method: &str, url: String, body: Value) -> (u16, Value) {
    let mut r = c.request(method.parse().unwrap(), &url);
    if !body.is_null() {
        r = r.json(&body);
    }
    let r = r.send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

fn rule(from: &str, to: &[&str], link: &str, direction: &str, case: &str) -> Value {
    json!({"from": [from], "to": to, "link": link, "direction": direction, "case": case})
}

#[tokio::test]
async fn rules_are_suggested_saved_and_checked() {
    let (at, c) = up().await;
    let shop = format!("{at}/api/projects/SHOP/link-rules");
    let (_, d) = call(&c, "GET", format!("{shop}/suggest"), Value::Null).await;
    let found: Vec<String> = d["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let r = &s["rule"];
            format!("{} {} {}", r["from"][0], r["phrase"], r["to"][0]).replace('"', "")
        })
        .collect();
    assert!(found.contains(&"Test tests Story".to_string()), "{found:?}");
    assert!(
        found.contains(&"NCR is created by Test Execution".to_string()),
        "{found:?}"
    );

    // without rules there is nothing to check
    let (_, d) = call(&c, "GET", format!("{shop}/check"), Value::Null).await;
    assert_eq!(d["rows"], json!([]));

    let mut created = rule("NCR", &["Test Execution"], "Created", "inward", "found");
    created["expected"] = json!(true);
    created["phrase"] = json!("is created by");
    let settings = format!("{at}/api/settings");
    let wrong = json!({"link_rules": [rule("NCR", &[], "Created", "inward", "found")]});
    assert_eq!(call(&c, "PUT", settings.clone(), wrong).await.0, 400);
    let (status, _) = call(
        &c,
        "PUT",
        settings.clone(),
        json!({"link_rules": [created]}),
    )
    .await;
    assert_eq!(status, 200);
    let (_, s) = call(&c, "GET", settings, Value::Null).await;
    assert_eq!(s["link_rules"][0]["link"], "Created");

    let (_, d) = call(&c, "GET", format!("{shop}/check"), Value::Null).await;
    let missing = |d: &Value| -> Vec<String> {
        let rows = d["rows"].as_array().unwrap().iter();
        rows.map(|r| format!("{} {}", r["key"], r["state"]).replace('"', ""))
            .collect()
    };
    assert_eq!(
        (&d["rules"][0]["asked"], &d["rules"][0]["have"]),
        (&json!(5), &json!(2))
    );
    assert_eq!(
        missing(&d),
        ["SHOP-7 missing", "SHOP-8 missing", "SHOP-10 missing"]
    );

    // a link to an issue of another type is refused, the right one is made, both answered
    let change = |to: &str| {
        json!({"from": "SHOP-7", "to": to, "link": "Created", "direction": "inward",
               "types": ["Test Execution"], "remove": ""})
    };
    let changes = json!([change("SHOP-101"), change("SHOP-401"), change("SHOP-999")]);
    let (_, r) = call(&c, "POST", format!("{shop}/check"), changes).await;
    assert_eq!(r["done"], json!([{"from": "SHOP-7", "to": "SHOP-401"}]));
    let failed = r["failed"].to_string();
    assert!(failed.contains("SHOP-101 is a Test"), "{failed}");
    assert!(failed.contains("SHOP-999 was not found"), "{failed}");
    let (_, d) = call(&c, "GET", format!("{shop}/check"), Value::Null).await;
    assert_eq!(missing(&d), ["SHOP-8 missing", "SHOP-10 missing"]);

    // it is in the list of changes, and can be undone
    let (_, log) = call(&c, "GET", format!("{at}/api/jira-log"), Value::Null).await;
    let entry = log["entries"].as_array().or(log.as_array()).unwrap()[0].clone();
    assert!(entry.to_string().contains("SHOP-401"), "{entry}");
    let undo = format!("{at}/api/jira-log/{}/undo", entry["id"]);
    assert_eq!(call(&c, "POST", undo, json!({})).await.0, 200);
    let (_, d) = call(&c, "GET", format!("{shop}/check"), Value::Null).await;
    assert_eq!(missing(&d).len(), 3);
}

#[tokio::test]
async fn a_different_link_is_replaced_and_does_not_count_when_strict() {
    let (at, c) = up().await;
    let mut tested = rule("NCR", &["Test"], "Created", "inward", "found");
    tested["strict"] = json!(true);
    let settings = json!({"link_rules": [tested]});
    call(&c, "PUT", format!("{at}/api/settings"), settings).await;
    let shop = format!("{at}/api/projects/SHOP");
    let check = format!("{shop}/link-rules/check");
    let (_, d) = call(&c, "GET", check.clone(), Value::Null).await;
    let row = &d["rows"][0];
    assert_eq!(
        (&row["key"], &row["state"], &row["have"][0]["key"]),
        (&json!("SHOP-11"), &json!("different"), &json!("SHOP-103"))
    );
    let change = json!([{"from": "SHOP-11", "to": "SHOP-103", "link": "Created",
                         "direction": "inward", "remove": "Tests"}]);
    let (_, r) = call(&c, "POST", check.clone(), change).await;
    assert_eq!(
        (r["done"].as_array().unwrap().len(), &r["failed"]),
        (1, &json!([]))
    );
    let (_, d) = call(&c, "GET", check, Value::Null).await;
    assert_eq!(
        (&d["rows"], &d["rules"][0]["have"]),
        (&json!([]), &json!(1))
    );
}

#[tokio::test]
async fn a_new_ncr_is_linked_as_the_rules_say() {
    let (at, c) = up().await;
    let mut created = rule(
        "NCR",
        &["Test Execution", "Test"],
        "Created",
        "inward",
        "found",
    );
    created["phrase"] = json!("is created by");
    let settings = json!({"link_rules": [created]});
    call(&c, "PUT", format!("{at}/api/settings"), settings).await;
    let shop = format!("{at}/api/projects/SHOP");

    let ask = json!({"test": "SHOP-102", "execution": "SHOP-402", "actual": "Error 500"});
    let (status, d) = call(&c, "POST", format!("{shop}/bugs/draft"), ask).await;
    assert_eq!(status, 200, "{d}");
    let text = |t: &str| -> Vec<String> {
        let l = d["links_by_type"][t].as_array().unwrap().iter();
        l.map(|l| format!("{} {}", l["text"], l["key"]).replace('"', ""))
            .collect()
    };
    assert_eq!(
        text("NCR"),
        [
            "is created by SHOP-402",
            "is created by SHOP-102",
            "relates to SHOP-2"
        ]
    );
    // no rule for bugs: linked as before, and not with the execution
    assert_eq!(text("Bug"), ["relates to SHOP-102", "relates to SHOP-2"]);

    let mut b = d["draft"].clone();
    for (k, v) in [
        ("test", "SHOP-102"),
        ("execution", "SHOP-402"),
        ("story", "SHOP-2"),
        ("issue_type", "NCR"),
    ] {
        b[k] = json!(v);
    }
    let (status, r) = call(&c, "POST", format!("{shop}/bugs"), b).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["linked"], json!(["SHOP-402", "SHOP-102", "SHOP-2"]));
    assert_eq!(r["warnings"], json!([]));

    // the execution's page lists it, once
    let run = format!("{shop}/executions/SHOP-402");
    let (status, x) = call(&c, "GET", run, Value::Null).await;
    assert_eq!(status, 200, "{x}");
    let all = x.to_string();
    assert!(all.contains(r["key"].as_str().unwrap()), "{all}");
}

#[tokio::test]
async fn a_link_turned_round_is_put_back_when_jira_refuses_the_new_one() {
    // SHOP-9 is created by SHOP-402; the rule wants it the other way round
    let rule: LinkRule = serde_json::from_value(rule(
        "NCR",
        &["Test Execution"],
        "Created",
        "outward",
        "found",
    ))
    .unwrap();
    let jira = Arc::new(DemoJira::default());
    let a = Analyzer {
        s: Settings {
            dry_run: false,
            link_rules: vec![rule],
            ..Settings::demo()
        },
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let change: LinkChange = serde_json::from_value(json!({"from": "SHOP-9", "to": "SHOP-402",
        "link": "Created", "direction": "outward", "remove": "Created"}))
    .unwrap();
    let links = || async {
        let i = jira.search("key in (SHOP-9)", 1).await.unwrap().remove(0);
        let l = i.links.iter().filter(|l| l.key == "SHOP-402");
        l.map(|l| l.direction.clone()).collect::<Vec<_>>()
    };
    assert_eq!(links().await, ["inward"]);

    jira.refused
        .lock()
        .unwrap()
        .push("SHOP-9 > SHOP-402".into());
    let r = a
        .change_links("SHOP", std::slice::from_ref(&change))
        .await
        .unwrap();
    assert!(
        r["failed"][0]["error"].to_string().contains("refused"),
        "{r}"
    );
    assert_eq!(links().await, ["inward"], "the old link is still there");

    jira.refused.lock().unwrap().clear();
    let r = a
        .change_links("SHOP", std::slice::from_ref(&change))
        .await
        .unwrap();
    assert_eq!(r["failed"], json!([]));
    assert_eq!(links().await, ["outward"]);
}

#[tokio::test]
async fn what_does_not_exist_is_no_failure_of_the_app() {
    let (at, c) = up().await;
    let shop = format!("{at}/api/projects/SHOP");
    let of = |m: &'static str, url: String, b: Value| call(&c, m, url, b);
    let run = format!("{shop}/executions/SHOP-401/run/NOPE-1");
    for (code, (got, v)) in [
        (
            404,
            of("POST", format!("{at}/api/suggestions/99/apply"), json!({})).await,
        ),
        (
            404,
            of("POST", format!("{shop}/readiness/NOPE-1"), json!({})).await,
        ),
        (404, of("GET", run, Value::Null).await),
        (
            400,
            of("POST", format!("{shop}/link-rules/check"), json!([])).await,
        ),
    ] {
        assert_eq!(got, code, "{v}");
        assert!(!v["detail"].as_str().unwrap().is_empty());
    }
}
