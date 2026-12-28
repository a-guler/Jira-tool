//! Running the tests of an execution in the app: kept until sent, sent only once and never over
//! somebody else's result; files on test runs and issues.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, Request};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::{JiraApi, JiraClient};
use jira_test_assistant::models::{NewFile, RunUpdate, StepUpdate};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

async fn up(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{a}")
}

struct Up {
    base: String,
    jira: Arc<DemoJira>,
    store: Arc<Store>,
}

const RUN: &str = "/api/projects/SHOP/executions/SHOP-401/run";
const SEND: &str = "/api/projects/SHOP/executions/SHOP-401/send";

async fn serve(dry_run: bool) -> Up {
    let mut s = Settings::demo();
    s.dry_run = dry_run;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let jira = Arc::new(DemoJira::default());
    app.set_analyzer(Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(DemoAi),
        store: store.clone(),
        embedder: None,
    });
    let base = up(router(app)).await;
    Up { base, jira, store }
}

impl Up {
    async fn call(&self, m: &str, path: &str, b: Value) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{path}", self.base))
            .json(&b)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn get(&self, path: &str) -> Value {
        self.call("GET", path, Value::Null).await.1
    }
    async fn upload(&self, path: &str, data: &[u8]) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .post(format!("{}{path}", self.base))
            .body(data.to_vec())
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    /// Record a result as the page does: from the start of the test, changed.
    async fn record(&self, test: &str, status: &str, steps: &[(&str, &str)]) {
        let mut r = self.get(&format!("{RUN}/{test}")).await["start"].take();
        r["status"] = json!(status);
        for (n, (s, note)) in steps.iter().enumerate() {
            r["steps"][n] = json!({"status": s, "note": note});
        }
        let put = self.call("PUT", &format!("{RUN}/{test}"), r).await;
        assert_eq!(put.0, 200, "{put:?}");
    }
    async fn send(&self, tests: &[&str], replace: &[&str]) -> (u16, Value) {
        self.call("POST", SEND, json!({"tests": tests, "replace": replace}))
            .await
    }
    /// (test, status) written to Xray so far
    fn written(&self) -> Vec<(String, String)> {
        let r = self.jira.results.lock().unwrap();
        r.iter()
            .map(|(_, t, r)| (t.clone(), r.status.clone()))
            .collect()
    }
}

#[tokio::test]
async fn results_are_kept_until_they_are_sent() {
    let up = serve(false).await;
    let t = up.get(&format!("{RUN}/SHOP-103")).await;
    assert_eq!(t["steps"].as_array().unwrap().len(), 2);
    assert_eq!((&t["recorded"], &t["kind"]), (&Value::Null, &json!("fail")));
    up.record(
        "SHOP-103",
        "FAIL",
        &[("PASS", ""), ("FAIL", "still signed in")],
    )
    .await;
    up.record("SHOP-104", "", &[("PASS", "")]).await;
    let f = up
        .upload(
            &format!("{RUN}/SHOP-103/files?name=C:%5Ca%5Cshot.png&step=2"),
            b"png",
        )
        .await;
    assert_eq!((f.0, &f.1["name"]), (200, &json!("shot.png")));

    // nothing in Jira yet; the execution says what is not sent
    assert!(up.written().is_empty());
    let o = up.get(RUN).await;
    let of = |o: &Value, t: &str| {
        let all = o["recorded"].as_array().unwrap();
        all.iter().find(|r| r["test"] == t).unwrap().clone()
    };
    let r = of(&o, "SHOP-103");
    assert_eq!(
        (&r["files"], &r["steps_done"], &r["sent_at"]),
        (&json!(1), &json!(2), &Value::Null)
    );
    let d = up.get("/api/projects/SHOP/executions/SHOP-401").await;
    assert_eq!(d["unsent"], 2);

    // one has no result yet and one was never opened: said for each, the other is sent
    let (code, v) = up.send(&["SHOP-103", "SHOP-104", "SHOP-101"], &[]).await;
    assert_eq!(code, 200);
    let v = &v["results"];
    assert_eq!((&v[0]["ok"], &v[0]["files"]), (&json!(true), &json!(1)));
    assert_eq!(v[1]["error"], "the test has no result yet");
    assert_eq!(v[2]["error"], "nothing is recorded for this test");
    assert_eq!(up.written(), [("SHOP-103".into(), "FAIL".into())]);
    let files = up.jira.files.lock().unwrap().clone();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0, "SHOP-401/SHOP-103");
    let t = up.get(&format!("{RUN}/SHOP-103")).await;
    assert_eq!(t["start"]["steps"][1]["note"], "still signed in");
    assert!(t["sent_at"].is_string());

    // sent again: the same result, but the file is not added twice
    let (_, v) = up.send(&["SHOP-103"], &[]).await;
    assert_eq!(v["results"][0]["files"], 0);
    assert_eq!(up.jira.files.lock().unwrap().len(), 1);

    // the other one is discarded
    up.call("DELETE", &format!("{RUN}/SHOP-104"), Value::Null)
        .await;
    assert_eq!(up.store.unsent_runs("SHOP").unwrap(), []);
}

#[tokio::test]
async fn a_report_left_for_later_is_there_until_it_is_created() {
    let up = serve(false).await;
    let at = |t: &str| format!("{RUN}/{t}/report");
    let left = || async {
        let o = up.get(RUN).await["reports"].take();
        serde_json::from_value::<Vec<Value>>(o).unwrap()
    };
    assert_eq!(up.call("GET", &at("SHOP-103"), json!({})).await.0, 404);
    let ask = json!({"test": "SHOP-103", "execution": "SHOP-401", "step": 2, "actual": "still signed in", "manual": true});
    let (code, d) = up.call("POST", "/api/projects/SHOP/bugs/draft", ask).await;
    assert_eq!(code, 200, "{d}");
    let mut kept = json!({"step": 2, "actual": "still signed in", "environment": "", "d": d});
    kept["d"]["draft"]["summary"] = json!("The session stays open");
    kept["d"]["issue_type"] = json!("NCR");
    for t in ["SHOP-103", "SHOP-104"] {
        assert_eq!(up.call("PUT", &at(t), kept.clone()).await.0, 200);
    }
    // without a draft there is nothing to keep
    let none = up.call("PUT", &at("SHOP-101"), json!({"step": 1})).await;
    assert_eq!(none.0, 400);
    assert_eq!(up.get(&at("SHOP-103")).await, kept);
    let l = left().await;
    assert_eq!(l.len(), 2);
    assert_eq!(l[0]["summary"], "The session stays open");
    assert_eq!(
        (&l[0]["test"], &l[0]["type"]),
        (&json!("SHOP-103"), &json!("NCR"))
    );

    // creating it ends the draft; so does discarding the result of the test
    let mut b = kept["d"]["draft"].clone();
    b["test"] = json!("SHOP-103");
    b["execution"] = json!("SHOP-401");
    let (code, made) = up.call("POST", "/api/projects/SHOP/bugs", b).await;
    assert_eq!(code, 200, "{made}");
    let l = left().await;
    assert_eq!((l.len(), &l[0]["test"]), (1, &json!("SHOP-104")));
    let gone = up
        .call("DELETE", &format!("{RUN}/SHOP-104"), json!({}))
        .await;
    assert_eq!(gone.0, 200);
    assert!(left().await.is_empty());
}

#[tokio::test]
async fn a_dry_run_keeps_the_report_draft() {
    let up = serve(true).await;
    let at = format!("{RUN}/SHOP-103/report");
    let kept =
        json!({"step": 1, "actual": "x", "environment": "", "d": {"draft": {"summary": "s"}}});
    up.call("PUT", &at, kept.clone()).await;
    let b = json!({"test": "SHOP-103", "execution": "SHOP-401", "summary": "s", "steps": ["a"], "expected": "b", "actual": "x"});
    let (code, made) = up.call("POST", "/api/projects/SHOP/bugs", b).await;
    assert_eq!((code, &made["dry_run"]), (200, &json!(true)), "{made}");
    assert_eq!(up.get(&at).await, kept);
}

#[tokio::test]
async fn the_result_of_somebody_else_is_not_overwritten() {
    let up = serve(false).await;
    up.record("SHOP-104", "PASS", &[("PASS", "")]).await;
    let theirs = RunUpdate {
        status: "FAIL".into(),
        ..Default::default()
    };
    let row = ("SHOP-401".into(), "SHOP-104".into(), theirs);
    up.jira.results.lock().unwrap().push(row);
    let (_, v) = up.send(&["SHOP-104"], &[]).await;
    let r = &v["results"][0];
    assert_eq!(
        (&r["changed"], &r["was"], &r["status"]),
        (&json!("FAIL"), &json!("TODO"), &json!("PASS"))
    );
    assert_eq!(up.written().len(), 1);
    assert_eq!(up.store.unsent_runs("SHOP").unwrap().len(), 1);
    // the tester decides to replace it
    let (_, v) = up.send(&["SHOP-104"], &["SHOP-104"]).await;
    assert_eq!(v["results"][0]["ok"], true);
    assert_eq!(up.written()[1], ("SHOP-104".into(), "PASS".into()));
}

#[tokio::test]
async fn a_result_for_other_steps_is_not_sent() {
    let up = serve(false).await;
    let mut r = up.get(&format!("{RUN}/SHOP-104")).await["start"].take();
    r["status"] = json!("PASS");
    r["steps_id"] = json!("the steps before they were changed");
    up.call("PUT", &format!("{RUN}/SHOP-104"), r).await;
    assert_eq!(
        up.get(&format!("{RUN}/SHOP-104")).await["outdated"],
        json!(true)
    );
    let (_, v) = up.send(&["SHOP-104"], &["SHOP-104"]).await;
    let e = v["results"][0]["error"].as_str().unwrap();
    assert!(e.contains("were changed since"), "{e}");
    assert!(up.written().is_empty());
}

#[tokio::test]
async fn a_dry_run_writes_nothing() {
    let up = serve(true).await;
    up.record("SHOP-104", "PASS", &[]).await;
    let (code, v) = up.send(&["SHOP-104", "SHOP-103"], &[]).await;
    assert_eq!((code, v), (200, json!({"dry_run": true, "tests": 1})));
    let (_, v) = up
        .upload("/api/projects/SHOP/attachments/SHOP-9?name=a.txt", b"x")
        .await;
    assert_eq!(v["dry_run"], true);
    assert!(up.written().is_empty() && up.jira.files.lock().unwrap().is_empty());
    assert_eq!(up.store.unsent_runs("SHOP").unwrap().len(), 1);
}

#[tokio::test]
async fn files_are_checked_and_never_open_as_a_page() {
    let up = serve(false).await;
    let of = |name: &str| format!("{RUN}/SHOP-103/files?name={name}");
    let (code, e) = up.upload(&of("a.txt"), b"").await;
    assert_eq!((code, &e["detail"]), (400, &json!("a.txt is empty")));
    let (code, e) = up.upload(&of("a.log"), &vec![0; 11 * 1024 * 1024]).await;
    assert_eq!(code, 400);
    assert!(e["detail"].as_str().unwrap().contains("at most 10.0 MB"));

    for (name, mime, how) in [
        ("a.png", "image/png", "inline"),
        ("a.svg", "application/octet-stream", "attachment"),
        ("a.html", "application/octet-stream", "attachment"),
    ] {
        let id = up.upload(&of(name), b"<script>").await.1["id"].clone();
        let url = format!("{}/api/projects/SHOP/run-files/{id}", up.base);
        let r = jira_test_assistant::http::client()
            .get(&url)
            .send()
            .await
            .unwrap();
        let h = |k: &str| r.headers()[k].to_str().unwrap().to_string();
        assert_eq!(h("content-type"), mime);
        assert!(h("content-disposition").starts_with(how), "{name}");
        assert_eq!(h("x-content-type-options"), "nosniff");
        // of this project only
        let other = url.replace("SHOP", "PORTAL");
        assert_eq!(
            jira_test_assistant::http::client()
                .get(other)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    // a file of the run goes to an issue; it stays on the run
    let (id, there) = {
        let f = up.store.run_files("SHOP", "SHOP-401", "SHOP-103").unwrap();
        (f[0].id, f.len())
    };
    let to = format!("/api/projects/SHOP/attachments/SHOP-9?file={id}");
    let (_, v) = up.upload(&to, b"").await;
    assert_eq!(v, json!({"attached": "a.png", "issue": "SHOP-9"}));
    assert_eq!(up.jira.files.lock().unwrap()[0].0, "SHOP-9");
    let f = up.store.run_files("SHOP", "SHOP-401", "SHOP-103").unwrap();
    assert!(f.len() == there && f.iter().all(|f| f.sent_at.is_none()));
    // an issue that does not exist
    let to = "/api/projects/SHOP/attachments/SHOP-99999?name=a.txt";
    assert!(up.upload(to, b"x").await.0 >= 400);
}

// ---- a Jira with Xray, as its REST API answers -----------------------------------------------

fn settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url.into();
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s
}

fn file() -> NewFile {
    NewFile {
        name: "ekran görüntüsü.png".into(),
        mime: "image/png".into(),
        data: b"PNG".to_vec(),
    }
}

#[tokio::test]
async fn a_result_is_written_to_the_xray_run() {
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
    let s1 = seen.clone();
    let url = up(Router::new()
        .route(
            "/rest/raven/1.0/api/settings/teststatuses",
            get(|| async {
                Json(
                    json!([{"name":"TODO"},{"name":"EXECUTING"},{"name":"Blocked"},
                    {"name":"FAIL"},{"name":"PASS"},{"name":"ABORTED"}]),
                )
            }),
        )
        // this account may not read them
        .route(
            "/rest/raven/1.0/api/settings/teststepstatuses",
            get(|| async { StatusCode::FORBIDDEN }),
        )
        .route(
            "/rest/raven/1.0/api/testrun",
            get(|q: Query<HashMap<String, String>>| async move {
                if q["testExecIssueKey"] != "P-10" || q["testIssueKey"] != "P-1" {
                    return StatusCode::NOT_FOUND.into_response();
                }
                Json(json!({
                    "id": 77, "status": "FAIL",
                    "comment": {"raw": "on staging", "rendered": "<p>on staging</p>"},
                    "steps": [
                        {"id": 5, "index": 1, "status": "PASS",
                         "step": {"raw": "Open", "rendered": "<p>Open</p>"},
                         "data": {"raw": ""}, "result": {"raw": "Shown"}},
                        {"id": 6, "index": 2, "status": "FAIL",
                         "fields": {"Action": {"value": {"raw": "Save"}},
                                    "Expected Result": {"value": {"raw": "Saved"}}},
                         "comment": {"rendered": "<p>an <b>error</b> &amp; no mail</p>"}}
                    ]
                }))
                .into_response()
            }),
        )
        .route(
            "/rest/raven/1.0/api/testrun/{id}",
            put(move |Path(id): Path<String>, Json(b): Json<Value>| {
                s1.lock().unwrap().push((id, b));
                async { Json(json!({})) }
            }),
        )
        .route(
            "/rest/raven/1.0/api/test/{k}/preconditions",
            get(|| async {
                Json(json!([{"key":"P-7","condition":"A user exists"},{"key":"P-8"}]))
            }),
        )
        .route("/rest/api/2/field", get(|| async { Json(json!([])) })))
    .await;
    let c = JiraClient::new(&settings(&url)).unwrap();
    let st = c.run_statuses().await.unwrap();
    assert_eq!(st.run, ["PASS", "FAIL", "BLOCKED", "ABORTED"]);
    assert_eq!(st.step, ["PASS", "FAIL"]);
    let pre = c.test_preconditions("P-1").await.unwrap();
    assert_eq!(pre, ["P-7: A user exists", "P-8"]);

    let run = c.run_detail("P-10", "P-1").await.unwrap().unwrap();
    assert_eq!(
        (run.id.as_str(), run.comment.as_str()),
        ("77", "on staging")
    );
    let s = &run.steps[1];
    assert_eq!(
        [&s.id, &s.action, &s.expected, &s.status, &s.comment],
        ["6", "Save", "Saved", "FAIL", "an error & no mail"]
    );
    assert_eq!(run.steps[0].action, "Open");
    // a test that is not in the execution
    assert!(c.run_detail("P-10", "P-2").await.is_err());

    let r = RunUpdate {
        status: "PASS".into(),
        comment: None,
        steps: vec![StepUpdate {
            id: "6".into(),
            status: "PASS".into(),
            comment: Some(String::new()),
        }],
    };
    c.save_run("P-10", "P-1", &run, &r).await.unwrap();
    c.add_evidence("P-10", "P-1", &run, &file()).await.unwrap();
    let seen = seen.lock().unwrap();
    // only what changed: the run's comment is left alone
    let b = json!({"status":"PASS","steps":[{"id":"6","status":"PASS","comment":""}]});
    assert_eq!(seen[0], ("77".into(), b));
    let e = &seen[1].1["evidences"]["add"][0];
    assert_eq!(
        (&e["filename"], &e["contentType"], &e["data"]),
        (
            &json!("ekran görüntüsü.png"),
            &json!("image/png"),
            &json!("UE5H")
        )
    );
}

#[tokio::test]
async fn files_are_attached_to_an_issue() {
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s1 = seen.clone();
    let url = up(Router::new()
        .route(
            "/rest/api/2/issue/{k}/attachments",
            post(move |Path(k): Path<String>, r: Request| async move {
                let token = r.headers().get("x-atlassian-token").cloned();
                let kind = r.headers()["content-type"].to_str().unwrap().to_string();
                let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
                let text = String::from_utf8_lossy(&body).to_string();
                s1.lock().unwrap().push(text);
                if token.is_none_or(|t| t != "no-check") || !kind.starts_with("multipart/form-data")
                {
                    return StatusCode::FORBIDDEN.into_response();
                }
                match k.as_str() {
                    "P-1" => Json(json!([{"filename":"a"}])).into_response(),
                    "P-2" => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
                    "P-3" => StatusCode::FORBIDDEN.into_response(),
                    _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            }),
        )
        .route(
            "/rest/api/2/attachment/meta",
            get(|| async { Json(json!({"enabled": true, "uploadLimit": 1000})) }),
        ))
    .await;
    let c = JiraClient::new(&settings(&url)).unwrap();
    assert_eq!(c.attachment_limit().await.unwrap(), Some(1000));
    c.attach("P-1", &file()).await.unwrap();
    {
        let b = seen.lock().unwrap();
        assert!(b[0].contains("name=\"file\"") && b[0].contains("\r\n\r\nPNG\r\n"));
        assert!(b[0].contains("Content-Type: image/png"), "{}", b[0]);
        assert!(b[0].contains("ekran görüntüsü.png"), "{}", b[0]);
    }
    let why = |r: anyhow::Result<()>| format!("{:#}", r.unwrap_err());
    let e = why(c.attach("P-2", &file()).await);
    assert!(e.contains("larger than Jira allows"), "{e}");
    let e = why(c.attach("P-3", &file()).await);
    assert!(e.contains("may not add them to P-3"), "{e}");
    assert!(c.attach("P-4", &file()).await.is_err());
}

/// The connection ends without an answer after Jira took the file.
#[tokio::test]
async fn a_file_that_arrived_without_an_answer_is_not_an_error() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let posts = Arc::new(Mutex::new(0));
    let p2 = posts.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0; 65536];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            if head.starts_with("POST") {
                *p2.lock().unwrap() += 1;
                // read the rest, then hang up
                let wait = std::time::Duration::from_millis(100);
                let _ = tokio::time::timeout(wait, s.read(&mut buf)).await;
                continue;
            }
            // only P-1 has it
            let have = head.starts_with("GET /rest/api/2/issue/P-1?");
            let a = json!([{"filename":"ekran görüntüsü.png","size":3}]);
            let b = json!({"fields":{"attachment": if have { a } else { json!([]) }}}).to_string();
            let r = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}",
                b.len()
            );
            s.write_all(r.as_bytes()).await.unwrap();
        }
    });
    let c = JiraClient::new(&settings(&url)).unwrap();
    c.attach("P-1", &file()).await.unwrap();
    assert!(c.attach("P-2", &file()).await.is_err());
    // never sent twice
    assert_eq!(*posts.lock().unwrap(), 2);
}

#[tokio::test]
async fn xray_cloud_takes_results_and_evidence() {
    let seen: Arc<Mutex<Vec<Value>>> = Default::default();
    let s1 = seen.clone();
    let url = up(Router::new()
        .route(
            "/api/v2/authenticate",
            post(|| async { Json(json!("token")) }),
        )
        .route(
            "/api/v2/graphql",
            post(move |Json(b): Json<Value>| {
                s1.lock().unwrap().push(b.clone());
                let q = b["query"].as_str().unwrap().to_string();
                async move {
                    Json(if q.contains("getStatuses") {
                        json!({"data": {
                            "getStatuses": [{"name":"TO DO"},{"name":"FAILED"},{"name":"PASSED"}],
                            "getStepStatuses": [{"name":"TO DO"},{"name":"PASSED"},{"name":"FAILED"}]}})
                    } else if q.contains("getTestRun(") {
                        json!({"data": {"getTestRun": {"id":"r1","comment":null,"gherkin":null,
                            "status":{"name":"TO DO"},
                            "steps":[{"id":"s1","action":"Open","data":null,"result":"Shown",
                                      "comment":null,"status":{"name":"TO DO"}}]}}})
                    } else {
                        json!({"data": {}})
                    })
                }
            }),
        ))
    .await;
    let x = jira_test_assistant::xray_cloud::XrayCloud::new(
        jira_test_assistant::http::client(),
        &url,
        "i",
        "s",
    );
    let st = x.run_statuses().await.unwrap();
    assert_eq!(st.run, ["PASSED", "FAILED"]);
    assert_eq!(st.todo, "TO DO");
    let run = x.run_detail("1", "2").await.unwrap();
    assert_eq!((run.status.as_str(), run.steps.len()), ("TO DO", 1));
    let r = RunUpdate {
        status: "FAILED".into(),
        comment: Some("on staging".into()),
        steps: vec![StepUpdate {
            id: "s1".into(),
            status: "FAILED".into(),
            comment: Some("nothing shown".into()),
        }],
    };
    x.save_run(&run, &r).await.unwrap();
    x.add_evidence("r1", "a.png", "image/png", "UE5H")
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    let last: Vec<&Value> = seen[2..].iter().map(|b| &b["variables"]).collect();
    // the run's own result last: Xray works one out from the steps
    assert_eq!(
        last[0],
        &json!({"run":"r1","step":"s1","data":{"status":"FAILED","comment":"nothing shown"}})
    );
    assert_eq!(last[1], &json!({"run":"r1","text":"on staging"}));
    assert_eq!(last[2], &json!({"run":"r1","status":"FAILED"}));
    assert_eq!(last[3]["files"][0]["filename"], "a.png");
}
