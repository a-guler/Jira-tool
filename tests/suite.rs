//! The test suite's health checks, automation candidates and drafted scripts, and Gherkin tests.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::publisher::publish;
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

fn check<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no check {id} in {v}"))
}

fn keys(c: &Value) -> Vec<&str> {
    c["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn the_test_suite_from_a_testers_side() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    // the analysis knows which story an unlinked test looks like
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    let v: Value = c
        .get(format!("{base}/api/projects/SHOP/suite"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tests"], 9);
    assert_eq!(v["executions"], 2);
    // tests nobody linked to a story (the wishlist and order email tests, the discount test)
    let unlinked = check(&v, "unlinked");
    assert_eq!(
        keys(unlinked),
        ["SHOP-106", "SHOP-107", "SHOP-108", "SHOP-109"]
    );
    let discount = &unlinked["items"][0];
    assert_eq!(discount["story"], "SHOP-4");
    assert!(discount["note"]
        .as_str()
        .unwrap()
        .starts_with("Likely belongs to SHOP-4"));
    // SHOP-104 waits in an execution not run yet; SHOP-101..103 ran in SHOP-401
    let not_run = keys(check(&v, "not_run"));
    assert!(not_run.contains(&"SHOP-104") && !not_run.contains(&"SHOP-103"));
    assert_eq!(
        check(&v, "failing")["count"],
        0,
        "SHOP-103 failed only once"
    );
    assert_eq!(check(&v, "titles")["count"], 0);
    assert_eq!(v["healthy"], 3);

    // automation: the tests that ran and passed, are in a set or labelled, and matter most
    let cands = v["automation"]["candidates"].as_array().unwrap();
    assert_eq!(cands[0]["key"], "SHOP-101");
    assert!(cands[0]["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("Passes reliably")));
    let login = cands.iter().find(|c| c["key"] == "SHOP-102").unwrap();
    assert!(login["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("Labelled for regression or smoke runs")));
    // the failed test is not called reliable
    let logout = cands.iter().find(|c| c["key"] == "SHOP-103").unwrap();
    assert!(!logout["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("Passes reliably")));
    assert!(logout["score"].as_i64() < cands[0]["score"].as_i64());

    // a first script from the manual steps
    let r = c
        .post(format!("{base}/api/projects/SHOP/automation/SHOP-101"))
        .json(&json!({"framework": "playwright-ts"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let s: Value = r.json().await.unwrap();
    let code = s["code"].as_str().unwrap();
    assert!(
        code.contains("@playwright/test") && code.contains("Step 3: Submit"),
        "{code}"
    );
    assert!(code.contains("process.env.BASE_URL"));
    assert_eq!(s["file_name"], "shop_101.spec.ts");
    // asked again: the saved draft, not a new AI call
    let again: Value = c
        .post(format!("{base}/api/projects/SHOP/automation/SHOP-101"))
        .json(&json!({"framework": "playwright-ts"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["code"], s["code"]);
    for (body, test, want) in [
        (json!({"framework": "cobol"}), "SHOP-101", 400),
        (json!({"framework": "robot"}), "PORTAL-101", 400),
        (json!({"framework": "robot"}), "SHOP-9999", 500),
    ] {
        let r = c
            .post(format!("{base}/api/projects/SHOP/automation/{test}"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), want, "{test} {body}");
    }
}

#[tokio::test]
async fn gherkin_drafts_become_cucumber_tests() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    // every draft also comes as a scenario
    let drafts: Value = c
        .get(format!("{base}/api/projects/SHOP/drafts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let d = &drafts[0];
    let g = d["gherkin"].as_str().unwrap();
    assert!(g.starts_with(&format!(
        "Scenario: {}\n",
        d["test"]["title"].as_str().unwrap()
    )));
    assert!(g.contains("\n  When ") && g.contains("\n  Then "), "{g}");
    // and as one feature file, each scenario tagged with its story
    let r = c
        .get(format!(
            "{base}/api/projects/SHOP/drafts/export?format=feature&status=all"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .ends_with(".feature\""));
    let f = r.text().await.unwrap();
    assert!(f.starts_with("Feature: SHOP test cases\n"), "{f}");
    assert!(f.contains(&format!(
        "  @{}\n  Scenario: ",
        d["covers"].as_str().unwrap()
    )));

    // published in Gherkin: an Xray Cucumber test with the scenario in its own field
    let mut s = Settings::demo();
    s.test_format = "gherkin".into();
    let jira = Arc::new(DemoJira::default());
    let a = Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    a.run("SHOP").await.unwrap();
    let d = a.store.list_drafts("SHOP", None).unwrap().remove(0);
    a.store
        .set_status(d.id, "approved", Some("qa"), None)
        .unwrap();
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    assert_eq!(r.created[0].steps, "cucumber");
    let key = r.created[0].jira_key.clone().unwrap();
    let issues = jira.issues.lock().unwrap();
    let t = issues.iter().find(|i| i.key == key).unwrap();
    let (_, scenario) = t
        .details
        .iter()
        .find(|(f, _)| f == "Cucumber Scenario")
        .expect("the scenario is set");
    assert!(
        scenario.starts_with("Given ") || scenario.starts_with("When "),
        "{scenario}"
    );
    assert!(
        !scenario.contains("Scenario:"),
        "Xray adds the title itself"
    );
    // the description keeps the rest, without a steps table
    assert!(!t.description.contains("||#||"));
    assert!(a
        .store
        .get_draft(d.id)
        .unwrap()
        .unwrap()
        .note
        .unwrap()
        .ends_with("Xray Cucumber scenario"));
}
