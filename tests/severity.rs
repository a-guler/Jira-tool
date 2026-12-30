//! The severity of new bugs and NCRs with a real Jira client: the values come from Jira's create
//! screen, a required severity goes with the request that creates the issue, and nothing is
//! created twice.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::bugs::{BugRequest, NewBug};
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::jira::JiraClient;
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

const SEV: &str = "customfield_10200";

#[derive(Clone, Copy, PartialEq)]
enum Field {
    List,
    Number,
    /// On the edit screen, not on the create screen.
    EditOnly,
}
#[derive(Clone, Copy, PartialEq)]
enum Meta {
    /// Jira 8.4 and later, a few fields a page.
    New,
    Old,
    None,
}

struct Fake {
    field: Field,
    meta: Meta,
    required: bool,
    /// Severities on the project's bugs.
    used: Vec<Value>,
    created: Mutex<Vec<Value>>,
    refused: Mutex<Vec<Value>>,
    edited: Mutex<Vec<Value>>,
}
type F = State<Arc<Fake>>;

impl Fake {
    fn screen(&self, issue_type: &str) -> Vec<(&'static str, Value)> {
        let ncr = issue_type == "NCR";
        let mut v = vec![
            ("summary", json!({"fieldId": "summary", "required": true})),
            (
                "description",
                json!({"fieldId": "description", "required": false}),
            ),
            ("labels", json!({"fieldId": "labels", "required": false})),
            (
                "priority",
                json!({"fieldId": "priority", "required": true, "hasDefaultValue": true,
                "allowedValues": [{"name": "High"}, {"name": "Low"}]}),
            ),
        ];
        let required = ncr && self.required;
        match self.field {
            // Jira lists them in its own order; "9" was switched off
            Field::List => v.push((SEV, json!({"fieldId": SEV, "required": required,
                "allowedValues": [{"value": "3"}, {"value": "1"}, {"value": "2"}, {"value": "9", "disabled": true}]}))),
            Field::Number => v.push((SEV, json!({"fieldId": SEV, "required": required}))),
            Field::EditOnly => {}
        }
        v
    }
    fn refuses(&self, v: &Value, create: bool) -> Option<&'static str> {
        match self.field {
            Field::EditOnly if create => {
                Some("Field cannot be set. It is not on the appropriate screen, or unknown.")
            }
            Field::Number => (!v.is_number()).then_some("Operation value must be a number"),
            _ => {
                let known = ["1", "2", "3"].iter().any(|x| v["value"] == *x);
                (!known).then_some("Option value is not valid")
            }
        }
    }
}

type Answer = (StatusCode, Json<Value>);
fn bad(errors: Value) -> Answer {
    let body = json!({"errorMessages": [], "errors": errors});
    (StatusCode::BAD_REQUEST, Json(body))
}

async fn create(State(f): F, Json(b): Json<Value>) -> Answer {
    let x = &b["fields"];
    let mut e = serde_json::Map::new();
    if let Some(why) = x.get(SEV).and_then(|v| f.refuses(v, true)) {
        e.insert(SEV.into(), json!(why));
    }
    if f.required && x["issuetype"]["name"] == "NCR" && x.get(SEV).is_none() {
        e.insert(SEV.into(), json!("Severity is required."));
    }
    if x["priority"]["name"] == "Unknown" {
        e.insert(
            "priority".into(),
            json!("The priority selected is invalid."),
        );
    }
    if !e.is_empty() {
        f.refused.lock().unwrap().push(x.clone());
        return bad(Value::Object(e));
    }
    let mut all = f.created.lock().unwrap();
    all.push(x.clone());
    let key = format!("P-{}", 900 + all.len());
    (StatusCode::CREATED, Json(json!({ "key": key })))
}

async fn edit(State(f): F, Path(_): Path<String>, Json(b): Json<Value>) -> Answer {
    if let Some(why) = b["fields"].get(SEV).and_then(|v| f.refuses(v, false)) {
        return bad(json!({ SEV: why }));
    }
    if b["fields"]["priority"]["name"] == "Unknown" {
        return bad(json!({"priority": "The priority selected is invalid."}));
    }
    f.edited.lock().unwrap().push(b["fields"].clone());
    (StatusCode::OK, Json(Value::Null))
}

async fn meta_new(
    State(f): F,
    Path((_, id)): Path<(String, String)>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Answer {
    if f.meta != Meta::New {
        return (StatusCode::NOT_FOUND, Json(Value::Null));
    }
    let all = f.screen(if id == "11" { "NCR" } else { "Bug" });
    let start: usize = q["startAt"].parse().unwrap();
    let page: Vec<&Value> = all.iter().skip(start).take(2).map(|(_, v)| v).collect();
    let last = start + page.len() >= all.len();
    let body = json!({"startAt": start, "maxResults": 2, "total": all.len(), "isLast": last, "values": page});
    (StatusCode::OK, Json(body))
}

async fn meta_old(State(f): F, Query(q): Query<BTreeMap<String, String>>) -> Answer {
    if f.meta != Meta::Old {
        return (StatusCode::NOT_FOUND, Json(Value::Null));
    }
    let t = &q["issuetypeNames"];
    let fields: serde_json::Map<String, Value> = f
        .screen(t)
        .into_iter()
        .map(|(id, v)| (id.to_string(), v))
        .collect();
    let body = json!({"projects": [{"key": "P", "issuetypes": [{"name": t, "fields": fields}]}]});
    (StatusCode::OK, Json(body))
}

async fn search(State(f): F, Query(q): Query<BTreeMap<String, String>>) -> Json<Value> {
    let issue = |key: &str, t: &str, more: Value| {
        let mut fields = json!({"summary": format!("{t} {key}"), "issuetype": {"name": t},
            "status": {"name": "Open", "statusCategory": {"key": "new"}}, "labels": []});
        for (k, v) in more.as_object().unwrap() {
            fields[k] = v.clone();
        }
        json!({"key": key, "fields": fields})
    };
    let jql = &q["jql"];
    let issues = if jql.contains("P-1)") {
        vec![issue("P-1", "Test", json!({}))]
    } else if jql.contains("issuetype in") || jql.contains("ersion") {
        let bug = |(n, v): (usize, &Value)| {
            let fields =
                json!({SEV: v, "priority": {"name": "Low"}, "versions": [{"name": "2.0"}]});
            issue(&format!("P-{}", 50 + n), "Bug", fields)
        };
        f.used.iter().enumerate().map(bug).collect()
    } else {
        vec![]
    };
    Json(json!({"total": issues.len(), "startAt": 0, "issues": issues}))
}

struct Says;
#[async_trait]
impl Ai for Says {
    async fn complete(&self, _: &str, _: &str, _: Option<&Value>) -> anyhow::Result<String> {
        Ok(json!({"summary": "Total is wrong", "steps": ["Add an item"], "expected": "10",
            "actual": "12", "severity": "2", "priority": "High", "components": [], "environment": "",
            "reason": "Wrong amounts"})
        .to_string())
    }
}

async fn world(
    field: Field,
    meta: Meta,
    required: bool,
    used: Vec<Value>,
) -> (Analyzer, Arc<Fake>) {
    let f = Arc::new(Fake {
        field,
        meta,
        required,
        used,
        created: Mutex::default(),
        refused: Mutex::default(),
        edited: Mutex::default(),
    });
    let kind = if field == Field::Number {
        "number"
    } else {
        "option"
    };
    let fields = json!([{"id": SEV, "name": "Severity", "schema": {"type": kind, "custom": "x"}}]);
    let project = json!({"key": "P", "issueTypes": [{"id": "10", "name": "Bug"}, {"id": "11", "name": "NCR"}]});
    let app = Router::new()
        .route(
            "/rest/api/2/field",
            get(move || async move { Json(fields) }),
        )
        .route(
            "/rest/api/2/project/P",
            get(move || async move { Json(project) }),
        )
        .route(
            "/rest/api/2/project/P/versions",
            get(|| async { Json(json!([{"name": "2.0"}])) }),
        )
        .route("/rest/api/2/search", get(search))
        .route("/rest/api/2/issue", post(create))
        .route("/rest/api/2/issue/createmeta", get(meta_old))
        .route(
            "/rest/api/2/issue/createmeta/{p}/issuetypes/{t}",
            get(meta_new),
        )
        .route("/rest/api/2/issue/{key}", put(edit))
        .route(
            "/rest/api/2/issueLink",
            post(|| async { StatusCode::CREATED }),
        )
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.dry_run = false;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_base_url = url;
    s.severity_field = "Severity".into();
    s.severity_values.clear();
    s.test_steps_mode = "description".into();
    s.extra_jql.clear();
    let a = Analyzer {
        jira: Arc::new(JiraClient::new(&s).unwrap()),
        s,
        ai: Arc::new(Says),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    };
    (a, f)
}

async fn draft(a: &Analyzer) -> Value {
    let r = BugRequest {
        passed: false,
        test: "P-1".into(),
        execution: String::new(),
        step: 0,
        actual: "The total is 12".into(),
        environment: String::new(),
        manual: false,
    };
    a.draft_bug("P", &r).await.unwrap()
}

fn report(issue_type: &str, severity: &str, priority: &str) -> NewBug {
    serde_json::from_value(json!({"test": "P-1", "issue_type": issue_type,
        "summary": "Total is wrong", "steps": ["Add an item"], "expected": "10", "actual": "12",
        "environment": "", "components": [], "reason": "", "severity": severity, "priority": priority}))
    .unwrap()
}

#[tokio::test]
async fn the_dialog_offers_what_jira_offers() {
    for meta in [Meta::New, Meta::Old] {
        let (a, _) = world(Field::List, meta, true, vec![]).await;
        let d = draft(&a).await;
        // the most severe first, without the value that is switched off
        assert_eq!(d["severities"], json!(["1", "2", "3"]));
        assert_eq!(d["draft"]["severity"], "2");
        let (bug, ncr) = (&d["severity_by_type"]["Bug"], &d["severity_by_type"]["NCR"]);
        assert_eq!(bug["values"], json!(["1", "2", "3"]));
        assert_eq!(
            (&bug["required"], &ncr["required"]),
            (&json!(false), &json!(true))
        );
        assert_eq!(ncr["free"], false);
    }
}

#[tokio::test]
async fn the_values_in_settings_come_first() {
    let (mut a, _) = world(Field::List, Meta::New, false, vec![]).await;
    // 4 is not in Jira: choosing it could only fail
    a.s.severity_values = ["2", "1", "4"].map(String::from).to_vec();
    let d = draft(&a).await;
    assert_eq!(d["severity_by_type"]["NCR"]["values"], json!(["2", "1"]));
}

#[tokio::test]
async fn values_in_use_when_jira_does_not_list_them() {
    // a number field, and a Jira that does not show its create screens
    for (field, meta) in [(Field::Number, Meta::New), (Field::Number, Meta::None)] {
        let (a, _) = world(field, meta, false, vec![json!(4.0), json!(2.0)]).await;
        let d = draft(&a).await;
        let s = &d["severity_by_type"]["Bug"];
        assert_eq!(s["values"], json!(["1", "2", "3", "4"]));
        assert_eq!(s["free"], true, "another value can be typed");
    }
}

#[tokio::test]
async fn a_type_without_the_field_shows_none() {
    let (a, _) = world(Field::EditOnly, Meta::New, false, vec![]).await;
    assert_eq!(draft(&a).await["severity_by_type"], json!({}));
    // used on bugs all the same: it is on the edit screen
    let (a, _) = world(
        Field::EditOnly,
        Meta::New,
        false,
        vec![json!({"value": "3"})],
    )
    .await;
    let d = draft(&a).await;
    assert_eq!(
        d["severity_by_type"]["Bug"]["values"],
        json!(["1", "2", "3"])
    );
    assert!(d["severity_by_type"].get("NCR").is_none());
}

#[tokio::test]
async fn a_required_severity_goes_with_the_new_issue() {
    for (field, sent) in [
        (Field::List, json!({"value": "2"})),
        (Field::Number, json!(2)),
    ] {
        let (a, f) = world(field, Meta::New, true, vec![]).await;
        let r = a
            .create_bug("P", &report("NCR", "2", "High"))
            .await
            .unwrap();
        assert_eq!(r["key"], "P-901");
        assert_eq!(r["warnings"], json!([]));
        let created = f.created.lock().unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0][SEV], sent);
        assert!(f.refused.lock().unwrap().is_empty(), "right the first time");
        assert!(f.edited.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_missing_severity_is_said_in_plain_words() {
    let (a, f) = world(Field::List, Meta::New, true, vec![]).await;
    for (severity, says) in [
        ("", "Severity is required."),
        ("7", "Option value is not valid"),
    ] {
        let e = a
            .create_bug("P", &report("NCR", severity, "High"))
            .await
            .unwrap_err();
        let e = format!("{e:#}");
        assert!(
            e.contains("did not create the NCR") && e.contains(says),
            "{e}"
        );
        assert!(!e.contains('{'), "no raw answer: {e}");
    }
    assert!(f.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn what_the_create_screen_refuses_is_set_afterwards() {
    let (a, f) = world(Field::EditOnly, Meta::New, false, vec![]).await;
    let r = a
        .create_bug("P", &report("Bug", "3", "High"))
        .await
        .unwrap();
    assert_eq!(r["warnings"], json!([]));
    assert_eq!(f.created.lock().unwrap().len(), 1, "created once");
    assert_eq!(*f.edited.lock().unwrap(), [json!({SEV: {"value": "3"}})]);
}

#[tokio::test]
async fn an_unknown_value_is_left_out_with_a_warning() {
    let (a, f) = world(Field::List, Meta::New, false, vec![]).await;
    let r = a
        .create_bug("P", &report("Bug", "7", "Unknown"))
        .await
        .unwrap();
    let w = r["warnings"].to_string();
    assert!(
        w.contains("severity not set: Option value is not valid"),
        "{w}"
    );
    assert!(
        w.contains("priority not set: The priority selected is invalid."),
        "{w}"
    );
    let created = f.created.lock().unwrap();
    assert_eq!(created.len(), 1);
    assert!(created[0].get(SEV).is_none() && created[0].get("priority").is_none());
}

#[tokio::test]
async fn sign_off_counts_the_two_most_severe_values_as_critical() {
    let today = jira_test_assistant::dates::today();
    let used = vec![json!({"value": "2"}), json!({"value": "3"})];
    let (a, _) = world(Field::List, Meta::New, false, used).await;
    let d = a.signoff_report("P", "2.0", today).await.unwrap().unwrap();
    let rows = d["bugs"].as_array().unwrap();
    let critical: Vec<&str> = rows
        .iter()
        .filter(|b| b["critical"] == true)
        .map(|b| b["severity"].as_str().unwrap())
        .collect();
    assert_eq!(critical, ["2"], "the scale is 1 to 3: {rows:?}");
}
