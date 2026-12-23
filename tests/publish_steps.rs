//! New test cases in Jira: steps as real test steps, and fix versions.
use std::sync::Arc;

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::NewIssue;
use jira_test_assistant::publisher::{description, publish, publish_with};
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

/// Approve the first draft covering `story`; returns its id.
async fn approve(a: &Analyzer, story: &str) -> i64 {
    if a.store.list_drafts("SHOP", None).unwrap().is_empty() {
        a.run("SHOP").await.unwrap();
    }
    let d = a
        .store
        .list_drafts("SHOP", Some("draft"))
        .unwrap()
        .into_iter()
        .find(|d| d.covers == story)
        .unwrap();
    a.store.set_status(d.id, "approved", None, None).unwrap();
    d.id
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
async fn steps_become_test_steps_and_the_story_version_is_kept() {
    let (a, jira) = setup(|_| {});
    let id = approve(&a, "SHOP-2").await; // SHOP-2 is in 2.4
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, None)
        .await
        .unwrap();
    let c = &r.created[0];
    let key = c.jira_key.clone().unwrap();
    assert_eq!(c.fix_versions, ["2.4"]);
    assert_eq!(c.steps, "xray");
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);

    let draft = a.store.get_draft(id).unwrap().unwrap();
    let steps = jira.steps.lock().unwrap();
    let (k, written) = &steps[0];
    assert_eq!(k, &key);
    assert_eq!(written, &draft.test.steps);
    let issues = jira.issues.lock().unwrap();
    let t = issues.iter().find(|i| i.key == key).unwrap();
    assert_eq!(t.fix_versions, ["2.4"]);
    assert!(
        !t.description.contains("h3. Steps"),
        "the table left the description"
    );
    assert!(t.description.contains("*Covers:* SHOP-2"));
    // the demo drafts' preconditions became an Xray Pre-Condition, left out of the description
    let pc = &c.preconditions;
    assert!(pc.starts_with("SHOP-"), "{pc}");
    assert!(
        !t.description.contains("Preconditions"),
        "{}",
        t.description
    );
    assert_eq!(
        draft.note.as_deref(),
        Some(format!("fix version 2.4 · Xray steps · Pre-Condition {pc}").as_str())
    );
}

#[tokio::test]
async fn a_chosen_version_or_none() {
    let (a, jira) = setup(|_| {});
    approve(&a, "SHOP-1").await;
    let r = publish_with("SHOP", &a.s, jira.as_ref(), &a.store, None, Some("2.4"))
        .await
        .unwrap();
    assert_eq!(r.created[0].fix_versions, ["2.4"]);

    approve(&a, "SHOP-2").await;
    let r = publish_with("SHOP", &a.s, jira.as_ref(), &a.store, None, Some(""))
        .await
        .unwrap();
    assert!(r.created[0].fix_versions.is_empty());

    // a version Jira does not know: the test is still created, without it
    approve(&a, "SHOP-3").await;
    let r = publish_with("SHOP", &a.s, jira.as_ref(), &a.store, None, Some("9.9"))
        .await
        .unwrap();
    let c = &r.created[0];
    assert!(c.jira_key.is_some());
    assert!(c.fix_versions.is_empty());
    assert!(c.warnings[0].contains("9.9"), "{:?}", c.warnings);
}

#[tokio::test]
async fn description_with_and_without_steps() {
    let (a, jira) = setup(|_| {});
    approve(&a, "SHOP-1").await;
    let _ = jira;
    let d = a
        .store
        .list_drafts("SHOP", Some("approved"))
        .unwrap()
        .remove(0);
    assert!(description(&d.test, true).contains("||#||Action||Expected result||"));
    assert!(!description(&d.test, false).contains("Action"));
}

/// The real client against a fake Jira Server with Xray, then with Zephyr Squad.
#[tokio::test]
async fn jira_client_writes_xray_and_zephyr_steps() {
    use std::sync::Mutex;

    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{extract::Path, Json, Router};
    use jira_test_assistant::config::JiraDeployment;
    use jira_test_assistant::jira::{JiraApi, JiraClient};
    use jira_test_assistant::models::TestStep;
    use serde_json::{json, Value};

    async fn serve(xray: bool) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let (c1, c2, c3, c4) = (calls.clone(), calls.clone(), calls.clone(), calls.clone());
        let app = Router::new()
            .route(
                "/rest/api/2/issue",
                post(move |Json(b): Json<Value>| {
                    let c = c1.clone();
                    async move {
                        c.lock().unwrap().push(("create".into(), b.clone()));
                        if b["fields"]["fixVersions"][0]["name"] == "9.9" {
                            return (StatusCode::BAD_REQUEST, Json(json!({"errors": {"fixVersions": "Version name '9.9' is not valid"}})));
                        }
                        (StatusCode::CREATED, Json(json!({"id": "10001", "key": "P-7"})))
                    }
                }),
            )
            .route(
                "/rest/api/2/issue/{key}",
                get(|| async { Json(json!({"id": "10001", "key": "P-7"})) }).put(move |Json(b): Json<Value>| {
                    let c = c2.clone();
                    async move {
                        if b["fields"]["fixVersions"][0]["name"] == "9.9" {
                            return StatusCode::BAD_REQUEST;
                        }
                        c.lock().unwrap().push(("edit".into(), b));
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/rest/raven/1.0/api/test/{key}/step",
                get(move || async move { if xray { (StatusCode::OK, Json(json!([]))) } else { (StatusCode::NOT_FOUND, Json(json!({}))) } })
                    .put(move |Path(k): Path<String>, Json(b): Json<Value>| {
                        let c = c3.clone();
                        async move {
                            c.lock().unwrap().push((format!("xray {k}"), b));
                            Json(json!({}))
                        }
                    }),
            )
            .route(
                "/rest/zapi/latest/teststep/{id}",
                get(|| async { Json(json!({"stepBeanCollection": []})) }).post(move |Path(id): Path<String>, Json(b): Json<Value>| {
                    let c = c4.clone();
                    async move {
                        c.lock().unwrap().push((format!("zephyr {id}"), b));
                        Json(json!({}))
                    }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), calls)
    }
    let steps = vec![
        TestStep {
            action: "Open the login page".into(),
            expected: "The form shows".into(),
            data: String::new(),
        },
        TestStep {
            action: "Log in".into(),
            expected: "The dashboard opens".into(),
            data: "user: demo / pass: demo".into(),
        },
    ];
    for xray in [true, false] {
        let (url, calls) = serve(xray).await;
        let mut s = Settings::demo();
        s.demo_mode = false;
        s.jira_base_url = url;
        s.jira_deployment = JiraDeployment::Server;
        s.jira_api_token = "t".into();
        let j = JiraClient::new(&s).unwrap();
        let new = NewIssue {
            fix_versions: vec!["2.4".into()],
            ..test("Login")
        };
        let made = j.create(&new).await.unwrap();
        assert_eq!((made.key.as_str(), made.not_set.len()), ("P-7", 0));
        let api = j.add_test_steps("P-7", &steps).await.unwrap();
        assert_eq!(api, Some(if xray { "xray" } else { "zephyr" }));
        let c = calls.lock().unwrap();
        assert_eq!(c[0].1["fields"]["fixVersions"][0]["name"], "2.4");
        let written: Vec<&(String, Value)> = c
            .iter()
            .filter(|(k, _)| k.starts_with("xray") || k.starts_with("zephyr"))
            .collect();
        assert_eq!(written.len(), 2);
        assert_eq!(written[0].0, if xray { "xray P-7" } else { "zephyr 10001" });
        assert_eq!(
            written[1].1,
            json!({"step": "Log in", "data": "user: demo / pass: demo", "result": "The dashboard opens"})
        );
    }
    // a version Jira refuses is left out, the test is still created
    let (url, calls) = serve(true).await;
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = url;
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    s.test_steps_mode = "description".into();
    let j = JiraClient::new(&s).unwrap();
    let new = NewIssue {
        priority: Some("High".into()),
        fix_versions: vec!["9.9".into()],
        ..test("x")
    };
    let made = j.create(&new).await.unwrap();
    assert_eq!(
        (made.key.as_str(), made.warnings()),
        (
            "P-7",
            vec!["fix version 9.9 not set: Version name '9.9' is not valid".to_string()]
        )
    );
    {
        let c = calls.lock().unwrap();
        assert_eq!(c.len(), 2);
        assert!(c[1].1["fields"].get("fixVersions").is_none());
        assert_eq!(
            c[1].1["fields"]["priority"]["name"], "High",
            "the priority stays"
        );
    }
    assert_eq!(
        j.add_test_steps("P-7", &steps).await.unwrap(),
        None,
        "description mode"
    );
}

#[tokio::test]
async fn drafts_export() {
    use jira_test_assistant::export::{select, to_csv, to_xlsx};
    let (a, _) = setup(|_| {});
    approve(&a, "SHOP-1").await;
    let all = a.store.list_drafts("SHOP", None).unwrap();
    let approved = select(&all, "approved");
    assert_eq!(approved.len(), 1);
    assert_eq!(select(&all, "all").len(), all.len());

    let csv = to_csv(&approved);
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines[0].starts_with("TCID,Summary,Covers"));
    let t = &approved[0].test;
    assert_eq!(lines.len(), 1 + t.steps.len(), "one row per step");
    assert!(lines[1].starts_with(&format!("\"1\",\"{}\",\"SHOP-1\"", t.title)));
    // later steps leave the test's fields empty
    assert!(lines[2].starts_with("\"1\",\"\",\"\""));
    assert!(lines[2].contains(&format!("\"2\",\"{}\"", t.steps[1].action)));

    let x = to_xlsx(&select(&all, "all"), None).unwrap();
    assert_eq!(&x[..2], b"PK", "a zip (xlsx) file");
}

#[tokio::test]
async fn export_and_overview_endpoints() {
    use jira_test_assistant::server::{router, App};
    use serde_json::{json, Value};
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
    let c = jira_test_assistant::http::client();
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    let r = c
        .get(format!(
            "{base}/api/projects/SHOP/drafts/export?format=csv&status=open"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains(".csv"));
    let body = r.text().await.unwrap();
    assert!(body.starts_with('\u{feff}'));
    assert!(body.lines().count() > 10);
    let r = c
        .get(format!("{base}/api/projects/SHOP/drafts/export?format=pdf"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = c
        .get(format!("{base}/api/projects/SHOP/drafts/export"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // pin SHOP: the overview says what waits
    let r = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "SHOP", "name": "Demo Web Shop", "pinned": true}}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let o: Value = c
        .get(format!("{base}/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let w = &o["projects"][0]["attention"];
    assert!(w.is_object(), "{o}");
    assert_eq!(w["open_ncrs"], 2, "{w}");
    assert_eq!(w["field_suggestions"], 0);
    assert_eq!(w["ncrs_to_check"], 0, "not checked yet");
}

/// A Jira during whose first new issue the user rejects one draft and edits another.
struct Meanwhile {
    store: Arc<Store>,
    made: std::sync::Mutex<Vec<String>>,
    rejected: i64,
    edited: i64,
}

#[async_trait::async_trait]
impl jira_test_assistant::jira::JiraApi for Meanwhile {
    async fn list_projects(&self) -> anyhow::Result<Vec<jira_test_assistant::models::Project>> {
        Ok(vec![])
    }
    async fn search(
        &self,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<jira_test_assistant::models::Issue>> {
        Ok(vec![])
    }
    async fn create_issue(
        &self,
        _: &str,
        _: &str,
        summary: &str,
        _: &str,
        _: &[String],
        _: Option<&str>,
    ) -> anyhow::Result<String> {
        let mut made = self.made.lock().unwrap();
        if made.is_empty() {
            let status = |s| self.store.set_status(self.rejected, s, None, Some("no"));
            status("rejected").unwrap();
            let mut t = self.store.get_draft(self.edited).unwrap().unwrap().test;
            t.title = "Edited meanwhile".into();
            self.store.update_test(self.edited, &t).unwrap();
        }
        made.push(summary.into());
        Ok(format!("SHOP-90{}", made.len()))
    }
    async fn link(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn what_is_decided_while_others_are_created_counts() {
    let (a, _) = setup(|_| {});
    a.run("SHOP").await.unwrap();
    let ids: Vec<i64> = a.store.list_drafts("SHOP", Some("draft")).unwrap()[..3]
        .iter()
        .map(|d| d.id)
        .collect();
    for id in &ids {
        a.store.set_status(*id, "approved", None, None).unwrap();
    }
    // the order in which they are created
    let order = a.store.list_drafts("SHOP", Some("approved")).unwrap();
    let order: Vec<i64> = order.iter().map(|d| d.id).collect();
    let jira = Meanwhile {
        store: a.store.clone(),
        made: Default::default(),
        rejected: order[1],
        edited: order[2],
    };
    let r = publish("SHOP", &a.s, &jira, &a.store, None).await.unwrap();
    let made = jira.made.lock().unwrap().clone();
    assert_eq!((made.len(), made[1].as_str()), (2, "Edited meanwhile"));
    assert_eq!((r.created.len(), r.failed.len()), (2, 1));
    assert!(r.failed[0].error.contains("no longer approved"));
    let d = a.store.get_draft(order[1]).unwrap().unwrap();
    assert_eq!(d.status, "rejected");
}
