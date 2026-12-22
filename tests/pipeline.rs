use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::{complete_json, extract_json, json_schema_for, Ai, Gateway};
use jira_test_assistant::analyzer::{report_to_markdown, Analyzer};
use jira_test_assistant::config::{ApiStyle, JsonMode, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{adf_to_text, parse_issue, JiraApi};
use jira_test_assistant::models::{Category, ProjectBrief, SuggestedTest, TestStep};
use jira_test_assistant::privacy::redact;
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
        embedder: None,
    };
    (a, jira)
}

#[tokio::test]
async fn full_flow_review_then_publish() {
    let (a, jira) = setup(|_| {});
    let rep = a.run("SHOP").await.unwrap();
    let t = &rep["totals"];
    assert_eq!(t["requirements"], 6);
    assert_eq!(t["tests"], 9);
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
        jira.search("project = \"SHOP\" AND issuetype = \"Test\"", 100)
            .await
            .unwrap()
            .len(),
        9
    ); // nothing created
}

#[test]
fn description_rendering() {
    let t = SuggestedTest {
        title: "t".into(),
        covers: "X-1".into(),
        scenario: "s".into(),
        criteria: vec![],
        test_type: "edge".into(),
        priority: "High".into(),
        preconditions: "p".into(),
        steps: vec![TestStep {
            action: "a|b".into(),
            expected: "c".into(),
            data: String::new(),
        }],
        labels: vec![],
        components: vec![],
        assignee: None,
        test_set: None,
        also_covers: vec![],
        cases: None,
        source: None,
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
    // a word at the end of a line is not a secret, and the next line stays
    let out = redact(
        "- SHOP-1 Register with email and password\n=== Group 2\npassword: hunter2 and token = x9",
    );
    assert!(out.contains("=== Group 2"), "{out}");
    assert!(!out.contains("hunter2") && !out.contains("x9"), "{out}");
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
    answers: Vec<(u16, Value)>,
) -> (String, Arc<Mutex<Vec<(HeaderMap, Value)>>>) {
    let seen = Arc::new(Mutex::new(vec![]));
    let (seen2, answers) = (seen.clone(), Arc::new(Mutex::new(answers)));
    let app = Router::new().route(
        path,
        post(move |h: HeaderMap, Json(b): Json<Value>| {
            let (seen, answers) = (seen2.clone(), answers.clone());
            async move {
                seen.lock().unwrap().push((h, b));
                let (code, body) = answers.lock().unwrap().remove(0);
                (axum::http::StatusCode::from_u16(code).unwrap(), Json(body))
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
            (
                200,
                json!({"choices": [{"message": {"content": "not json"}}]}),
            ),
            (200, json!({"choices": [{"message": {"content": ok}}]})),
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
    let b: ProjectBrief = complete_json(gw.as_ref(), "sys", "user").await.unwrap();
    assert_eq!(b.summary, "ok");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one repair retry");
    let (h, body) = &seen[0];
    assert_eq!(h["api-key"], "k");
    assert_eq!(h["x-team"], "qa");
    assert_eq!(body["model"], "m1");
    assert_eq!(body["response_format"]["type"], "json_schema");
    let schema = &body["response_format"]["json_schema"]["schema"];
    assert!(schema["properties"]["summary"].is_object());
}

#[tokio::test]
async fn anthropic_style_gateway() {
    let (url, seen) = fake_gateway(
        "/v1/messages",
        vec![(200, json!({
        "stop_reason": "end_turn",
        "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "{\"summary\": \"hi\"}"}]
    }))]).await;
    let mut s = Settings::demo();
    s.ai_api_style = ApiStyle::Anthropic;
    s.ai_base_url = url;
    s.ai_api_key = "k".into();
    s.ai_auth_header = "x-api-key".into();
    s.ai_auth_prefix = "".into();
    s.ai_model = "claude-opus-5-5".into();
    let gw = Gateway::new(&s).unwrap();
    let b: ProjectBrief = complete_json(&gw, "sys", "user").await.unwrap();
    assert_eq!(b.summary, "hi");
    let seen = seen.lock().unwrap();
    let (h, body) = &seen[0];
    assert_eq!(h["x-api-key"], "k");
    assert_eq!(h["anthropic-version"], "2026-10-21");
    assert_eq!(h["anthropic-beta"], "server-side-fallback-2026-07-01");
    assert_eq!(body["fallbacks"], "default");
    assert_eq!(body["model"], "claude-opus-5-5");
}

/// A local model server (Ollama / LM Studio / vLLM / llama.cpp): no API key, rejects
/// `json_schema`, and the model is a reasoning model that writes <think> first.
#[tokio::test]
async fn local_openai_compatible_server() {
    let answer = format!(
        "<think>The user wants {{json}}... let me think.</think>\n{}",
        json!({"summary": "local ok"})
    );
    let (url, seen) = fake_gateway(
        "/v1/chat/completions",
        vec![
            (400, json!({"error": {"message": "'response_format.type' must be 'json_object' or 'text'"}})),
            (200, json!({"choices": [{"message": {"content": answer}}]})),
        ],
    )
    .await;
    let mut s = Settings::demo();
    s.ai_api_style = ApiStyle::OpenAi;
    s.ai_base_url = format!("{url}/v1");
    s.ai_api_key = String::new();
    s.ai_model = "qwen3:8b".into();
    s.ai_json_mode = JsonMode::Schema;
    s.ai_max_tokens = Some(4096);
    s.ai_extra_body = json!({"temperature": 0.1}).as_object().unwrap().clone();
    let gw = Gateway::new(&s).unwrap();
    let b: ProjectBrief = complete_json(&gw, "sys", "user").await.unwrap();
    assert_eq!(b.summary, "local ok");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let (h, first) = &seen[0];
    assert!(
        h.get("authorization").is_none(),
        "no auth header without a key"
    );
    assert_eq!(first["response_format"]["type"], "json_schema");
    assert_eq!(first["max_tokens"], 4096);
    assert_eq!(first["temperature"], 0.1);
    assert_eq!(
        seen[1].1["response_format"]["type"], "json_object",
        "fell back"
    );
}

#[test]
fn schema_is_inlined_for_grammar_engines() {
    let s = json_schema_for::<jira_test_assistant::models::GapAnalysis>().to_string();
    assert!(!s.contains("$ref"), "{s}");
    assert!(s.contains("suggested_tests") && s.contains("expected"));
}

#[test]
fn classification_thresholds() {
    use Category::*;
    let c = |tests, score, failed| Category::classify(tests, 0, score, failed, 60, 85);
    assert_eq!(c(0, 0, false), NoTests);
    assert_eq!(c(0, 0, true), NoTests); // no tests is a fact even if the AI call failed
    assert_eq!(c(2, 0, true), NotAnalysed);
    assert_eq!(c(1, 59, false), Weak);
    assert_eq!(c(1, 60, false), Improvable);
    assert_eq!(c(1, 84, false), Improvable);
    assert_eq!(c(1, 85, false), Good);
    assert_eq!(Category::classify(0, 2, 0, false, 60, 85), Unlinked);
    assert_eq!(Category::classify(1, 2, 90, false, 60, 85), Good); // linked tests win
}

#[tokio::test]
async fn report_groups_stories_by_category() {
    let (a, _) = setup(|_| {});
    let rep = a.run("SHOP").await.unwrap();
    let count = |c: &str| rep["categories"][c]["count"].as_u64().unwrap();
    assert_eq!(count("no_tests"), 3); // SHOP-3, SHOP-4, SHOP-5
    assert_eq!(count("weak"), 1); // SHOP-1: 1 of 3 criteria tested
    assert_eq!(count("improvable"), 1); // SHOP-6: 2 of 3 criteria tested
    assert_eq!(count("good"), 1); // SHOP-2: all criteria tested
    let cat_of = |k: &str| {
        rep["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == k)
            .unwrap()["category"]
            .clone()
    };
    assert_eq!(cat_of("SHOP-6"), "improvable");
    assert_eq!(cat_of("SHOP-2"), "good");
    // most urgent first
    assert_eq!(rep["requirements"][0]["category"], "no_tests");
    // every suggestion is listed on its story
    let r1 = rep["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "SHOP-1")
        .unwrap();
    assert_eq!(r1["suggested_titles"].as_array().unwrap().len(), 2);

    let md = report_to_markdown(&rep);
    for h in [
        "## Stories without tests (3)",
        "## Stories not covered well (1)",
        "## Test cases could be added (1)",
        "## Well covered (1)",
    ] {
        assert!(md.contains(h), "missing heading {h}\n{md}");
    }
}
