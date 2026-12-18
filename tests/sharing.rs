//! Project knowledge shared with the team through Jira: two testers, one Jira.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::audit::{undo, Audited};
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

fn tester(jira: &Arc<DemoJira>) -> Analyzer {
    let store = Arc::new(Store::open(":memory:").unwrap());
    Analyzer {
        s: Settings::demo(),
        jira: Audited::wrap(jira.clone(), store.clone()),
        ai: Arc::new(DemoAi),
        store,
        embedder: None,
    }
}

fn list(a: &Analyzer, which: &str, field: &str) -> Vec<String> {
    let mut v: Vec<String> = a.knowledge_view("SHOP").unwrap()[which]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x[field].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn team(jira: &DemoJira) -> Value {
    jira.shared.lock().unwrap()["SHOP"].clone()
}

#[tokio::test]
async fn two_testers_share_their_knowledge_through_jira() {
    let jira = Arc::new(DemoJira::default());
    let (ayse, ali) = (tester(&jira), tester(&jira));

    // Mehmet shared a glossary term, a rule and a note on the environment two days ago
    let s = ayse.shared_status("SHOP").await.unwrap();
    assert_eq!(s["in_jira"], true);
    assert_eq!(s["jira"]["updated_by"], "Mehmet Kaya");
    assert_eq!(s["jira_changed"], true);
    assert_eq!(s["mine_changed"], false);
    assert_eq!(s["incoming"]["added"], 3);
    assert_eq!(s["can_share"], true);

    // Ayşe gets them, then adds a term of her own
    let g = ayse.get_shared("SHOP").await.unwrap();
    assert_eq!(g["got"]["added"], 3);
    assert_eq!(g["same"], true);
    assert_eq!(list(&ayse, "glossary", "term"), ["SKU"]);
    let mut glossary = ayse.knowledge_view("SHOP").unwrap()["glossary"].clone();
    glossary
        .as_array_mut()
        .unwrap()
        .push(json!({"term": "RMA", "meaning": "Return merchandise authorization"}));
    ayse.update_knowledge("SHOP", &json!({ "glossary": glossary }))
        .unwrap();
    let s = ayse.shared_status("SHOP").await.unwrap();
    assert_eq!(
        (s["mine_changed"].as_bool(), s["jira_changed"].as_bool()),
        (Some(true), Some(false))
    );

    // Ali never synced and has a rule of his own: sharing merges the team's in first
    ali.update_knowledge(
        "SHOP",
        &json!({"rules": ["Refunds go back to the card that paid"]}),
    )
    .unwrap();
    let r = ali.share_knowledge("SHOP").await.unwrap();
    assert_eq!(r["shared"], true);
    assert_eq!(r["got"]["added"], 3);
    assert_eq!(r["same"], true);
    assert_eq!(team(&jira)["updated_by"], "Demo Tester");
    assert_eq!(list(&ali, "rules", "text").len(), 2);

    // Ayşe shares: Ali's rule comes in, her RMA goes out
    let r = ayse.share_knowledge("SHOP").await.unwrap();
    assert_eq!(r["got"]["added"], 1);
    assert_eq!(r["shared"], true);
    assert_eq!(list(&ayse, "rules", "text").len(), 2);
    let k = &team(&jira)["knowledge"];
    assert_eq!(k["glossary"].as_array().unwrap().len(), 2);
    // sharing again writes nothing
    let again = ayse.share_knowledge("SHOP").await.unwrap();
    assert_eq!(again["shared"], false);

    // Ayşe removes Mehmet's rule; Ali gets the removal and her term
    ayse.update_knowledge(
        "SHOP",
        &json!({"rules": ["Refunds go back to the card that paid"]}),
    )
    .unwrap();
    ayse.share_knowledge("SHOP").await.unwrap();
    let s = ali.shared_status("SHOP").await.unwrap();
    assert_eq!(s["jira_changed"], true);
    assert_eq!(s["incoming"]["added"], 1);
    assert_eq!(s["incoming"]["removed"], 1);
    let g = ali.get_shared("SHOP").await.unwrap();
    assert_eq!(g["got"]["removed"], 1);
    assert_eq!(list(&ali, "glossary", "term"), ["RMA", "SKU"]);
    assert_eq!(
        list(&ali, "rules", "text"),
        ["Refunds go back to the card that paid"]
    );

    // each share is in Ayşe's Jira changes and can be undone while nobody shared since
    let log = ayse.store.jira_log("SHOP", 20).unwrap();
    let shares: Vec<&Value> = log
        .iter()
        .filter(|e| e["action"] == "knowledge shared")
        .collect();
    assert_eq!(shares.len(), 2, "{log:?}");
    assert!(shares[0]["detail"]
        .as_str()
        .unwrap()
        .starts_with("project knowledge shared: 4 entries (2 glossary terms, 1 business rule, 1 environment note)"));
    let undo_of = |e: &Value| {
        ayse.store
            .jira_change(e["id"].as_i64().unwrap())
            .unwrap()
            .unwrap()
            .1
            .unwrap()
    };
    let done = undo(ayse.jira.as_ref(), &undo_of(shares[0])).await.unwrap();
    assert_eq!(done, "SHOP: the shared knowledge is back as it was");
    assert_eq!(
        team(&jira)["knowledge"]["rules"].as_array().unwrap().len(),
        2
    );
    // Ali shares again after her first share: undoing that one is refused now
    ali.update_knowledge(
        "SHOP",
        &json!({"out_of_scope": ["Payment pages: the provider tests them"]}),
    )
    .unwrap();
    ali.share_knowledge("SHOP").await.unwrap();
    let err = undo(ayse.jira.as_ref(), &undo_of(shares[1]))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with("The knowledge of SHOP in Jira was shared again since (by Demo Tester)"),
        "{err}"
    );
}

#[tokio::test]
async fn the_shared_knowledge_over_http() {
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
    let c = reqwest::Client::new();
    let url = format!("{base}/api/projects/SHOP/knowledge/shared");
    let s: Value = c.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(s["in_jira"], true);
    assert_eq!(s["property"], "jira-test-assistant.knowledge");
    let g: Value = c
        .post(format!("{url}/get"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["got"]["added"], 3);
    let k: Value = c
        .get(format!("{base}/api/projects/SHOP/knowledge"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(k["glossary"][0]["term"], "SKU");
    // nothing of yours to share: the same as the team's
    let r: Value = c
        .post(format!("{url}/share"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["shared"], false);
    let res = c.post(format!("{url}/nope")).send().await.unwrap();
    assert_eq!(res.status(), 404);
    // a project nobody shared knowledge in
    let res = c
        .post(format!("{base}/api/projects/PORTAL/knowledge/shared/get"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let res = c
        .post(format!("{base}/api/projects/PORTAL/knowledge/shared/share"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400, "nothing to share yet");
}
