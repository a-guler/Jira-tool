//! What the AI is given to judge by: the steps Xray keeps outside the description, long stories up
//! to their end, and texts with a password that stay whole on the way there and back.
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::audit::Audited;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::DemoJira;
use jira_test_assistant::http::client;
use jira_test_assistant::models::{SuggestedTest, TestStep};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn listen(r: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    url
}

/// Where this Xray tells the steps: "field", "export", "each" (test by test) or "" (it fails).
struct World {
    steps_in: &'static str,
    story: String,
    log: Vec<String>,
}
type W = Arc<Mutex<World>>;

fn steps() -> Value {
    json!([
        {"id": 1, "step": "Open the cart", "data": "User: ali\nPassword: Test1234!", "result": "The cart is empty"},
        {"id": 2, "step": "Add an item", "data": "", "result": "One item is shown"}
    ])
}

async fn jira(
    State(w): State<W>,
    uri: Uri,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let mut w = w.lock().unwrap();
    let path = uri.path().strip_prefix("/rest/").unwrap_or_default();
    w.log
        .push(format!("{path} {}", q.get("fields").map_or("", |f| f)));
    let link = json!([{"type": {"name": "Tests"}, "outwardIssue": {"key": "SHOP-1", "fields": {"issuetype": {"name": "Story"}}}}]);
    let status = json!({"name": "Open", "statusCategory": {"key": "new"}});
    let steps_field = w.steps_in == "field";
    let test = |key: &str| {
        let mut t = json!({"id": key, "key": key, "fields": {"summary": format!("Cart test {key}"),
            "issuetype": {"name": "Test"}, "status": status, "description": "See steps.", "issuelinks": link}});
        if steps_field && q["fields"].contains("customfield_5") {
            t["fields"]["customfield_5"] = json!({ "steps": steps() });
        }
        t
    };
    let answer = match path {
        "api/2/field" => json!([{"id": "customfield_5", "name": "Test adımları",
            "schema": {"type": "any", "custom": "com.xpandit.plugins.xray:manual-test-steps-custom-field"}}]),
        "raven/1.0/api/settings/teststatuses" if w.steps_in != "each" => json!([]),
        "raven/1.0/api/test" if w.steps_in == "export" => q["keys"]
            .split(';')
            .map(|k| json!({"key": k, "type": "Manual", "definition": {"steps": steps()}}))
            .collect(),
        p if p.ends_with("/step") && w.steps_in == "each" => steps(),
        "api/2/search" => {
            let jql = &q["jql"];
            let story = json!({"id": "1", "key": "SHOP-1", "fields": {"summary": "The cart",
                "issuetype": {"name": "Story"}, "status": status, "description": w.story}});
            let found = match jql {
                j if j.starts_with("key in (SHOP-1)") => vec![story],
                j if j.contains("SHOP-11") => vec![test("SHOP-11"), test("SHOP-12")],
                j if j.contains("issuetype = \"Test\"") => vec![test("SHOP-11"), test("SHOP-12")],
                j if j.contains("issuetype in (\"Story\"") => vec![story],
                _ => vec![],
            };
            json!({"total": found.len(), "issues": found})
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(answer).into_response()
}

type Seen = Arc<Mutex<Vec<String>>>;

/// A model that answers the project brief, the analysis, and feedback on a draft (it gives the
/// draft back with one step less).
async fn model(State(seen): State<Seen>, Json(b): Json<Value>) -> Response {
    let messages = b["messages"].as_array().unwrap();
    let text = |i: usize| {
        messages[i]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let (system, user) = (text(0), text(1));
    let form = system.rsplit("schema:\n").next().unwrap().to_string();
    let form: Value = serde_json::from_str(&form).unwrap();
    seen.lock()
        .unwrap()
        .push(format!("{}\n{user}", form["title"]));
    let answer = match form["title"].as_str().unwrap() {
        "GapAnalysis" => {
            let data = user
                .contains("[SECRET_1]")
                .then_some("Password: [SECRET_1]");
            json!({"stories": [{"key": "SHOP-1", "coverage_score": 40, "missing_scenarios": ["Two items"],
            "suggested_tests": [{"title": "Two items", "covers": "SHOP-1", "scenario": "s", "type": "negative", "priority": "High",
                "preconditions": "", "steps": [{"action": "Sign in", "data": data.unwrap_or("none"), "expected": "The cart"},
                    {"action": "Add two", "data": null, "expected": "Two items"}]}]}]})
        }
        "ProjectBrief" => json!({"summary": "A shop", "modules": ["Cart"]}),
        t if !t.starts_with("Revised") => json!({}),
        _ => {
            let draft = user
                .lines()
                .find(|l| l.starts_with('{'))
                .expect("the draft");
            let mut draft: Value = serde_json::from_str(draft).expect("whole JSON");
            draft["steps"].as_array_mut().unwrap().pop();
            draft["reply"] = json!("Done");
            draft["changes"] = json!(["One step less"]);
            draft
        }
    };
    let said =
        json!({"choices": [{"message": {"content": answer.to_string()}, "finish_reason": "stop"}]});
    Json(said).into_response()
}

struct Up {
    app: Arc<App>,
    store: Arc<Store>,
    url: String,
    seen: Seen,
    jira: W,
}

async fn up(steps_in: &'static str, story: &str) -> Up {
    let world = World {
        steps_in,
        story: story.into(),
        log: vec![],
    };
    let w: W = Arc::new(Mutex::new(world));
    let seen = Seen::default();
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = listen(Router::new().fallback(jira).with_state(w.clone())).await;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.requirement_types = vec!["Story".into()];
    s.test_steps_mode = "auto".into();
    s.ai_base_url = listen(Router::new().fallback(model).with_state(seen.clone())).await;
    s.ai_model = "m".into();
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s, store.clone(), None).unwrap());
    let url = listen(router(app.clone())).await;
    Up {
        app,
        store,
        url,
        seen,
        jira: w,
    }
}

fn long(middle: usize) -> String {
    let filler = "The customer sees the price of every item. ".repeat(middle / 43);
    format!("First rule.\n{filler}\nTHE LAST RULE: at most 99 items.")
}

#[tokio::test]
async fn the_analysis_sees_the_steps_and_the_whole_story() {
    for way in ["field", "export", "each"] {
        let u = up(way, &long(20_000)).await;
        let report = u.app.get().run("SHOP").await.unwrap();
        let asked = u.seen.lock().unwrap().join("\n");
        for there in [
            "1. Open the cart",
            "expected: The cart is empty",
            "2. Add an item",
            "THE LAST RULE",
            "User: ali",
            "[SECRET_1]",
        ] {
            assert!(asked.contains(there), "{way}: {there} is missing");
        }
        assert!(!asked.contains("Test1234"), "{way}");
        assert_eq!(report["warnings"], json!([]), "{way}");
        // the test data and the password are in the draft
        let d = &u.store.list_drafts("SHOP", None).unwrap()[0].test;
        assert_eq!(d.steps[0].data, "Password: Test1234!", "{way}");
        assert_eq!((d.steps[1].data.as_str(), d.steps.len()), ("", 2), "{way}");
        // both tests in one request where that works
        let w = u.jira.lock().unwrap();
        let each = w.log.iter().filter(|l| l.contains("/step")).count();
        assert_eq!(each > 0, way == "each", "{way}: {:?}", w.log);
    }
}

#[tokio::test]
async fn what_the_ai_could_not_see_is_said() {
    let u = up("", &long(50_000)).await;
    let report = u.app.get().run("SHOP").await.unwrap();
    let said = report["warnings"].to_string();
    assert!(said.contains("only part of it was sent: SHOP-1"), "{said}");
    // the same when the result is taken from the last run
    let again = u.app.get().run("SHOP").await.unwrap();
    assert!(again["warnings"].to_string().contains("SHOP-1"), "{again}");
    let n = u
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q.starts_with("\"GapA"))
        .count();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn feedback_on_a_draft_with_a_password_leaves_it_whole() {
    let u = up("field", &long(50_000)).await;
    let step = |action: &str, data: &str| TestStep {
        action: action.into(),
        data: data.into(),
        expected: format!("{action} worked"),
    };
    let test = SuggestedTest {
        title: "Pay by card".into(),
        covers: "SHOP-1".into(),
        preconditions: "User: ali\nPassword: Test1234!".into(),
        steps: vec![
            step("Sign in", "Password: Test1234!"),
            step("Pay", "Card: 1"),
            step("Leave", ""),
        ],
        ..Default::default()
    };
    let id = u.store.add_draft("SHOP", &test).unwrap().unwrap();
    let say = json!({"on": format!("test:{id}"), "text": "Leave out the last step"});
    let url = format!("{}/api/projects/SHOP/feedback", u.url);
    let r = client().post(url).json(&say).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let told = r
        .headers()
        .get("x-ai-cut")
        .map(|v| v.to_str().unwrap().to_string());
    assert!(
        told.is_some_and(|t| t.ends_with(": SHOP-1")),
        "the story is longer than what is sent"
    );
    let now = &u.store.list_drafts("SHOP", None).unwrap()[0].test;
    assert_eq!(now.preconditions, test.preconditions);
    assert_eq!(now.steps, test.steps[..2]);
    assert!(!u.seen.lock().unwrap().join("").contains("Test1234"));
}

#[tokio::test]
async fn a_hidden_name_never_reaches_jira() {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let jira = Audited::wrap(Arc::new(DemoJira::default()), store.clone());
    let e = jira
        .add_comment("SHOP-1", "Password: [HIDDEN]")
        .await
        .unwrap_err();
    assert!(
        e.to_string()
            .contains("[HIDDEN], which stands for a hidden password"),
        "{e}"
    );
    let step = |data: &str| TestStep {
        action: "Sign in".into(),
        data: data.into(),
        expected: "ok".into(),
    };
    let e = jira
        .replace_steps("SHOP-11", &[step("as [PERSON_1]")])
        .await
        .unwrap_err();
    assert!(e.to_string().contains("[PERSON_1]"), "{e}");
    assert!(jira
        .create_issue("SHOP", "Test", "Log in as [SYSTEM_2]", "", &[], None)
        .await
        .is_err());
    // brackets of their own are fine
    jira.add_comment("SHOP-1", "Fill in [NAME] and [x_1]")
        .await
        .unwrap();
}
