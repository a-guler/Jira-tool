//! Test-engineer tools: house style, tests that need updating, regression set for a release,
//! NCR verification and the traceability matrix.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::progress::Tracker;
use jira_test_assistant::release::Scope;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

fn analyzer(f: impl FnOnce(&mut Settings)) -> (Analyzer, Arc<DemoJira>) {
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

fn keys(v: &Value, field: &str) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x[field].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn house_style_goes_into_the_instructions() {
    let (a, _) = analyzer(|_| {});
    assert_eq!(
        a.house_style().await,
        "",
        "nothing set: instructions unchanged"
    );
    let (a, _) = analyzer(|s| {
        s.style_guide = "Titles start with 'Verify that'.".into();
        s.style_example_tests = vec!["shop-103".into(), "SHOP-999".into()];
    });
    let h = a.house_style().await;
    assert!(h.contains("Titles start with 'Verify that'."), "{h}");
    assert!(h.contains("--- SHOP-103: Logout clears session"), "{h}");
    assert!(!h.contains("SHOP-999"));
}

#[tokio::test]
async fn changed_story_flags_its_older_tests() {
    let (a, jira) = analyzer(|_| {});
    // first run: the baseline, nothing flagged
    let rep = a.run("SHOP").await.unwrap();
    assert_eq!(rep["totals"]["tests_to_review"], 0);

    // the login story changes after its tests were written; SHOP-103 was edited since
    for i in jira.issues.lock().unwrap().iter_mut() {
        match i.key.as_str() {
            "SHOP-2" => {
                i.acceptance_criteria = i.acceptance_criteria.replace("5 failed", "3 failed");
                i.updated = "2026-12-01T09:00:00.000+0000".into();
            }
            "SHOP-103" => i.updated = "2026-12-05T09:00:00.000+0000".into(),
            _ => {}
        }
    }
    let rep = a.run("SHOP").await.unwrap();
    let stale = rep["stale_tests"].as_array().unwrap();
    assert_eq!(keys(&rep["stale_tests"], "test"), ["SHOP-102"], "{stale:?}");
    assert_eq!(stale[0]["story"], "SHOP-2");
    assert!(stale[0]["added"][0].as_str().unwrap().contains("3 failed"));
    assert!(stale[0]["removed"][0]
        .as_str()
        .unwrap()
        .contains("5 failed"));
    let row = rep["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "SHOP-2")
        .unwrap();
    assert_eq!(row["tests_to_review"], json!(["SHOP-102"]));
    let md = jira_test_assistant::analyzer::report_to_markdown(&rep);
    assert!(md.contains("Tests that may need updating (1)"));

    // checked by the user: not flagged again for this change
    let hash = stale[0]["hash"].as_str().unwrap();
    a.store
        .mark_test_reviewed("SHOP", "SHOP-102", "SHOP-2", hash)
        .unwrap();
    let rep = a.run("SHOP").await.unwrap();
    assert_eq!(rep["totals"]["tests_to_review"], 0);
}

#[tokio::test]
async fn regression_set_for_a_release() {
    let (a, _) = analyzer(|_| {});
    // SHOP-3 already has a test draft waiting for review
    let t: jira_test_assistant::models::SuggestedTest = serde_json::from_value(json!({
        "title": "Add one product", "covers": "SHOP-3", "steps": []
    }))
    .unwrap();
    a.store.add_draft("SHOP", &t).unwrap();
    let set = a
        .regression_for("SHOP", &Scope::Release("2.4".into()))
        .await
        .unwrap();
    let tests = set["tests"].as_array().unwrap();
    let tier = |k: &str| {
        tests
            .iter()
            .find(|t| t["key"] == k)
            .map(|t| t["tier"].as_str().unwrap().to_string())
    };
    // tests of the login story in the release must run
    assert_eq!(tier("SHOP-102").as_deref(), Some("must"));
    assert_eq!(tier("SHOP-103").as_deref(), Some("must"));
    // registration shares Accounts (high priority, with NCRs): should run
    assert_eq!(tier("SHOP-101").as_deref(), Some("should"));
    // search is in no component of the release
    assert_eq!(tier("SHOP-104"), None);
    assert_eq!(set["counts"]["must"], 2);
    // SHOP-103 failed in its last run (the demo's SHOP-401): it comes first
    assert_eq!(set["jql_must"], "key in (SHOP-103, SHOP-102)");
    assert_eq!(keys(&set["untested_stories"], "key"), ["SHOP-3", "SHOP-4"]);
    assert_eq!(set["untested_stories"][0]["drafts"], 1);
    assert_eq!(set["untested_stories"][1]["drafts"], 0);
    let csv = jira_test_assistant::release::to_csv(&set);
    assert!(csv.starts_with("Tier,Test,Summary"));
    assert!(csv.contains("\"must\",\"SHOP-102\""));
    // a title that Excel would run
    let like = json!({"tests": [{"tier": "must", "key": "P-1", "summary": "=HYPERLINK(\"x\")"}]});
    let csv = jira_test_assistant::release::to_csv(&like);
    assert!(csv.contains(r#""'=HYPERLINK(""x"")""#), "{csv}");
}

#[tokio::test]
async fn resolved_ncrs_are_verified() {
    let (a, _) = analyzer(|s| s.ncr_verification_fields = vec!["Verified by".into()]);
    let r = a.verify_ncrs("SHOP", &Tracker::new("SHOP")).await.unwrap();
    assert_eq!(r["resolved"], 3);
    let row = |k: &str| {
        r["ncrs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["key"] == k)
            .unwrap()
            .clone()
    };
    let kinds = |v: &Value| keys(&v["flags"], "kind");

    // SHOP-11: a test was linked, but SHOP-9 (raised later) shows the problem came back
    let s11 = row("SHOP-11");
    assert_eq!(s11["status"], "recurred");
    assert_eq!(s11["tests"], json!(["SHOP-103"]));
    assert_eq!(keys(&s11["recurrences"], "key"), ["SHOP-9"]);
    // SHOP-10: "team informed" is no corrective action, and no fix is linked
    let s10 = row("SHOP-10");
    assert_eq!(s10["status"], "weak_action");
    assert!(kinds(&s10).contains(&"no_fix_link".to_string()));
    assert!(kinds(&s10).contains(&"missing_field".to_string()));
    // SHOP-8: sound, linked to its bug, but no verification test: one is drafted
    let s8 = row("SHOP-8");
    assert_eq!(s8["status"], "no_test");
    assert!(!kinds(&s8).contains(&"no_fix_link".to_string()));
    assert_eq!(s8["verdict"]["corrective_action"], "concrete");
    assert_eq!(r["new_drafts"], 2);
    let drafts = a.store.list_drafts("SHOP", None).unwrap();
    assert!(drafts
        .iter()
        .any(|d| d.covers == "SHOP-8" && d.test.test_type == "regression"));
    // most serious first
    assert_eq!(r["ncrs"][0]["key"], "SHOP-11");

    // marked verified by hand; a second check re-uses the AI verdicts and drafts nothing new
    a.store
        .set_ncr_mark("SHOP", "SHOP-8", Some("SHOP-201 passed in 2.4.1"))
        .unwrap();
    let last = a.last_verification("SHOP").unwrap().unwrap();
    let s8 = last["ncrs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["key"] == "SHOP-8")
        .unwrap();
    assert_eq!(s8["status"], "verified");
    assert_eq!(s8["mark"]["note"], "SHOP-201 passed in 2.4.1");
    let t = Tracker::new("SHOP");
    let again = a.verify_ncrs("SHOP", &t).await.unwrap();
    assert_eq!(again["new_drafts"], 0);
    assert_eq!(t.snapshot().reused, 3);
    assert_eq!(again["counts"]["verified"], 1);
}

#[tokio::test]
async fn traceability_workbook() {
    let (a, _) = analyzer(|_| {});
    a.run("SHOP").await.unwrap();
    let bytes = a.traceability_xlsx("SHOP").await.unwrap();
    // an .xlsx is a zip with the five sheets
    assert_eq!(&bytes[..2], b"PK");
    let text = String::from_utf8_lossy(&bytes);
    for n in 1..=5 {
        assert!(
            text.contains(&format!("xl/worksheets/sheet{n}.xml")),
            "sheet {n}"
        );
    }
    assert!(!text.contains("xl/worksheets/sheet6.xml"));
    let mut book = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    let mut words = String::new();
    let mut strings = book.by_name("xl/sharedStrings.xml").unwrap();
    std::io::Read::read_to_string(&mut strings, &mut words).unwrap();
    for w in ["Criterion", "Password min 8 chars, 1 digit", "Not covered"] {
        assert!(words.contains(&format!(">{w}<")), "{w}");
    }
}

#[tokio::test]
async fn endpoints() {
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
    let get = |p: &str| c.get(format!("{base}{p}")).send();

    let v: Value = get("/api/projects/SHOP/versions")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v[1]["name"], "2.4");
    let set: Value = get("/api/projects/SHOP/regression?version=2.4")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set["counts"]["must"], 2);
    let csv = get("/api/projects/SHOP/regression?version=2.4&format=csv")
        .await
        .unwrap();
    assert!(csv.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("regression-SHOP-2.4.csv"));
    let x = get("/api/projects/SHOP/traceability.xlsx").await.unwrap();
    assert_eq!(x.status(), 200);
    assert!(x.headers()["content-type"]
        .to_str()
        .unwrap()
        .contains("spreadsheetml"));

    // verification job, then mark and comment (the demo is a dry run: nothing reaches Jira)
    assert!(get("/api/projects/SHOP/verify")
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()
        .is_null());
    let r = c
        .post(format!("{base}/api/projects/SHOP/verify"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let mut done = false;
    for _ in 0..100 {
        let p: Value = get("/api/projects/SHOP/verify/progress")
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if p["state"] == "done" {
            assert!(
                p["note"]
                    .as_str()
                    .unwrap()
                    .starts_with("Checked 3 resolved NCRs"),
                "{p}"
            );
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(done);
    let r = c
        .post(format!("{base}/api/projects/SHOP/verify/SHOP-8/mark"))
        .json(&json!({"note": "passed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let last: Value = get("/api/projects/SHOP/verify")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(last["counts"]["verified"], 1);
    c.delete(format!("{base}/api/projects/SHOP/verify/SHOP-8/mark"))
        .send()
        .await
        .unwrap();
    let last: Value = get("/api/projects/SHOP/verify")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(last["counts"]["verified"].is_null());
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/verify/SHOP-10/comment"))
        .json(&json!({"text": "Corrective action is vague."}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
}

#[tokio::test]
async fn comments_reach_jira() {
    use jira_test_assistant::jira::JiraApi;
    let jira = DemoJira::default();
    jira.add_comment("SHOP-10", "hello").await.unwrap();
    assert_eq!(
        jira.comments.lock().unwrap().as_slice(),
        [("SHOP-10".to_string(), "hello".to_string())]
    );
}
