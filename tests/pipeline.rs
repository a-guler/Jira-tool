use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{complete_json, extract_json, redact, Ai, Gateway};
use jira_test_assistant::analyzer::{report_to_markdown, Analyzer};
use jira_test_assistant::config::{ApiStyle, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{adf_to_text, parse_issue, JiraApi};
use jira_test_assistant::models::{ProjectBrief, SuggestedTest, TestStep};
use jira_test_assistant::publisher::{publish, render_description};
use jira_test_assistant::store::Store;

fn setup(f: impl FnOnce(&mut Settings)) -> (Analyzer, Arc<DemoJira>) {
    let mut s = Settings::demo();
    f(&mut s);
    let jira = Arc::new(DemoJira::default());
    let a = Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
    };
    (a, jira)
}

#[tokio::test]
async fn full_flow_review_then_publish() {
    let (a, jira) = setup(|_| {});
    let rep = a.run("SHOP").await.unwrap();
    let t = &rep["totals"];
    assert_eq!(t["requirements"], 5);
    assert_eq!(t["tests"], 3);
    assert_eq!(t["uncovered"], 3);
    assert!(t["new_drafts"].as_u64().unwrap() > 0);
    assert!(report_to_markdown(&rep).contains("SHOP-4"));

    // A second run must not duplicate drafts
    assert_eq!(a.run("SHOP").await.unwrap()["totals"]["new_drafts"], 0);

    // Nothing reaches Jira until a draft is approved
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    assert!(r.created.is_empty());

    let d = a.store.list_drafts("SHOP", None).unwrap().remove(0);
    a.store
        .set_status(d.id, "approved", Some("qa"), None)
        .unwrap();
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    assert_eq!(r.created.len(), 1);
    let key = r.created[0].jira_key.clone().unwrap();
    assert_eq!(
        a.store.get_draft(d.id).unwrap().unwrap().status,
        "published"
    );
    let issues = jira.issues.lock().unwrap();
    let req = issues.iter().find(|i| i.key == d.covers).unwrap();
    assert!(req.links.iter().any(|l| l.key == key));
}

#[tokio::test]
async fn auto_publish_respects_dry_run_and_cap() {
    let (a, jira) = setup(|s| {
        s.auto_publish = true;
        s.dry_run = true;
        s.max_publish_per_run = 2;
    });
    a.run("SHOP").await.unwrap();
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    assert_eq!(r.created.len(), 2);
    assert!(r.dry_run);
    assert_eq!(
        jira.search("issuetype = \"Test\"", 100)
            .await
            .unwrap()
            .len(),
        3
    ); // nothing created
}

#[test]
fn description_rendering() {
    let t = SuggestedTest {
        title: "t".into(),
        covers: "X-1".into(),
        scenario: "s".into(),
        test_type: "edge".into(),
        priority: "High".into(),
        preconditions: "p".into(),
        steps: vec![TestStep {
            action: "a|b".into(),
            expected: "c".into(),
        }],
    };
    let d = render_description(&t);
    assert!(d.contains("|1|a/b|c|") && d.contains("X-1"));
}

#[test]
fn redaction_and_json_extraction() {
    let out = redact("mail bob@corp.com token=abc123 ip 10.0.0.1");
    assert!(
        !out.contains("bob@corp.com") && !out.contains("abc123") && !out.contains("10.0.0.1"),
        "{out}"
    );
    assert_eq!(
        extract_json("Sure:\n```json\n{\"a\": 1}\n```").unwrap(),
        json!({"a": 1})
    );
    assert_eq!(
        extract_json("blah {\"a\": 2} blah").unwrap(),
        json!({"a": 2})
    );
}

#[test]
fn jira_parsing() {
    let adf = json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Hello"}]}]});
    assert_eq!(adf_to_text(&adf).trim(), "Hello");
    let raw = json!({"key": "P-1", "fields": {"summary": "S", "issuetype": {"name": "Story"},
        "components": [{"name": "Cart"}], "labels": ["x"],
        "issuelinks": [{"type": {"name": "Tests"}, "inwardIssue": {"key": "P-9", "fields": {"issuetype": {"name": "Test"}}}}]}});
    let i = parse_issue(&raw, "");
    assert_eq!(
        (
            i.key.as_str(),
            i.components[0].as_str(),
            i.links[0].key.as_str()
        ),
        ("P-1", "Cart", "P-9")
    );
}

/// Starts a fake gateway; records (path, headers, body) and replies with `answers` in order.
async fn fake_gateway(
    path: &'static str,
    answers: Vec<Value>,
) -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
    let seen = Arc::new(Mutex::new(vec![]));
    let (seen2, answers) = (seen.clone(), Arc::new(Mutex::new(answers)));
    let app = Router::new().route(
        path,
        post(move |h: HeaderMap, Json(b): Json<Value>| {
            let (seen, answers) = (seen2.clone(), answers.clone());
            async move {
                seen.lock().unwrap().push((h, b));
                Json(answers.lock().unwrap().remove(0))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn openai_style_gateway_with_repair() {
    let ok = json!({"summary": "ok", "modules": ["A"]}).to_string();
    let (url, seen) = fake_gateway(
        "/v1/chat/completions",
        vec![
            json!({"choices": [{"message": {"content": "not json"}}]}),
            json!({"choices": [{"message": {"content": ok}}]}),
        ],
    )
    .await;
    let mut s = Settings::demo();
    s.ai_api_style = ApiStyle::OpenAi;
    s.ai_base_url = format!("{url}/v1");
    s.ai_api_key = "k".into();
    s.ai_model = "m1".into();
    s.ai_auth_header = "api-key".into();
    s.ai_auth_prefix = "".into();
    s.ai_extra_headers = [("x-team".to_string(), "qa".to_string())].into();
    let gw: Box<dyn Ai> = Box::new(Gateway::new(&s).unwrap());
    let b: ProjectBrief = complete_json(gw.as_ref(), "sys", "user", true)
        .await
        .unwrap();
    assert_eq!(b.summary, "ok");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one repair retry");
    let (h, body) = &seen[0];
    assert_eq!(h["api-key"], "k");
    assert_eq!(h["x-team"], "qa");
    assert_eq!(body["model"], "m1");
    assert_eq!(body["response_format"], json!({"type": "json_object"}));
}

#[tokio::test]
async fn anthropic_style_gateway() {
    let (url, seen) = fake_gateway("/v1/messages", vec![json!({
        "stop_reason": "end_turn",
        "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "{\"summary\": \"hi\"}"}]
    })]).await;
    let mut s = Settings::demo();
    s.ai_api_style = ApiStyle::Anthropic;
    s.ai_base_url = url;
    s.ai_api_key = "k".into();
    s.ai_auth_header = "x-api-key".into();
    s.ai_auth_prefix = "".into();
    s.ai_model = "claude-opus-5-5".into();
    let gw = Gateway::new(&s).unwrap();
    let b: ProjectBrief = complete_json(&gw, "sys", "user", true).await.unwrap();
    assert_eq!(b.summary, "hi");
    let seen = seen.lock().unwrap();
    let (h, body) = &seen[0];
    assert_eq!(h["x-api-key"], "k");
    assert_eq!(h["anthropic-version"], "2026-10-21");
    assert_eq!(h["anthropic-beta"], "server-side-fallback-2026-07-01");
    assert_eq!(body["fallbacks"], "default");
    assert_eq!(body["model"], "claude-opus-5-5");
}
