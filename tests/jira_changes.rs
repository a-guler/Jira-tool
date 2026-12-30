//! Changes to issues that exist already: status, steps of a test, test plans, links; and what is
//! read for them.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::audit::{undo, Audited};
use jira_test_assistant::bugs::BugRequest;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::models::TestStep;
use jira_test_assistant::publisher::{link_again, publish};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// A Jira with Xray: one test with steps, one execution, one plan, one NCR.
struct World {
    steps: BTreeMap<u64, Value>,
    status: String,
    /// The workflow asks for more than the fields of a change say
    strict: bool,
    revision: String,
    plan_of: Vec<String>,
    plan_tests: Vec<String>,
    /// The plan of the execution does not change, and nothing is said.
    plan_stays: bool,
    /// Writes to steps that work before one is refused.
    writes: Option<usize>,
    tokens: Option<Value>,
    log: Vec<(String, Value)>,
}
type W = Arc<Mutex<World>>;

async fn answer(State(w): State<W>, method: Method, uri: Uri, body: Bytes) -> Response {
    let mut w = w.lock().unwrap();
    let sent: Value = serde_json::from_slice(&body).unwrap_or_default();
    let path = uri.path().trim_start_matches("/rest/").to_string();
    let get = method == Method::GET;
    if !get {
        w.log.push((format!("{method} {path}"), sent.clone()));
    }
    let done = StatusCode::NO_CONTENT.into_response();
    if path.starts_with("raven/1.0/api/test/P-1/step") {
        if get {
            let all: Vec<&Value> = w.steps.values().collect();
            return Json(json!(all)).into_response();
        }
        match &mut w.writes {
            Some(0) => return StatusCode::FORBIDDEN.into_response(),
            Some(n) => *n -= 1,
            None => {}
        }
        let raw = |k: &str| json!({"raw": sent[k], "rendered": ""});
        let id = path.rsplit('/').next().unwrap().parse::<u64>().ok();
        match (method.as_str(), id) {
            ("PUT", None) => {
                let id = w.steps.keys().max().unwrap_or(&0) + 1;
                let s = json!({"id": id, "step": raw("step"), "data": raw("data"), "result": raw("result")});
                w.steps.insert(id, s);
            }
            ("POST", Some(id)) => {
                let s = w.steps.get_mut(&id).unwrap();
                for k in ["step", "data", "result"] {
                    s[k] = raw(k);
                }
            }
            ("DELETE", Some(id)) => {
                w.steps.remove(&id);
            }
            _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
        return done;
    }
    match path.as_str() {
        "api/2/field" => Json(json!([
            {"id": "customfield_9", "name": "Test Plan", "schema": {"type": "array", "custom": "com.xpandit.plugins.xray:test-plan-custom-field"}},
        ]))
        .into_response(),
        "api/2/search" => {
            let of = |key: &str, ty: &str, status: &str| {
                json!({"id": key, "key": key, "fields": {"summary": key, "issuetype": {"name": ty},
                       "status": {"name": status},
                       "comment": {"comments": [{"created": "2026-12-01T10:00:00.000+0300",
                           "author": {"name": "ayla"}, "body": format!("About {key}")}]}}})
            };
            let status = w.status.clone();
            let all = [of("P-1", "Test", "Open"), of("P-5", "NCR", &status)];
            let query = uri.query().unwrap_or_default();
            let found: Vec<&Value> = all
                .iter()
                .filter(|i| query.contains(i["key"].as_str().unwrap()))
                .collect();
            Json(json!({"total": found.len(), "issues": found})).into_response()
        }
        "api/2/issue/P-5/transitions" if get => {
            let mut all = vec![
                json!({"id": "7", "name": "Verify", "to": {"name": "Verified", "statusCategory": {"key": "done"}},
                    "fields": {"resolution": {"required": true, "name": "Resolution", "schema": {"type": "resolution"},
                               "allowedValues": [{"id": "1", "name": "Fixed"}]},
                               "comment": {"required": false, "name": "Comment"},
                               "customfield_21": {"required": false, "name": "Checked by means of", "schema": {"type": "option"},
                                   "allowedValues": [{"id": "31", "value": "Test"}]},
                               "attachment": {"required": false, "name": "Attachment"}}}),
                json!({"id": "8", "name": "Reopen", "to": {"name": "Resolved"}, "fields": {}}),
            ];
            all.retain(|t| t["to"]["name"] != w.status.as_str());
            Json(json!({ "transitions": all })).into_response()
        }
        "api/2/issue/P-5/transitions" => {
            if sent["transition"]["id"] == "7" && sent["fields"]["resolution"]["id"] != "1" {
                return StatusCode::BAD_REQUEST.into_response();
            }
            // rules of the workflow, of which the fields say nothing
            let mut errors = serde_json::Map::new();
            if w.strict && sent["fields"]["customfield_21"]["id"] != "31" {
                errors.insert("customfield_21".into(), json!("Checked by means of is required."));
            }
            if w.strict && w.revision.is_empty() {
                errors.insert("customfield_22".into(), json!("Checked in is required."));
            }
            if w.strict && sent["update"]["comment"][0]["add"]["body"] != "Passed" {
                errors.insert("comment".into(), json!("A comment is required."));
            }
            if sent["transition"]["id"] == "7" && !errors.is_empty() {
                let e = json!({"errorMessages": [], "errors": errors});
                return (StatusCode::BAD_REQUEST, Json(e)).into_response();
            }
            w.status = match sent["transition"]["id"].as_str() {
                Some("7") => "Verified".into(),
                _ => "Resolved".into(),
            };
            done
        }
        "api/2/issue/P-5/editmeta" => Json(json!({"fields": {
            "customfield_22": {"required": false, "name": "Checked in", "schema": {"type": "string"}},
        }}))
        .into_response(),
        "api/2/issue/P-5" if !get => {
            w.revision = sent["fields"]["customfield_22"].as_str().unwrap().into();
            done
        }
        "api/2/issue/P-9" if get => {
            Json(json!({"key": "P-9", "fields": {"customfield_9": w.plan_of}})).into_response()
        }
        "api/2/issue/P-9" => {
            let Some(plans) = sent["fields"]["customfield_9"].as_array() else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if w.plan_stays {
                return done;
            }
            w.plan_of = plans.iter().map(|p| p.as_str().unwrap().into()).collect();
            done
        }
        "raven/1.0/api/testplan/P-8/test" if get => {
            let all: Vec<Value> = w.plan_tests.iter().map(|k| json!({"key": k})).collect();
            Json(all).into_response()
        }
        "raven/1.0/api/testplan/P-8/test" => {
            let new = sent["add"].as_array().unwrap();
            w.plan_tests
                .extend(new.iter().map(|k| k.as_str().unwrap().to_string()));
            Json(json!([])).into_response()
        }
        "pat/latest/tokens" => match &w.tokens {
            Some(t) => Json(t.clone()).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn step(action: &str) -> TestStep {
    TestStep {
        action: action.into(),
        data: String::new(),
        expected: "ok".into(),
    }
}

async fn up() -> (Arc<dyn JiraApi>, Arc<Store>, W) {
    let one = |id: u64, a: &str| (id, json!({"id": id, "step": a, "data": "", "result": "ok"}));
    let w = Arc::new(Mutex::new(World {
        steps: [one(1, "Open"), one(2, "Search"), one(3, "Buy")].into(),
        status: "Resolved".into(),
        strict: false,
        revision: String::new(),
        plan_of: vec![],
        plan_tests: vec!["P-1".into()],
        plan_stays: false,
        writes: None,
        tokens: None,
        log: vec![],
    }));
    let app = Router::new().fallback(answer).with_state(w.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field = String::new();
    s.test_steps_mode = "xray".into();
    let store = Arc::new(Store::open(":memory:").unwrap());
    let jira = Audited::wrap(Arc::new(JiraClient::new(&s).unwrap()), store.clone());
    (jira, store, w)
}

fn last_undo(store: &Store, project: &str) -> Value {
    let row = &store.jira_log(project, 1).unwrap()[0];
    let id = row["id"].as_i64().unwrap();
    store.jira_change(id).unwrap().unwrap().1.unwrap()
}

#[tokio::test]
async fn steps_change_in_place_and_come_back() {
    let (jira, store, w) = up().await;
    let old = jira.test_steps("P-1").await.unwrap();
    let new = [step("Open"), step("Buy two")];
    let how = jira.replace_steps("P-1", &new).await.unwrap();
    assert_eq!(how, Some("xray"));
    assert_eq!(jira.test_steps("P-1").await.unwrap(), new);
    // two writes: one step changed, one taken out; the first keeps its id and attachments
    assert_eq!(w.lock().unwrap().log.len(), 2);
    let u = last_undo(&store, "P");
    undo(jira.as_ref(), &u).await.unwrap();
    assert_eq!(jira.test_steps("P-1").await.unwrap(), old);
    // changed by somebody else since: not undone
    let e = undo(jira.as_ref(), &u).await.unwrap_err();
    assert!(e.to_string().contains("changed again since"), "{e}");
}

#[tokio::test]
async fn steps_written_in_part_are_told_and_can_be_put_back() {
    let (jira, store, w) = up().await;
    let old = jira.test_steps("P-1").await.unwrap();
    w.lock().unwrap().writes = Some(1);
    let new = [step("Open A"), step("Search B"), step("Buy")];
    let e = jira.replace_steps("P-1", &new).await.unwrap_err();
    assert!(format!("{e:#}").contains("only 1 of 2 changes"), "{e:#}");
    w.lock().unwrap().writes = None;
    undo(jira.as_ref(), &last_undo(&store, "P")).await.unwrap();
    assert_eq!(jira.test_steps("P-1").await.unwrap(), old);
    // a step that runs another test has no text: it must stay
    let called = json!({"id": 9, "callTestIssueKey": "P-2"});
    w.lock().unwrap().steps.insert(9, called);
    let e = jira.replace_steps("P-1", &new).await.unwrap_err();
    assert!(format!("{e:#}").contains("cannot be written"), "{e:#}");
    w.lock().unwrap().steps.remove(&9);
    // refused at once: nothing to undo
    let n = store.jira_log("P", 100).unwrap().len();
    w.lock().unwrap().writes = Some(0);
    let e = jira.replace_steps("P-1", &new).await.unwrap_err();
    assert!(format!("{e:#}").contains("were not changed"), "{e:#}");
    assert_eq!(store.jira_log("P", 100).unwrap().len(), n);
}

fn analyzer(jira: &Arc<dyn JiraApi>, store: &Arc<Store>) -> Analyzer {
    Analyzer {
        s: Settings {
            dry_run: false,
            jira_deployment: JiraDeployment::Server,
            ..Settings::demo()
        },
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: store.clone(),
        embedder: None,
    }
}

/// A rule of the workflow asks for fields that Jira does not name before: the app asks for them,
/// one of them not even on the screen of the change, and the next time from the start.
#[tokio::test]
async fn a_status_changes_with_what_a_rule_of_the_workflow_asks_for() {
    let (jira, store, w) = up().await;
    w.lock().unwrap().strict = true;
    let a = analyzer(&jira, &store);
    let ids = |v: &Value| -> Vec<String> {
        let l = v.as_array().unwrap().iter();
        l.map(|f| f["id"].as_str().unwrap().to_string()).collect()
    };
    let now = a.status_changes("P-5").await.unwrap();
    assert_eq!(ids(&now["changes"][0]["fields"]), ["resolution"]);
    assert_eq!(
        ids(&now["changes"][0]["more"]),
        ["comment", "customfield_21"]
    );
    let fields = json!({"resolution": "1"});
    let r = a.change_status_of("P-5", "7", fields.as_object().unwrap());
    let r = r.await.unwrap();
    assert_eq!(
        ids(&r["needs"]),
        ["comment", "customfield_21", "customfield_22"],
        "{r}"
    );
    assert_eq!(r["needs"][0]["widget"], "area");
    assert_eq!(r["needs"][1]["widget"], "select");
    assert!(r["said"]
        .as_str()
        .unwrap()
        .contains("Checked in is required"));
    assert_eq!(w.lock().unwrap().status, "Resolved");
    // asked for from the start now
    let now = a.status_changes("P-5").await.unwrap();
    let all = &now["changes"][0]["fields"];
    let want = ["resolution", "comment", "customfield_21", "customfield_22"];
    assert_eq!(ids(all), want);
    assert_eq!(
        (&all[0]["must"], &all[1]["must"]),
        (&json!(true), &json!(false))
    );
    let fields = json!({"resolution": "1", "comment": "Passed", "customfield_21": "31", "customfield_22": "2.4"});
    let r = a.change_status_of("P-5", "7", fields.as_object().unwrap());
    assert_eq!(r.await.unwrap()["status"], "Verified");
    let w = w.lock().unwrap();
    assert_eq!(
        (w.status.as_str(), w.revision.as_str()),
        ("Verified", "2.4")
    );
}

#[tokio::test]
async fn a_status_changes_with_what_jira_requires() {
    let (jira, store, _) = up().await;
    let a = analyzer(&jira, &store);
    let now = a.status_changes("P-5").await.unwrap();
    assert_eq!(now["status"], "Resolved");
    assert_eq!(now["changes"].as_array().unwrap().len(), 1);
    let way = &now["changes"][0];
    assert_eq!(
        (&way["to"], &way["done"]),
        (&json!("Verified"), &json!(true))
    );
    assert_eq!(way["fields"].as_array().unwrap().len(), 1);
    assert_eq!(way["fields"][0]["widget"], "select");
    let none = Default::default();
    let e = a.change_status_of("P-5", "7", &none).await.unwrap_err();
    assert!(e.to_string().contains("Resolution"), "{e}");
    let fields = json!({"resolution": "1"});
    let r = a.change_status_of("P-5", "7", fields.as_object().unwrap());
    assert_eq!(r.await.unwrap()["status"], "Verified");
    let row = &store.jira_log("P", 1).unwrap()[0];
    assert_eq!(row["detail"], "Resolved → Verified");
    let said = undo(jira.as_ref(), &last_undo(&store, "P")).await.unwrap();
    assert_eq!(said, "P-5: status back to Resolved");
    // Jira does not offer that change any more
    let e = a.change_status_of("P-5", "8", &none).await.unwrap_err();
    assert!(e.to_string().contains("does not offer"), "{e}");
}

#[tokio::test]
async fn plans_comments_and_the_token_are_read_and_written() {
    let (jira, _, w) = up().await;
    jira.add_to_plan("P-9", "P-8").await.unwrap();
    assert_eq!(w.lock().unwrap().plan_of, ["P-8"]);
    assert_eq!(jira.plan_tests("P-8").await.unwrap().unwrap(), ["P-1"]);
    jira.add_tests_to_plan("P-8", &["P-2".into()])
        .await
        .unwrap();
    assert_eq!(w.lock().unwrap().plan_tests, ["P-1", "P-2"]);

    // P-80 is not P-8
    w.lock().unwrap().plan_of = vec!["P-80".into()];
    w.lock().unwrap().plan_stays = true;
    let e = jira.add_to_plan("P-9", "P-8").await.unwrap_err();
    assert!(e.to_string().contains("does not show P-8"), "{e}");

    let c = jira.comments(&["P-1".into(), "P-5".into()]).await.unwrap();
    assert_eq!(c["P-5"][0].text, "About P-5");
    assert_eq!(c.len(), 2);

    // a Jira that has no such page, and one that has
    assert_eq!(jira.token_ends().await.unwrap(), None);
    w.lock().unwrap().tokens =
        Some(json!([{"id": 1, "expiringAt": "2027-01-04T12:00:00.000+0300"}]));
    let end = jira.token_ends().await.unwrap();
    assert_eq!(end.as_deref(), Some("2027-01-04T09:00:00Z"));
}

fn demo(jira: Arc<DemoJira>, more: impl Fn(&mut Settings)) -> Analyzer {
    let mut s = Settings::demo();
    s.dry_run = false;
    more(&mut s);
    let store = Arc::new(Store::open(":memory:").unwrap());
    Analyzer {
        s,
        jira: Audited::wrap(jira, store.clone()),
        ai: Arc::new(DemoAi),
        store,
        embedder: None,
    }
}

#[tokio::test]
async fn an_execution_goes_into_a_plan_with_its_tests() {
    let jira = Arc::new(DemoJira::default());
    let a = demo(jira.clone(), |_| {});
    let plan = a.open_plans("SHOP").await.unwrap()[0]["key"].clone();
    let plan = plan.as_str().unwrap();
    for i in jira.issues.lock().unwrap().iter_mut() {
        if i.key == plan {
            i.links.retain(|l| l.key != "SHOP-105");
        }
    }
    let before = jira.plan_tests(plan).await.unwrap().unwrap();
    let all = ["SHOP-101", "SHOP-102", "SHOP-103", "SHOP-104", "SHOP-105"].map(String::from);
    let new = all.iter().filter(|t| !before.contains(t)).count();
    assert!(new > 0);
    let choose = |plan: &str| jira_test_assistant::release::ExecChoices {
        plan: plan.into(),
        ..Default::default()
    };
    let more = choose(plan);
    let r = a.create_execution("SHOP", "2.4", "Regression", &all, &more);
    let r = r.await.unwrap();
    assert_eq!(r["plan"], json!({"key": plan, "tests_added": new}));
    assert_eq!(r["plan_error"], Value::Null);
    let there = jira.plan_tests(plan).await.unwrap().unwrap();
    assert!(all.iter().all(|t| there.contains(t)));
    // a plan that does not take it is said; the execution is there
    let more = choose("SHOP-9999");
    let r = a.create_execution("SHOP", "2.4", "Regression 2", &all, &more);
    let r = r.await.unwrap();
    assert!(r["key"].is_string() && r["plan_error"].is_string(), "{r}");
}

#[tokio::test]
async fn a_test_follows_its_changed_story() {
    let jira = Arc::new(DemoJira::default());
    let a = demo(jira.clone(), |_| {});
    a.run("SHOP").await.unwrap();
    for i in jira.issues.lock().unwrap().iter_mut() {
        if i.key == "SHOP-2" {
            i.acceptance_criteria = i.acceptance_criteria.replace("5 failed", "3 failed");
            i.updated = "2026-12-01T09:00:00.000+0000".into();
        }
    }
    a.run("SHOP").await.unwrap();
    let p = a.propose_test_update("SHOP", "SHOP-102", "SHOP-2", true);
    let p = p.await.unwrap();
    assert_eq!(
        (&p["needed"], &p["in_description"]),
        (&json!(true), &json!(true))
    );
    let of = |k: &str| -> Vec<TestStep> { serde_json::from_value(p[k].clone()).unwrap() };
    let (was, new) = (of("steps"), of("proposed"));
    assert!(new.last().unwrap().action.contains("3 failed"), "{p}");
    let r = a.update_test("SHOP", "SHOP-102", &was, new.clone()).await;
    assert_eq!(r.unwrap()["in"], "description");
    assert_eq!(a.steps_of("SHOP-102").await.unwrap().1, new);
    // the user saw other steps than those there now: nothing is written
    let e = a.update_test("SHOP", "SHOP-102", &was, was.clone()).await;
    assert!(e.unwrap_err().to_string().contains("meanwhile"));
    undo(a.jira.as_ref(), &last_undo(&a.store, "SHOP"))
        .await
        .unwrap();
    assert_eq!(a.steps_of("SHOP-102").await.unwrap().1, was);
    // by hand, without the AI
    let p = a.propose_test_update("SHOP", "SHOP-102", "SHOP-2", false);
    let p = p.await.unwrap();
    assert_eq!(p["proposed"], p["steps"]);
}

#[tokio::test]
async fn comments_count_in_the_analysis_until_switched_off() {
    let jira = Arc::new(DemoJira::default());
    let text = "Decided in the meeting: the lock lasts 15 minutes.";
    jira.comments
        .lock()
        .unwrap()
        .push(("SHOP-2".into(), text.into()));
    let a = demo(jira.clone(), |_| {});
    let reqs = a.fetch("SHOP").await.unwrap().0;
    let c = a.story_comments("SHOP", &reqs).await.unwrap();
    assert_eq!(c.len(), 1);
    assert!(c["SHOP-2"][0].ends_with(text));
    // the AI is told about them with their story
    struct Heard(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl jira_test_assistant::ai::Ai for Heard {
        async fn complete(&self, s: &str, u: &str, f: Option<&Value>) -> anyhow::Result<String> {
            self.0.lock().unwrap().push(u.to_string());
            DemoAi.complete(s, u, f).await
        }
    }
    let ai = Arc::new(Heard(Mutex::new(vec![])));
    let mut b = demo(jira.clone(), |_| {});
    b.ai = ai.clone();
    b.run("SHOP").await.unwrap();
    assert!(ai.0.lock().unwrap().iter().any(|p| p.contains(text)));
    let off = demo(jira, |s| s.story_comments = false);
    assert!(off.story_comments("SHOP", &reqs).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_refused_link_is_made_later() {
    let jira = Arc::new(DemoJira::default());
    let a = demo(jira.clone(), |_| {});
    let t = serde_json::from_value(json!({"title": "Lock after three", "covers": "SHOP-2",
        "also_covers": ["SHOP-3"], "steps": [{"action": "Open", "expected": "Shown"}]}));
    let id = a.store.add_draft("SHOP", &t.unwrap()).unwrap().unwrap();
    a.store.set_status(id, "approved", None, None).unwrap();
    // the demo names its new issues one after the other
    let key = {
        let n = jira
            .create_issue("SHOP", "Task", "x", "", &[], None)
            .await
            .unwrap();
        format!("SHOP-{}", n[5..].parse::<u32>().unwrap() + 1)
    };
    jira.refused.lock().unwrap().push(format!("{key} > SHOP-2"));
    publish("SHOP", &a.s, a.jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    let d = || a.store.get_draft(id).unwrap().unwrap();
    assert!(
        d().note.unwrap().contains("link failed: "),
        "{:?}",
        d().note
    );
    let r = link_again(a.jira.as_ref(), &a.s, &a.store, &d())
        .await
        .unwrap();
    assert_eq!(
        (&r["there"], &r["failed"][0]["key"]),
        (&json!(["SHOP-3"]), &json!("SHOP-2"))
    );
    assert!(d().note.unwrap().contains("link to SHOP-2 failed: "));
    jira.refused.lock().unwrap().clear();
    let r = link_again(a.jira.as_ref(), &a.s, &a.store, &d())
        .await
        .unwrap();
    assert_eq!(
        (&r["linked"], &r["failed"]),
        (&json!(["SHOP-2"]), &json!([]))
    );
    assert!(!d().note.unwrap_or_default().contains("failed"));
}

#[tokio::test]
async fn a_report_without_the_ai() {
    struct Down;
    #[async_trait::async_trait]
    impl jira_test_assistant::ai::Ai for Down {
        async fn complete(&self, _: &str, _: &str, _: Option<&Value>) -> anyhow::Result<String> {
            anyhow::bail!("the AI server is down")
        }
    }
    let mut a = demo(Arc::new(DemoJira::default()), |_| {});
    a.ai = Arc::new(Down);
    let mut r = BugRequest {
        test: "SHOP-103".into(),
        actual: "The session is still open after the logout. The cart is shown.".into(),
        ..Default::default()
    };
    assert!(a.draft_bug("SHOP", &r).await.is_err());
    r.manual = true;
    let d = a.draft_bug("SHOP", &r).await.unwrap();
    let report = &d["draft"];
    assert_eq!(
        report["summary"],
        "The session is still open after the logout"
    );
    assert_eq!(report["actual"], r.actual);
    assert!(!report["steps"].as_array().unwrap().is_empty(), "{d}");
    assert_eq!((&d["manual"], &d["filled"]), (&json!(true), &json!([])));
    assert_eq!(d["with_embeddings"], false);
}

/// Every NCR linked to an execution is listed, whichever way it is linked, also where a link rule
/// lets only one way count, and also when it is linked to one of its tests.
#[tokio::test]
async fn an_execution_lists_all_its_ncrs() {
    use jira_test_assistant::linkrules::LinkRule;
    let jira = Arc::new(DemoJira::default());
    let a = demo(jira.clone(), |_| {});
    let mut keys = vec![];
    for (n, back) in [("First", false), ("Second", true)] {
        let b = json!({"test": "SHOP-103", "issue_type": "NCR", "summary": n});
        let made = a
            .create_bug("SHOP", &serde_json::from_value(b).unwrap())
            .await;
        let key = made.unwrap()["key"].as_str().unwrap().to_string();
        match back {
            true => jira.link("SHOP-401", &key, "Problem").await.unwrap(),
            false => jira.link(&key, "SHOP-401", "Problem").await.unwrap(),
        }
        keys.push(key);
    }
    let rule: LinkRule = serde_json::from_value(json!({"from": ["NCR"], "to": ["Test Execution"],
        "link": "Problem", "direction": "outward", "phrase": "is created by", "case": "found",
        "strict": true}))
    .unwrap();
    let s = Settings {
        link_rules: vec![rule],
        ..a.s.clone()
    };
    let mut a = a;
    a.jira = jira_test_assistant::jira_cache::Cached::with_rules(jira, &s);
    a.s = s;
    let today = jira_test_assistant::dates::today();
    let x = a.execution_detail("SHOP", "SHOP-401", today).await.unwrap();
    let Ok(x) = x else { panic!("not read") };
    for k in &keys {
        let own = x["defects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["key"] == k.as_str());
        assert_eq!(own.unwrap()["tests"], json!(["SHOP-103"]), "{x}");
    }
}

/// The assignee is the one that was chosen; "nobody" also takes away the one Jira set by itself.
#[tokio::test]
async fn a_report_goes_to_the_person_chosen() {
    let jira = Arc::new(DemoJira::default());
    let a = demo(jira.clone(), |_| {});
    let who = |s: &str, id: &str, name: &str| {
        serde_json::from_value::<jira_test_assistant::bugs::NewBug>(json!({
            "test": "SHOP-103", "issue_type": "NCR", "summary": s,
            "assignee": {"id": id, "name": name}}))
        .unwrap()
    };
    for (s, id, name) in [("First", "mehmet.kaya", "Mehmet Kaya"), ("Second", "", "")] {
        let made = a.create_bug("SHOP", &who(s, id, name)).await.unwrap();
        assert_eq!(made["warnings"], json!([]));
        let q = format!("key in ({})", made["key"].as_str().unwrap());
        let found = jira.search(&q, 1).await.unwrap();
        assert_eq!(found[0].assignee_id, id);
    }
}

/// An issue noticed in a test that passed: minor, and nothing says that the test failed.
#[tokio::test]
async fn an_ncr_on_a_test_that_passed() {
    let a = demo(Arc::new(DemoJira::default()), |_| {});
    let r = BugRequest {
        test: "SHOP-103".into(),
        actual: "The logout works, but the page flickers.".into(),
        passed: true,
        manual: true,
        ..Default::default()
    };
    let d = a.draft_bug("SHOP", &r).await.unwrap();
    assert_eq!(d["passed"], true);
    let all = d["severities"].as_array().unwrap();
    assert!(!all.is_empty() && d["draft"]["severity"] != all[0], "{d}");
    assert!(!d["draft"]["severity"].as_str().unwrap().is_empty());
    // what the test expected was met
    assert_eq!(d["draft"]["expected"], "");
    // also where the AI judges it like a failure
    let r = BugRequest { manual: false, ..r };
    let d = a.draft_bug("SHOP", &r).await.unwrap();
    let all = d["severities"].as_array().unwrap();
    assert_ne!(d["draft"]["severity"], all[0], "{d}");
    assert_eq!(d["draft"]["priority"], "");
}
