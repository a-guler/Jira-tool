//! Tests added to Jira: who they are assigned to, the test set they join and their labels, with
//! suggestions from the tests that already exist for the same story, epic or component.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve() -> String {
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
    base
}

async fn send(r: reqwest::RequestBuilder) -> (u16, Value) {
    let r = r.send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

fn names(v: &Value, field: &str) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x[field].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn new_tests_get_an_assignee_a_test_set_and_labels() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let (st, r) = send(c.post(format!("{base}/api/projects/SHOP/analyze"))).await;
    assert_eq!(st, 200, "{r}");
    let (_, drafts) = send(c.get(format!("{base}/api/projects/SHOP/drafts"))).await;
    let of = |story: &str| -> Vec<i64> {
        drafts
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["covers"] == story)
            .map(|d| d["id"].as_i64().unwrap())
            .collect()
    };
    let (a, b, cart) = (of("SHOP-2")[0], of("SHOP-2")[1], of("SHOP-3")[0]);
    for id in [a, b, cart] {
        let (st, _) = send(
            c.post(format!("{base}/api/drafts/{id}/approve"))
                .json(&json!({})),
        )
        .await;
        assert_eq!(st, 200);
    }

    // suggestions for the approved tests' stories: SHOP-2's tests are in the set SHOP-300, one
    // has the label "regresion", and Ayşe looks after them
    let (st, s) = send(c.get(format!("{base}/api/projects/SHOP/new-tests/suggestions"))).await;
    assert_eq!(st, 200, "{s}");
    let login = &s["stories"]["SHOP-2"];
    assert_eq!(login["test_set"]["key"], "SHOP-300", "{s}");
    assert_eq!(login["test_set"]["why"], "holds 1 test of SHOP-2");
    assert_eq!(login["assignee"]["id"], "ayse.demir");
    assert_eq!(login["labels"][0]["label"], "regresion");
    assert_eq!(login["labels"][0]["why"], "on 1 of the 2 tests of SHOP-2");
    assert_eq!(login["components"], json!(["Accounts"]));
    // no tests near the cart story: only its component
    let cart_s = &s["stories"]["SHOP-3"];
    assert!(
        cart_s["test_set"].is_null() && cart_s["assignee"].is_null(),
        "{s}"
    );
    assert_eq!(cart_s["components"], json!(["Cart"]));
    assert!(
        s["stories"].get("SHOP-6").is_none(),
        "only the approved tests' stories"
    );
    assert_eq!(names(&s["sets"], "key"), ["SHOP-300"]);
    assert_eq!(names(&s["people"], "id"), ["ayse.demir", "mehmet.kaya"]);
    assert_eq!(s["me"]["id"], "demo.tester");
    // or for chosen drafts
    let (_, s6) = send(c.get(format!(
        "{base}/api/projects/SHOP/new-tests/suggestions?ids={}",
        of("SHOP-6")[0]
    )))
    .await;
    assert_eq!(s6["stories"]["SHOP-6"]["assignee"]["name"], "Mehmet Kaya");

    // every new test goes to Zeynep unless it says otherwise
    let (_, d) = send(c.get(format!("{base}/api/projects/SHOP/new-tests/defaults"))).await;
    assert_eq!(d, json!({"assignee": null, "test_set": null}));
    let (st, d) = send(
        c.put(format!("{base}/api/projects/SHOP/new-tests/defaults"))
            .json(&json!({"assignee": {"mode": "set", "id": "zeynep.arslan", "name": "Zeynep Arslan"}})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(d["assignee"]["id"], "zeynep.arslan");
    let (st, _) = send(
        c.put(format!("{base}/api/projects/SHOP/new-tests/defaults"))
            .json(&json!({"test_set": {"mode": "maybe"}})),
    )
    .await;
    assert_eq!(st, 400);

    // the first login test takes the suggestions, the second goes to nobody
    let (st, r) = send(
        c.post(format!("{base}/api/projects/SHOP/drafts/fields")).json(&json!({"drafts": [
            {"id": a, "test_set": {"mode": "set", "id": "SHOP-300", "name": "Login and account tests"},
             "assignee": {"mode": "set", "id": "ayse.demir", "name": "Ayşe Demir"},
             "labels": ["regresion", " sprint_42 ", "regresion"], "components": ["Accounts"]},
            {"id": b, "assignee": {"mode": "none"}},
            {"id": 999_999, "labels": ["x"]},
        ]})),
    )
    .await;
    assert_eq!(st, 200, "{r}");
    assert_eq!(r, json!({"changed": 2, "skipped": 1}));
    let (st, _) = send(
        c.post(format!("{base}/api/projects/SHOP/drafts/fields"))
            .json(&json!({"drafts": [{"id": a, "assignee": {"mode": "set"}}]})),
    )
    .await;
    assert_eq!(st, 400, "a person needs an id");
    let (_, drafts) = send(c.get(format!("{base}/api/projects/SHOP/drafts?status=approved"))).await;
    let draft = |id: i64| {
        drafts
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        draft(a)["test"]["labels"],
        json!(["regresion", "sprint_42"])
    );
    assert_eq!(draft(a)["test"]["test_set"]["key"], "SHOP-300");
    assert_eq!(
        draft(b)["test"]["assignee"],
        json!({"id": "", "name": "", "email": ""})
    );
    assert!(draft(cart)["test"].get("assignee").is_none());

    // created in Jira: assigned, and the login test joins its set
    let (st, r) = send(
        c.post(format!("{base}/api/projects/SHOP/publish"))
            .json(&json!({"draft_ids": [a, b, cart]})),
    )
    .await;
    assert_eq!(st, 200, "{r}");
    let created = r["created"].as_array().unwrap();
    let made = |id: i64| created.iter().find(|x| x["draft"] == id).unwrap().clone();
    assert_eq!(made(a)["assignee"], "Ayşe Demir");
    assert_eq!(made(a)["test_set"], "SHOP-300");
    assert_eq!(made(b)["assignee"], "");
    assert_eq!(made(b)["test_set"], "");
    assert_eq!(
        made(cart)["assignee"],
        "Zeynep Arslan",
        "the project's default"
    );
    assert!(created.iter().all(|x| x["warnings"] == json!([])), "{r}");
    let key_a = made(a)["jira_key"].as_str().unwrap().to_string();
    let key_cart = made(cart)["jira_key"].as_str().unwrap().to_string();

    let (_, sets) = send(c.get(format!("{base}/api/projects/SHOP/testsets"))).await;
    let set = sets["sets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "SHOP-300")
        .unwrap();
    assert!(set.to_string().contains(&key_a), "{set}");
    let (_, log) = send(c.get(format!("{base}/api/jira-log?project=SHOP"))).await;
    let rows: Vec<String> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {} {}",
                r["action"].as_str().unwrap(),
                r["issue"].as_str().unwrap(),
                r["detail"].as_str().unwrap()
            )
        })
        .collect();
    assert!(
        rows.contains(&format!("assigned {key_a} to Ayşe Demir")),
        "{rows:?}"
    );
    assert!(
        rows.contains(&format!("assigned {key_cart} to Zeynep Arslan")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.starts_with("test set changed SHOP-300") && r.contains(&key_a)),
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|r| r.starts_with("assigned")).count(),
        2,
        "{rows:?}"
    );

    // the draft notes say so, and the people the project's tests go to now include Zeynep
    let (_, done) = send(c.get(format!("{base}/api/projects/SHOP/drafts?status=published"))).await;
    let note = |id: i64| {
        done.as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .unwrap()["note"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(note(a).starts_with("assigned to Ayşe Demir"), "{}", note(a));
    assert!(note(a).ends_with("in test set SHOP-300"), "{}", note(a));
    assert!(!note(b).contains("assigned"));
    let (_, s) = send(c.get(format!(
        "{base}/api/projects/SHOP/new-tests/suggestions?ids={a}"
    )))
    .await;
    assert!(
        names(&s["people"], "id").contains(&"zeynep.arslan".to_string()),
        "{s}"
    );
    // drafts in Jira are not changed any more
    let (_, r) = send(
        c.post(format!("{base}/api/projects/SHOP/drafts/fields"))
            .json(&json!({"drafts": [{"id": a, "labels": []}]})),
    )
    .await;
    assert_eq!(r, json!({"changed": 0, "skipped": 1}));
}
