//! A company's Jira with its own screens, priorities and field names, that fails now and then.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::audit::Audited;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{FieldChange, JiraApi, JiraClient, NewIssue};
use jira_test_assistant::models::TestStep;
use jira_test_assistant::new_issue::Kind;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// What this Jira is like, and what was asked of it.
#[derive(Default)]
struct World {
    fields: Value,
    /// Field ids on the create screen; None: Jira does not show it.
    screen: Option<Vec<&'static str>>,
    priorities: Vec<&'static str>,
    /// More about these fields of the create screen, by id.
    details: Value,
    /// How Xray takes the steps in customfield_5 of a new test: "4" or "3" (the format of that
    /// version), "none" (it says nothing and has none), "crash" (Jira fails), "crash after"
    /// (Jira fails after it created the test).
    xray: &'static str,
    /// Issues by key, as Jira sends them.
    issues: HashMap<String, Value>,
    /// Old key -> new key.
    moved: HashMap<String, String>,
    steps: Vec<Value>,
    /// Adding a step fails once there are so many.
    step_limit: Option<usize>,
    steps_stay: bool,
    /// Statuses the next answers have: (part of the request, status, whether it is done all the same).
    trouble: Vec<(&'static str, u16, bool)>,
    /// Xray's own maximum per page, and the runs.
    page: usize,
    runs: usize,
    boards: usize,
    log: Vec<String>,
}

type W = Arc<Mutex<World>>;

fn issue(key: &str, fields: Value) -> Value {
    let mut f = json!({"summary": key, "issuetype": {"name": "Story"}, "status": {"name": "Open"}});
    for (k, v) in fields.as_object().unwrap() {
        f[k] = v.clone();
    }
    json!({"id": key, "key": key, "fields": f})
}

fn refuse(errors: Value) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "errors": errors }))).into_response()
}

async fn answer(
    State(w): State<W>,
    method: Method,
    uri: Uri,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let mut w = w.lock().unwrap();
    let path = uri.path().to_string();
    let line = format!("{method} {path}");
    w.log.push(line.clone());
    let at = w.trouble.iter().position(|(p, ..)| line.contains(p));
    let fails = at.map(|i| w.trouble.remove(i));
    if let Some((_, status, done)) = fails {
        if status == 0 {
            // the connection breaks in the middle of the answer
            let half: Vec<Result<Bytes, std::io::Error>> =
                vec![Ok("{\"iss".into()), Err(std::io::Error::other("reset"))];
            return Body::from_stream(futures::stream::iter(half)).into_response();
        }
        if done {
            act(&mut w, &method, &path, &q, &body);
        }
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    act(&mut w, &method, &path, &q, &body)
}

fn act(
    w: &mut World,
    method: &Method,
    path: &str,
    q: &HashMap<String, String>,
    body: &Bytes,
) -> Response {
    let sent: Value = serde_json::from_slice(body).unwrap_or_default();
    let n = |k: &str, d: usize| q.get(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    let last = path.rsplit('/').next().unwrap().to_string();
    let get = method == Method::GET;
    let known = |w: &World, id: &str| w.screen.as_ref().is_none_or(|s| s.contains(&id));
    match path.strip_prefix("/rest/").unwrap() {
        "api/2/field" => Json(w.fields.clone()).into_response(),
        "api/2/priority" => {
            let all: Vec<Value> = w.priorities.iter().map(|p| json!({ "name": p })).collect();
            Json(all).into_response()
        }
        "api/2/project/P" => {
            Json(json!({"issueTypes": [{"id": "1", "name": "Test"}]})).into_response()
        }
        p if p.starts_with("api/2/issue/createmeta/") => match &w.screen {
            None => StatusCode::NOT_FOUND.into_response(),
            Some(ids) => {
                let one = |id: &&str| {
                    let values: Vec<Value> = match *id {
                        "priority" => w.priorities.iter().map(|p| json!({ "name": p })).collect(),
                        _ => vec![],
                    };
                    let mut f = json!({"fieldId": id, "required": false, "allowedValues": values});
                    for (k, v) in w.details[*id].as_object().into_iter().flatten() {
                        f[k] = v.clone();
                    }
                    f
                };
                let all: Vec<Value> = ids.iter().map(one).collect();
                Json(json!({"values": all, "isLast": true})).into_response()
            }
        },
        "api/2/issue" => {
            let mut errors = serde_json::Map::new();
            for (id, v) in sent["fields"].as_object().unwrap() {
                let always = ["project", "issuetype", "summary"].contains(&id.as_str());
                if !always && !known(w, id) {
                    let why = format!("Field '{id}' cannot be set. It is not on the screen.");
                    errors.insert(id.clone(), json!(why));
                } else if id == "priority" && !w.priorities.iter().any(|p| v["name"] == *p) {
                    errors.insert(id.clone(), json!("The priority selected is invalid."));
                }
            }
            for (id, f) in w.details.as_object().into_iter().flatten() {
                if f["required"] == true && sent["fields"].get(id).is_none() {
                    let why = format!("{} is required.", f["name"].as_str().unwrap());
                    errors.insert(id.clone(), json!(why));
                }
            }
            let steps = &sent["fields"]["customfield_5"]["steps"];
            let v4 = steps[0].get("fields").is_some();
            match w.xray {
                "4" | "3" if steps.is_array() && v4 != (w.xray == "4") => {
                    errors.insert("customfield_5".into(), json!("Steps in a wrong format"));
                }
                "crash" if steps.is_array() => {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                _ => {}
            }
            if !errors.is_empty() {
                return refuse(Value::Object(errors));
            }
            if ["4", "3", "crash after"].contains(&w.xray) && steps.is_array() {
                w.steps = steps.as_array().unwrap().iter().enumerate()
                    .map(|(i, s)| match v4 {
                        true => json!({"id": i, "step": s["fields"]["Action"], "result": s["fields"]["Expected Result"]}),
                        false => json!({"id": i, "step": s["step"], "result": s["result"]}),
                    })
                    .collect();
            }
            let key = format!("P-{}", 100 + w.issues.len());
            let mut new = issue(&key, sent["fields"].clone());
            new["fields"]["issuetype"] = json!({"name": "Test"});
            new["fields"]["created"] = json!(jiff::Timestamp::now().to_string());
            w.issues.insert(key.clone(), new);
            if w.xray == "crash after" && steps.is_array() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (StatusCode::CREATED, Json(json!({ "key": key }))).into_response()
        }
        "api/2/search" => {
            let jql = &q["jql"];
            let mut found: Vec<Value> = match jql.strip_prefix("key in (") {
                Some(rest) => rest
                    .split(')')
                    .next()
                    .unwrap()
                    .split(',')
                    .map(str::trim)
                    .filter_map(|k| w.issues.get(w.moved.get(k).map_or(k, |n| n.as_str())))
                    .cloned()
                    .collect(),
                None => w.issues.values().cloned().collect(),
            };
            found.sort_by_key(|i| i["key"].to_string());
            Json(json!({"total": found.len(), "issues": found})).into_response()
        }
        p if p.ends_with("/editmeta") => {
            let ids = ["customfield_2"].map(|i| (i.to_string(), json!({})));
            let fields: serde_json::Map<String, Value> = ids.into_iter().collect();
            Json(json!({ "fields": fields })).into_response()
        }
        p if p.starts_with("api/2/issue/") => {
            let key = w.moved.get(&last).cloned().unwrap_or(last);
            let Some(i) = w.issues.get_mut(&key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if get {
                return Json(i.clone()).into_response();
            }
            for (k, v) in sent["fields"].as_object().unwrap() {
                i["fields"][k] = v.clone();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        p if p.ends_with("/step") => {
            if get {
                return Json(json!(w.steps)).into_response();
            }
            if w.step_limit.is_some_and(|l| w.steps.len() >= l) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let id = w.steps.len() + 1;
            w.steps
                .push(json!({"id": id, "step": sent["step"], "result": sent["result"]}));
            Json(json!({ "id": id })).into_response()
        }
        p if p.contains("/step/") => {
            if w.steps_stay {
                return StatusCode::FORBIDDEN.into_response();
            }
            w.steps.retain(|s| s["id"].as_u64() != last.parse().ok());
            StatusCode::NO_CONTENT.into_response()
        }
        "raven/1.0/testruns" => {
            let limit = n("limit", w.page).min(w.page);
            let from = (n("page", 1) - 1) * limit;
            let run =
                |i| json!({"testKey": format!("T-{i}"), "finishedOnIso": "2026-12-01T10:00:00Z"});
            let page: Vec<Value> = (0..w.runs).skip(from).take(limit).map(run).collect();
            // where the list ends Xray says so in words, not with an empty list
            if page.is_empty() {
                return "The search did not return any execution results or you do not have permissions to view them.".into_response();
            }
            Json(page).into_response()
        }
        "agile/1.0/board" => {
            let at = n("startAt", 0);
            let one = |i| json!({"id": i, "name": format!("Board {i}"), "type": "scrum"});
            let page: Vec<Value> = (0..w.boards).skip(at).take(50).map(one).collect();
            let last = at + page.len() >= w.boards;
            Json(json!({"values": page, "isLast": last})).into_response()
        }
        p if p.starts_with("agile/1.0/board/") => {
            let board: u64 = p.split('/').nth(3).unwrap().parse().unwrap();
            let own = json!([{"id": 1000 + board, "name": format!("S{board}"), "state": "active"}]);
            let open = q["state"] == "active,future";
            Json(json!({"values": if open { own } else { json!([]) }, "isLast": true}))
                .into_response()
        }
        p if p.starts_with("api/2/issueLink/") => StatusCode::NO_CONTENT.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn up(w: World) -> (JiraClient, W) {
    let w = Arc::new(Mutex::new(w));
    let app = Router::new().fallback(answer).with_state(w.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.severity_field = "Severity".into();
    s.test_steps_mode = "xray".into();
    s.test_set_mode = "links".into();
    s.test_link_type = "Tests".into();
    (JiraClient::new(&s).unwrap(), w)
}

const SCREEN: [&str; 4] = ["summary", "description", "priority", "customfield_2"];

fn asked(w: &W, what: &str) -> usize {
    let w = w.lock().unwrap();
    w.log.iter().filter(|l| l.contains(what)).count()
}

fn steps(n: usize) -> Vec<TestStep> {
    (1..=n)
        .map(|i| TestStep {
            action: format!("Step {i}"),
            data: String::new(),
            expected: "ok".into(),
        })
        .collect()
}

fn test(summary: &str) -> NewIssue {
    NewIssue {
        project: "P".into(),
        issue_type: "Test".into(),
        summary: summary.into(),
        description: "d".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_new_issue_follows_the_projects_screen_and_priorities() {
    let labels = ["ai-generated".to_string()];
    for screen in [Some(SCREEN.to_vec()), None] {
        let shown = screen.is_some();
        let (j, w) = up(World {
            screen,
            priorities: vec!["Blocker", "Critical", "Major", "Minor"],
            fields: json!([]),
            ..Default::default()
        })
        .await;
        let new = NewIssue {
            labels: labels.to_vec(),
            priority: Some("High".into()),
            ..test("Login")
        };
        let made = j.create(&new).await.unwrap();
        let (key, not_set) = (made.key.clone(), made.warnings());
        assert!(not_set.is_empty(), "{not_set:?}");
        let w = w.lock().unwrap();
        let f = &w.issues[&key]["fields"];
        // the second highest of this project; the labels by an edit, or with the issue
        assert_eq!(f["priority"]["name"], "Critical");
        assert_eq!(f["labels"], json!(labels));
        let posts = w.log.iter().filter(|l| *l == "POST /rest/api/2/issue");
        assert_eq!(posts.count(), 1, "right the first time");
        let edited = w.log.iter().any(|l| l.starts_with("PUT"));
        assert_eq!(edited, shown);
    }
}

#[tokio::test]
async fn what_cannot_be_set_at_all_is_said() {
    let (j, w) = up(World {
        screen: Some(SCREEN.to_vec()),
        priorities: vec!["Blocker", "Critical"],
        fields: json!([]),
        trouble: vec![("PUT /rest/api/2/issue/", 400, false)],
        ..Default::default()
    })
    .await;
    let labels = ["a".to_string()];
    let new = NewIssue {
        labels: labels.to_vec(),
        priority: Some("Acil".into()),
        ..test("Login")
    };
    let made = j.create(&new).await.unwrap();
    let (key, mut not_set) = (made.key.clone(), made.warnings());
    not_set.sort();
    assert_eq!(
        not_set,
        [
            "labels not set: this field is not on Jira's screens for Test",
            "priority not set: The priority selected is invalid."
        ]
        .map(String::from)[..not_set.len()]
    );
    assert!(w.lock().unwrap().issues.contains_key(&key));
}

#[tokio::test]
async fn half_written_steps_are_taken_out_again() {
    let (j, w) = up(World {
        step_limit: Some(2),
        ..Default::default()
    })
    .await;
    let e = j.add_test_steps("P-1", &steps(3)).await.unwrap_err();
    assert!(format!("{e:#}").contains("the test steps could not be written"));
    assert!(w.lock().unwrap().steps.is_empty());
    // where they cannot be taken out, it is said
    w.lock().unwrap().steps_stay = true;
    let e = j.add_test_steps("P-1", &steps(3)).await.unwrap_err();
    assert!(
        format!("{e:#}").contains("only 2 of 3 test steps were written"),
        "{e:#}"
    );
}

#[tokio::test]
async fn one_issue_when_jira_is_busy() {
    let store = || Arc::new(Store::open(":memory:").unwrap());
    let make = async |created: bool| {
        let (j, w) = up(World {
            fields: json!([]),
            trouble: vec![("POST /rest/api/2/issue", 503, created)],
            ..Default::default()
        })
        .await;
        let j = Audited::wrap(Arc::new(j), store());
        let key = j.create_issue("P", "Test", "Login", "d", &[], None).await;
        let n = w.lock().unwrap().issues.len();
        (key.unwrap(), n, asked(&w, "POST /rest/api/2/issue"))
    };
    let (done, not) = tokio::join!(make(true), make(false));
    // made behind the 503: found, not made again
    assert_eq!(done, ("P-100".to_string(), 1, 1));
    // not made: tried once more
    assert_eq!(not, ("P-100".to_string(), 1, 2));
}

#[tokio::test]
async fn one_failed_page_is_read_again() {
    for status in [502, 504, 503, 0] {
        let (j, w) = up(World {
            fields: json!([]),
            issues: [("P-1".to_string(), issue("P-1", json!({})))].into(),
            trouble: vec![("/search", status, false)],
            ..Default::default()
        })
        .await;
        let found = j.search("project = P", 10).await;
        assert_eq!(found.unwrap().len(), 1, "after {status}");
        assert_eq!(asked(&w, "/search"), 2);
    }
    // a failure that stays is said soon
    let (j, w) = up(World {
        fields: json!([]),
        trouble: vec![("/search", 502, false); 9],
        ..Default::default()
    })
    .await;
    assert!(j.search("project = P", 10).await.is_err());
    assert_eq!(asked(&w, "/search"), 3);
}

/// The epic field renamed, and two fields named "Severity": a text nobody fills in, and the list.
#[tokio::test]
async fn fields_are_found_in_a_translated_jira() {
    let epic = "com.pyxis.greenhopper.jira:gh-epic-link";
    let own = json!({"customfield_1": "P-9", "customfield_2": {"value": "1"}});
    let other = json!({"customfield_3": "2"});
    let (j, w) = up(World {
        fields: json!([
            {"id": "customfield_1", "name": "Epik Bağlantısı", "schema": {"type": "any", "custom": epic}},
            {"id": "customfield_3", "name": "Severity", "schema": {"type": "string"}},
            {"id": "customfield_2", "name": "Severity", "schema": {"type": "option"}}]),
        screen: Some(SCREEN.to_vec()),
        priorities: vec!["High"],
        issues: [("P-1", own), ("P-2", other)]
            .map(|(k, f)| (k.to_string(), issue(k, f)))
            .into(),
        ..Default::default()
    })
    .await;
    let found = j.search("project = P", 10).await.unwrap();
    assert_eq!(
        (found[0].parent.as_str(), found[0].severity.as_str()),
        ("P-9", "1")
    );
    assert_eq!(found[1].severity, "2", "from the other field");
    // written to the one on the project's screens
    let severity = FieldChange::Severity("3".into());
    let new = NewIssue {
        fields: vec![severity.clone()],
        ..test("x")
    };
    let made = j.create(&new).await.unwrap();
    let (key, not_set) = (made.key.clone(), made.warnings());
    assert!(not_set.is_empty(), "{not_set:?}");
    j.set_field("P-1", &severity).await.unwrap();
    let w = w.lock().unwrap();
    for k in [key.as_str(), "P-1"] {
        assert_eq!(w.issues[k]["fields"]["customfield_2"]["value"], "3", "{k}");
    }
}

#[tokio::test]
async fn a_moved_issue_is_found_by_its_old_key() {
    let (j, w) = up(World {
        fields: json!([]),
        issues: ["P-1", "NEW-7"]
            .map(|k| (k.to_string(), issue(k, json!({}))))
            .into(),
        moved: [("P-3".to_string(), "NEW-7".to_string())].into(),
        ..Default::default()
    })
    .await;
    let keys = async |jql: &str| -> Vec<(String, String)> {
        let found = j.search(jql, 10).await.unwrap();
        found.into_iter().map(|i| (i.key, i.summary)).collect()
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(keys("key in (P-3)").await, [pair("P-3", "NEW-7")]);
    let mut both = keys("key in (P-1, P-3, NEW-7, P-404)").await;
    both.sort();
    both.dedup();
    let all = [
        pair("NEW-7", "NEW-7"),
        pair("P-1", "P-1"),
        pair("P-3", "NEW-7"),
    ];
    assert_eq!(both, all);
    // a deleted one is asked for once
    keys("key in (P-404)").await;
    assert_eq!(asked(&w, "GET /rest/api/2/issue/P-404"), 1);
}

#[tokio::test]
async fn long_lists_are_read_to_the_end() {
    let (j, _) = up(World {
        page: 100,
        runs: 250,
        boards: 120,
        trouble: vec![("/board/7/sprint", 500, false)],
        ..Default::default()
    })
    .await;
    let dates = j.run_dates("P-1").await.unwrap().unwrap();
    let tests: HashSet<&String> = dates.iter().map(|(t, _)| t).collect();
    assert_eq!(tests.len(), 250);
    let sprints = j.sprints("P").await.unwrap();
    assert_eq!(sprints.len(), 119, "all boards but the one that failed");
}

#[tokio::test]
async fn leaving_a_test_set_keeps_the_other_links() {
    let link = |id: &str, kind: &str, key: &str| json!({"id": id, "type": {"name": kind}, "inwardIssue": {"key": key}});
    let links = json!([
        link("1", "Tests", "T-1"),
        link("2", "Relates", "T-1"),
        link("3", "Relates", "T-2")
    ]);
    let (j, w) = up(World {
        issues: [(
            "P-1".to_string(),
            issue("P-1", json!({ "issuelinks": links })),
        )]
        .into(),
        ..Default::default()
    })
    .await;
    let out = ["T-1", "T-2"].map(String::from);
    j.change_test_set("P-1", &[], &out).await.unwrap();
    let w = w.lock().unwrap();
    let gone: Vec<&str> = w
        .log
        .iter()
        .filter_map(|l| l.strip_prefix("DELETE /rest/api/2/issueLink/"))
        .collect();
    // T-2 is a member by its only link
    assert_eq!(gone, ["1", "3"]);
}

/// A create screen with Xray's fields for the steps and the type of a test.
fn with_xray(xray: &'static str) -> World {
    World {
        screen: Some([&SCREEN[..], &["customfield_4", "customfield_5"]].concat()),
        priorities: vec!["High"],
        fields: json!([]),
        details: json!({
            "customfield_4": {"name": "Test Type", "allowedValues": [{"value": "Manual"}, {"value": "Cucumber"}]},
            "customfield_5": {"name": "Manual Test Steps",
                "schema": {"custom": "com.xpandit.plugins.xray:manual-test-steps-custom-field"}},
        }),
        xray,
        ..Default::default()
    }
}

fn with_steps(summary: &str) -> NewIssue {
    NewIssue {
        description: "with the table".into(),
        without_steps: "short".into(),
        steps: steps(3),
        ..test(summary)
    }
}

#[tokio::test]
async fn the_steps_come_with_the_new_test() {
    for xray in ["4", "3"] {
        let (j, w) = up(with_xray(xray)).await;
        for n in 0..3 {
            let made = j.create(&with_steps(&format!("Test {n}"))).await.unwrap();
            assert_eq!(made.steps, Some("xray"), "Xray {xray}");
            assert!(made.not_set.is_empty(), "{:?}", made.not_set);
            let w = w.lock().unwrap();
            let f = &w.issues[&made.key]["fields"];
            assert_eq!(f["description"], "short");
            assert_eq!(f["customfield_4"]["value"], "Manual");
            assert_eq!(w.steps.len(), 3);
        }
        let w = w.lock().unwrap();
        // the format is found once and looked at once; then a test is one request
        let first = w
            .log
            .iter()
            .position(|l| l == "POST /rest/api/2/issue")
            .unwrap();
        let later = &w.log[first..];
        let tries = if xray == "4" { 3 } else { 4 };
        assert_eq!(
            later.iter().filter(|l| l.starts_with("POST")).count(),
            tries
        );
        assert_eq!(later.len(), tries + 2, "{later:?}");
        assert!(!w
            .log
            .iter()
            .any(|l| l.starts_with("PUT") && l.ends_with("/step")));
    }
}

#[tokio::test]
async fn an_xray_that_does_not_take_the_steps_gets_them_one_by_one() {
    for xray in ["none", "crash", "crash after"] {
        let (j, w) = up(with_xray(xray)).await;
        let store = Arc::new(Store::open(":memory:").unwrap());
        let j = Audited::wrap(Arc::new(j), store);
        let made = j.create(&with_steps("Login")).await.unwrap();
        assert_eq!(
            (made.steps, made.found),
            (None, xray == "crash after"),
            "{xray}"
        );
        assert_eq!(w.lock().unwrap().issues.len(), 1, "{xray}: one test");
        if xray == "crash after" {
            assert_eq!(j.test_steps(&made.key).await.unwrap().len(), 3);
            continue;
        }
        let text = w.lock().unwrap().issues[&made.key]["fields"]["description"].clone();
        assert_eq!(text, "with the table", "{xray}");
        assert_eq!(
            j.add_test_steps(&made.key, &steps(3)).await.unwrap(),
            Some("xray")
        );
        // and it is not tried again
        let before = w.lock().unwrap().log.len();
        assert_eq!(j.create(&with_steps("Logout")).await.unwrap().steps, None);
        assert_eq!(w.lock().unwrap().log.len(), before + 1, "{xray}");
    }
}

#[tokio::test]
async fn required_fields_get_the_values_entered_for_the_project() {
    let mut world = with_xray("4");
    world
        .screen
        .as_mut()
        .unwrap()
        .extend(["customfield_7", "customfield_8"]);
    let team = json!([{"id": "11", "value": "Red"}, {"id": "12", "value": "Blue"}]);
    world.details["customfield_7"] = json!({"name": "Team", "required": true, "allowedValues": team, "schema": {"type": "option"}});
    world.details["customfield_8"] =
        json!({"name": "Phase", "required": false, "schema": {"type": "string"}});
    let (j, w) = up(world).await;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let a = Analyzer {
        s: Settings {
            test_issue_type: "Test".into(),
            ..Settings::demo()
        },
        jira: Audited::wrap(Arc::new(j), store.clone()),
        ai: Arc::new(DemoAi),
        store,
        embedder: None,
    };
    let fields = a.new_issue_fields("P", &[Kind::Test], "").await;
    assert_eq!(fields.len(), 1);
    let f = &fields[0]["fields"];
    assert_eq!(f.as_array().unwrap().len(), 1, "{f}");
    assert_eq!(
        (&f[0]["name"], &f[0]["widget"]),
        (&json!("Team"), &json!("select"))
    );
    assert_eq!(f[0]["input"], Value::Null);
    let e = a.jira.create(&test("Login")).await.unwrap_err();
    assert!(format!("{e:#}").contains("Team is required."), "{e:#}");
    assert!(w.lock().unwrap().issues.is_empty());
    let entered = json!({"customfield_7": "12"}).as_object().unwrap().clone();
    a.keep_new_issue_values("P", "Test", &entered)
        .await
        .unwrap();
    let f = a.new_issue_fields("P", &[Kind::Test], "").await;
    assert_eq!(f[0]["fields"][0]["input"], "12", "entered last");
    let made = a.jira.create(&test("Login")).await.unwrap();
    let sent = w.lock().unwrap().issues[&made.key]["fields"].clone();
    assert_eq!(sent["customfield_7"], json!({"id": "12"}));
    assert!(sent.get("customfield_8").is_none());
    // no longer required: not filled in either
    w.lock().unwrap().details["customfield_7"]["required"] = json!(false);
    a.jira.forget();
    let made = a.jira.create(&test("Logout")).await.unwrap();
    let w = w.lock().unwrap();
    assert!(w.issues[&made.key]["fields"].get("customfield_7").is_none());
}

#[tokio::test]
async fn the_check_names_what_is_missing() {
    let a = |s: Settings| Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    let bad = |v: &Value| -> Vec<String> {
        let groups = v["groups"].as_array().unwrap().iter();
        groups
            .flat_map(|g| g["rows"].as_array().unwrap())
            .filter(|r| r["state"] == "bad")
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect()
    };
    let fine = a(Settings::demo()).check_jira("SHOP").await.unwrap();
    assert!(bad(&fine).is_empty(), "{fine}");
    assert_eq!(fine["groups"].as_array().unwrap().len(), 6);
    let wrong = Settings {
        test_issue_type: "Prüfung".into(),
        severity_field: "Schwere".into(),
        test_link_type: "Prüft".into(),
        ..Settings::demo()
    };
    let v = a(wrong).check_jira("SHOP").await.unwrap();
    assert_eq!(
        bad(&v),
        ["Tests", "Severity", "Links from tests to stories"]
    );
}
