//! Project knowledge shared with the team as a file: testers export it, colleagues import it,
//! merged so that additions, corrections and removals travel and nothing is written to Jira.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::audit::Audited;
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

fn meaning(a: &Analyzer, term: &str) -> String {
    a.knowledge_view("SHOP").unwrap()["glossary"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["term"] == term)
        .map(|g| g["meaning"].as_str().unwrap().to_string())
        .unwrap_or_default()
}

fn set_term(a: &Analyzer, term: &str, m: Option<&str>) {
    let mut g: Vec<Value> = a.knowledge_view("SHOP").unwrap()["glossary"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["term"] != term)
        .cloned()
        .collect();
    if let Some(m) = m {
        g.push(json!({"term": term, "meaning": m}));
    }
    a.update_knowledge("SHOP", &json!({ "glossary": g }))
        .unwrap();
}

fn labels(p: &Value, what: &str) -> Vec<String> {
    let mut v: Vec<String> = p["merge"]["details"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["what"] == what)
        .map(|d| d["label"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn testers_pass_their_knowledge_on_as_files() {
    let jira = Arc::new(DemoJira::default());
    let (ayse, ali, mehmet) = (tester(&jira), tester(&jira), tester(&jira));

    // Ayşe writes down two terms and a rule: not shared yet
    set_term(&ayse, "SKU", Some("Stock unit"));
    set_term(&ayse, "RMA", Some("Return merchandise authorization"));
    ayse.update_knowledge(
        "SHOP",
        &json!({"rules": ["Orders over 500 EUR need a manager's approval"]}),
    )
    .unwrap();
    let s = &ayse.knowledge_view("SHOP").unwrap()["sharing"];
    assert_eq!(
        (s["unshared"].as_bool(), s["entries"].as_u64()),
        (Some(true), Some(3))
    );
    assert!(s["exported"].is_null());

    // she exports it for the team
    let file1 = ayse.knowledge_file("SHOP").await.unwrap();
    assert_eq!(file1["format"], "jira-test-assistant-knowledge");
    assert_eq!(file1["version"], 2);
    assert_eq!(file1["exported_by"], "Demo Tester");
    assert_eq!(
        file1["glossary"].as_array().unwrap().len(),
        2,
        "at the top, as older apps read it"
    );
    assert_eq!(file1["seen"], json!([file1["hash"]]));
    let s = &ayse.knowledge_view("SHOP").unwrap()["sharing"];
    assert_eq!(s["unshared"], false);
    assert_eq!(s["exported"]["entries"], 3);

    // Ali has a rule of his own; a first file adds, and replacing would drop his rule
    ali.update_knowledge(
        "SHOP",
        &json!({"rules": ["Refunds go back to the card that paid"]}),
    )
    .unwrap();
    let p = ali.import_preview("SHOP", &file1).unwrap();
    assert_eq!(p["common"], false);
    assert_eq!(p["file"]["exported_by"], "Demo Tester");
    assert_eq!(p["file"]["entries"], 3);
    assert_eq!(p["merge"]["added"], 3);
    assert_eq!(p["merge"]["removed"], 0);
    assert_eq!(p["replace"]["removed"], 1);
    assert_eq!(
        labels(&p, "added"),
        [
            "Orders over 500 EUR need a manager's approval",
            "RMA",
            "SKU"
        ]
    );
    let v = ali.import_file("SHOP", &file1, false).unwrap();
    assert_eq!(v["imported"]["added"], 3);
    assert_eq!(list(&ali, "glossary", "term"), ["RMA", "SKU"]);
    assert_eq!(list(&ali, "rules", "text").len(), 2);
    assert_eq!(
        v["sharing"]["unshared"], true,
        "his own rule is not in any file yet"
    );
    assert_eq!(v["sharing"]["imported"]["by"], "Demo Tester");
    // the same file again: nothing new
    let again = ali.import_preview("SHOP", &file1).unwrap();
    assert_eq!(again["changes"], false);
    assert_eq!(again["common"], true);

    // Ali corrects SKU and drops RMA, then sends his file; Ayşe added PO meanwhile
    set_term(
        &ali,
        "SKU",
        Some("Stock keeping unit: one sellable variant"),
    );
    set_term(&ali, "RMA", None);
    let file2 = ali.knowledge_file("SHOP").await.unwrap();
    assert_eq!(
        file2["seen"].as_array().unwrap().len(),
        2,
        "his file and Ayşe's"
    );
    set_term(&ayse, "PO", Some("Purchase order"));
    let p = ayse.import_preview("SHOP", &file2).unwrap();
    assert_eq!(p["common"], true, "both come from Ayşe's first file");
    assert_eq!(labels(&p, "changed"), ["SKU"]);
    assert_eq!(labels(&p, "removed"), ["RMA"]);
    assert_eq!(
        labels(&p, "added"),
        ["Refunds go back to the card that paid"]
    );
    assert_eq!(p["merge"]["conflicts"], 0);
    ayse.import_file("SHOP", &file2, false).unwrap();
    assert_eq!(
        list(&ayse, "glossary", "term"),
        ["PO", "SKU"],
        "PO stays, RMA goes"
    );
    assert_eq!(
        meaning(&ayse, "SKU"),
        "Stock keeping unit: one sellable variant"
    );
    assert_eq!(list(&ayse, "rules", "text").len(), 2);

    // both change SKU before the next exchange: whoever imports keeps theirs
    set_term(&ayse, "SKU", Some("Article number"));
    let file3 = ayse.knowledge_file("SHOP").await.unwrap();
    set_term(&ali, "SKU", Some("Stock keeping unit"));
    let p = ali.import_preview("SHOP", &file3).unwrap();
    assert_eq!(p["merge"]["conflicts"], 1);
    let c = p["merge"]["details"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["what"] == "conflict")
        .unwrap();
    assert_eq!(
        (c["mine"].as_str(), c["theirs"].as_str()),
        (Some("Stock keeping unit"), Some("Article number"))
    );
    assert_eq!(labels(&p, "added"), ["PO"]);
    ali.import_file("SHOP", &file3, false).unwrap();
    assert_eq!(meaning(&ali, "SKU"), "Stock keeping unit");
    assert_eq!(list(&ali, "glossary", "term"), ["PO", "SKU"]);

    // Mehmet starts from Ayşe's newest file, then replaces his knowledge with the first one
    mehmet.import_file("SHOP", &file3, false).unwrap();
    assert_eq!(list(&mehmet, "glossary", "term"), ["PO", "SKU"]);
    mehmet
        .update_knowledge(
            "SHOP",
            &json!({"environment": ["Staging: buyer1 to buyer5"]}),
        )
        .unwrap();
    mehmet.import_file("SHOP", &file1, true).unwrap();
    assert_eq!(list(&mehmet, "glossary", "term"), ["RMA", "SKU"]);
    assert_eq!(meaning(&mehmet, "SKU"), "Stock unit");
    assert!(list(&mehmet, "environment", "text").is_empty());

    // a file from an older app (version 1): added to, nothing removed
    let old = json!({"format": "jira-test-assistant-knowledge", "version": 1, "project": "SHOP",
        "glossary": [{"term": "EAN", "meaning": "Barcode number"}], "rules": []});
    let p = mehmet.import_preview("SHOP", &old).unwrap();
    assert_eq!(
        (
            p["common"].as_bool(),
            p["merge"]["added"].as_u64(),
            p["merge"]["removed"].as_u64()
        ),
        (Some(false), Some(1), Some(0))
    );

    // none of it went to Jira
    assert!(jira.comments.lock().unwrap().is_empty());
    for t in [&ayse, &ali, &mehmet] {
        assert!(t.store.jira_log("SHOP", 50).unwrap().is_empty());
    }

    // knowledge shared in Jira by 0.43 / 0.44 stays listed, but without Undo
    let st = &ayse.store;
    st.log_jira_change(
        "SHOP",
        "knowledge shared",
        "SHOP",
        "project knowledge shared: 3 entries",
        Some(
            &json!({"kind": "shared_knowledge", "project": "SHOP", "before": null, "after": "abc"}),
        ),
    )
    .unwrap();
    st.log_jira_change(
        "SHOP",
        "commented",
        "SHOP-1",
        "a comment",
        Some(&json!({"kind": "comment", "issue": "SHOP-1"})),
    )
    .unwrap();
    let log = st.jira_log("SHOP", 10).unwrap();
    let undoable = |a: &str| log.iter().find(|e| e["action"] == a).unwrap()["undoable"].clone();
    assert_eq!(
        (undoable("knowledge shared"), undoable("commented")),
        (json!(false), json!(true))
    );
}

#[tokio::test]
async fn knowledge_files_over_http() {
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
    let url = format!("{base}/api/projects/SHOP/knowledge");
    c.put(&url)
        .json(&json!({"glossary": [{"term": "SKU", "meaning": "Stock unit"}]}))
        .send()
        .await
        .unwrap();

    let res = c.get(format!("{url}/export")).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let day = jira_test_assistant::dates::today();
    assert_eq!(
        res.headers()["content-disposition"],
        format!("attachment; filename=\"SHOP-project-knowledge-{day}.json\"").as_str()
    );
    let mut file: Value = res.json().await.unwrap();
    file["glossary"] = json!([{"term": "SKU", "meaning": "Stock keeping unit"}, {"term": "PO", "meaning": "Purchase order"}]);

    let import = |mode: &str| {
        c.post(format!("{url}/import"))
            .json(&json!({ "data": file, "mode": mode }))
            .send()
    };
    let p: Value = import("preview").await.unwrap().json().await.unwrap();
    assert_eq!(p["common"], true);
    assert_eq!(
        (p["merge"]["changed"].as_u64(), p["merge"]["added"].as_u64()),
        (Some(1), Some(1))
    );
    // a preview changes nothing
    let k: Value = c.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(k["glossary"].as_array().unwrap().len(), 1);
    let r: Value = import("merge").await.unwrap().json().await.unwrap();
    assert_eq!(r["imported"]["added"], 1);
    assert_eq!(r["glossary"].as_array().unwrap().len(), 2);
    assert_eq!(import("sideways").await.unwrap().status(), 400);
    let bad = c
        .post(format!("{url}/import"))
        .json(&json!({"data": {"glossary": []}, "mode": "preview"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(bad
        .text()
        .await
        .unwrap()
        .contains("not a project knowledge file"));
    // sharing in Jira is gone
    let gone = c.post(format!("{url}/shared/share")).send().await.unwrap();
    assert!(!gone.status().is_success(), "{}", gone.status());
}
