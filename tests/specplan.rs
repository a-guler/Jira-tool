//! The whole process of a specification: draft stories, tests, end-to-end tests and test sets
//! from its requirements, reviewed, and created in Jira in an order in which every link has a
//! target. What the user changed stays, and a run that stops continues where it was.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira, SAMPLE_SPEC};
use jira_test_assistant::limits::{Meter, Metered};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

const WHY: &str = "AI gateway returned 503: the model is being replaced";

/// The demo AI; without an answer to requests that contain `out`.
#[derive(Default)]
struct Model {
    out: Mutex<Option<String>>,
    asked: Mutex<Vec<String>>,
}
#[async_trait]
impl Ai for Model {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        self.asked.lock().unwrap().push(user.to_string());
        let out = self.out.lock().unwrap().clone();
        if out.is_some_and(|t| system.contains(&t) || user.contains(&t)) {
            anyhow::bail!("{WHY}");
        }
        DemoAi.complete(system, user, schema).await
    }
}

struct Up {
    base: String,
    ai: Arc<Model>,
    app: Arc<App>,
    jira: Arc<DemoJira>,
}

async fn serve(change: impl FnOnce(&mut Settings)) -> Up {
    let mut s = Settings::demo();
    s.dry_run = false;
    change(&mut s);
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    let (ai, jira) = (Arc::new(Model::default()), Arc::new(DemoJira::default()));
    app.set_analyzer(Analyzer {
        s,
        jira: jira.clone(),
        ai: Arc::new(Metered::new(ai.clone(), Arc::new(Meter::default()), 0, 0)),
        store,
        embedder: Some(Arc::new(jira_test_assistant::embed::DemoEmbedder)),
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/projects/SHOP", l.local_addr().unwrap());
    let router = router(app.clone());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    Up {
        base,
        ai,
        app,
        jira,
    }
}

const ALL: [&str; 5] = ["check", "stories", "tests", "e2e", "groups"];

impl Up {
    async fn send(&self, m: &str, path: &str, body: Value) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{path}", self.base))
            .json(&body)
            .send()
            .await
            .unwrap();
        let code = r.status().as_u16();
        let text = r.text().await.unwrap();
        (code, serde_json::from_str(&text).unwrap_or(json!(text)))
    }
    /// The sample document; the path of its plan.
    async fn sample(&self) -> String {
        let (code, d) = self.send("POST", "/specs/sample", json!({})).await;
        assert_eq!(code, 200, "{d}");
        format!("/specs/{}/plan", d["id"].as_str().unwrap())
    }
    async fn excel(&self) -> Vec<(String, Vec<Vec<String>>)> {
        let c = jira_test_assistant::http::client();
        let r = c.get(format!("{}/specs.xlsx", self.base)).send().await;
        sheets(&r.unwrap().bytes().await.unwrap())
    }
    async fn plan(&self, p: &str) -> Value {
        self.send("GET", p, json!({})).await.1
    }
    /// Start a job and wait for its end: its state, and its note or error.
    async fn job(&self, path: &str, body: Value) -> (String, String) {
        let (code, v) = self.send("POST", path, body).await;
        assert_eq!(code, 202, "{v}");
        for _ in 0..1200 {
            let p = self.send("GET", "/specs/progress", json!({})).await.1;
            if p["state"] != "running" {
                let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
                return (text("state"), text("note") + &text("error"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{path} did not end")
    }
    async fn run(&self, p: &str, steps: &[&str]) -> Value {
        let (state, said) = self.job(&format!("{p}/run"), json!({"steps": steps})).await;
        assert_eq!(state, "done", "{said}");
        self.plan(p).await
    }
    async fn approve(&self, p: &str, ids: &[String]) -> Value {
        let b = json!({"ids": ids, "status": "approved"});
        let (code, v) = self.send("POST", &format!("{p}/review"), b).await;
        assert_eq!(code, 200, "{v}");
        v
    }
    /// Another model: saved answers are not used again.
    fn new_model(&self) {
        let a = self.app.get();
        let mut s = a.s.clone();
        s.ai_model.push('+');
        self.app.set_analyzer(Analyzer {
            s,
            jira: a.jira.clone(),
            ai: a.ai.clone(),
            store: a.store.clone(),
            embedder: a.embedder.clone(),
        });
    }
}

/// The sheets of an Excel file with the texts of their rows.
fn sheets(bytes: &[u8]) -> Vec<(String, Vec<Vec<String>>)> {
    use calamine::Reader;
    let mut wb = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes)).unwrap();
    let all = wb.worksheets().into_iter();
    let texts = |r: &[calamine::Data]| r.iter().map(|c| c.to_string()).collect();
    all.map(|(n, r)| (n, r.rows().map(texts).collect()))
        .collect()
}

fn list<'a>(v: &'a Value, k: &str) -> &'a Vec<Value> {
    v[k].as_array().unwrap_or_else(|| panic!("no {k} in {v}"))
}
fn ids(v: &Value, k: &str) -> Vec<String> {
    let l = list(v, k).iter();
    l.map(|x| x["id"].as_str().unwrap().to_string()).collect()
}
fn everything(v: &Value) -> Vec<String> {
    [ids(v, "stories"), ids(v, "tests")].concat()
}
fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

#[tokio::test]
async fn from_the_document_to_jira() {
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;

    // every requirement no story describes is in one story, once
    let mut planned: Vec<&str> = list(&v, "stories")
        .iter()
        .flat_map(|s| strings(&s["reqs"]))
        .collect();
    planned.sort();
    assert_eq!(
        planned,
        ["3.1.3", "3.1.4", "3.2.3", "3.3.1", "3.3.2", "REQ-040"]
    );
    for s in list(&v, "stories") {
        assert_eq!(s["status"], "draft", "{s}");
        // every criterion says which requirement it comes from, and has a test
        assert!(
            list(s, "criteria")
                .iter()
                .all(|c| !strings(&c["reqs"]).is_empty()),
            "{s}"
        );
        assert_eq!(s["untested"], json!([]), "{s}");
    }
    // an epic of Jira is used when there is one for the area, else a new one
    let epic = |n: &str| {
        list(&v, "epics")
            .iter()
            .find(|e| e["name"] == n)
            .unwrap()
            .clone()
    };
    assert_eq!(epic("Customer accounts")["key"], "SHOP-20");
    assert_eq!(epic("Checkout and orders")["existing"], false);
    // a story in Jira that describes a requirement but has no test gets tests too
    let old: Vec<&Value> = list(&v, "tests")
        .iter()
        .filter(|t| t["stories"] == json!(["SHOP-3"]))
        .collect();
    assert!(!old.is_empty());
    assert_eq!(v["known"]["SHOP-3"], "Add product to cart");
    // with the test data of each step
    assert_eq!(old[0]["test"]["steps"][0]["data"], "anna@example.com");
    // end-to-end tests go through several stories
    let e2e: Vec<&Value> = list(&v, "tests")
        .iter()
        .filter(|t| t["kind"] == "e2e")
        .collect();
    assert_eq!(e2e.len(), 2);
    assert!(e2e.iter().all(|t| strings(&t["stories"]).len() >= 2));
    // each requirement ends in a test
    let c = &v["counts"];
    assert_eq!(
        (&c["requirements"], &c["with_story"], &c["with_test"]),
        (&json!(10), &json!(10), &json!(10))
    );
    // sets: by feature, smoke with one test per story, end-to-end, regression
    let set = |k: &str| {
        list(&v, "sets")
            .iter()
            .filter(|s| s["kind"] == k)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(set("feature").len(), 3);
    assert_eq!(strings(&set("smoke")[0]["tests"]).len(), 6);
    assert_eq!(strings(&set("e2e")[0]["tests"]).len(), 2);
    assert_eq!(set("regression").len(), 1);

    // the Excel file has the drafts, also before they are in Jira
    let sheets = up.excel().await;
    let of = |n: &str| sheets.iter().find(|s| s.0 == n).unwrap().1.clone();
    assert_eq!(of("Stories from the documents").len(), 6, "a head and 5");
    let tests = of("Tests from the documents");
    assert_eq!(tests.len(), 19);
    let e2e = tests.iter().find(|r| r[3] == "End-to-end").unwrap();
    assert!(e2e[5].contains(", ") && e2e[12].contains("1. "), "{e2e:?}");
    assert!(tests
        .iter()
        .any(|r| r[12].contains(" [anna@example.com] → ")));
    let reqs = of("Requirements");
    let row = reqs.iter().find(|r| r[1] == "3.1.3").unwrap();
    assert!(row[9].starts_with("Lock the account"), "{row:?}");

    // nothing goes to Jira without an approval
    let (code, said) = up.send("POST", &format!("{p}/create"), json!({})).await;
    assert_eq!(code, 400, "{said}");
    let v = up.approve(&p, &everything(&v)).await;
    assert_eq!(list(&v["ready"], "stories").len(), 5);
    assert_eq!(list(&v["ready"], "epics").len(), 1);

    let (state, said) = up
        .job(&format!("{p}/create"), json!({"fix_version": "2.4"}))
        .await;
    assert_eq!(state, "done", "{said}");
    assert_eq!(
        said,
        "Created in Jira: 1 epic, 5 stories, 18 tests and 6 test sets."
    );
    let v = up.plan(&p).await;
    let key = |id: &str| {
        let all = list(&v, "stories").iter();
        let s = all.clone().find(|s| s["id"] == id);
        s.map_or(id.to_string(), |s| {
            s["jira_key"].as_str().unwrap().to_string()
        })
    };
    let a = up.app.get();
    let issue = |k: String| {
        let a = a.clone();
        async move {
            a.jira
                .search(&format!("key in ({k})"), 1)
                .await
                .unwrap()
                .remove(0)
        }
    };
    for t in list(&v, "tests") {
        assert_eq!(t["status"], "created", "{t}");
        assert_eq!(t["warnings"], json!([]), "{t}");
        let i = issue(t["jira_key"].as_str().unwrap().into()).await;
        // linked to every story it checks
        for s in strings(&t["stories"]) {
            let k = key(s);
            let story = issue(k.clone()).await;
            assert!(
                story.links.iter().any(|l| l.key == i.key),
                "{} is not linked to {k}",
                i.key
            );
        }
        assert_eq!(i.fix_versions, ["2.4"]);
    }
    let story = issue(key(list(&v, "stories")[4]["id"].as_str().unwrap())).await;
    assert!(story.labels.contains(&"from-specification".to_string()));
    assert!(
        story.description.contains("REQ-040"),
        "{}",
        story.description
    );
    for s in list(&v, "sets") {
        assert!(!s["key"].as_str().unwrap().is_empty());
        assert_eq!(strings(&s["added"]).len(), strings(&s["tests"]).len());
    }
    // the document shows it at once
    let docs = up.send("GET", "/specs", json!({})).await.1;
    assert_eq!(
        docs["docs"][0]["counts"]["covered"], 10,
        "{}",
        docs["docs"][0]["counts"]
    );
    assert_eq!(docs["docs"][0]["counts"]["untested"], 0);
    // and there is nothing left to do, also after another run
    let v = up.run(&p, &["stories", "tests"]).await;
    assert_eq!(list(&v, "stories").len(), 5);
    assert_eq!(list(&v["ready"], "tests").len(), 0);
    let (code, _) = up.send("POST", &format!("{p}/create"), json!({})).await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn what_the_user_changed_stays() {
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    // the check comes first by itself: which requirements need a story is only known after it
    let v = up.run(&p, &["stories", "tests", "e2e", "groups"]).await;
    assert_eq!(list(&v, "stories").len(), 5);

    let s = &list(&v, "stories")[1];
    let (sid, item) = (s["id"].as_str().unwrap(), format!("{p}/items"));
    let kept = &s["criteria"][0]["id"];
    let b = json!({"summary": "Reset the password", "epic": "Accounts 2",
        "criteria": [{"id": kept, "text": "Changed"}, {"text": "A new one", "reqs": ["3.1.4", "9.9"]}]});
    let (code, v) = up.send("PUT", &format!("{item}/{sid}"), b).await;
    assert_eq!(code, 200, "{v}");
    let s = &list(&v, "stories")[1];
    // the criterion is still the one its tests point to; the new one has no test yet
    assert_eq!(&s["criteria"][0]["id"], kept);
    assert_eq!(s["criteria"][0]["reqs"], json!(["3.1.4"]));
    assert_eq!(s["criteria"][1]["reqs"], json!(["3.1.4"]));
    assert_eq!(s["untested"], json!([s["criteria"][1]["id"]]));
    assert!(list(&v, "epics")
        .iter()
        .any(|e| e["name"] == "Accounts 2" && e["id"] == s["epic"]));

    let e2e = list(&v, "tests")
        .iter()
        .find(|t| t["kind"] == "e2e")
        .unwrap();
    let eid = e2e["id"].as_str().unwrap().to_string();
    let (code, v) = up
        .send(
            "PUT",
            &format!("{item}/{eid}"),
            json!({"test": {"title": "My journey"}}),
        )
        .await;
    assert_eq!(code, 200, "{v}");
    let (code, _) = up
        .send(
            "PUT",
            &format!("{item}/g-smoke"),
            json!({"name": "Quick check", "on": false}),
        )
        .await;
    assert_eq!(code, 200);
    for (id, b) in [
        (sid, json!({"summary": " "})),
        (&eid, json!({"test": {"title": ""}})),
        (&eid, json!({"test": {"steps": []}})),
        ("g-smoke", json!({"name": ""})),
    ] {
        let (code, said) = up.send("PUT", &format!("{item}/{id}"), b).await;
        assert_eq!(code, 400, "{said}");
    }
    assert_eq!(
        up.send("PUT", &format!("{item}/nope"), json!({})).await.0,
        404
    );

    // a second run writes the missing test and leaves the rest
    let tests = list(&v, "tests").len();
    let v = up.run(&p, &["stories", "tests", "e2e", "groups"]).await;
    let s = &list(&v, "stories")[1];
    assert_eq!(s["summary"], "Reset the password");
    assert_eq!(s["untested"], json!([]));
    assert_eq!(
        list(&v, "tests")
            .iter()
            .filter(|t| t["id"] == eid.as_str() && t["test"]["title"] == "My journey")
            .count(),
        1
    );
    let smoke = list(&v, "sets")
        .iter()
        .find(|s| s["id"] == "g-smoke")
        .unwrap();
    assert_eq!(
        (&smoke["name"], &smoke["on"]),
        (&json!("Quick check"), &json!(false))
    );
    assert!(list(&v, "tests").len() > tests);

    // a rejected story takes its tests along, and its requirements are not planned again
    let b = json!({"ids": [sid], "status": "rejected"});
    let v = up.send("POST", &format!("{p}/review"), b).await.1;
    let mine = |v: &Value| {
        list(v, "tests")
            .iter()
            .filter(|t| t["stories"] == json!([sid]))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(mine(&v).iter().all(|t| t["wanted"] == false));
    assert_eq!(v["counts"]["with_story"], 9);
    let v = up.run(&p, &["stories", "groups"]).await;
    assert_eq!(list(&v, "stories").len(), 5);
    let gone: Vec<String> = mine(&v)
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    assert!(list(&v, "sets").iter().all(|s| strings(&s["tests"])
        .iter()
        .all(|t| !gone.contains(&t.to_string()))));

    // one taken out of the plan is planned again
    let (code, v) = up.send("DELETE", &format!("{item}/{sid}"), json!({})).await;
    assert_eq!(code, 200, "{v}");
    assert!(mine(&v).is_empty());
    let v = up.run(&p, &["stories"]).await;
    assert_eq!(v["counts"]["with_story"], 10);

    // written again on request, over the user's text
    let s = &list(&v, "stories")[0];
    let id = s["id"].as_str().unwrap();
    let was = s["summary"].clone();
    up.send("PUT", &format!("{item}/{id}"), json!({"summary": "Mine"}))
        .await;
    let (state, said) = up
        .job(
            &format!("{p}/run"),
            json!({"steps": ["stories"], "only": id}),
        )
        .await;
    assert_eq!(state, "done", "{said}");
    let v = up.plan(&p).await;
    assert_eq!(list(&v, "stories")[0]["summary"], was);

    // start again
    let v = up.send("POST", &format!("{p}/clear"), json!({})).await.1;
    assert_eq!((list(&v, "stories").len(), list(&v, "tests").len()), (0, 0));
}

#[tokio::test]
async fn a_changed_document_is_noticed() {
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    up.run(&p, &["stories"]).await;
    let put = |text: String| {
        let c = jira_test_assistant::http::client();
        let url = format!("{}/specs?name=Shop%20requirements%20v1.2.txt", up.base);
        async move {
            let r = c
                .post(url)
                .header("Content-Type", "application/octet-stream")
                .body(text)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
        }
    };
    put(SAMPLE_SPEC.replace("after 24 hours", "after 12 hours")).await;
    let v = up.plan(&p).await;
    let changed: Vec<&Value> = list(&v, "stories")
        .iter()
        .filter(|s| s["changed"] != json!([]))
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["changed"], json!(["3.1.4"]));
}

#[tokio::test]
async fn without_the_ai_the_plan_stays() {
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    let sid = list(&v, "stories")[0]["id"].as_str().unwrap().to_string();
    up.new_model();

    // no answer at all: the step fails, says why, and everything stays
    *up.ai.out.lock().unwrap() = Some(String::new());
    let good = up.plan(&p).await;
    for b in [
        json!({"steps": ["e2e"]}),
        json!({"steps": ["stories"], "only": sid}),
    ] {
        let (state, said) = up.job(&format!("{p}/run"), b).await;
        assert_eq!(state, "failed", "{said}");
        assert!(
            said.contains("earlier results are kept") && said.contains(WHY),
            "{said}"
        );
    }
    assert_eq!(up.plan(&p).await, good);

    // one story without tests: the others get theirs, the note counts it
    let up = serve(|s| s.ai_concurrency = 1).await;
    let p = up.sample().await;
    up.run(&p, &["stories"]).await;
    *up.ai.out.lock().unwrap() = Some("Approve and confirm orders\nAs".into());
    let (state, said) = up
        .job(&format!("{p}/run"), json!({"steps": ["tests"]}))
        .await;
    assert_eq!(state, "done", "{said}");
    assert!(
        said.contains("have no tests. Run the step again") && said.contains(WHY),
        "{said}"
    );
    *up.ai.out.lock().unwrap() = None;
    let v = up.run(&p, &["tests"]).await;
    assert!(list(&v, "stories")
        .iter()
        .all(|s| s["untested"] == json!([])));
}

#[tokio::test]
async fn a_dry_run_changes_nothing_and_a_run_has_a_limit() {
    let up = serve(|s| s.dry_run = true).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    let good = up.approve(&p, &everything(&v)).await;
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "done", "{said}");
    assert_eq!(said, "Dry run: would create 1 epic, 5 stories, 18 tests and 6 test sets. Nothing was changed in Jira.");
    assert_eq!(up.plan(&p).await, good);

    // at most so many tests per run; the next run goes on and completes the sets
    let up = serve(|s| s.max_publish_per_run = 10).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    let v = up.approve(&p, &everything(&v)).await;
    assert_eq!(
        (list(&v["ready"], "tests").len(), &v["ready"]["later"]),
        (10, &json!(8))
    );
    let (_, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert!(
        said.contains("5 stories, 10 tests") && said.contains("8 more approved tests are pending"),
        "{said}"
    );
    let there = |v: &Value| {
        let sets = list(v, "sets").iter();
        sets.filter(|s| s["key"] != "").count()
    };
    let first = there(&up.plan(&p).await);
    let (_, said) = up.job(&format!("{p}/create"), json!({})).await;
    let v = up.plan(&p).await;
    // the sets of the first run got more tests: they are not counted as created again
    let (all, new) = (list(&v, "sets").len(), there(&v) - first);
    assert!(first > 0 && new > 0 && all == first + new, "{first} {new}");
    let one = |n: usize| if n == 1 { "" } else { "s" };
    assert!(
        said.starts_with(&format!(
            "Created in Jira: 8 tests and {new} test set{}.",
            one(new)
        )),
        "{said}"
    );
    assert!(said.contains(" got more tests."), "{said}");
    for s in list(&v, "sets") {
        assert_eq!(
            strings(&s["added"]).len(),
            strings(&s["tests"]).len(),
            "{s}"
        );
    }
}

#[tokio::test]
async fn a_run_that_stops_goes_on_where_it_was() {
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    up.approve(&p, &everything(&v)).await;
    let before = up.jira.issues.lock().unwrap().len();
    let refuse = |t: &[&str]| {
        *up.jira.refused.lock().unwrap() = t.iter().map(|t| t.to_string()).collect();
    };
    // the epic, one story and one test set are refused: the rest is created
    let texts = [
        "Checkout and orders",
        "Approve and confirm orders",
        "Smoke test",
    ];
    refuse(&texts);
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "done", "{said}");
    assert!(
        said.contains("Not created: ") && said.contains("was refused"),
        "{said}"
    );
    // tests of the missing story wait for it, also the journey through it
    assert!(
        said.contains("5 tests wait for a story that was not created."),
        "{said}"
    );
    let v = up.plan(&p).await;
    let story = |v: &Value, t: &str| {
        list(v, "stories")
            .iter()
            .find(|s| s["summary"] == t)
            .unwrap()
            .clone()
    };
    let s = story(&v, "Approve and confirm orders");
    assert_eq!(s["status"], "approved");
    assert!(s["error"].as_str().unwrap().contains("was refused"));
    // a story whose epic is missing says so
    let s = story(&v, "Choose a payment method at checkout");
    assert!(
        strings(&s["warnings"])[0].contains("Checkout and orders"),
        "{s}"
    );
    let left: Vec<&Value> = list(&v, "tests")
        .iter()
        .filter(|t| t["status"] == "approved")
        .collect();
    assert_eq!(left.len(), 5);

    // once Jira takes them, only what is missing is created
    refuse(&[]);
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "done", "{said}");
    assert!(said.contains("1 epic, 1 story, 5 tests"), "{said}");
    let v = up.plan(&p).await;
    assert!(list(&v, "tests").iter().all(|t| t["status"] == "created"));
    assert!(list(&v, "sets")
        .iter()
        .all(|s| strings(&s["added"]).len() == strings(&s["tests"]).len()));
    assert!(list(&v, "stories").iter().all(|s| s["error"] == ""));
    let all = up.jira.issues.lock().unwrap().clone();
    let new = &all[before..];
    let mut names: Vec<&str> = new.iter().map(|i| i.summary.as_str()).collect();
    names.sort();
    let n = names.len();
    names.dedup();
    assert_eq!(names.len(), n, "something was created twice: {names:?}");

    // Jira refuses everything: it stops soon instead of trying each of them
    let up = serve(|_| {}).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    up.approve(&p, &everything(&v)).await;
    *up.jira.refused.lock().unwrap() = vec![String::new()];
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "failed", "{said}");
    assert!(said.contains("refused 3 stories in a row"), "{said}");
}

#[tokio::test]
async fn a_test_added_from_the_drafts_is_not_created_twice() {
    let up = serve(|s| s.max_publish_per_run = 1).await;
    let p = up.sample().await;
    let v = up.run(&p, &ALL).await;
    let stories = ids(&v, "stories");
    up.approve(&p, &stories).await;
    up.job(&format!("{p}/create"), json!({})).await;
    // the test is refused, then added from the list of drafts
    let t = &list(&v, "tests")[0];
    let (tid, title) = (
        t["id"].as_str().unwrap().to_string(),
        t["test"]["title"].as_str().unwrap().to_string(),
    );
    up.approve(&p, std::slice::from_ref(&tid)).await;
    *up.jira.refused.lock().unwrap() = vec![title.clone()];
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "failed", "{said}");
    *up.jira.refused.lock().unwrap() = vec![];
    let a = up.app.get();
    let d = a
        .store
        .list_drafts("SHOP", None)
        .unwrap()
        .into_iter()
        .find(|d| d.test.title == title)
        .unwrap();
    a.store.set_status(d.id, "approved", None, None).unwrap();
    let (code, r) = up
        .send("POST", "/publish", json!({"draft_ids": [d.id]}))
        .await;
    assert_eq!(code, 200, "{r}");
    let key = r["created"][0]["jira_key"].clone();
    let n = up.jira.issues.lock().unwrap().len();
    let (state, said) = up.job(&format!("{p}/create"), json!({})).await;
    assert_eq!(state, "done", "{said}");
    let v = up.plan(&p).await;
    let t = list(&v, "tests")
        .iter()
        .find(|t| t["id"] == tid.as_str())
        .unwrap();
    assert_eq!((&t["status"], &t["jira_key"]), (&json!("created"), &key));
    let all = up.jira.issues.lock().unwrap().clone();
    assert_eq!(all[n..].iter().filter(|i| i.summary == title).count(), 0);
}
