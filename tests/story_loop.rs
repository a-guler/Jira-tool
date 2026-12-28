//! The way of a story through a sprint: planned, run, failed, reported, fixed, tested again and
//! passed. The sprint's page, the page of the test runs and the start page say the same.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

struct Up {
    base: String,
    c: reqwest::Client,
    jira: Arc<DemoJira>,
}

impl Up {
    async fn new(dry_run: bool) -> Up {
        let mut s = Settings::demo();
        s.dry_run = dry_run;
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
        let jira = Arc::new(DemoJira::default());
        app.set_analyzer(Analyzer {
            s,
            jira: jira.clone(),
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
    async fn call(&self, m: &str, path: &str, b: Value) -> (u16, Value) {
        let m = m.parse().unwrap();
        let r = self.c.request(m, format!("{}{path}", self.base)).json(&b);
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn ok(&self, m: &str, path: &str, b: Value) -> Value {
        let (status, v) = self.call(m, path, b).await;
        assert!(status < 300, "{m} {path}: {status} {v}");
        v
    }
    async fn get(&self, path: &str) -> Value {
        self.ok("GET", path, json!({})).await
    }
    async fn analyse(&self) {
        self.ok("POST", "/api/projects/SHOP/analyze", json!({}))
            .await;
        for _ in 0..200 {
            let v = self.get("/api/projects/SHOP/progress").await;
            if v["state"] != "running" {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the analysis did not end");
    }
    /// The state of a story on the page of sprint 15.
    async fn state(&self, story: &str) -> Value {
        let v = self.get("/api/projects/SHOP/sprints/15").await;
        let l = v["stories"].as_array().unwrap().iter();
        let mut l = l.filter(|s| s["key"] == story);
        l.next().unwrap()["state"].clone()
    }
    /// Record a result and send it to Jira.
    async fn run(&self, exec: &str, test: &str, status: &str) {
        let of = format!("/api/projects/SHOP/executions/{exec}/run/{test}");
        let mut start = self.get(&of).await["start"].take();
        start["status"] = json!(status);
        self.ok("PUT", &of, start).await;
        let send = format!("/api/projects/SHOP/executions/{exec}/send");
        let r = self.ok("POST", &send, json!({"tests": [test]})).await;
        assert_eq!(r["failed"].as_array().map_or(0, Vec::len), 0, "{r}");
    }
}

fn need(s: &Value) -> (&str, u64) {
    let n = &s["need"];
    (n["act"].as_str().unwrap(), n["n"].as_u64().unwrap())
}

#[tokio::test]
async fn each_story_of_a_sprint_needs_one_thing() {
    let up = Up::new(false).await;
    // SHOP-103 failed and nobody reported it
    let s = up.state("SHOP-2").await;
    assert_eq!(need(&s), ("report", 1), "{s}");
    assert_eq!((&s["run"], &s["end"]), (&json!("failed"), &json!("none")));
    assert_eq!(s["need"]["execution"], "SHOP-401");
    assert_eq!(need(&up.state("SHOP-4").await), ("draft", 0));
    // SHOP-104 waits in an open execution, SHOP-105 in none
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s), &s["need"]["execution"]),
        (("run", 2), &json!(""))
    );

    up.analyse().await;
    // the analysis drafted tests, and knows a test that looks like it covers SHOP-4
    let s = up.state("SHOP-3").await;
    assert_eq!(need(&s).0, "review", "{s}");
    assert!(need(&s).1 > 0);
}

#[tokio::test]
async fn from_the_plan_to_passed() {
    let up = Up::new(false).await;
    let sprint = up.get("/api/projects/SHOP/sprints/15").await["sprint"].clone();
    // its stories' tests, those that failed, and those of the same components
    let set = up.get("/api/projects/SHOP/regression?sprint=15").await;
    assert_eq!(
        (&set["version"], &set["sprint"]),
        (&json!("SHOP Sprint 15"), &json!(true))
    );
    let must: Vec<&Value> = set["tests"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["tier"] == "must")
        .map(|t| &t["key"])
        .collect();
    assert!(
        must.contains(&&json!("SHOP-104")) && must.contains(&&json!("SHOP-103")),
        "{must:?}"
    );
    let v = up
        .ok(
            "POST",
            "/api/projects/SHOP/plan/tests",
            json!({"tests": ["SHOP-103", "SHOP-105"]}),
        )
        .await;
    let t = &v["tests"][0];
    assert_eq!(
        (&t["stories"], &t["last_run"]["result"]),
        (&json!(["SHOP-2"]), &json!("fail"))
    );

    // planned for the sprint, and assigned to me
    let me = json!({"id": "demo.tester", "name": "Demo Tester"});
    let plan = json!({"runs": [{"summary": "Sprint 15 tests", "tests": ["SHOP-104", "SHOP-105"], "assignee": me}],
        "due": "2099-01-15", "sprint": sprint, "about": "Tests of SHOP Sprint 15"});
    let r = up.ok("POST", "/api/projects/SHOP/plan", plan).await;
    let exec = r["created"][0]["key"].as_str().unwrap().to_string();
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s), &s["need"]["execution"]),
        (("run", 2), &json!(exec))
    );

    // it is listed under its sprint, and on the start page
    let find = |v: &Value, key: &str| -> Value {
        let l = v["items"].as_array().unwrap().iter();
        l.clone().find(|i| i["key"] == key).unwrap().clone()
    };
    let v = up.get("/api/projects/SHOP/tracking").await;
    let i = find(&v, &exec);
    assert_eq!(
        (&i["for"]["kind"], &i["for"]["id"]),
        (&json!("sprint"), &json!(15))
    );
    assert_eq!(
        (&i["for"]["name"], &i["due_date"]),
        (&json!("SHOP Sprint 15"), &json!("2099-01-15"))
    );
    assert_eq!(find(&v, "SHOP-401")["for"]["name"], "2.4");
    up.ok(
        "PUT",
        "/api/prefs",
        json!({"pin": {"key": "SHOP", "name": "Shop", "pinned": true}}),
    )
    .await;
    let mine = up.get("/api/my-work").await;
    let run = mine["runs"].as_array().unwrap().iter();
    let run = run.clone().find(|r| r["key"] == exec.as_str()).unwrap();
    assert_eq!((&run["todo"], &run["total"]), (&json!(2), &json!(2)));
    assert_eq!(mine["again"], json!([]));

    // one passes, one fails: it is reported, and waits for the fix
    up.run(&exec, "SHOP-104", "PASS").await;
    up.run(&exec, "SHOP-105", "FAIL").await;
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s), &s["need"]["execution"]),
        (("report", 1), &json!(exec))
    );
    let bug = json!({"summary": "No message", "test": "SHOP-105", "execution": exec, "story": "SHOP-6", "issue_type": "NCR"});
    let r = up.ok("POST", "/api/projects/SHOP/bugs", bug).await;
    let ncr = r["key"].as_str().unwrap().to_string();
    let s = up.state("SHOP-6").await;
    assert_eq!((need(&s), &s["view"]), (("wait", 1), &json!("wait")), "{s}");
    let p = &s["need"]["problems"][0];
    assert_eq!(
        (&p["key"], &p["ncr"], &p["open"]),
        (&json!(ncr), &json!(true), &json!(true))
    );
    let v = up.get("/api/projects/SHOP/tracking").await;
    let row = |v: &Value| {
        let l = v["execution"]["failing"].as_array().unwrap().iter();
        l.clone().find(|f| f["test"] == "SHOP-105").cloned()
    };
    assert_eq!(row(&v).unwrap()["need"]["act"], "wait");

    // resolved in Jira: test it again
    let of = format!("/api/projects/SHOP/issues/{ncr}/status");
    let done = json!({"id": "31", "fields": {"resolution": "1"}});
    up.ok("POST", &of, done).await;
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s), &s["end"]),
        (("retest", 1), &json!("fixed")),
        "{s}"
    );
    let mine = up.get("/api/my-work").await;
    let again = &mine["again"][0];
    assert_eq!(
        (&again["problem"]["key"], &again["tests"][0]["key"]),
        (&json!(ncr), &json!("SHOP-105"))
    );

    // the re-test is planned: it waits in the new execution, and is no work of its own any more
    let plan = json!({"runs": [{"summary": "Re-test", "tests": ["SHOP-105"], "assignee": me}], "version": "2.4"});
    let r = up.ok("POST", "/api/projects/SHOP/plan", plan).await;
    let retest = r["created"][0]["key"].as_str().unwrap().to_string();
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s).0, &s["need"]["execution"]),
        ("retest", &json!(retest))
    );
    let mine = up.get("/api/my-work").await;
    assert_eq!(mine["again"], json!([]), "{mine}");
    let v = up.get("/api/projects/SHOP/tracking").await;
    assert_eq!(row(&v).unwrap()["again_in"], json!(retest));
    assert_eq!(find(&v, &retest)["for"]["name"], "2.4");

    // it fails again: the fix did not hold; then it passes
    up.run(&retest, "SHOP-105", "FAIL").await;
    assert_eq!(need(&up.state("SHOP-6").await).0, "report");
    up.run(&retest, "SHOP-105", "PASS").await;
    let s = up.state("SHOP-6").await;
    assert_eq!(
        (need(&s), &s["end"], &s["view"]),
        (("", 0), &json!("passed"), &json!("")),
        "{s}"
    );
    assert!(row(&up.get("/api/projects/SHOP/tracking").await).is_none());
}

/// An NCR counts as closed by its status in some teams, and Jira does not say when that was.
#[tokio::test]
async fn an_ncr_without_a_date_of_its_resolution() {
    let up = Up::new(false).await;
    let ncr = |change: &dyn Fn(&mut jira_test_assistant::models::Issue)| {
        let mut all = up.jira.issues.lock().unwrap();
        change(all.iter_mut().find(|i| i.key == "SHOP-11").unwrap());
    };
    // changed last after the test failed two days ago
    let day = |d: i64| {
        let day = jira_test_assistant::dates::plus_days(jira_test_assistant::dates::today(), d);
        format!("{day}T12:00:00.000+0000")
    };
    let (before, after) = (day(-9), day(-1));
    ncr(&|i| (i.resolved, i.updated) = (String::new(), after.clone()));
    assert_eq!(need(&up.state("SHOP-2").await).0, "retest");
    // and before it: the fix did not hold
    ncr(&|i| i.updated = before.clone());
    let s = up.state("SHOP-2").await;
    assert_eq!(need(&s).0, "report");
    assert_eq!(s["need"]["problems"][0]["key"], "SHOP-11");
}

#[tokio::test]
async fn a_changed_story_asks_for_its_tests() {
    let up = Up::new(false).await;
    up.analyse().await;
    assert_eq!(need(&up.state("SHOP-2").await).0, "report");
    // its text is changed in Jira; nothing is analysed again
    if let Some(i) = up
        .jira
        .issues
        .lock()
        .unwrap()
        .iter_mut()
        .find(|i| i.key == "SHOP-2")
    {
        i.acceptance_criteria
            .push_str("\n- Users can stay signed in");
        i.updated = "2099-01-01T10:00:00.000+0000".into();
    }
    let s = up.state("SHOP-2").await;
    assert_eq!(
        (need(&s), &s["text"], &s["tests"]),
        (("check", 2), &json!("changed"), &json!("check"))
    );
    assert_eq!(s["need"]["tests"], json!(["SHOP-102", "SHOP-103"]));
    // the pages of the tests know it as well
    let r = up.get("/api/projects/SHOP/report").await;
    let l = r["stale_tests"].as_array().unwrap();
    assert_eq!(l.len(), 2, "{l:?}");
    assert_eq!(l[0]["added"], json!(["- Users can stay signed in"]));
    assert_eq!(r["totals"]["tests_to_review"], 2);
    let run = up.get("/api/projects/SHOP/executions/SHOP-401").await;
    let row = &run["tests"][1];
    assert_eq!(
        (&row["test"], &row["check"], &row["stories"]),
        (&json!("SHOP-102"), &json!("SHOP-2"), &json!(["SHOP-2"]))
    );
    // one still fits, then the other
    for t in ["SHOP-102", "SHOP-103"] {
        let ok = json!({"test": t, "story": "SHOP-2", "hash": l[0]["hash"]});
        up.ok("POST", "/api/projects/SHOP/stale/reviewed", ok).await;
    }
    let s = up.state("SHOP-2").await;
    assert_eq!((need(&s).0, &s["text"]), ("report", &json!("ok")));
}

#[tokio::test]
async fn a_plan_is_divided_between_people() {
    let up = Up::new(false).await;
    let tests = json!(["SHOP-101", "SHOP-102", "SHOP-103", "SHOP-104", "SHOP-105"]);
    let v = up
        .ok(
            "POST",
            "/api/projects/SHOP/plan/split",
            json!({"tests": tests, "people": 2}),
        )
        .await;
    // SHOP-102 and 103 test SHOP-2, SHOP-104 and 105 test SHOP-6: they stay together
    let parts = v["parts"].as_array().unwrap();
    let has = |p: &Value, t: &str| p.as_array().unwrap().iter().any(|x| x == t);
    for p in parts {
        assert_eq!(has(p, "SHOP-102"), has(p, "SHOP-103"), "{v}");
        assert_eq!(has(p, "SHOP-104"), has(p, "SHOP-105"), "{v}");
    }
    assert_eq!(parts.len(), 2);
    let runs = json!([
        {"summary": "2.4 · Ayşe", "tests": parts[0], "assignee": {"id": "ayse.demir", "name": "Ayşe Demir"}},
        {"summary": "2.4 · Mehmet", "tests": parts[1], "assignee": {"id": "mehmet.kaya", "name": "Mehmet Kaya"}},
    ]);
    let r = up
        .ok(
            "POST",
            "/api/projects/SHOP/plan",
            json!({"runs": runs, "version": "2.4"}),
        )
        .await;
    let made = r["created"].as_array().unwrap();
    assert_eq!((made.len(), &r["error"]), (2, &Value::Null), "{r}");
    let v = up.get("/api/projects/SHOP/tracking").await;
    for (m, who) in made.iter().zip(["Ayşe Demir", "Mehmet Kaya"]) {
        let l = v["items"].as_array().unwrap();
        let i = l.iter().find(|i| i["key"] == m["key"]).unwrap();
        assert_eq!(
            (&i["assignee"], &i["runs"]["total"]),
            (&json!(who), &m["tests"])
        );
        assert_eq!(i["for"]["name"], "2.4");
    }
    // wrong plans are refused
    for bad in [
        json!({"runs": []}),
        json!({"runs": [{"summary": "x", "tests": []}]}),
        json!({"runs": [{"summary": "x", "tests": ["nonsense"]}]}),
        json!({"runs": [{"summary": "x", "tests": ["SHOP-101"]}], "due": "soon"}),
    ] {
        let (status, v) = up.call("POST", "/api/projects/SHOP/plan", bad).await;
        assert_eq!(status, 400, "{v}");
    }
    let one = json!({"tests": tests, "people": 1});
    let (status, _) = up.call("POST", "/api/projects/SHOP/plan/split", one).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn a_dry_run_plans_nothing_in_jira() {
    let up = Up::new(true).await;
    let runs =
        json!([{"summary": "A", "tests": ["SHOP-101"]}, {"summary": "B", "tests": ["SHOP-102"]}]);
    let r = up
        .ok("POST", "/api/projects/SHOP/plan", json!({"runs": runs}))
        .await;
    assert_eq!(
        (&r["dry_run"], &r["created"][1]["dry_run"]),
        (&json!(true), &json!(true))
    );
    let v = up.get("/api/projects/SHOP/tracking").await;
    let l = v["items"].as_array().unwrap();
    assert!(l.iter().all(|i| i["summary"] != "A"));
}
