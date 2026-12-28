//! What is in work in a project: its sprints, releases and documents, each read by itself, and the
//! tasks that run in the background. The requests to Jira are counted below the app's cache.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use async_trait::async_trait;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::JiraApi;
use jira_test_assistant::jira_cache::Cached;
use jira_test_assistant::models::{Issue, JiraUser, Project, Sprint, TestRun, Version};
use jira_test_assistant::release::LastRun;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

/// The demo's Jira; keeps what it was asked, and can be without the sprints.
#[derive(Default)]
struct Jira {
    demo: DemoJira,
    asked: Mutex<Vec<String>>,
    no_sprints: AtomicBool,
    no_versions: AtomicBool,
}

impl Jira {
    fn ask(&self, what: impl Into<String>) {
        self.asked.lock().unwrap().push(what.into());
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

#[async_trait]
impl JiraApi for Jira {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        self.demo.list_projects().await
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        self.ask(format!("search {jql}"));
        self.demo.search(jql, limit).await
    }
    async fn create_issue(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        fix_version: Option<&str>,
    ) -> Result<String> {
        self.demo
            .create_issue(
                project,
                issue_type,
                summary,
                description,
                labels,
                fix_version,
            )
            .await
    }
    async fn link(&self, a: &str, b: &str, kind: &str) -> Result<()> {
        self.demo.link(a, b, kind).await
    }
    async fn execution_runs(&self, key: &str) -> Result<Option<Vec<TestRun>>> {
        self.ask(format!("runs {key}"));
        self.demo.execution_runs(key).await
    }
    async fn run_dates(&self, key: &str) -> Result<Option<Vec<(String, String)>>> {
        self.ask(format!("dates {key}"));
        self.demo.run_dates(key).await
    }
    async fn runs_of_test(&self, key: &str) -> Result<Option<Vec<LastRun>>> {
        self.ask(format!("test {key}"));
        self.demo.runs_of_test(key).await
    }
    async fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        self.ask("sprints");
        if self.no_sprints.load(Ordering::SeqCst) {
            bail!("the boards are not available");
        }
        self.demo.sprints(project).await
    }
    async fn myself(&self) -> Result<Option<JiraUser>> {
        self.demo.myself().await
    }
    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        self.ask("versions");
        if self.no_versions.load(Ordering::SeqCst) {
            bail!("the versions are not available");
        }
        self.demo.versions(project).await
    }
}

struct Up {
    base: String,
    c: reqwest::Client,
    jira: Arc<Jira>,
}

impl Up {
    async fn new() -> Up {
        let jira = Arc::new(Jira::default());
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(Settings::demo(), store.clone(), None).unwrap());
        app.set_analyzer(Analyzer {
            s: Settings::demo(),
            jira: Cached::wrap(jira.clone()),
            ai: Arc::new(DemoAi),
            store,
            embedder: None,
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
        let c = jira_test_assistant::http::client();
        Up { base, c, jira }
    }
    async fn get(&self, path: &str) -> (u16, Value) {
        let r = self.c.get(format!("{}{path}", self.base));
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn ok(&self, path: &str) -> Value {
        let (status, v) = self.get(path).await;
        assert_eq!(status, 200, "{path}: {v}");
        v
    }
    async fn post(&self, path: &str, body: Value) -> Value {
        let r = self.c.post(format!("{}{path}", self.base)).json(&body);
        let r = r.send().await.unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
        r.json().await.unwrap()
    }
}

#[tokio::test]
async fn sprints_and_releases_are_two_lists_and_read_once() {
    let up = Up::new().await;
    let v = up.ok("/api/projects/SHOP/work/sprints").await;
    let s = &v["sprints"][0];
    assert_eq!(v["sprints"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(
        (&s["name"], &s["release"]),
        (&json!("SHOP Sprint 15"), &json!("2.4"))
    );
    assert_eq!((&s["stories"], &s["tested"]), (&json!(4), &json!(2)));
    assert_eq!((&s["ran"], &s["failed"]), (&json!(2), &json!(1)));
    assert_eq!(s["needs"], true);
    let v = up.ok("/api/projects/SHOP/work/releases").await;
    let r = &v["releases"][0];
    assert_eq!((&r["name"], &r["failed"]), (&json!("2.4"), &json!(1)));
    assert_eq!((&r["needs"], &r["quiet"]), (&json!(true), &json!(false)));
    let v = up.ok("/api/projects/SHOP/work/documents").await;
    assert_eq!(v["documents"], json!([]));
    // a project of the size of the demo: a dozen requests for the whole page
    let asked = up.jira.take();
    println!("{} requests:\n{}", asked.len(), asked.join("\n"));
    assert!(asked.len() <= 16, "{}", asked.join("\n"));
    // the page is opened again: nothing is read
    for part in ["sprints", "releases", "documents"] {
        up.ok(&format!("/api/projects/SHOP/work/{part}")).await;
    }
    assert_eq!(up.jira.take(), Vec::<String>::new());
    // ↻ reads again
    let r = up.c.get(format!("{}/api/projects/SHOP/versions", up.base));
    r.header("X-Jira-Fresh", "1").send().await.unwrap();
    up.ok("/api/projects/SHOP/work/sprints").await;
    up.ok("/api/projects/SHOP/work/releases").await;
    let again = up.jira.take();
    assert!(again.iter().any(|a| a == "sprints"), "{again:?}");
    assert!(
        again.iter().any(|a| a.contains("fixVersion")),
        "{}",
        again.join("\n")
    );
}

/// Each page reads little, and nothing twice: opened again, or after another page, it goes by what
/// was read already.
#[tokio::test]
async fn the_pages_share_what_they_read() {
    let up = Up::new().await;
    let pin = json!({"pin": {"key": "SHOP", "name": "Shop", "pinned": true}});
    let r = up.c.put(format!("{}/api/prefs", up.base)).json(&pin);
    assert!(r.send().await.unwrap().status().is_success());
    let read = |name: &str, most: usize| {
        let asked = up.jira.take();
        println!("{name}: {} requests\n  {}", asked.len(), asked.join("\n  "));
        assert!(asked.len() <= most, "{name}: {}", asked.join("\n"));
        let once: std::collections::BTreeSet<&String> = asked.iter().collect();
        assert_eq!(once.len(), asked.len(), "{name}: asked twice");
    };
    up.ok("/api/projects/SHOP/sprints").await;
    let v = up.ok("/api/projects/SHOP/sprints/15").await;
    assert_eq!(v["stories"][0]["state"]["need"]["act"], "report");
    read("sprint page", 12);
    up.ok("/api/projects/SHOP/sprints/15").await;
    // a single issue is always read as Jira has it now: the failed test and its NCR
    read("sprint page again", 2);
    up.ok("/api/projects/SHOP/tracking").await;
    read("test runs, after the sprint page", 6);

    // the same pages in a new app, the other way round
    let up = Up::new().await;
    let r = up.c.put(format!("{}/api/prefs", up.base)).json(&pin);
    assert!(r.send().await.unwrap().status().is_success());
    let read = |name: &str, most: usize| {
        let asked = up.jira.take();
        println!("{name}: {} requests\n  {}", asked.len(), asked.join("\n  "));
        assert!(asked.len() <= most, "{name}: {}", asked.join("\n"));
    };
    up.ok("/api/projects/SHOP/tracking").await;
    read("test runs", 9);
    let up = Up::new().await;
    let r = up.c.put(format!("{}/api/prefs", up.base)).json(&pin);
    assert!(r.send().await.unwrap().status().is_success());
    up.ok("/api/waiting").await;
    let before = up.jira.take().len();
    let mine = up.ok("/api/my-work").await;
    assert_eq!(mine["runs"][0]["key"], "SHOP-402");
    let more = up.jira.take();
    println!(
        "home: {before} for what waits, {} for your work\n  {}",
        more.len(),
        more.join("\n  ")
    );
    // it goes by the executions that were read; only failed tests of yours are looked at
    assert_eq!(more, Vec::<String>::new());
}

#[tokio::test]
async fn projects_without_sprints_or_releases() {
    let up = Up::new().await;
    let v = up.ok("/api/projects/PAY/work/sprints").await;
    assert_eq!(v["sprints"], json!([]));
    let v = up.ok("/api/projects/PAY/work/releases").await;
    assert_eq!((&v["releases"], &v["more"]), (&json!([]), &json!([])));
    // a release without a date is listed as well
    let v = up.ok("/api/projects/KIOSK/work/releases").await;
    let r = &v["releases"][0];
    assert_eq!((&r["date"], &r["days_left"]), (&json!(""), &Value::Null));
}

#[tokio::test]
async fn an_error_in_one_part_leaves_the_others() {
    let up = Up::new().await;
    up.jira.no_sprints.store(true, Ordering::SeqCst);
    let v = up.ok("/api/projects/SHOP/work/sprints").await;
    assert_eq!((&v["sprints"], &v["unread"]), (&json!([]), &json!(true)));
    let v = up.ok("/api/projects/SHOP/work/releases").await;
    assert_eq!(v["releases"][0]["name"], "2.4");
    // what could not be read is not kept
    up.jira.no_sprints.store(false, Ordering::SeqCst);
    let v = up.ok("/api/projects/SHOP/work/sprints").await;
    assert_eq!(v["sprints"][0]["name"], "SHOP Sprint 15");
    assert_eq!(v["unread"], false);

    let up = Up::new().await;
    up.jira.no_versions.store(true, Ordering::SeqCst);
    let (status, v) = up.get("/api/projects/SHOP/work/releases").await;
    assert_eq!(status, 502, "{v}");
    let v = up.ok("/api/projects/SHOP/work/sprints").await;
    assert_eq!(v["sprints"][0]["name"], "SHOP Sprint 15");
}

#[tokio::test]
async fn a_specification_says_where_it_stands() {
    let up = Up::new().await;
    let d = up.post("/api/projects/SHOP/specs/sample", json!({})).await;
    let id = d["id"].as_str().unwrap();
    let v = up.ok("/api/projects/SHOP/work/documents").await;
    let w = &v["documents"][0];
    assert_eq!((&w["kind"], &w["step"]), (&json!("spec"), &json!(1)));
    assert_eq!(w["now"][0]["what"], "check");
    // the page of the document says the same, with a row for each requirement
    let one = up
        .ok(&format!("/api/projects/SHOP/documents/spec/{id}"))
        .await;
    assert_eq!(
        (&one["steps"], &one["now"], &one["step"]),
        (&w["steps"], &w["now"], &w["step"])
    );
    assert_eq!(one["rows"].as_array().unwrap().len(), 11);
    let (status, _) = up.get("/api/projects/SHOP/documents/spec/none").await;
    assert_eq!(status, 404);

    // a task shows while it runs and after it, with the document it is about
    let r =
        up.c.post(format!("{}/api/projects/SHOP/specs/{id}/check", up.base));
    assert_eq!(r.send().await.unwrap().status().as_u16(), 202);
    let mut seen = Value::Null;
    for _ in 0..200 {
        let v = up.ok("/api/jobs").await;
        if let Some(j) = v["ended"].as_array().and_then(|l| l.first()) {
            assert_eq!(v["running"], json!([]));
            seen = j.clone();
            break;
        }
        assert_eq!(v["running"][0]["project"], "SHOP", "{v}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        (&seen["kind"], &seen["state"], &seen["on"], &seen["tab"]),
        (&json!("specs"), &json!("done"), &json!(id), &json!("specs"))
    );
    assert_eq!(seen["about"], d["name"]);
    // cancelling what does not run any more does nothing
    up.post("/api/jobs/cancel", json!({"job": seen["job"]}))
        .await;
    let v = up.ok("/api/projects/SHOP/work/documents").await;
    let w = &v["documents"][0];
    assert_eq!(w["steps"][0]["done"], true);
    // its stories have failed tests in Jira: that comes first
    assert_eq!(w["now"][0]["what"], "failed", "{w}");
}

#[tokio::test]
async fn finished_sprints_and_releases_keep_their_figures() {
    let up = Up::new().await;
    let v = up.ok("/api/projects/SHOP/work/finished").await;
    let s = &v["sprints"]["sprints"][0];
    assert_eq!(s["name"], "SHOP Sprint 14", "{v}");
    assert_eq!((&s["stories"], &s["tested"]), (&json!(2), &json!(2)));
    let names = |v: &Value| {
        let l = v["releases"].as_array().unwrap().iter();
        l.map(|r| r["name"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(names(&v), [json!("2.3")], "2.4 is not released");
    let r = &v["releases"][0];
    assert_eq!((&r["stories"], &r["signed"]), (&json!(2), &Value::Null));
    let asked = up.jira.take();
    println!("{} requests:\n{}", asked.len(), asked.join("\n"));
    assert!(asked.len() <= 14, "{}", asked.join("\n"));
    // a sign-off shows at once, and Jira is not asked again for it
    let sign = json!({"version": "2.3", "decision": "go", "signed_by": "Ayşe"});
    up.post("/api/projects/SHOP/signoff", sign).await;
    up.jira.take();
    let v = up.ok("/api/projects/SHOP/work/finished").await;
    let signed = &v["releases"][0]["signed"];
    assert_eq!(
        (&signed["decision"], &signed["signed_by"]),
        (&json!("go"), &json!("Ayşe"))
    );
    assert_eq!(up.jira.take(), Vec::<String>::new());
    // the newest first; a project without boards has no sprints
    let v = up.ok("/api/projects/PAY/work/finished").await;
    assert_eq!(names(&v), [json!("2.1"), json!("2.0")]);
    assert_eq!(v["sprints"]["sprints"], json!([]));
}

/// The page of a release: the report, and its stories with the states of the page of a sprint.
#[tokio::test]
async fn the_page_of_a_release_reads_little() {
    let up = Up::new().await;
    let r = up.ok("/api/projects/SHOP/signoff?version=2.4").await;
    let f = &r["failing"][0];
    assert_eq!(f["test"], "SHOP-103");
    // its NCR was closed before the test failed: a new report is needed
    assert_eq!(
        (&f["need"]["act"], &f["again_in"]),
        (&json!("report"), &Value::Null)
    );
    assert_eq!(f["need"]["problems"][0]["key"], "SHOP-11");
    // who has it in Jira, where Jira says so
    assert_eq!(r["bugs"][0]["assignee"], "Demo Tester", "{}", r["bugs"]);
    let who = |l: &Value, key: &str| {
        let mut l = l.as_array().unwrap().iter();
        l.find(|x| x["key"] == key).unwrap()["assignee"].clone()
    };
    assert_eq!(who(&r["executions"], "SHOP-401"), "Mehmet Kaya");
    assert_eq!(who(&r["stories"]["without_tests"], "SHOP-3"), "");
    let status = up.jira.take();
    println!("status: {}\n{}", status.len(), status.join("\n"));
    assert!(status.len() <= 14, "{}", status.join("\n"));

    let v = up.ok("/api/projects/SHOP/sprints/release%3A2.4").await;
    assert_eq!((&v["release"], &v["sprint"]), (&json!("2.4"), &Value::Null));
    let keys: Vec<&str> = v["stories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["SHOP-2", "SHOP-3", "SHOP-4"]);
    assert_eq!(v["stories"][0]["state"]["need"]["act"], "report");
    let stories = up.jira.take();
    println!("stories: {}\n{}", stories.len(), stories.join("\n"));
    assert!(stories.len() <= 8, "{}", stories.join("\n"));
}

#[tokio::test]
async fn drafts_questions_and_texts_of_documents_are_gathered() {
    let up = Up::new().await;
    let none = up.ok("/api/projects/SHOP/other-drafts").await;
    assert_eq!(none, json!({"specs": [], "gaps": []}));
    let d = up.post("/api/projects/SHOP/specs/sample", json!({})).await;
    let id = d["id"].as_str().unwrap();
    let run = json!({"steps": ["check", "stories", "tests", "e2e", "groups"]});
    let plan = format!("/api/projects/SHOP/specs/{id}/plan");
    up.post(&format!("{plan}/run"), run).await;
    for _ in 0..400 {
        let v = up.ok("/api/projects/SHOP/specs/progress").await;
        if v["state"] != "running" {
            assert_eq!(v["state"], "done", "{v}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let v = up.ok("/api/projects/SHOP/other-drafts").await;
    let items = v["specs"][0]["items"].as_array().unwrap().clone();
    let of = |kind: &str| items.iter().filter(|x| x["kind"] == kind).count();
    let (stories, tests) = (of("story"), of("test") + of("e2e"));
    assert!(
        stories > 1 && tests > stories,
        "{stories} stories, {tests} tests"
    );
    assert_eq!(v["specs"][0]["ready"], 0);
    // the numbers of the menu count the same
    let o = up.ok("/api/overview?project=SHOP").await;
    assert_eq!(
        o["projects"][0]["others"],
        json!({"stories": stories, "tests": tests})
    );
    // approved in the list is approved in the plan, and the other way round
    let story = items.iter().find(|x| x["kind"] == "story").unwrap();
    let one = |status: &str| json!({"ids": [story["id"]], "status": status});
    up.post(&format!("{plan}/review"), one("approved")).await;
    let v = up.ok("/api/projects/SHOP/other-drafts").await;
    let now = v["specs"][0]["items"].as_array().unwrap().iter();
    let now = now.filter(|x| x["status"] == "approved").count();
    assert_eq!((now, &v["specs"][0]["ready"]), (1, &json!(1)));
    // what its stories ask, with the story each question is about
    let q = up.ok("/api/projects/SHOP/questions").await;
    assert_eq!(
        (&q[0]["kind"], &q[0]["id"]),
        (&json!("spec"), &json!(id)),
        "{q}"
    );
    let q = &q[0]["questions"][0];
    assert!(items.iter().any(|x| x["id"] == q["story"]), "{q}");
    // the text of the requirements is searched, all words of it
    let find = |q: &str| format!("/api/projects/SHOP/documents/search?q={q}");
    let h = up.ok(&find("LOCKED%20minutes")).await;
    assert_eq!((&h["total"], &h["hits"][0]["doc"]), (&json!(1), &json!(id)));
    assert_eq!(up.ok(&find("locked%20banana")).await["total"], 0);
    assert_eq!(up.ok(&find("%20")).await["total"], 0);
}

/// The requirements and clauses that count for a release are two checks of its sign-off. They
/// need no request to Jira when the overview has read the results shortly before.
#[tokio::test]
async fn a_release_is_checked_against_its_requirements_and_standards() {
    let up = Up::new().await;
    let release = "/api/projects/SHOP/signoff?version=2.4";
    let check = |r: &Value, id: &str| {
        let l = r["criteria"].as_array().unwrap().iter();
        l.clone().find(|c| c["id"] == id).cloned()
    };
    let r = up.ok(release).await;
    let alone = up.jira.take().len();
    // the project has no document: no line and no request more
    assert_eq!(r["documents"], Value::Null);
    assert!(check(&r, "requirements").is_none() && check(&r, "clauses").is_none());
    let before = r["suggested"].clone();
    let sign = json!({"version": "2.4", "decision": "no_go", "signed_by": "Ayşe"});
    let old = up.post("/api/projects/SHOP/signoff", sign.clone()).await;

    // a specification that nobody compared with the stories: it has requirements without a story
    let d = up.post("/api/projects/SHOP/specs/sample", json!({})).await;
    let id = d["id"].as_str().unwrap();
    let r = up.ok(release).await;
    let c = check(&r, "requirements").unwrap();
    assert_eq!((&c["ok"], &c["advisory"]), (&json!(false), &json!(true)));
    assert_eq!(
        c["text"],
        "No requirement is in this release; 11 more requirements have no story"
    );
    assert_eq!(r["suggested"], before, "advice does not change it");

    let r =
        up.c.post(format!("{}/api/projects/SHOP/specs/{id}/check", up.base));
    assert_eq!(r.send().await.unwrap().status().as_u16(), 202);
    for _ in 0..200 {
        let v = up.ok("/api/jobs").await;
        if v["running"] == json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // only requirements whose stories are in 2.4 count; those of other releases do not
    let way = up
        .ok(&format!("/api/projects/SHOP/documents/spec/{id}"))
        .await;
    let rows = way["rows"].as_array().unwrap();
    let of = |r: &Value| -> Vec<String> {
        let l = r["stories"].as_array().unwrap().iter();
        l.map(|s| s.as_str().unwrap().to_string()).collect()
    };
    let here = |r: &&Value| {
        of(r)
            .iter()
            .any(|s| s == "SHOP-2" || s == "SHOP-3" || s == "SHOP-4")
    };
    let counted: Vec<&Value> = rows.iter().filter(here).collect();
    let bare = rows.iter().filter(|r| of(r).is_empty()).count();
    let failed = counted.iter().filter(|r| r["state"] == "failed").count();
    assert!(!counted.is_empty() && failed > 0 && counted.len() + bare < rows.len());
    up.jira.take();
    let r = up.ok(release).await;
    let asked = up.jira.take();
    println!("read shortly before: {} instead of {alone}", asked.len());
    // from nothing, as "Read Jira again" does it: the test executions of the project once more
    let again = up.c.get(format!("{}{release}", up.base));
    let again = again.header("X-Jira-Fresh", "1").send().await.unwrap();
    assert_eq!(again.status().as_u16(), 200);
    let asked = up.jira.take();
    println!("with a document: {} instead of {alone}", asked.len());
    println!("{}", asked.join("\n"));
    assert!(asked.len() <= alone + 3, "{}", asked.join("\n"));
    let v = &r["documents"]["requirements"];
    assert_eq!(v["total"], counted.len());
    assert_eq!(
        (&v["failed"], &v["without_story"]),
        (&json!(failed), &json!(bare))
    );
    let c = check(&r, "requirements").unwrap();
    // its test failed: that is told like other failed tests
    assert_eq!((&c["ok"], &c["advisory"]), (&json!(false), &json!(false)));
    let one = &r["documents"]["list"][0];
    assert_eq!(one["elsewhere"], rows.len() - counted.len() - bare);
    assert_eq!(one["bad"][0]["tests"][0]["key"], "SHOP-103", "{one}");

    // a standard: imported, nothing of it applies yet, so it does not count
    let (name, body) = jira_test_assistant::demo::SAMPLE_STANDARD;
    let url = format!(
        "{}/api/standards?name={name}&project=SHOP&ways=shows",
        up.base
    );
    let r = up.c.post(url).body(body.to_vec()).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 202);
    for _ in 0..400 {
        if up.ok("/api/standards/progress").await["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(check(&up.ok(release).await, "clauses").is_none());
    let all = up.ok("/api/standards?project=SHOP").await;
    let std = all["standards"][0]["id"].as_str().unwrap().to_string();
    let v = up.ok(&format!("/api/standards/{std}?project=SHOP")).await;
    let chapters: Vec<&Value> = v["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["id"])
        .collect();
    let its = format!("/api/projects/SHOP/standards/{std}");
    up.post(
        &format!("{its}/scope"),
        json!({"chapters": chapters, "on": true}),
    )
    .await;
    let r = up.ok(release).await;
    let c = check(&r, "clauses").unwrap();
    assert_eq!((&c["ok"], &c["advisory"]), (&json!(false), &json!(true)));
    let total = r["documents"]["clauses"]["total"].as_u64().unwrap();
    assert!(
        total > 2 && c["text"].as_str().unwrap().starts_with("0 of "),
        "{c}"
    );
    // one clause has a test that passed, another one that failed
    let m = up.ok(&format!("{its}/matrix")).await;
    let link = |n: usize, key: &str| json!({"item": m["rows"][n]["item"], "key": key, "on": true});
    up.post(&format!("{its}/link"), link(0, "SHOP-101")).await;
    let v = &up.ok(release).await["documents"]["clauses"];
    assert_eq!((&v["passed"], &v["failed"]), (&json!(1), &json!(0)), "{v}");
    up.post(&format!("{its}/link"), link(1, "SHOP-103")).await;
    let r = up.ok(release).await;
    let v = &r["documents"]["clauses"];
    assert_eq!((&v["passed"], &v["failed"]), (&json!(1), &json!(1)), "{v}");
    assert_eq!(check(&r, "clauses").unwrap()["advisory"], false);
    // every other release has the standard as well, until it is left out of one
    let leave = |version: &str, out: bool| {
        let to = format!("{}/api/projects/SHOP/signoff/standards", up.base);
        let b = json!({"version": version, "standard": std, "out": out});
        up.c.put(to).json(&b).send()
    };
    assert!(leave("2.4", true).await.unwrap().status().is_success());
    let r = up.ok(release).await;
    assert!(check(&r, "clauses").is_none(), "left out");
    let l = r["documents"]["list"].as_array().unwrap();
    assert_eq!(
        l.iter().find(|d| d["kind"] == "standard").unwrap()["out"],
        true
    );
    let next = up.ok("/api/projects/SHOP/signoff?version=2.3").await;
    assert!(check(&next, "clauses").is_some(), "only of 2.4");
    // the document says it, without the texts of the requirements
    let md = up.c.get(format!("{}{release}&format=md", up.base));
    let md = md.send().await.unwrap().text().await.unwrap();
    assert!(md.contains("## Requirements and standards"), "{md}");
    assert!(md.contains("does not count for this release"), "{md}");
    assert!(md.contains("(SHOP-103)"), "{md}");
    let text = rows[0]["text"].as_str().unwrap();
    assert!(!md.contains(text), "{text}");
    assert!(leave("2.4", false).await.unwrap().status().is_success());
    assert!(check(&up.ok(release).await, "clauses").is_some());

    // what was signed off before stays as it was
    let was = up
        .ok(&format!("/api/projects/SHOP/signoff/{}", old["id"]))
        .await;
    assert!(was["report"]["documents"].is_null());
    let new = up.post("/api/projects/SHOP/signoff", sign).await;
    assert!(new["report"]["documents"]["clauses"]["total"].is_u64());
    // a failed read of the results is no reason to say that something passed
    assert_eq!(
        up.ok("/api/projects/SHOP/signoff?version=2.4").await["suggested"],
        before
    );
}

/// The status on one page, of a release and of the Portfolio, as Word and PDF, in the language
/// that documents are written in.
#[tokio::test]
async fn the_status_on_one_page_is_a_file() {
    let up = Up::new().await;
    for (key, name) in [
        ("SHOP", "Demo Web Shop"),
        ("PORTAL", "Demo Customer Portal"),
    ] {
        let pin = json!({"pin": {"key": key, "name": name, "pinned": true}});
        let r = up.c.put(format!("{}/api/prefs", up.base)).json(&pin);
        assert!(r.send().await.unwrap().status().is_success());
    }
    for (path, name) in [
        (
            "/api/projects/SHOP/signoff?version=2.4",
            "release-status-SHOP-2.4",
        ),
        ("/api/lead/report?scope=project:PORTAL", "test-status-"),
    ] {
        for (f, start) in [("docx", &b"PK"[..]), ("pdf", &b"%PDF-"[..])] {
            let r = up.c.get(format!("{}{path}&format={f}", up.base));
            let r = r.send().await.unwrap();
            assert_eq!(r.status().as_u16(), 200, "{path} {f}");
            let said = r.headers()["content-disposition"].to_str().unwrap();
            assert!(said.starts_with(&format!("attachment; filename=\"{name}")));
            assert!(said.ends_with(&format!(".{f}\"")), "{said}");
            let body = r.bytes().await.unwrap();
            assert!(body.starts_with(start) && body.len() > 2000);
            if f == "pdf" {
                let pages = pdf_extract::extract_text_from_mem_by_pages(&body).unwrap();
                assert_eq!(pages.len(), 1);
                let of = |t: &str| pages[0].contains(t);
                assert!(of("What is in the way") && of("Demo "), "{}", pages[0]);
            }
        }
    }
    let r = up
        .get("/api/projects/SHOP/signoff?version=9&format=pdf")
        .await;
    assert_eq!(r.0, 404);
}
