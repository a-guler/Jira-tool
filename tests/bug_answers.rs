//! Bug and NCR drafts from models that do not fill in the fields one by one: whatever shape the
//! answer has, the report's fields are filled in and the title is only a title.
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::bugs::BugRequest;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::DemoJira;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// Answers every request with the same text.
struct Says(String);

#[async_trait]
impl Ai for Says {
    async fn complete(&self, _: &str, _: &str, _: Option<&Value>) -> Result<String> {
        Ok(self.0.clone())
    }
}

async fn draft_of(answer: &str) -> Result<Value> {
    let a = Analyzer {
        s: Settings::demo(),
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(Says(answer.to_string())),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let r = BugRequest {
        passed: false,
        test: "SHOP-103".into(),
        execution: "SHOP-401".into(),
        step: 2,
        actual: "After logout the back button shows the account page".into(),
        environment: "staging, Chrome".into(),
        manual: false,
    };
    a.draft_bug("SHOP", &r).await
}

const TITLE: &str = "Account page is shown with Back after logout";

/// The answers, by what the model did.
fn answers() -> Vec<(&'static str, String)> {
    let inner = json!({
        "summary": TITLE, "steps": ["Login as buyer1", "Click logout"],
        "expected": "The login page is shown", "actual": "The account page is shown",
        "environment": "staging, Chrome", "severity": "2", "priority": "High",
        "components": ["Accounts"], "reason": "Security",
    });
    let in_title = |t: &str| json!({ "summary": t }).to_string();
    vec![
        ("as asked", inner.to_string()),
        ("the whole object as the title", in_title(&inner.to_string())),
        ("the whole object in a code block as the title", in_title(&format!("```json\n{inner:#}\n```"))),
        ("single quotes from the title on", in_title(&format!(
            "{TITLE}','steps':['Login as buyer1','Click logout'],'expected':'The login page is shown','actual':'The account page is shown','severity':'2'}}"))),
        ("single quotes and an odd apostrophe", in_title(&format!(
            "{TITLE}','steps':['Login as buyer1','Click logout'],'expected':'The login page is shown','actual':'The account page is shown','reason':'It shows the users', admins' and guests' data'}}"))),
        ("escaped double quotes from the title on", in_title(&format!(
            "{TITLE}\", \"steps\": [\"Login as buyer1\", \"Click logout\"], \"expected\": \"The login page is shown\", \"actual\": \"The account page is shown\", \"severity\": \"2\"}}"))),
        ("escaped double quotes and new lines", in_title(&format!(
            "{TITLE}\",\n  \"steps\": [\n    \"Login as buyer1\",\n    \"Click logout\"\n  ],\n  \"expected\": \"The login page\nis shown\",\n  \"actual\": \"The account page is shown\"\n}}"))),
        ("headings", in_title(&format!(
            "{TITLE}\n\nSteps to reproduce:\n1. Login as buyer1\n2. Click logout\n\nExpected result: The login page is shown\nActual result: The account page is shown\nSeverity: 2"))),
        ("bold headings", in_title(&format!(
            "**Summary:** {TITLE}\n**Steps to Reproduce:**\n- Login as buyer1\n- Click logout\n**Expected Result:** The login page is shown\n**Actual Result:** The account page is shown"))),
        ("markdown headings", in_title(&format!(
            "# {TITLE}\n## Steps to reproduce\n1. Login as buyer1\n2. Click logout\n## Expected result\nThe login page is shown\n## Actual result\nThe account page is shown"))),
        ("everything on one line", in_title(&format!(
            "{TITLE}. Steps: 1. Login as buyer1 2. Click logout Expected: The login page is shown Actual: The account page is shown"))),
        ("Turkish headings", in_title(&format!(
            "Özet: {TITLE}\nYeniden üretme adımları:\n1) Login as buyer1\n2) Click logout\nBeklenen sonuç: The login page is shown\nGerçekleşen sonuç: The account page is shown\nÖncelik: High"))),
        ("a description with headings", json!({"summary": TITLE, "description":
            "h3. Steps to reproduce\n# Login as buyer1\n# Click logout\nh3. Expected result\nThe login page is shown\nh3. Actual result\nThe account page is shown"}).to_string()),
        ("other names for the fields", json!({"title": TITLE, "steps_to_reproduce": ["1. Login as buyer1", "2. Click logout"],
            "expectedResult": "The login page is shown", "Actual Result": "The account page is shown", "severity": 2}).to_string()),
        ("other types", json!({"summary": TITLE, "steps": "1. Login as buyer1\n2. Click logout", "expected": ["The login page is shown"],
            "actual": "The account page is shown", "environment": null, "severity": 2, "priority": "high", "components": "Accounts"}).to_string()),
        ("steps as objects", json!({"summary": TITLE, "steps": [{"step": 1, "action": "Login as buyer1"}, {"step": 2, "action": "Click logout", "expected": "login page"}],
            "expected": "The login page is shown", "actual": "The account page is shown"}).to_string()),
    ]
}

#[tokio::test]
async fn every_shape_of_answer_fills_in_the_fields() {
    let mut wrong = vec![];
    for (what, answer) in answers() {
        let d = match draft_of(&answer).await {
            Ok(d) => d,
            Err(e) => {
                wrong.push(format!("{what}: {e:#}"));
                continue;
            }
        };
        let r = &d["draft"];
        let ok = r["summary"].as_str().map(|s| s.trim_end_matches('.')) == Some(TITLE)
            && r["steps"] == json!(["Login as buyer1", "Click logout"])
            && r["expected"].as_str().map(|s| s.replace('\n', " "))
                == Some("The login page is shown".into())
            && r["actual"] == "The account page is shown"
            && d["filled"] == json!([]);
        if !ok {
            wrong.push(format!("{what}: {r} filled {}", d["filled"]));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n\n"));
}

/// Only a title, or a paragraph in it: the rest comes from the test and the tester's words, and
/// the page is told which fields to check.
#[tokio::test]
async fn what_the_ai_leaves_out_comes_from_the_test() {
    let d = draft_of(&json!({ "summary": TITLE }).to_string())
        .await
        .unwrap();
    let r = &d["draft"];
    assert_eq!(d["filled"], json!(["steps", "expected", "actual"]), "{d}");
    assert_eq!(r["summary"], TITLE);
    assert_eq!(r["steps"], json!(["Login", "Click logout"]));
    assert!(!r["expected"].as_str().unwrap().is_empty());
    assert_eq!(
        r["actual"],
        "After logout the back button shows the account page"
    );
    assert_eq!(r["environment"], "staging, Chrome");

    let story = format!(
        "{TITLE}. The tester logged in as buyer1, clicked logout and pressed the back button of \
         the browser, and the account page was shown again although the login page was expected, \
         which is a security problem for everyone who shares a computer."
    );
    let d = draft_of(&json!({ "summary": story }).to_string())
        .await
        .unwrap();
    assert_eq!(d["draft"]["summary"], TITLE);
    assert_eq!(
        d["filled"],
        json!(["steps", "expected", "actual", "summary"])
    );
}

/// A good report stays as the AI wrote it, whatever words and marks are in it.
#[tokio::test]
async fn a_good_report_is_not_touched() {
    let good = json!({
        "summary": "Sayaç 'Beklenen: 5' yazıyor, oysa 'Gerçekleşen: 6' olmalı; the users', admins' and guests' pages are all affected by the same wrong counter",
        "steps": ["Open {\"steps\": 2}", "Type 'a','b'", "Wait for version 2. of the page"],
        "expected": "Expected: 5, actual: 5", "actual": "Steps: 6 are shown",
        "environment": "", "severity": "", "priority": "", "components": [], "reason": "",
    });
    let d = draft_of(&good.to_string()).await.unwrap();
    for k in ["summary", "steps", "expected", "actual"] {
        assert_eq!(d["draft"][k], good[k], "{k}");
    }
    assert_eq!(d["filled"], json!([]));
}
