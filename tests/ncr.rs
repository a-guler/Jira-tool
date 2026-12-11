//! Non-conformance reports as knowledge: brief, related NCRs per story, regression drafts, report.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::{report_to_markdown, Analyzer};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::jira::parse_issue_full;
use jira_test_assistant::store::Store;

fn analyzer(f: impl FnOnce(&mut Settings)) -> Analyzer {
    let mut s = Settings::demo();
    f(&mut s);
    Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai: Arc::new(DemoAi),
        store: Arc::new(Store::open(":memory:").unwrap()),
        embedder: None,
    }
}

fn related(rep: &Value, story: &str) -> Vec<String> {
    rep["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == story)
        .unwrap()["related_ncrs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["key"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn ncrs_feed_brief_stories_and_report() {
    let a = analyzer(|_| {});
    let rep = a.run("SHOP").await.unwrap();

    // the brief learnt recurring problems
    assert!(!rep["brief"]["known_problems"]
        .as_array()
        .unwrap()
        .is_empty());

    // stories see the NCRs about them: by words (VAT after discount), by link, by component+words
    assert_eq!(related(&rep, "SHOP-4"), ["SHOP-10", "SHOP-7"]);
    assert_eq!(related(&rep, "SHOP-5"), ["SHOP-8"]);
    assert_eq!(related(&rep, "SHOP-2"), ["SHOP-9", "SHOP-11"]);
    assert!(
        related(&rep, "SHOP-1").is_empty(),
        "matched to the login story only"
    );
    assert!(related(&rep, "SHOP-6").is_empty());

    // a regression draft names its NCR
    let drafts = a.store.list_drafts("SHOP", None).unwrap();
    let reg = drafts
        .iter()
        .find(|d| d.test.covers == "SHOP-4" && d.test.scenario.contains("SHOP-7"))
        .expect("regression draft for SHOP-7");
    assert_eq!(reg.test.test_type, "regression");

    // the report's NCR section
    let n = &rep["ncr"];
    assert_eq!(n["total"], 5);
    assert_eq!(n["open"], 2);
    assert_eq!(n["matched_to_stories"], 5);
    // SHOP-11 has a linked test
    assert_eq!(n["without_test_count"], 4);
    let comps: Vec<&str> = n["by_component"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["component"].as_str().unwrap())
        .collect();
    assert!(comps.contains(&"(no component)") && comps.contains(&"Accounts"));
    // open NCRs are listed first
    assert_eq!(n["without_test"][2]["key"], "SHOP-8");
    assert_eq!(n["without_test"][1]["open"], true);
    assert_eq!(n["without_test"][0]["open"], true);

    let md = report_to_markdown(&rep);
    assert!(md.contains("Non-conformance reports"), "{md}");
    assert!(md.contains("SHOP-9"));
}

#[tokio::test]
async fn ncrs_can_be_turned_off() {
    let a = analyzer(|s| s.use_ncrs = false);
    let rep = a.run("SHOP").await.unwrap();
    assert!(rep["ncr"].is_null());
    assert!(related(&rep, "SHOP-4").is_empty());
    assert!(rep["brief"]["known_problems"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn ncr_details_and_done_are_read() {
    let raw = json!({"key": "P-7", "fields": {
        "summary": "S", "issuetype": {"name": "NCR"},
        "status": {"name": "Closed", "statusCategory": {"key": "done"}},
        "customfield_1": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Wrong rate table"}]}]},
        "customfield_2": {"value": "Supplier"},
        "customfield_3": null,
    }});
    let fields = [
        ("Root cause".to_string(), "customfield_1".to_string()),
        ("Origin".to_string(), "customfield_2".to_string()),
        ("Containment".to_string(), "customfield_3".to_string()),
    ];
    let i = parse_issue_full(&raw, "", "", &fields);
    assert!(i.done);
    assert_eq!(
        i.details,
        [
            ("Root cause".to_string(), "Wrong rate table".to_string()),
            ("Origin".to_string(), "Supplier".to_string())
        ]
    );
}

#[test]
fn ncr_settings_apply() {
    let mut s = Settings::demo();
    let p: jira_test_assistant::settings::SettingsPatch = serde_json::from_value(
        json!({"use_ncrs": false, "ncr_fields": ["Root cause", "customfield_9"]}),
    )
    .unwrap();
    p.apply(&mut s).unwrap();
    assert!(!s.use_ncrs);
    assert_eq!(s.ncr_fields, ["Root cause", "customfield_9"]);
}

/// A Jira whose NCR type is called "NonconformityReport" and that rejects unknown issue types
/// in JQL, as Jira does.
struct RenamedNcrJira(DemoJira);

#[async_trait::async_trait]
impl jira_test_assistant::jira::JiraApi for RenamedNcrJira {
    async fn list_projects(&self) -> anyhow::Result<Vec<jira_test_assistant::models::Project>> {
        self.0.list_projects().await
    }
    async fn search(
        &self,
        jql: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<jira_test_assistant::models::Issue>> {
        if jql.contains("\"NCR\"") {
            anyhow::bail!("Jira returned 400: {{\"errorMessages\":[\"The value 'NCR' does not exist for the field 'issuetype'.\"]}}");
        }
        let mut out = self
            .0
            .search(&jql.replace("NonconformityReport", "NCR"), limit)
            .await?;
        for i in &mut out {
            if i.issue_type == "NCR" {
                i.issue_type = "NonconformityReport".into();
            }
        }
        Ok(out)
    }
    async fn create_issue(
        &self,
        p: &str,
        t: &str,
        s: &str,
        d: &str,
        l: &[String],
        pr: Option<&str>,
    ) -> anyhow::Result<String> {
        self.0.create_issue(p, t, s, d, l, pr).await
    }
    async fn link(&self, a: &str, b: &str, t: &str) -> anyhow::Result<()> {
        self.0.link(a, b, t).await
    }
    async fn issue_types(&self, _project: &str) -> anyhow::Result<Vec<String>> {
        Ok(["Story", "Bug", "NonconformityReport", "Test"]
            .map(String::from)
            .to_vec())
    }
}

#[tokio::test]
async fn wrong_ncr_type_name_is_found_by_itself() {
    let mut a = analyzer(|s| s.ncr_types = vec!["NCR".into()]);
    a.jira = Arc::new(RenamedNcrJira(DemoJira::default()));
    // the analysis finds the NCRs anyway and says which type it used
    let rep = a.run("SHOP").await.unwrap();
    assert_eq!(rep["ncr"]["total"], 5);
    let w = rep["warnings"][0].as_str().unwrap();
    assert!(
        w.contains("\"NCR\" does not exist") && w.contains("\"NonconformityReport\""),
        "{w}"
    );
    // verification and the field review work too
    let r = a
        .verify_ncrs("SHOP", &jira_test_assistant::progress::Tracker::new("SHOP"))
        .await
        .unwrap();
    assert_eq!(r["resolved"], 3);
    assert!(r["type_note"]
        .as_str()
        .unwrap()
        .contains("NonconformityReport"));
    a.review_fields("SHOP", &jira_test_assistant::progress::Tracker::new("SHOP"))
        .await
        .unwrap();

    // set correctly (any spelling): no note
    a.s.ncr_types = vec!["Nonconformity Report".into()];
    let rep = a.run("SHOP").await.unwrap();
    assert_eq!(rep["ncr"]["total"], 5);
    assert!(
        rep["warnings"].as_array().unwrap().is_empty(),
        "{}",
        rep["warnings"]
    );
}
