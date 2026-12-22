//! A bug from a failed test: drafted by the AI, created in Jira, linked to the test and its
//! story and added to the test run; and undoing changes from the Jira history.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve(dry_run: bool) -> String {
    let mut s = Settings::demo();
    s.dry_run = dry_run;
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn post(c: &reqwest::Client, url: String, body: Value) -> (u16, Value) {
    let r = c.post(url).json(&body).send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn draft(c: &reqwest::Client, base: &str) -> Value {
    let (s, v) = post(
        c,
        format!("{base}/api/projects/SHOP/bugs/draft"),
        json!({"test": "SHOP-103", "execution": "SHOP-401", "step": 2,
               "actual": "After logout the back button shows the account page, still logged in",
               "environment": "staging, Chrome"}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v
}

fn new_bug(d: &Value) -> Value {
    let mut b = d["draft"].clone();
    b["test"] = json!("SHOP-103");
    b["execution"] = json!("SHOP-401");
    b["story"] = d["story"]["key"].clone();
    b["issue_type"] = d["issue_type"].clone();
    b
}

#[tokio::test]
async fn a_failed_test_becomes_a_linked_bug() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let d = draft(&c, &base).await;
    // the test's steps up to the failed one, its story, and Jira's own values
    assert_eq!(d["story"]["key"], "SHOP-2", "{d}");
    assert_eq!(d["steps"], 2);
    assert_eq!(d["draft"]["steps"], json!(["Login", "Click logout"]));
    assert_eq!(d["draft"]["environment"], "staging, Chrome");
    assert_eq!(d["issue_type"], "Bug");
    let sev = d["draft"]["severity"].as_str().unwrap();
    assert!(
        d["severities"].as_array().unwrap().iter().any(|s| s == sev),
        "{d}"
    );
    assert_eq!(d["draft"]["components"], json!(["Accounts"]));

    let (s, r) = post(&c, format!("{base}/api/projects/SHOP/bugs"), new_bug(&d)).await;
    assert_eq!(s, 200, "{r}");
    let key = r["key"].as_str().unwrap().to_string();
    assert_eq!(r["in_run"], true);
    assert_eq!(r["warnings"], json!([]));

    // the bug is shown with the failed test in the execution
    let x = get(&c, format!("{base}/api/projects/SHOP/executions/SHOP-401")).await;
    let row = x["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["test"] == "SHOP-103")
        .unwrap()
        .clone();
    assert_eq!(row["defects"][0]["key"], key.as_str(), "{row}");

    // the description has the sections, and the log every step
    let log = get(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    let actions: Vec<&str> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "defect added",
            "linked",
            "linked",
            "field changed",
            "field changed",
            "created"
        ]
    );
    // the components set with the new bug can be undone
    let undoable = |r: &&Value| r["action"] == "field changed" && r["undoable"] == true;
    assert_eq!(
        log.as_array().unwrap().iter().filter(undoable).count(),
        1,
        "{log}"
    );

    // a similar report is offered next time
    let d = draft(&c, &base).await;
    assert_eq!(d["similar"][0]["key"], key.as_str(), "{d}");
}

#[tokio::test]
async fn a_bug_can_be_an_ncr_with_labels_and_the_execution_version() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let d = draft(&c, &base).await;
    // NCR types are offered next to the bug types
    assert_eq!(d["ncr_types"], json!(["NCR"]), "{d}");
    // found-by-test by default, and labels bugs of the same component use
    assert_eq!(d["labels"], json!(["found-by-test"]));
    let sug: Vec<&str> = d["label_suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["label"].as_str().unwrap())
        .collect();
    assert!(sug.contains(&"security"), "{d}");
    assert!(d["labels_known"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l == "cart"));
    // the version under test comes from the execution; unreleased versions first
    assert_eq!(d["affects_versions"], json!(["2.4"]), "{d}");
    assert_eq!(d["affects_from"], "execution");
    assert_eq!(d["versions"][0]["released"], false, "{d}");
    assert!(d["versions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["name"] == "2.3"));

    let mut b = new_bug(&d);
    b["issue_type"] = json!("NCR");
    b["labels"] = json!(["found-by-test", "security", "needs triage", "security", " "]);
    b["affects_versions"] = json!(["2.4"]);
    let (s, r) = post(&c, format!("{base}/api/projects/SHOP/bugs"), b).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["type"], "NCR");
    assert_eq!(
        r["labels"],
        json!(["found-by-test", "security", "needs_triage"])
    );
    assert_eq!(r["affects_versions"], json!(["2.4"]));
    assert_eq!(r["warnings"], json!([]), "{r}");
    let log = get(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    assert!(
        log.as_array().unwrap().iter().any(|r| r["detail"]
            .as_str()
            .unwrap_or("")
            .contains("Affects versions → 2.4")),
        "{log}"
    );
}

#[tokio::test]
async fn bug_requests_are_checked() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/bugs/draft"),
        json!({"test": "SHOP-103", "actual": "  "}),
    )
    .await;
    assert_eq!(s, 400);
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/bugs"),
        json!({"test": "SHOP-103", "summary": ""}),
    )
    .await;
    assert_eq!(s, 400);
    // dry run: a preview, nothing in Jira
    let d = draft(&c, &base).await;
    let (s, r) = post(&c, format!("{base}/api/projects/SHOP/bugs"), new_bug(&d)).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["dry_run"], true);
    let desc = r["description"].as_str().unwrap();
    assert!(
        desc.starts_with("h3. Steps to reproduce\n# Login\n# Click logout"),
        "{desc}"
    );
    assert!(desc.contains("Found by test SHOP-103 in SHOP-401."));
    assert_eq!(get(&c, format!("{base}/api/jira-log")).await, json!([]));
}

#[tokio::test]
async fn changes_in_jira_can_be_undone() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let d = draft(&c, &base).await;
    post(&c, format!("{base}/api/projects/SHOP/bugs"), new_bug(&d)).await;
    let log = get(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    let rows = log.as_array().unwrap();
    let id = |action: &str, detail: &str| {
        rows.iter()
            .find(|r| r["action"] == action && r["detail"].as_str().unwrap().contains(detail))
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let link = id("linked", "SHOP-2");
    let created = id("created", "");
    assert_eq!(
        rows.iter().find(|r| r["id"] == link).unwrap()["undoable"],
        true
    );
    assert_eq!(
        rows.iter().find(|r| r["id"] == created).unwrap()["undoable"],
        false
    );

    let (s, r) = post(&c, format!("{base}/api/jira-log/{link}/undo"), json!({})).await;
    assert_eq!(
        (s, r["done"].as_str().unwrap()),
        (200, "SHOP-201 is no longer linked to SHOP-2")
    );
    let (s, _) = post(&c, format!("{base}/api/jira-log/{link}/undo"), json!({})).await;
    assert_eq!(s, 409, "already undone");
    let (s, _) = post(&c, format!("{base}/api/jira-log/{created}/undo"), json!({})).await;
    assert_eq!(s, 400, "a created issue is not deleted");
    let (s, _) = post(&c, format!("{base}/api/jira-log/999999/undo"), json!({})).await;
    assert_eq!(s, 404);

    let log = get(&c, format!("{base}/api/jira-log?project=SHOP")).await;
    assert_eq!(log[0]["action"], "unlinked");
    let undone = log
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == link)
        .unwrap();
    assert!(undone["undone_at"].is_string(), "{undone}");
}
