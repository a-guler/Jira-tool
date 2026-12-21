//! Missing stories: behaviour that is tested or reported but in no story, drafted and published.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

async fn serve(dry_run: bool) -> String {
    serve_in(dry_run, "").await
}

async fn serve_in(dry_run: bool, language: &str) -> String {
    let mut s = Settings::demo();
    s.dry_run = dry_run;
    s.output_language = language.into();
    let app = Arc::new(App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

async fn get(c: &reqwest::Client, url: String) -> Value {
    c.get(url).send().await.unwrap().json().await.unwrap()
}

async fn find(c: &reqwest::Client, base: &str) -> Value {
    let r = c
        .post(format!("{base}/api/projects/SHOP/stories/find"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    for _ in 0..200 {
        let p = get(c, format!("{base}/api/projects/SHOP/stories/progress")).await;
        if p["state"] != "running" {
            assert_eq!(p["state"], "done", "{p}");
            return get(c, format!("{base}/api/projects/SHOP/stories")).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the search did not finish");
}

fn gap<'a>(v: &'a Value, title: &str) -> &'a Value {
    v["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["title"].as_str().unwrap_or("").contains(title))
        .unwrap_or_else(|| panic!("no gap {title} in {v}"))
}

fn keys(g: &Value) -> Vec<&str> {
    g["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["key"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn finds_drafts_and_publishes_missing_stories() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    assert!(get(&c, format!("{base}/api/projects/SHOP/stories"))
        .await
        .is_null());

    let v = find(&c, &base).await;
    // tested behaviour without a story, grouped
    let wish = gap(&v, "Wishlist");
    assert_eq!(keys(wish), ["SHOP-107", "SHOP-108"]);
    assert_eq!(wish["source"], "test");
    assert_eq!(wish["confidence"], "high");
    assert_eq!(keys(gap(&v, "Order confirmation")), ["SHOP-109"]);
    // an NCR about behaviour no story describes
    assert_eq!(gap(&v, "Invoice")["source"], "ncr");
    // the epic promises more than its stories cover; each gap quotes the epic
    let reset = gap(&v, "Password reset");
    assert_eq!(reset["source"], "epic");
    assert_eq!(reset["epic"], "SHOP-20");
    assert!(reset["quote"]
        .as_str()
        .unwrap()
        .contains("reset their password"));
    assert_eq!(gap(&v, "Delete account")["epic"], "SHOP-20");
    // what a story already covers is not a gap (the lockout NCR: SHOP-2; the expired code: SHOP-4)
    let all: Vec<&str> = v["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["source"] != "category")
        .flat_map(keys)
        .collect();
    for k in ["SHOP-9", "SHOP-10", "SHOP-106", "SHOP-101", "SHOP-5"] {
        assert!(!all.contains(&k), "{k} is covered by a story: {all:?}");
    }
    assert!(
        v["counts"]["covered"].as_u64().unwrap() >= 4,
        "{}",
        v["counts"]
    );
    assert_eq!(v["counts"]["open"], 7);
    // the checklist: quality concerns no story of a component covers, with the evidence it shows
    let lock = gap(&v, "Lock-out on every login channel");
    assert_eq!(
        (
            lock["source"].as_str(),
            lock["category"].as_str(),
            lock["component"].as_str()
        ),
        (Some("category"), Some("security"), Some("Accounts"))
    );
    assert_eq!(keys(lock), ["SHOP-9", "SHOP-11"]);
    assert_eq!(lock["confidence"], "high");
    let audit = gap(&v, "Audit trail");
    assert_eq!(
        audit["confidence"], "low",
        "no evidence: a question, not a finding"
    );
    assert!(keys(audit).is_empty());

    // draft: criteria tied to the evidence
    let id = wish["id"].as_str().unwrap().to_string();
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{id}/draft"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["status"], "drafted");
    let crit = g["draft"]["criteria"].as_array().unwrap();
    assert_eq!(crit.len(), 2);
    assert_eq!(crit[0]["evidence"], json!(["SHOP-107"]));
    assert_eq!(g["draft"]["checks"], json!([]), "{}", g["draft"]);

    // edits are checked: a vague criterion, one without a result or evidence
    let r = c
        .put(format!("{base}/api/projects/SHOP/stories/{id}"))
        .json(&json!({
            "summary": "Wishlist keeps products for later",
            "user_story": "As a shopper, I want to keep products in a wishlist, so that I can buy them later.",
            "description": "Logged-in shoppers save products to a wishlist.",
            "acceptance_criteria": [
                {"text": "Given a saved product, when the shopper logs out and in again, then it is still in the wishlist", "evidence": ["SHOP-107"]},
                {"text": "Given a saved product, when the shopper removes it, then it is removed quickly", "evidence": ["SHOP-108"]},
                {"text": "The wishlist can be shared", "evidence": []}
            ],
            "open_questions": ["Can guests use the wishlist?", " "]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let g: Value = r.json().await.unwrap();
    let checks = g["draft"]["checks"].to_string();
    assert!(
        checks.contains("Criterion 2 is vague: \\\"quickly\\\""),
        "{checks}"
    );
    assert!(
        checks.contains("Criterion 3 has no observable result"),
        "{checks}"
    );
    assert!(
        checks.contains("Criterion 3 is not backed by the evidence"),
        "{checks}"
    );
    assert_eq!(
        g["draft"]["questions"],
        json!(["Can guests use the wishlist?"])
    );
    // an empty summary is refused; an unknown gap is 404
    let r = c
        .put(format!("{base}/api/projects/SHOP/stories/{id}"))
        .json(&json!({"summary": " ", "acceptance_criteria": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = c
        .post(format!("{base}/api/projects/SHOP/stories/gnope/draft"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    // publishing needs a draft
    let order = gap(&v, "Order confirmation")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = c
        .post(format!("{base}/api/projects/SHOP/stories/{order}/publish"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    // publish: a story in Jira, linked to its tests, logged
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{id}/publish"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["status"], "published", "{g}");
    let story = g["jira_key"].as_str().unwrap().to_string();
    assert_eq!(g["linked"], json!(["SHOP-107", "SHOP-108"]));
    assert_eq!(g["warnings"], json!([]));
    let log = get(&c, format!("{base}/api/jira-log")).await.to_string();
    assert!(log.contains(&story), "{log}");
    let r = c
        .post(format!("{base}/api/projects/SHOP/stories/{id}/publish"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "published twice");

    // an epic gap goes under its epic
    let rid = reset["id"].as_str().unwrap().to_string();
    c.post(format!("{base}/api/projects/SHOP/stories/{rid}/draft"))
        .send()
        .await
        .unwrap();
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{rid}/publish"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["status"], "published", "{g}");
    assert!(log.contains("SHOP") && g["warnings"] == json!([]), "{g}");
    let log = get(&c, format!("{base}/api/jira-log")).await.to_string();
    assert!(log.contains("under SHOP-20"), "{log}");

    // dismiss and reopen
    let inv = gap(&v, "Invoice")["id"].as_str().unwrap().to_string();
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{inv}/dismiss"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["status"], "dismissed");

    // looking again: the published story counts as a story, its tests are no longer orphans,
    // and what was dismissed or published is kept
    let v2 = find(&c, &base).await;
    let pub_gap = v2["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == id.as_str())
        .unwrap();
    assert_eq!(pub_gap["status"], "published");
    assert_eq!(
        v2["counts"]["orphan_tests"].as_u64(),
        Some(v["counts"]["orphan_tests"].as_u64().unwrap() - 2)
    );
    assert_eq!(
        v2["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"] == inv.as_str())
            .unwrap()["status"],
        "dismissed"
    );
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{inv}/reopen"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["status"], "open");
}

#[tokio::test]
async fn dry_run_writes_nothing() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let v = find(&c, &base).await;
    let id = gap(&v, "Wishlist")["id"].as_str().unwrap().to_string();
    c.post(format!("{base}/api/projects/SHOP/stories/{id}/draft"))
        .send()
        .await
        .unwrap();
    let r: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{id}/publish"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["dry_run"], true);
    assert_eq!(r["type"], "Story");
    let v = get(&c, format!("{base}/api/projects/SHOP/stories")).await;
    assert_eq!(gap(&v, "Wishlist")["status"], "drafted");
}

#[tokio::test]
async fn english_template_words_in_a_turkish_draft_are_flagged() {
    // the demo AI always answers in English: in a Turkish project that is what the check catches
    let base = serve_in(false, "Türkçe").await;
    let c = jira_test_assistant::http::client();
    let v = find(&c, &base).await;
    let id = gap(&v, "Wishlist")["id"].as_str().unwrap().to_string();
    let g: Value = c
        .post(format!("{base}/api/projects/SHOP/stories/{id}/draft"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let checks = g["draft"]["checks"].to_string();
    assert!(
        checks.contains("English words left in the text"),
        "{checks}"
    );
    assert!(
        checks.contains("\\\"as a\\\"") && checks.contains("so that"),
        "{checks}"
    );
}

async fn post(c: &reqwest::Client, url: String, body: Option<Value>) -> (u16, Value) {
    let mut r = c.post(url);
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().await.unwrap();
    let s = r.status().as_u16();
    (s, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn big_gaps_are_split_into_stories() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let v = find(&c, &base).await;
    let g = gap(&v, "Wishlist").clone();
    assert_eq!(g["parts"].as_array().unwrap().len(), 2, "{g}");
    let id = g["id"].as_str().unwrap().to_string();
    let mut all = keys(&g);
    all.sort();

    // the AI proposes stories and every piece of evidence lands in exactly one of them
    let (s, p) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{p}");
    let parts = p["stories"].as_array().unwrap();
    assert!(parts.len() >= 2, "{p}");
    let mut got: Vec<&str> = parts
        .iter()
        .flat_map(|s| s["evidence"].as_array().unwrap().iter())
        .map(|k| k.as_str().unwrap())
        .collect();
    got.sort();
    assert_eq!(got, all, "{p}");

    // one story is not a split
    let one = json!({"group": "x", "stories": [parts[0]]});
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split/apply"),
        Some(one),
    )
    .await;
    assert_eq!(s, 400);

    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split/apply"),
        Some(p.clone()),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let gaps = v["gaps"].as_array().unwrap();
    let kids: Vec<&Value> = gaps.iter().filter(|x| x["split_from"] == id).collect();
    assert_eq!(kids.len(), parts.len(), "{v}");
    assert!(kids
        .iter()
        .all(|k| k["status"] == "open" && k["group"].is_string()));
    let parent = gaps.iter().find(|x| x["id"] == id).unwrap();
    assert_eq!(parent["status"], "split");

    // finding again keeps the split
    let v = find(&c, &base).await;
    let gaps = v["gaps"].as_array().unwrap();
    assert_eq!(
        gaps.iter().filter(|x| x["split_from"] == id).count(),
        parts.len()
    );
    assert_eq!(
        gaps.iter().find(|x| x["id"] == id).unwrap()["status"],
        "split"
    );

    // undo brings the story back as it was
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/unsplit"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let v = get(&c, format!("{base}/api/projects/SHOP/stories")).await;
    let gaps = v["gaps"].as_array().unwrap();
    assert!(gaps.iter().all(|x| x["split_from"] != id), "{v}");
    assert_eq!(
        gaps.iter().find(|x| x["id"] == id).unwrap()["status"],
        "open"
    );

    // one test can show several features: it may back several stories
    let k = all[0].to_string();
    let both = json!({"group": "Wishlist", "stories": [
        {"title": "Save a product for later", "behaviour": "", "evidence": [k]},
        {"title": "See the saved products", "behaviour": "", "evidence": [k]},
    ]});
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split/apply"),
        Some(both),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let kids: Vec<&Value> = v["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["split_from"] == id)
        .collect();
    assert_eq!(kids.len(), 2, "{v}");
    assert_ne!(kids[0]["id"], kids[1]["id"]);
    assert!(kids.iter().all(|x| keys(x) == vec![k.as_str()]));
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/unsplit"),
        None,
    )
    .await;
    assert_eq!(s, 200);

    // a gap with one piece of evidence that names several features can be split too
    let v = get(&c, format!("{base}/api/projects/SHOP/stories")).await;
    let gaps = v["gaps"].as_array().unwrap();
    if let Some(small) = gaps
        .iter()
        .find(|x| x["status"] == "open" && x["evidence"].as_array().map_or(0, |e| e.len()) == 1)
    {
        let sid = small["id"].as_str().unwrap();
        let (s, p) = post(
            &c,
            format!("{base}/api/projects/SHOP/stories/{sid}/split"),
            None,
        )
        .await;
        assert_eq!(s, 200, "{p}");
        assert!(p["stories"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["evidence"].as_array().unwrap().len() == 1));
    }
}

fn kids<'a>(v: &'a Value, parent: &str) -> Vec<&'a Value> {
    v["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["split_from"] == parent)
        .collect()
}

#[tokio::test]
async fn split_stories_can_be_merged_and_split_again() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let v = find(&c, &base).await;
    let g = gap(&v, "Wishlist").clone();
    let id = g["id"].as_str().unwrap().to_string();
    let ks = keys(&g);
    let three = json!({"group": "Wishlist", "stories": [
        {"title": "Save a product", "evidence": [ks[0]]},
        {"title": "Remove a product", "evidence": [ks[1]]},
        {"title": "See the wishlist", "evidence": ks},
    ]});
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split/apply"),
        Some(three),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let k: Vec<String> = kids(&v, &id)
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(k.len(), 3);

    // merge two of them: one story with the evidence of both, the given title
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{}/merge", k[0]),
        Some(json!({"with": k[1], "title": "Save and remove products"})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    let now = kids(&v, &id);
    assert_eq!(now.len(), 2);
    let merged = now.iter().find(|x| x["id"] == k[0].as_str()).unwrap();
    assert_eq!(merged["title"], "Save and remove products");
    assert_eq!(keys(merged).len(), 2);
    let parent = v["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap();
    assert_eq!(parent["split_into"].as_array().unwrap().len(), 2);

    // stories of different splits, or the same one twice, cannot be merged
    let (s, _) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{}/merge", k[0]),
        Some(json!({"with": k[0]})),
    )
    .await;
    assert_eq!(s, 400);

    // split a story of the split once more
    let inner = json!({"group": "Wishlist page", "stories": [
        {"title": "Open the wishlist", "evidence": [ks[0]]},
        {"title": "Sort the wishlist", "evidence": [ks[1]]},
    ]});
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{}/split/apply", k[2]),
        Some(inner),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(kids(&v, &k[2]).len(), 2);

    // undoing the outer split removes the inner one too
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/unsplit"),
        None,
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert!(
        v["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["split_from"].is_null()),
        "{v}"
    );
    assert_eq!(gap(&v, "Wishlist")["status"], "open");

    // merging the last two stories of a split puts the original back
    let (_, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split"),
        None,
    )
    .await;
    let (_, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{id}/split/apply"),
        Some(v),
    )
    .await;
    let k: Vec<String> = kids(&v, &id)
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(k.len(), 2);
    let (s, v) = post(
        &c,
        format!("{base}/api/projects/SHOP/stories/{}/merge", k[0]),
        Some(json!({"with": k[1], "title": "Wishlist"})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert!(kids(&v, &id).is_empty());
    // the name chosen for the merge is kept
    assert_eq!(
        v["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()["title"],
        "Wishlist"
    );
    assert_eq!(
        v["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()["status"],
        "open"
    );
}
