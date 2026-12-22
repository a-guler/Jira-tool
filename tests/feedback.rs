//! Feedback on drafts: the reviewer says what to change, the AI changes the draft, and every
//! change can be undone. For test drafts, planned stories and tests, missing stories and the
//! report of a bug.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira, SAMPLE_SPEC};
use jira_test_assistant::models::SuggestedTest;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

type Asked = Arc<Mutex<Vec<(String, String)>>>;
type During = Arc<Mutex<Option<Box<dyn FnOnce(&Store) + Send>>>>;

/// The demo AI. `down`: no answer; `during`: what happens while it works.
struct Model {
    asked: Asked,
    down: Mutex<bool>,
    during: During,
    store: Arc<Store>,
}
#[async_trait]
impl Ai for Model {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        let ask = (system.to_string(), user.to_string());
        self.asked.lock().unwrap().push(ask);
        if *self.down.lock().unwrap() {
            anyhow::bail!("AI gateway returned 503: overloaded");
        }
        let during = self.during.lock().unwrap().take();
        if let Some(f) = during {
            f(&self.store);
        }
        DemoAi.complete(system, user, schema).await
    }
}

struct Up {
    base: String,
    store: Arc<Store>,
    ai: Arc<Model>,
}

async fn serve() -> Up {
    let mut s = Settings::demo();
    s.dry_run = false;
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let ai = Arc::new(Model {
        asked: Asked::default(),
        down: Mutex::new(false),
        during: During::default(),
        store: store.clone(),
    });
    app.set_analyzer(Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: ai.clone(),
        store: store.clone(),
        embedder: Some(Arc::new(jira_test_assistant::embed::DemoEmbedder)),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/projects/SHOP", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    Up { base, store, ai }
}

impl Up {
    async fn send(&self, m: &str, path: &str, b: Value) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{path}", self.base))
            .json(&b)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn ok(&self, m: &str, path: &str, b: Value) -> Value {
        let (status, v) = self.send(m, path, b).await;
        assert_eq!(status, 200, "{m} {path}: {v}");
        v
    }
    async fn get(&self, path: &str) -> Value {
        self.ok("GET", path, json!(null)).await
    }
    async fn say(&self, on: &str, text: &str) -> Value {
        self.ok("POST", "/feedback", json!({"on": on, "text": text}))
            .await
    }
    /// Start a job and wait for its end.
    async fn job(&self, path: &str, b: Value, progress: &str) {
        let (status, v) = self.send("POST", path, b).await;
        assert_eq!(status, 202, "{v}");
        for _ in 0..400 {
            let v = self.get(progress).await;
            if v["state"] != "running" {
                assert_eq!(v["state"], "done", "{v}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{progress} does not end");
    }
    /// A draft with two steps, and its number.
    fn draft(&self, title: &str) -> i64 {
        let t: SuggestedTest = serde_json::from_value(json!({
            "title": title, "covers": "SHOP-3", "scenario": "Discount code", "type": "functional",
            "priority": "High", "preconditions": "A cart with one product",
            "steps": [
                {"action": "Open the cart page", "expected": "The cart shows the product"},
                {"action": "Enter the discount code SAVE10", "expected": "The total is 10 % lower"}],
        }))
        .unwrap();
        self.store.add_draft("SHOP", &t).unwrap().unwrap()
    }
    fn steps(&self, id: i64) -> usize {
        self.store.get_draft(id).unwrap().unwrap().test.steps.len()
    }
    fn status(&self, id: i64) -> String {
        self.store.get_draft(id).unwrap().unwrap().status
    }
}

fn last(v: &Value) -> &Value {
    v["messages"].as_array().unwrap().last().unwrap()
}

#[tokio::test]
async fn a_test_draft_is_changed_and_changed_back() {
    let up = serve().await;
    let id = up.draft("The discount code lowers the total");
    let on = format!("test:{id}");
    assert_eq!(
        up.get(&format!("/feedback?on={on}")).await["messages"],
        json!([])
    );
    up.store
        .set_status(id, "approved", Some("Anna"), None)
        .unwrap();

    let v = up.say(&on, "Add more steps please").await;
    let m = last(&v);
    assert!(
        m["reply"].as_str().unwrap().contains("I added step 3"),
        "{m}"
    );
    assert_eq!(m["changes"][0]["op"], "added", "{m}");
    assert_eq!(m["changes"][0]["n"], 3);
    assert_eq!(m["changes"].as_array().unwrap().len(), 1, "{m}");
    assert!(m["before"].is_null(), "the versions stay in the store");
    assert_eq!(up.steps(id), 3);
    // the change was not reviewed yet
    assert_eq!(up.status(id), "draft");

    // the AI gets the story, the draft as it is now and what was said before
    let v = up.say(&on, "That is too many steps now").await;
    assert_eq!(last(&v)["changes"][0]["op"], "removed");
    assert_eq!(up.steps(id), 2);
    let (system, user) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    assert!(user.contains("SHOP-3 [Story]"), "{user}");
    assert!(user.contains("Reviewer: Add more steps please"), "{user}");
    assert!(user.contains("Reload the page"), "{user}");
    assert!(system.contains("THE DRAFT IS A TEST CASE"));

    // a question changes nothing
    let v = up.say(&on, "Why is the priority High?").await;
    assert_eq!(last(&v)["changes"], json!([]));
    assert!(last(&v)["reply"].as_str().unwrap().len() > 10);
    assert_eq!(v["undo"]["edited"], false);

    // back, one change at a time
    let undo = json!({"on": on});
    let v = up.ok("POST", "/feedback/undo", undo.clone()).await;
    assert_eq!(v["messages"][1]["undone"], true);
    assert_eq!(up.steps(id), 3);
    let v = up.ok("POST", "/feedback/undo", undo.clone()).await;
    assert_eq!(up.steps(id), 2);
    assert!(v["undo"].is_null());
    let (status, _) = up.send("POST", "/feedback/undo", undo).await;
    assert_eq!(status, 400);
    let d = up.store.get_draft(id).unwrap().unwrap().test;
    assert_eq!(d.steps[0].action, "Open the cart page");
    // back at the AI's version: there is nothing to learn from it
    let k = up.store.get_setting("knowledge:SHOP").unwrap().unwrap();
    assert_eq!(k["edits"], json!([]));
    // the list of drafts says that something was said about it
    let list = up.get("/drafts").await;
    assert_eq!(list[0]["feedback"], 3);
}

#[tokio::test]
async fn a_change_by_hand_is_not_lost() {
    let up = serve().await;
    let id = up.draft("The discount code lowers the total");
    let on = format!("test:{id}");
    // edited while the AI works
    let edit = move |s: &Store| {
        let mut t = s.get_draft(id).unwrap().unwrap().test;
        t.title = "My own title".into();
        s.update_test(id, &t).unwrap();
    };
    *up.ai.during.lock().unwrap() = Some(Box::new(edit));
    let b = json!({"on": on, "text": "Add more steps"});
    let (status, v) = up.send("POST", "/feedback", b).await;
    assert_eq!(status, 409, "{v}");
    assert_eq!(up.steps(id), 2);
    let d = up.store.get_draft(id).unwrap().unwrap();
    assert_eq!(d.test.title, "My own title");

    // edited after the change: undo asks first
    up.say(&on, "Add more steps").await;
    let mut t = up.store.get_draft(id).unwrap().unwrap().test;
    t.preconditions = "Two products".into();
    up.store.update_test(id, &t).unwrap();
    let v = up.get(&format!("/feedback?on={on}")).await;
    assert_eq!(v["undo"]["edited"], true);
    let (status, _) = up.send("POST", "/feedback/undo", json!({"on": on})).await;
    assert_eq!(status, 409);
    let b = json!({"on": on, "edited": true});
    up.ok("POST", "/feedback/undo", b).await;
    let d = up.store.get_draft(id).unwrap().unwrap().test;
    assert_eq!((d.steps.len(), d.title.as_str()), (2, "My own title"));
    assert_eq!(d.preconditions, "A cart with one product");
}

#[tokio::test]
async fn what_cannot_be_changed_says_so() {
    let up = serve().await;
    let id = up.draft("The discount code lowers the total");
    let on = format!("test:{id}");
    let say = |on: &str, text: &str| json!({"on": on, "text": text});
    for (on, text, want) in [
        (on.as_str(), "  ", 400),
        (on.as_str(), &"x".repeat(2001), 400),
        ("test:999", "Add steps", 404),
        ("story:none", "Add steps", 404),
        ("plan:d1:s1", "Add steps", 404),
        ("nothing", "Add steps", 404),
    ] {
        let (status, v) = up.send("POST", "/feedback", say(on, text)).await;
        assert_eq!(status, want, "{on}: {v}");
    }
    assert!(up.ai.asked.lock().unwrap().is_empty());
    // another project's draft
    let other = up.base.replace("SHOP", "PORTAL");
    let r = jira_test_assistant::http::client()
        .post(format!("{other}/feedback"))
        .json(&say(&on, "Add steps"));
    assert_eq!(r.send().await.unwrap().status(), 404);
    // the AI is down
    *up.ai.down.lock().unwrap() = true;
    let (status, v) = up
        .send("POST", "/feedback", say(&on, "Add more steps"))
        .await;
    assert_eq!(status, 502, "{v}");
    assert!(v["detail"].as_str().unwrap().contains("503"), "{v}");
    *up.ai.down.lock().unwrap() = false;
    assert_eq!(
        up.get(&format!("/feedback?on={on}")).await["messages"],
        json!([])
    );
    // in Jira
    up.store.mark_published(id, "SHOP-900").unwrap();
    let (status, _) = up
        .send("POST", "/feedback", say(&on, "Add more steps"))
        .await;
    assert_eq!(status, 409);
}

#[tokio::test]
async fn facts_about_the_application_are_kept_for_other_drafts() {
    let up = serve().await;
    let on = format!("test:{}", up.draft("The discount code lowers the total"));
    let said = "The discount field is in the toolbar above the cart";
    let v = up.say(&on, said).await;
    let m = last(&v);
    assert_eq!(m["remember"][0]["kind"], "application", "{m}");
    assert_eq!(m["remember"][0]["saved"], false);
    // nothing is kept before the reviewer wants it
    let k = up.get("/knowledge").await;
    assert_eq!(k["application"], json!([]));
    let r = &m["remember"][0];
    let b = json!({"kind": r["kind"], "text": r["text"]});
    up.ok("POST", "/feedback/remember", b.clone()).await;
    up.ok("POST", "/feedback/remember", b).await;
    let k = up.get("/knowledge").await;
    let kept = k["application"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let v = up.get(&format!("/feedback?on={on}")).await;
    assert_eq!(v["messages"][0]["remember"][0]["saved"], true);

    // another draft about it gets the fact, and it is not offered again
    let on = format!("test:{}", up.draft("An expired discount code is refused"));
    let v = up.say(&on, said).await;
    let (system, _) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    assert!(system.contains("Where things are in the application"));
    assert!(system.contains("in the toolbar above the cart"), "{system}");
    assert_eq!(last(&v)["remember"], json!([]));
    // a story about something else does not
    let k = jira_test_assistant::knowledge::Knowledge {
        application: vec![
            said.into(),
            "Dışa aktar düğmesi sipariş listesindedir".into(),
        ],
        ..Default::default()
    };
    assert_eq!(k.story_text("SHOP-9", "Users can reset their password"), "");
    let t = k.story_text("SHOP-9", "Müşteri siparişlerini görür");
    assert!(
        t.contains("Dışa aktar") && !t.contains("discount"),
        "other endings count: {t}"
    );
    // only lists that exist
    let b = json!({"kind": "brief", "text": "x"});
    let (status, _) = up.send("POST", "/feedback/remember", b).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn what_reviewers_ask_for_teaches_the_ai() {
    let up = serve().await;
    for t in ["First test", "Second test"] {
        let on = format!("test:{}", up.draft(t));
        up.say(&on, "Too many steps, keep it short").await;
    }
    let k = up.store.get_setting("knowledge:SHOP").unwrap().unwrap();
    assert_eq!(k["edits"][0]["said"][0], "Too many steps, keep it short");
    up.ok("POST", "/knowledge/lessons/learn", json!({})).await;
    let (_, user) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    assert!(
        user.contains("asked for: Too many steps, keep it short"),
        "{user}"
    );
}

#[tokio::test]
async fn planned_stories_and_tests_take_feedback() {
    let up = serve().await;
    let r = jira_test_assistant::http::client()
        .post(format!("{}/specs?name=spec.txt", up.base))
        .header("Content-Type", "application/octet-stream")
        .body(SAMPLE_SPEC)
        .send()
        .await
        .unwrap();
    let v: Value = r.json().await.unwrap();
    let doc = v["id"].as_str().or(v["docs"][0]["id"].as_str());
    let doc = doc.unwrap().to_string();
    let plan = format!("/specs/{doc}/plan");
    let run = json!({"steps": ["stories", "tests"]});
    up.job(&format!("{plan}/run"), run, "/specs/progress").await;
    let p = up.get(&plan).await;
    let s = &p["stories"][0];
    let (sid, first) = (s["id"].as_str().unwrap(), s["criteria"][0]["id"].clone());
    let ids = json!({"ids": [sid, p["tests"][0]["id"]], "status": "approved"});
    up.ok("POST", &format!("{plan}/review"), ids).await;

    let on = format!("plan:{doc}:{sid}");
    let v = up.say(&on, "Add more criteria").await;
    let m = last(&v);
    assert_eq!(m["changes"][0]["field"], "criteria", "{m}");
    let (_, user) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    assert!(user.contains("REQUIREMENTS IT COMES FROM\n- "), "{user}");
    let now = up.get(&plan).await;
    let s2 = &now["stories"][0];
    assert_eq!(s2["status"], "draft");
    assert_eq!(s2["edited"], true);
    let (a, b) = (&s["criteria"], &s2["criteria"]);
    assert_eq!(b.as_array().unwrap().len(), a.as_array().unwrap().len() + 1);
    // tests still point to the criteria that stayed, which keep their requirements
    assert_eq!(s2["criteria"][0]["id"], first);
    assert_eq!(s2["criteria"][0]["reqs"], s["criteria"][0]["reqs"]);
    // removed and taken back: the same criterion again
    up.say(&on, "Too many criteria").await;
    up.ok("POST", "/feedback/undo", json!({"on": on})).await;
    let now = up.get(&plan).await;
    assert_eq!(now["stories"][0]["criteria"][0]["id"], first);

    let t = &p["tests"][0];
    let on = format!("plan:{doc}:{}", t["id"].as_str().unwrap());
    let v = up.say(&on, "More steps").await;
    assert_eq!(last(&v)["changes"][0]["field"], "steps");
    let (_, user) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    assert!(user.contains("(this test checks it)"), "{user}");
    let now = up.get(&plan).await;
    assert_eq!(now["tests"][0]["status"], "draft");
    let n = |v: &Value| v["test"]["steps"].as_array().unwrap().len();
    assert_eq!(n(&now["tests"][0]), n(t) + 1);

    // with the document, what was said about its drafts goes too
    assert_eq!(up.store.feedback_counts("SHOP").unwrap().len(), 2);
    up.ok("DELETE", &format!("/specs/{doc}"), json!(null)).await;
    assert!(up.store.feedback_counts("SHOP").unwrap().is_empty());
}

#[tokio::test]
async fn missing_stories_take_feedback() {
    let up = serve().await;
    up.job("/stories/find", json!({}), "/stories/progress")
        .await;
    let v = up.get("/stories").await;
    let gaps = v["gaps"].as_array().unwrap();
    let g = gaps
        .iter()
        .find(|g| !g["evidence"].as_array().unwrap().is_empty());
    let id = g.unwrap()["id"].as_str().unwrap().to_string();
    let on = format!("story:{id}");
    let b = json!({"on": on, "text": "Add more"});
    let (status, v) = up.send("POST", "/feedback", b).await;
    assert_eq!(status, 400, "there is no draft yet: {v}");
    let draft = format!("/stories/{id}/draft");
    let g = up.ok("POST", &draft, json!({})).await;
    let n = g["draft"]["criteria"].as_array().unwrap().len();
    let v = up.say(&on, "Add more criteria").await;
    assert_eq!(last(&v)["changes"][0]["op"], "added");
    let of = |v: &Value| {
        let mut all = v["gaps"].as_array().unwrap().iter();
        all.find(|g| g["id"] == id.as_str()).unwrap()["draft"].clone()
    };
    let d = of(&up.get("/stories").await);
    assert_eq!(d["criteria"].as_array().unwrap().len(), n + 1);
    assert_eq!(d["criteria"][0], g["draft"]["criteria"][0]);
    up.ok("POST", "/feedback/undo", json!({"on": on})).await;
    let d = of(&up.get("/stories").await);
    assert_eq!(d["criteria"], g["draft"]["criteria"]);
    // drafted again: the conversation was about the old draft
    up.ok("POST", &draft, json!({})).await;
    let v = up.get(&format!("/feedback?on={on}")).await;
    assert_eq!(v["messages"], json!([]));
}

#[tokio::test]
async fn a_bug_report_takes_feedback_before_it_is_created() {
    let up = serve().await;
    let b = json!({"test": "SHOP-103", "execution": "SHOP-401", "step": 2,
        "actual": "After logout the back button shows the account page"});
    let v = up.ok("POST", "/bugs/draft", b).await;
    let d = &v["draft"];
    let b = json!({"text": "Add more steps", "draft": d, "test": "SHOP-103", "issue_type": "Bug",
        "happened": "After logout the back button shows the account page",
        "said": [{"text": "Earlier words", "reply": "Done"}]});
    let r = up.ok("POST", "/bugs/feedback", b).await;
    assert_eq!(r["changes"][0]["op"], "added", "{r}");
    let n = d["steps"].as_array().unwrap().len();
    assert_eq!(r["draft"]["steps"].as_array().unwrap().len(), n + 1);
    // the rest is as it was, with values Jira knows
    for f in ["summary", "expected", "actual", "severity", "priority"] {
        assert_eq!(r["draft"][f], d[f], "{f}");
    }
    let (_, user) = up.ai.asked.lock().unwrap().last().cloned().unwrap();
    for t in [
        "THE FAILED TEST\nSHOP-103",
        "WHAT THE TESTER SAW\nAfter logout",
        "PRIORITIES: H",
        "Reviewer: Earlier words",
    ] {
        assert!(user.contains(t), "{t}: {user}");
    }
    assert!(up.store.feedback_counts("SHOP").unwrap().is_empty());
}

#[tokio::test]
async fn a_knowledge_file_of_an_older_app_takes_nothing_away() {
    let up = serve().await;
    let b = json!({"application": ["Export is in the toolbar"], "rules": ["Orders need approval"]});
    up.ok("PUT", "/knowledge", b).await;
    let mut file = up.get("/knowledge/export").await;
    file.as_object_mut().unwrap().remove("application");
    file["rules"] = json!([{"text": "Orders need approval"}, {"text": "Refunds take 5 days"}]);
    file.as_object_mut().unwrap().remove("hash");
    for mode in ["merge", "replace"] {
        let b = json!({"data": file, "mode": mode});
        let v = up.ok("POST", "/knowledge/import", b).await;
        let v = if v["knowledge"].is_object() {
            &v["knowledge"]
        } else {
            &v
        };
        assert_eq!(v["application"].as_array().unwrap().len(), 1, "{mode}");
        assert_eq!(v["rules"].as_array().unwrap().len(), 2, "{mode}");
    }
}
