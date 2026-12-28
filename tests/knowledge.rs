//! Project knowledge: the brief you correct, the glossary and rules you add and the AI's questions
//! you answer are kept, used by the next analysis, and can be exported and imported.
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};

use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::Settings;
use jira_test_assistant::demo::{DemoAi, DemoJira};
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

async fn send(r: reqwest::RequestBuilder) -> (u16, Value) {
    let r = r.send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn analyse(c: &reqwest::Client, base: &str) -> Value {
    let (st, r) = send(c.post(format!("{base}/api/projects/SHOP/analyze"))).await;
    assert_eq!(st, 200, "{r}");
    r
}

fn question<'a>(k: &'a Value, about: &str) -> &'a Value {
    k["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["question"].as_str().unwrap().contains(about))
        .unwrap_or_else(|| panic!("no question about {about}: {k}"))
}

fn comments(log: &Value) -> usize {
    log.as_array()
        .unwrap()
        .iter()
        .filter(|e| e.to_string().contains("commented"))
        .count()
}

#[tokio::test]
async fn knowledge_is_kept_and_used_by_the_next_analysis() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let k = format!("{base}/api/projects/SHOP/knowledge");

    let (_, empty) = send(c.get(&k)).await;
    assert_eq!(empty["has_brief"], false);
    assert!(empty["questions"].as_array().unwrap().is_empty());

    let first = analyse(&c, &base).await;
    let stories = first["totals"]["requirements"].as_u64().unwrap();
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["has_brief"], true);
    assert_eq!(v["questions"].as_array().unwrap().len(), 3, "{v}");
    let lock = question(&v, "lock-out")["id"].as_str().unwrap().to_string();
    let guests = question(&v, "guests")["id"].as_str().unwrap().to_string();

    // nothing changed: everything re-used
    let r = analyse(&c, &base).await;
    assert_eq!(r["totals"]["reused_from_last_run"], stories);

    // an answer about one story: only that story is analysed again; with a Jira comment
    let (st, a) = send(
        c.post(format!("{k}/questions/{lock}/answer"))
            .json(&json!({"answer": "Yes, on every channel", "comment": true})),
    )
    .await;
    assert_eq!(st, 200, "{a}");
    assert_eq!(a["answer"]["commented"], json!(["SHOP-2"]));
    assert_eq!(a["knowledge"]["questions"].as_array().unwrap().len(), 2);
    let (_, log) = send(c.get(format!("{base}/api/jira-log?project=SHOP"))).await;
    assert_eq!(comments(&log), 1, "{log}");
    let r = analyse(&c, &base).await;
    assert_eq!(r["totals"]["reused_from_last_run"], stories - 1);

    // answered and dismissed questions are not asked again
    let (st, _) = send(c.post(format!("{k}/questions/{guests}/dismiss"))).await;
    assert_eq!(st, 200);
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["questions"].as_array().unwrap().len(), 1);
    assert_eq!(v["dismissed_questions"], 1);
    let (_, v) = send(c.post(format!("{k}/questions/ask"))).await;
    assert_eq!(v["questions"].as_array().unwrap().len(), 1, "{v}");
    assert!(question(&v, "discount")["stories"] == json!(["SHOP-4"]));

    // a business rule: every story is analysed again
    let (st, v) = send(
        c.put(&k)
            .json(&json!({"rules": ["Orders over 500 EUR need approval"]})),
    )
    .await;
    assert_eq!(st, 200, "{v}");
    let r = analyse(&c, &base).await;
    assert_eq!(r["totals"]["reused_from_last_run"], 0);

    // your brief wins; what the AI writes later is a proposal
    let (_, v) = send(
        c.put(&k)
            .json(&json!({"brief": {"summary": "Our shop", "modules": ["Accounts"]}})),
    )
    .await;
    assert_eq!(v["mine"], json!(["summary", "modules"]));
    let r = analyse(&c, &base).await;
    assert_eq!(r["brief"]["summary"], "Our shop");
    assert_eq!(r["brief"]["modules"], json!(["Accounts"]));
    let (_, v) = send(c.get(&k)).await;
    assert!(v["proposals"]["summary"]
        .as_str()
        .unwrap()
        .contains("Demo Web Shop"));
    let (_, v) = send(c.post(format!("{k}/proposals/summary/dismiss"))).await;
    assert!(v["proposals"].get("summary").is_none());
    assert_eq!(v["brief"]["summary"], "Our shop");
    let (_, v) = send(c.post(format!("{k}/proposals/modules/accept"))).await;
    assert_eq!(v["mine"], json!(["summary"]));
    assert!(v["brief"]["modules"].as_array().unwrap().len() > 1);

    // mistakes are refused
    let (st, _) = send(c.put(&k).json(&json!({"brief": {"colour": "x"}}))).await;
    assert_eq!(st, 400);
    let (st, _) = send(
        c.post(format!("{k}/questions/qnope/answer"))
            .json(&json!({"answer": "x"})),
    )
    .await;
    assert_eq!(st, 404);
    let (st, _) = send(
        c.post(format!("{k}/questions/{lock}/answer"))
            .json(&json!({"answer": "  "})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, _) = send(c.put(&k).json(
        &json!({"glossary": [{"term": "SKU", "meaning": "a"}, {"term": "sku", "meaning": "b"}]}),
    ))
    .await;
    assert_eq!(st, 400);

    // edit and delete an answer
    let (_, v) = send(
        c.put(format!("{k}/answers/{lock}"))
            .json(&json!({"answer": "Only on the web"})),
    )
    .await;
    assert_eq!(v["answers"][0]["answer"], "Only on the web");

    // export, then import into a fresh app
    let file: Value = c
        .get(format!("{k}/export"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(file["format"], "jira-test-assistant-knowledge");
    let other = serve(false).await;
    let k2 = format!("{other}/api/projects/SHOP/knowledge");
    let (st, _) = send(
        c.post(format!("{k2}/import"))
            .json(&json!({"data": {"x": 1}})),
    )
    .await;
    assert_eq!(st, 400);
    let (st, v) = send(c.post(format!("{k2}/import")).json(&json!({"data": file}))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["rules"][0]["text"], "Orders over 500 EUR need approval");
    assert_eq!(v["answers"].as_array().unwrap().len(), 1);
    let (_, again) = send(c.post(format!("{k2}/import")).json(&json!({"data": file}))).await;
    assert_eq!(
        again["imported"],
        json!({"added": 0, "removed": 0, "changed": 0, "conflicts": 0, "folders": 0}),
        "the same file again: nothing new"
    );

    let (_, v) = send(c.delete(format!("{k}/answers/{lock}"))).await;
    assert!(v["answers"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn glossary_terms_go_to_the_stories_that_use_them() {
    let base = serve(true).await;
    let c = jira_test_assistant::http::client();
    let k = format!("{base}/api/projects/SHOP/knowledge");
    let first = analyse(&c, &base).await;
    let stories = first["totals"]["requirements"].as_u64().unwrap();
    // "discount" is used by the discount story only
    let (st, v) = send(c.put(&k).json(&json!({"glossary": [{"term": "discount code", "meaning": "A one-off code from a newsletter"}]}))).await;
    assert_eq!(st, 200, "{v}");
    let r = analyse(&c, &base).await;
    let reused = r["totals"]["reused_from_last_run"].as_u64().unwrap();
    assert!(
        reused < stories && reused >= stories - 2,
        "{reused} of {stories}"
    );

    // dry run: the answer is kept, no comment is written
    let (_, v) = send(c.get(&k)).await;
    let id = question(&v, "lock-out")["id"].as_str().unwrap().to_string();
    let (_, a) = send(
        c.post(format!("{k}/questions/{id}/answer"))
            .json(&json!({"answer": "Yes", "comment": true})),
    )
    .await;
    assert_eq!(a["dry_run"], true);
    assert_eq!(a["answer"]["commented"], json!([]));
    let (_, log) = send(c.get(format!("{base}/api/jira-log?project=SHOP"))).await;
    assert_eq!(comments(&log), 0);
}

#[tokio::test]
async fn rejected_drafts_teach_rules() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let k = format!("{base}/api/projects/SHOP/knowledge");
    let first = analyse(&c, &base).await;
    let stories = first["totals"]["requirements"].as_u64().unwrap();
    let (_, drafts) = send(c.get(format!("{base}/api/projects/SHOP/drafts"))).await;
    let drafts = drafts.as_array().unwrap().clone();
    let id = |i: usize| drafts[i]["id"].as_i64().unwrap();
    let reject = |i: i64, body: Value| c.post(format!("{base}/api/drafts/{i}/reject")).json(&body);

    // a reason the app does not know is refused; a reason becomes the draft's note
    let (st, _) = send(reject(id(0), json!({"reason": "nonsense"}))).await;
    assert_eq!(st, 400);
    let (st, d) = send(reject(
        id(0),
        json!({"reason": "trivial", "note": "checked in another test"}),
    ))
    .await;
    assert_eq!(st, 200, "{d}");
    assert_eq!(d["status"], "rejected");
    assert_eq!(d["note"], "Not worth a test: checked in another test");

    // only that story is analysed again: it is told the test was rejected
    let r = analyse(&c, &base).await;
    assert_eq!(r["totals"]["reused_from_last_run"], stories - 1);

    // one reason is not enough to learn from
    let (st, _) = send(c.post(format!("{k}/lessons/learn"))).await;
    assert_eq!(st, 400);

    // undo forgets the reason
    let (_, d) = send(
        c.post(format!("{base}/api/drafts/{}/reopen", id(0)))
            .json(&json!({})),
    )
    .await;
    assert_eq!(d["status"], "draft");
    assert_eq!(d["note"], "");
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["rejections"]["total"], 0);

    // three with a reason: the next analysis proposes a rule
    for i in 0..3 {
        let (st, _) = send(reject(id(i), json!({"reason": "trivial"}))).await;
        assert_eq!(st, 200);
    }
    // without a reason: rejected, but nothing to learn from
    let (_, d) = send(reject(id(3), json!({}))).await;
    assert_eq!(d["status"], "rejected");
    analyse(&c, &base).await;
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["rejections"]["total"], 3);
    assert_eq!(v["rejections"]["new"], 0);
    let lessons = v["lessons"].as_array().unwrap();
    assert_eq!(lessons.len(), 1, "{v}");
    let lesson = lessons[0]["id"].as_str().unwrap().to_string();
    let rule = lessons[0]["rule"].as_str().unwrap().to_string();

    // accepted: a rule for every story, so all are analysed again
    let (_, v) = send(c.post(format!("{k}/lessons/{lesson}/accept"))).await;
    assert_eq!(v["test_rules"][0]["text"], rule.as_str());
    assert!(v["lessons"].as_array().unwrap().is_empty());
    let r = analyse(&c, &base).await;
    assert_eq!(r["totals"]["reused_from_last_run"], 0);

    // a rule the team has is not proposed again
    let (_, v) = send(c.post(format!("{k}/lessons/learn"))).await;
    assert_eq!(v["learned"], 0);
    let (st, _) = send(c.post(format!("{k}/lessons/lnope/accept"))).await;
    assert_eq!(st, 404);

    // the rules travel with an export
    let file: Value = c
        .get(format!("{k}/export"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(file["test_rules"][0]["text"], rule.as_str());
}

#[tokio::test]
async fn corrected_drafts_teach_rules_too() {
    let base = serve(false).await;
    let c = jira_test_assistant::http::client();
    let k = format!("{base}/api/projects/SHOP/knowledge");
    analyse(&c, &base).await;
    let (_, drafts) = send(c.get(format!("{base}/api/projects/SHOP/drafts"))).await;
    let drafts = drafts.as_array().unwrap().clone();
    let put = |d: &Value| {
        c.put(format!("{base}/api/drafts/{}", d["id"]))
            .json(&d["test"])
    };

    // only labels changed: nothing to learn
    let mut d0 = drafts[0].clone();
    d0["test"]["labels"] = json!(["smoke"]);
    let (st, _) = send(put(&d0)).await;
    assert_eq!(st, 200);
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["rejections"]["edits"], 0);

    // steps rewritten in three drafts; edited twice counts once, with the AI's first version
    for d in drafts.iter().take(3) {
        let mut d = d.clone();
        d["test"]["steps"] = json!([{"action": "Open the page", "expected": "The page opens"}]);
        let (st, _) = send(put(&d)).await;
        assert_eq!(st, 200);
    }
    let mut d1 = drafts[1].clone();
    d1["test"]["steps"] = json!([{"action": "Open the cart", "expected": "The cart opens"}]);
    send(put(&d1)).await;
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["rejections"]["edits"], 3);

    // edited back to the AI's version: forgotten
    send(put(&drafts[2])).await;
    let (_, v) = send(c.get(&k)).await;
    assert_eq!(v["rejections"]["edits"], 2);

    let (st, v) = send(c.post(format!("{k}/lessons/learn"))).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["learned"], 1);
    assert!(v["lessons"][0]["rule"]
        .as_str()
        .unwrap()
        .contains("one action per step"));
}

/// The demo AI, but its questions come without likely answers; asked for them, it gives them under
/// names and in forms of its own.
#[derive(Default)]
struct Sparing {
    /// What it was asked for likely answers, and whether it gives any
    asked: Mutex<Vec<String>>,
    silent: bool,
}

#[async_trait]
impl Ai for Sparing {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        if system.starts_with("A test team has open questions") {
            self.asked.lock().unwrap().push(user.to_string());
            return Ok(match self.silent {
                true => "I cannot say.".into(),
                false => json!({"questions": [
                    {"number": 1, "suggested_answers": "A) Yes B) Only on the web"},
                    {"number": 2, "suggested_answers": [{"text": "One code"}, {"text": "Several codes"}]},
                    {"number": 3, "suggested_answers": {"A": "Yes", "B": "No"}}]})
                .to_string(),
            });
        }
        let t = DemoAi.complete(system, user, schema).await?;
        if !system.starts_with(jira_test_assistant::knowledge::QUESTION_SYSTEM) {
            return Ok(t);
        }
        let mut v: Value = serde_json::from_str(&t)?;
        for q in v["questions"].as_array_mut().unwrap() {
            q.as_object_mut().unwrap().remove("options");
        }
        Ok(v.to_string())
    }
}

async fn asked_by(ai: Arc<Sparing>) -> Value {
    let s = Settings::demo();
    let store = Arc::new(Store::open(":memory:").unwrap());
    let app = Arc::new(App::new(s.clone(), store.clone(), None).unwrap());
    app.set_analyzer(Analyzer {
        s,
        jira: Arc::new(DemoJira::default()),
        ai,
        store,
        embedder: None,
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    let c = jira_test_assistant::http::client();
    analyse(&c, &base).await;
    let k = format!("{base}/api/projects/SHOP/knowledge");
    let (st, v) = send(c.post(format!("{k}/questions/ask")).json(&json!({}))).await;
    assert_eq!(st, 200, "{v}");
    v
}

#[tokio::test]
async fn questions_without_likely_answers_get_them() {
    let ai = Arc::new(Sparing::default());
    let v = asked_by(ai.clone()).await;
    assert_eq!(v["questions"].as_array().unwrap().len(), 3, "{v}");
    let options = |about: &str| question(&v, about)["options"].clone();
    assert_eq!(options("lock-out"), json!(["Yes", "Only on the web"]));
    assert_eq!(options("discount"), json!(["One code", "Several codes"]));
    assert_eq!(options("guests"), json!(["Yes", "No"]));
    // one request about all of them, with their stories; not again for the same questions
    let asked = ai.asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("=== 3\nQuestion: ") && asked[0].contains("\nStory SHOP-2: "));
}

#[tokio::test]
async fn questions_stay_when_there_are_no_likely_answers() {
    let ai = Arc::new(Sparing {
        silent: true,
        ..Default::default()
    });
    let v = asked_by(ai).await;
    let q = v["questions"].as_array().unwrap();
    assert_eq!(q.len(), 3, "{v}");
    assert!(q.iter().all(|q| q["options"] == json!([])), "{v}");
}
