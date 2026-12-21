//! The preconditions of new tests go to a precondition field or to Xray Pre-Conditions, not
//! the description.
use std::sync::Arc;

use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
use jira_test_assistant::publisher::publish;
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

/// Approve `n` drafts with these preconditions; returns their ids.
async fn approve(a: &Analyzer, pre: &[&str]) -> Vec<i64> {
    if a.store.list_drafts("SHOP", None).unwrap().is_empty() {
        a.run("SHOP").await.unwrap();
    }
    let drafts = a.store.list_drafts("SHOP", Some("draft")).unwrap();
    let mut ids = vec![];
    for (d, p) in drafts.into_iter().zip(pre) {
        let mut t = d.test.clone();
        t.preconditions = p.to_string();
        a.store.update_test(d.id, &t).unwrap();
        a.store.set_status(d.id, "approved", None, None).unwrap();
        ids.push(d.id);
    }
    ids
}

fn description(jira: &DemoJira, key: &str) -> String {
    let issues = jira.issues.lock().unwrap();
    issues
        .iter()
        .find(|i| i.key == key)
        .unwrap()
        .description
        .clone()
}

#[tokio::test]
async fn preconditions_become_xray_pre_conditions() {
    let (a, jira) = setup(|_| {});
    let cart = "The cart holds two products\n- one of them is on sale";
    let ids = approve(
        &a,
        &[
            "User is logged in.",
            cart,
            "the cart holds two products - one of them is on sale",
        ],
    )
    .await;
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, Some(&ids))
        .await
        .unwrap();
    let made = |id: i64| r.created.iter().find(|c| c.draft == id).unwrap();
    // the team's own Pre-Condition is used; a new one is made once for the same text
    assert_eq!(made(ids[0]).preconditions, "SHOP-310");
    let k = made(ids[1]).preconditions.clone();
    assert!(k.starts_with("SHOP-") && k != "SHOP-310", "{k}");
    assert_eq!(
        made(ids[2]).preconditions,
        k,
        "same precondition, other spacing"
    );
    {
        let issues = jira.issues.lock().unwrap();
        let pc = issues.iter().find(|i| i.key == k).unwrap();
        assert_eq!(pc.issue_type, "Pre-Condition");
        assert_eq!(pc.summary, "The cart holds two products");
        assert_eq!(pc.description, cart);
        assert_eq!(
            issues
                .iter()
                .filter(|i| i.issue_type == "Pre-Condition")
                .count(),
            2
        );
    }
    let tests: Vec<String> = ids
        .iter()
        .map(|id| made(*id).jira_key.clone().unwrap())
        .collect();
    assert_eq!(
        *jira.preconditions.lock().unwrap(),
        [
            ("SHOP-310".to_string(), tests[0].clone()),
            (k.clone(), tests[1].clone()),
            (k.clone(), tests[2].clone())
        ]
    );
    // out of the description
    for t in &tests {
        assert!(!description(&jira, t).contains("Preconditions"), "{t}");
    }
    let note = |id: i64| {
        a.store
            .get_draft(id)
            .unwrap()
            .unwrap()
            .note
            .unwrap_or_default()
    };
    assert!(
        note(ids[0]).contains("Pre-Condition SHOP-310 (existing)"),
        "{}",
        note(ids[0])
    );
    assert!(
        note(ids[1]).contains(&format!("Pre-Condition {k}")),
        "{}",
        note(ids[1])
    );
    assert!(!note(ids[1]).contains("existing"));

    // a later run remembers the Pre-Conditions it made (their summary is only the first line)
    let more = approve(&a, &[cart]).await;
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, Some(&more))
        .await
        .unwrap();
    assert_eq!(r.created[0].preconditions, k);
    assert!(
        r.created[0].warnings.is_empty(),
        "{:?}",
        r.created[0].warnings
    );
}

#[tokio::test]
async fn preconditions_go_to_a_field_of_their_own() {
    let (a, jira) = setup(|_| {});
    *jira.precondition_field.lock().unwrap() =
        Some(("customfield_10500".into(), "Pre-Condition".into()));
    let ids = approve(&a, &["User is logged in."]).await;
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, Some(&ids))
        .await
        .unwrap();
    let c = &r.created[0];
    let key = c.jira_key.clone().unwrap();
    assert_eq!(c.preconditions, "Pre-Condition");
    assert!(jira.texts.lock().unwrap().contains(&(
        key.clone(),
        "customfield_10500".to_string(),
        "User is logged in.".to_string()
    )));
    assert!(
        jira.preconditions.lock().unwrap().is_empty(),
        "no Xray Pre-Condition"
    );
    assert!(!description(&jira, &key).contains("Preconditions"));
    let note = a.store.get_draft(ids[0]).unwrap().unwrap().note.unwrap();
    assert!(note.contains("preconditions in Pre-Condition"), "{note}");
}

#[tokio::test]
async fn preconditions_can_stay_in_the_description() {
    let (a, jira) = setup(|s| s.test_preconditions = "description".into());
    let ids = approve(&a, &["User is logged in."]).await;
    let r = publish("SHOP", &a.s, jira.as_ref(), &a.store, Some(&ids))
        .await
        .unwrap();
    let c = &r.created[0];
    assert_eq!(c.preconditions, "");
    let d = description(&jira, c.jira_key.as_ref().unwrap());
    assert!(d.contains("h3. Preconditions\nUser is logged in."), "{d}");
    assert!(jira.preconditions.lock().unwrap().is_empty());
}
