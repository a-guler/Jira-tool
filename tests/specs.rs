//! Specification documents: requirements read from a file, checked against the stories, sent to
//! Missing stories and created in Jira, then shown as covered.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve(dry_run: bool) -> String {
    let mut s = Settings::demo();
    s.dry_run = dry_run;
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn upload(c: &reqwest::Client, base: &str, name: &str, body: &str) -> reqwest::Response {
    c.post(format!("{base}/api/projects/SHOP/specs?name={name}"))
        .header("Content-Type", "application/octet-stream")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

async fn check(c: &reqwest::Client, base: &str, doc: &str) -> Value {
    let r = c
        .post(format!("{base}/api/projects/SHOP/specs/{doc}/check"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    for _ in 0..200 {
        let p = get(c, format!("{base}/api/projects/SHOP/specs/progress")).await;
        if p["state"] != "running" {
            assert_eq!(p["state"], "done", "{p}");
            let v = get(c, format!("{base}/api/projects/SHOP/specs")).await;
            return v["docs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["id"] == doc)
                .unwrap()
                .clone();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the check did not finish");
}

fn req<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no requirement {id} in {doc}"))
}

const SPEC: &str = "3.1 Accounts
3.1.1 Users shall be able to register with an email address and a password.
3.1.3 The account shall be locked for 15 minutes after 5 failed login attempts, on the web and in the mobile app.
3.3 Checkout
REQ-040: Orders over 500 EUR need a manager's approval before they are shipped.
The terms in this specification should be read as defined in ISO 9000.
";

#[tokio::test]
async fn checks_a_specification_and_creates_the_missing_story() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();

    // reading: numbered and ID'd requirements, with their sections
    let r = upload(&c, &base, "Spec%20v1.txt", SPEC).await;
    assert_eq!(r.status(), 200);
    let doc: Value = r.json().await.unwrap();
    let id = doc["id"].as_str().unwrap().to_string();
    assert_eq!(doc["counts"]["requirements"], 4, "{doc}");
    assert_eq!(req(&doc, "3.1.3")["section"], "3.1 Accounts");
    assert_eq!(req(&doc, "REQ-040")["section"], "3.3 Checkout");
    assert_eq!(doc["counts"]["unchecked"], 4);

    // ignore one line, then check: covered (with its tests), partly, not covered
    let ignored = doc["requirements"].as_array().unwrap()[3]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = c
        .put(format!(
            "{base}/api/projects/SHOP/specs/{id}/requirements/{ignored}"
        ))
        .json(&json!({"ignored": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let doc = check(&c, &base, &id).await;
    let n = &doc["counts"];
    assert_eq!(
        (
            n["covered"].as_u64(),
            n["partial"].as_u64(),
            n["missing"].as_u64(),
            n["ignored"].as_u64()
        ),
        (Some(1), Some(1), Some(1), Some(1)),
        "{n}"
    );
    let reg = req(&doc, "3.1.1");
    assert_eq!(reg["status"], "covered");
    assert_eq!(reg["stories"][0]["key"], "SHOP-1");
    assert_eq!(reg["tests"], json!(["SHOP-101"]));
    let lock = req(&doc, "3.1.3");
    assert_eq!(lock["status"], "partial");
    assert!(lock["missing"].as_str().unwrap().contains("mobile"));
    assert_eq!(req(&doc, "REQ-040")["status"], "missing");
    assert_eq!(
        req(&doc, &ignored)["status"],
        "unchecked",
        "ignored lines are not judged"
    );

    // the Excel matrix
    let x = c
        .get(format!("{base}/api/projects/SHOP/specs.xlsx"))
        .send()
        .await
        .unwrap();
    assert_eq!(x.status(), 200);
    assert!(x.bytes().await.unwrap().starts_with(b"PK"));

    // send to Missing stories, draft, create
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/specs/{id}/gap"))
        .json(&json!({"ids": ["REQ-040", "3.1.3"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["source"], "spec");
    assert_eq!(g["evidence"].as_array().unwrap().len(), 2);
    assert_eq!(
        g["near"][0]["key"], "SHOP-2",
        "the story that describes part of it"
    );
    let gid = g["id"].as_str().unwrap().to_string();
    let again: Value = c
        .post(format!("{base}/api/projects/SHOP/specs/{id}/gap"))
        .json(&json!({"ids": ["REQ-040", "3.1.3"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        again["id"],
        gid.as_str(),
        "the same requirements are one gap"
    );
    let d: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{gid}/draft"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(d["status"], "drafted", "{d}");
    let crit = d["draft"]["criteria"].as_array().unwrap();
    assert!(
        crit.iter().any(|c| c["evidence"] == json!(["REQ-040"])),
        "{crit:?}"
    );
    assert!(
        !d["draft"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().contains("not backed")),
        "requirement IDs count as evidence: {}",
        d["draft"]["checks"]
    );
    let p: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{gid}/publish"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["status"], "published", "{p}");
    let key = p["jira_key"].as_str().unwrap().to_string();
    assert_eq!(
        p["linked"],
        json!([]),
        "requirement IDs are not Jira issues"
    );
    let log = get(&c, format!("{base}/api/jira-log")).await.to_string();
    assert!(log.contains(&key));

    // the requirements now show the new story
    let v = get(&c, format!("{base}/api/projects/SHOP/specs")).await;
    let doc = &v["docs"][0];
    assert_eq!(req(doc, "REQ-040")["status"], "covered");
    assert_eq!(req(doc, "REQ-040")["how"], "created");
    assert!(req(doc, "3.1.3")["stories"].to_string().contains(&key));

    // a search for missing stories keeps the gaps from specifications
    let r = c
        .post(format!("{base}/api/projects/SHOP/stories/find"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    for _ in 0..200 {
        let p = get(&c, format!("{base}/api/projects/SHOP/stories/progress")).await;
        if p["state"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let s = get(&c, format!("{base}/api/projects/SHOP/stories")).await;
    assert!(s["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["id"] == gid.as_str()));

    // the portfolio counts both
    let pin = c
        .put(format!("{base}/api/prefs"))
        .json(&json!({"pin": {"key": "SHOP", "name": "Shop", "pinned": true}}))
        .send()
        .await
        .unwrap();
    assert_eq!(pin.status(), 200);
    let pf = get(&c, format!("{base}/api/lead/portfolio")).await;
    let sg = &pf["projects"][0]["story_gaps"];
    assert_eq!(sg["published"], 1, "{sg}");
    assert_eq!(sg["docs"], 1);
    assert_eq!(sg["spec"]["covered"], 3, "{sg}");

    // removing the document
    let r = c
        .delete(format!("{base}/api/projects/SHOP/specs/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        get(&c, format!("{base}/api/projects/SHOP/specs")).await["docs"],
        json!([])
    );
}

#[tokio::test]
async fn refuses_what_it_cannot_read() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    for (name, body) in [
        ("a.exe", "MZ"),
        ("a.txt", "Nothing to see here."),
        ("a.pdf", "not a pdf"),
        ("a.docx", "not a zip"),
        ("a.xlsx", "not a zip"),
        ("a.txt", ""),
    ] {
        let r = upload(&c, &base, name, body).await;
        assert_eq!(r.status(), 400, "{name}");
        let e: Value = r.json().await.unwrap();
        assert!(!e["detail"].as_str().unwrap().is_empty());
    }
    let r = c
        .post(format!("{base}/api/projects/SHOP/specs/nope/check"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = c
        .get(format!("{base}/api/projects/SHOP/specs.xlsx"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "nothing uploaded yet");
}

#[tokio::test]
async fn dry_run_creates_nothing() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let doc: Value = upload(&c, &base, "s.txt", SPEC).await.json().await.unwrap();
    let id = doc["id"].as_str().unwrap();
    check(&c, &base, id).await;
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/specs/{id}/gap"))
        .json(&json!({"ids": ["REQ-040"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let gid = g["id"].as_str().unwrap();
    c.post(format!("{base}/api/projects/SHOP/stories/{gid}/draft"))
        .send()
        .await
        .unwrap();
    let p: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{gid}/publish"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["dry_run"], true, "{p}");
    let v = get(&c, format!("{base}/api/projects/SHOP/specs")).await;
    assert_eq!(req(&v["docs"][0], "REQ-040")["status"], "missing");
}
