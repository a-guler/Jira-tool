//! Products and projects over the demo projects: relations, the comparison of needs with
//! capabilities, manual results, test scope, requests, impact and the exports.
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::{Json, Router};
use serde_json::{json, Value};

use jira_test_assistant::ai::Ai;
use jira_test_assistant::analyzer::Analyzer;
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::demo::DemoAi;
use jira_test_assistant::server::{nightly_pass, router, App};
use jira_test_assistant::store::Store;

struct Client(reqwest::Client, String, Arc<App>, Arc<Store>);

impl Client {
    async fn start() -> Client {
        let demo = [
            ("SHOP", "Demo Web Shop"),
            ("PAY", "Demo Payment Service"),
            ("KIOSK", "Demo Store Kiosk"),
        ];
        Client::with(Settings::demo(), &demo).await
    }
    /// The app with these settings, following these projects.
    async fn with(settings: Settings, follow: &[(&str, &str)]) -> Client {
        let store = Arc::new(Store::open(":memory:").unwrap());
        let app = Arc::new(App::new(settings, store.clone(), None).unwrap());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let served = router(app.clone());
        tokio::spawn(async move { axum::serve(l, served).await.unwrap() });
        let c = Client(jira_test_assistant::http::client(), base, app, store);
        for (key, name) in follow {
            let pin = json!({"pin": {"key": key, "name": name, "pinned": true}});
            c.send("PUT", "/api/prefs", pin).await;
        }
        c
    }
    async fn get(&self, path: &str) -> Value {
        let r = self.0.get(format!("{}{path}", self.1)).send().await;
        r.unwrap().json().await.unwrap()
    }
    /// The status and the answer.
    async fn try_send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let m = method.parse().unwrap();
        let r = self.0.request(m, format!("{}{path}", self.1)).json(&body);
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.try_send(method, path, body).await;
        assert!(status < 300, "{method} {path}: {status} {v}");
        v
    }
    async fn run(&self, body: Value) -> Value {
        self.job("/api/portfolio/run", body).await
    }
    /// Start a job of the Portfolio and wait for its end.
    async fn job(&self, path: &str, body: Value) -> Value {
        self.send("POST", path, body).await;
        for _ in 0..400 {
            let p = self.get("/api/portfolio/progress").await;
            if p["state"] != "running" {
                assert_eq!(p["state"], "done", "{p}");
                return p;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the job did not finish");
    }
    /// KIOSK uses SHOP 2.3 and PAY 2.0, compared.
    async fn compared() -> Client {
        let c = Client::start().await;
        c.run(json!({})).await;
        c.send("PUT", "/api/portfolio", map()).await;
        c.run(json!({"compare": true})).await;
        c
    }
}

fn map() -> Value {
    json!({
        "items": [
            {"id": "SHOP", "name": "Demo Web Shop", "kind": "product", "project": "SHOP"},
            {"id": "PAY", "name": "Demo Payment Service", "kind": "product", "project": "PAY"},
            {"id": "KIOSK", "name": "Demo Store Kiosk", "kind": "project", "project": "KIOSK"},
        ],
        "relations": [
            {"from": "KIOSK", "to": "SHOP", "kind": "uses", "version": "2.3"},
            {"from": "KIOSK", "to": "PAY", "kind": "uses", "version": "2.0"},
        ],
    })
}

fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("no list: {v}"))
}
fn with<'a>(v: &'a Value, field: &str, is: &str) -> &'a Value {
    let hit = list(v).iter().find(|x| x[field] == is);
    hit.unwrap_or_else(|| panic!("no {is} in {v}"))
}

#[tokio::test]
async fn relations_are_suggested_and_kept() {
    let c = Client::start().await;
    let v = c.get("/api/portfolio").await;
    assert_eq!(list(&v["unread"]).len(), 3);
    assert_eq!(
        v["per_request"], 13,
        "to say how many AI requests a comparison takes: 60 per short question, 30 per comparison"
    );
    // nothing to compare without a relation
    let (status, _) = c
        .try_send("POST", "/api/portfolio/run", json!({"compare": true}))
        .await;
    assert_eq!(status, 400);
    c.run(json!({})).await;
    let v = c.get("/api/portfolio").await;
    assert_eq!(list(&v["unread"]).len(), 0);
    let s = list(&v["suggestions"]["relations"]);
    let pairs: Vec<(&str, &str)> = s
        .iter()
        .map(|r| (r["from"].as_str().unwrap(), r["to"].as_str().unwrap()))
        .collect();
    // the kiosk is built on the others, not the other way round
    assert!(pairs.contains(&("KIOSK", "SHOP")), "{pairs:?}");
    assert!(pairs.contains(&("KIOSK", "PAY")), "{pairs:?}");

    // one is declined: it is not suggested again, also after the map was saved
    let pair = json!({"from": "KIOSK", "to": "PAY"});
    let v = c.send("POST", "/api/portfolio/dismiss", pair).await;
    assert_eq!(list(&v["suggestions"]["relations"]).len(), 1);
    let mut m = map();
    m["relations"] = json!([]);
    m["dismissed"] = v["dismissed"].clone();
    let v = c.send("PUT", "/api/portfolio", m).await;
    assert_eq!(list(&v["suggestions"]["relations"]).len(), 1);

    // an item cannot use itself
    let mut m = map();
    m["relations"] = json!([{"from": "SHOP", "to": "SHOP", "kind": "uses"}]);
    let (status, _) = c.try_send("PUT", "/api/portfolio", m).await;
    assert_eq!(status, 400);

    // a part of a Jira project by its components
    let mut m = map();
    m["items"][0] = json!({"id": "new-1", "name": "Accounts", "kind": "product",
        "project": "SHOP", "components": ["Accounts"]});
    m["relations"] = json!([{"from": "KIOSK", "to": "new-1", "kind": "uses"}]);
    let v = c.send("PUT", "/api/portfolio", m).await;
    let part = with(&v["items"], "name", "Accounts");
    assert_ne!(part["id"], "new-1");
    assert_eq!(v["relations"][0]["to"], part["id"]);
}

#[tokio::test]
async fn needs_deltas_and_scope() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio").await;
    let kiosk = with(&v["items"], "id", "KIOSK");
    assert_eq!(kiosk["counts"]["open"], 0, "{kiosk}");
    assert!(list(&v["items"]).iter().all(|i| i["to_compare"] == 0));
    // the same again: nothing is sent to the AI
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(p["note"], "No changes since the last comparison.");

    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let of = |k: &str| with(&v["needs"], "key", k)["status"].clone();
    assert_eq!(of("KIOSK-1"), "covered");
    assert_eq!(of("KIOSK-2"), "partial");
    assert_eq!(of("KIOSK-6"), "missing");
    assert_eq!(of("KIOSK-8"), "own");
    // covered by a capability that is not finished, and by one that came after the version in use
    let open = with(&v["needs"], "key", "KIOSK-3");
    assert_eq!(open["status"], "unfinished");
    assert_eq!(open["by"][0]["from_version"], "2.4");
    let later = with(&v["needs"], "key", "KIOSK-5");
    assert_eq!(later["status"], "later");
    assert_eq!(later["by"][0]["from_version"], "2.1");
    let shop = with(&v["products"], "id", "SHOP");
    // with three others that it does a part of
    assert_eq!(shop["upgrade"]["needs"], 4, "{shop}");
    // two products that each do a part cover it together, one of them is not finished; that
    // needs a test of the project
    let both = with(&v["needs"], "key", "KIOSK-10");
    assert_eq!(both["status"], "unfinished", "{both}");
    assert_eq!(list(&both["together"]).len(), 2);
    assert!(list(&both["by"]).iter().all(|b| b["status"] == "partial"));
    assert_eq!(both["verified"], "no_test");
    // how far each delta is, and what it is about
    let delta = |k: &str| {
        let n = with(&v["needs"], "key", k);
        [&n["kind"], &n["state"]].map(|x| x.as_str().unwrap().to_string())
    };
    assert_eq!(delta("KIOSK-2"), ["interface", "tested"]);
    assert_eq!(delta("KIOSK-7"), ["interface", "implemented"]);
    assert_eq!(delta("KIOSK-4"), ["limit", "open"]);
    assert_eq!(delta("KIOSK-1"), ["", ""]);
    let all = c.get("/api/portfolio").await;
    let n = &with(&all["items"], "id", "KIOSK")["deltas"];
    assert_eq!((&n["tested"], &n["implemented"]), (&json!(1), &json!(1)));
    // what is project-specific is not counted
    let n = &v["counts"];
    assert_eq!(n["asked"].as_i64(), Some(n["total"].as_i64().unwrap() - 1));

    // the scope: product tests for what is covered, the rest by delta
    let s = &v["scope"];
    assert!(list(&s["tests"]).iter().any(|t| t["key"] == "SHOP-104"));
    // tests of what comes with a later version are not among those to run now
    assert!(!list(&s["tests"]).iter().any(|t| t["key"] == "PAY-103"));
    assert_eq!(
        with(&s["coming"], "key", "PAY-103")["from_version"],
        "2.1",
        "{}",
        s["coming"]
    );
    with(&s["delta"], "key", "KIOSK-4");
    let both = with(&s["delta"], "key", "KIOSK-10");
    assert_eq!(list(&both["together"]).len(), 2);
    let full = with(&s["full"], "key", "KIOSK-6");
    assert_eq!(list(&full["delta"]).len(), 1);

    // with one product only
    let v = c.get("/api/portfolio/items/KIOSK/needs?with=PAY").await;
    assert_eq!(with(&v["needs"], "key", "KIOSK-4")["status"], "partial");
    let has = |k: &str| list(&v["needs"]).iter().any(|n| n["key"] == k);
    assert!(!has("KIOSK-1"), "the shop provides it");

    let (status, _) = c
        .try_send("GET", "/api/portfolio/items/NOPE/needs", json!({}))
        .await;
    assert_eq!(status, 404);
}

/// A model that says no more than it has to: what the schema does not require is left out.
struct Terse {
    /// Not even what is required, only the number and the verdict
    always: bool,
}

#[async_trait]
impl Ai for Terse {
    async fn complete(&self, system: &str, user: &str, schema: Option<&Value>) -> Result<String> {
        let said = DemoAi.complete(system, user, schema).await?;
        let mut v: Value = serde_json::from_str(&said)?;
        let schema = schema.cloned().unwrap_or_default();
        let required = &schema["properties"]["items"]["items"]["required"];
        for x in v["items"].as_array_mut().into_iter().flatten() {
            let all = x.as_object_mut().unwrap();
            all.retain(|k, _| match self.always {
                true => k == "n" || k == "verdict",
                false => list(required).iter().any(|r| r == k),
            });
        }
        Ok(v.to_string())
    }
}

#[tokio::test]
async fn a_model_that_leaves_fields_out() {
    let status = |v: &Value| -> Vec<(String, String)> {
        let of = |n: &Value, f: &str| n[f].as_str().unwrap().to_string();
        let all = list(&v["needs"]).iter();
        all.map(|n| (of(n, "key"), of(n, "status"))).collect()
    };
    let c = Client::compared().await;
    let normal = status(&c.get("/api/portfolio/items/KIOSK/needs").await);
    for always in [false, true] {
        let c = Client::start().await;
        let a = c.2.get();
        c.2.set_analyzer(Analyzer {
            s: a.s.clone(),
            jira: a.jira.clone(),
            ai: Arc::new(Terse { always }),
            store: a.store.clone(),
            embedder: a.embedder.clone(),
        });
        c.run(json!({})).await;
        c.send("PUT", "/api/portfolio", map()).await;
        c.run(json!({"compare": true})).await;
        let got = status(&c.get("/api/portfolio/items/KIOSK/needs").await);
        if !always {
            assert_eq!(got, normal, "all of it is asked for");
            continue;
        }
        // "missing" without a word about why is no result
        let count = |s: &str| got.iter().filter(|x| x.1 == s).count();
        assert!(count("check") > count("missing"), "{got:?}");
        let was = |k: &str| &normal.iter().find(|x| x.0 == k).unwrap().1;
        for (k, s) in got.iter().filter(|x| x.1 == "missing") {
            assert_eq!(was(k), s, "{k}");
        }
    }
}

/// What the AI is shown for one requirement and what it answers can be followed, and nothing is
/// changed by looking.
#[tokio::test]
async fn one_requirement_step_by_step() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let steps = |k: &str| {
        let need = with(&v["needs"], "key", k)["id"].clone();
        c.send(
            "POST",
            "/api/portfolio/items/KIOSK/steps",
            json!({ "need": need }),
        )
    };
    for (key, status) in [("KIOSK-2", "partial"), ("KIOSK-6", "missing")] {
        let s = steps(key).await;
        assert_eq!((&s["key"], &s["status"]), (&json!(key), &json!(status)));
        assert!(s["capabilities"].as_u64().unwrap() > 3, "{s}");
        assert!(!list(&s["shown"]).is_empty(), "{s}");
        // the same texts as in the comparison
        assert!(s["characters"].as_u64().unwrap() > 20, "{s}");
        assert!(list(&s["shown"]).iter().all(|x| x["characters"] != 0));
        let one = with(&v["needs"], "key", key)["id"].as_str().unwrap();
        let path = format!("/api/portfolio/items/KIOSK/requirement?need={one}");
        let page = c.get(&path).await;
        for p in list(&page["products"]) {
            for seen in list(&p["seen"]) {
                with(&s["shown"], "key", seen["key"].as_str().unwrap());
            }
        }
        let first = &s["steps"][0];
        assert_eq!(first["read"], "ok", "{first}");
        assert!(!first["sent"].as_str().unwrap().is_empty() && !first["answer"].is_null());
        let matched = list(&s["shown"]).iter().filter(|x| x["matched"] == true);
        assert_eq!(matched.count() > 0, status == "partial", "{s}");
    }
    let after = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(after["needs"], v["needs"]);
    for (item, need, code) in [("NOPE", "x", 404), ("KIOSK", "nope", 400)] {
        let path = format!("/api/portfolio/items/{item}/steps");
        let (status, _) = c.try_send("POST", &path, json!({ "need": need })).await;
        assert_eq!(status, code, "{item} {need}");
    }
}

#[tokio::test]
async fn manual_results_are_kept() {
    let c = Client::compared().await;
    let need = |v: &Value, k: &str| with(&v["needs"], "key", k).clone();
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let id = need(&v, "KIOSK-6")["id"].clone();
    let shop = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let cap = with(&shop["capabilities"], "key", "SHOP-6")["id"].clone();

    // covered needs a capability
    let mut d = json!({"from": "KIOSK", "to": "SHOP", "needs": [id], "status": "covered",
        "caps": [], "delta": ""});
    let (status, _) = c.try_send("PUT", "/api/portfolio/match", d.clone()).await;
    assert_eq!(status, 400);
    d["caps"] = json!([cap]);
    c.send("PUT", "/api/portfolio/match", d.clone()).await;
    // also when everything is compared again
    c.run(json!({"compare": true, "again": true})).await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let n = need(&v, "KIOSK-6");
    assert_eq!(n["status"], "covered", "{n}");
    assert_eq!(n["by"][0]["how"], "manual");
    // of products together: also that they leave something open
    let both = json!({"from": "KIOSK", "to": "*", "needs": [need(&v, "KIOSK-10")["id"]],
        "status": "partial", "delta": "The receipt names both.", "kind": "data"});
    c.send("PUT", "/api/portfolio/match", both.clone()).await;
    c.run(json!({"compare": true, "again": true})).await;
    let w = c.get("/api/portfolio/items/KIOSK/needs").await;
    let n = need(&w, "KIOSK-10");
    assert_eq!(
        (&n["status"], &n["kind"]),
        (&json!("partial"), &json!("data"))
    );
    assert_eq!(
        (&n["joint"], &n["delta"]),
        (&json!("manual"), &both["delta"])
    );
    let mut auto = both.clone();
    auto["status"] = json!("auto");
    c.send("PUT", "/api/portfolio/match", auto).await;
    // only of what several products cover in parts
    let mut one = both;
    one["needs"] = json!([need(&w, "KIOSK-4")["id"]]);
    let (status, _) = c.try_send("PUT", "/api/portfolio/match", one).await;
    assert_eq!(status, 400);
    // removed: the next comparison decides
    d["status"] = json!("auto");
    c.send("PUT", "/api/portfolio/match", d).await;
    c.run(json!({"compare": true})).await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(need(&v, "KIOSK-6")["status"], "missing");
    assert_eq!(need(&v, "KIOSK-10")["joint"], "ai");
}

#[tokio::test]
async fn capabilities_requests_and_executions() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let search = with(&v["capabilities"], "key", "SHOP-6");
    assert_eq!(search["by"]["KIOSK"]["status"], "covered");
    assert_eq!(with(&v["capabilities"], "key", "SHOP-1")["used"], 0);

    // what the product lacks becomes a missing story of the product
    let ask = &list(&v["asks"])[0]["needs"][0];
    let body = json!({"needs": [{"item": ask["item"], "need": ask["id"]}]});
    c.send("POST", "/api/portfolio/items/SHOP/request", body)
        .await;
    let gaps = c.get("/api/projects/SHOP/stories").await;
    assert!(
        gaps.to_string().contains("Requirements of projects"),
        "{gaps}"
    );

    // a test execution in the project with tests of the product
    let url = "/api/portfolio/items/KIOSK/execution";
    let (status, _) = c.try_send("POST", url, json!({"tests": ["NOPE-1"]})).await;
    assert_eq!(status, 400);
    let body = json!({"summary": "Product tests", "tests": ["SHOP-104", "PAY-101"]});
    let v = c.send("POST", url, body).await;
    let key = v["key"].as_str().unwrap_or_default();
    assert!(key.starts_with("KIOSK-"), "{v}");

    let r =
        c.0.get(format!("{}/api/portfolio/items/KIOSK/portfolio.xlsx", c.1));
    let bytes = r.send().await.unwrap().bytes().await.unwrap();
    assert!(bytes.starts_with(b"PK"));
}

#[tokio::test]
async fn impact_of_product_issues() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/impact").await;
    let refund = with(&v["rows"], "key", "PAY-2");
    with(&refund["issues"], "key", "PAY-5");
    let kiosk = with(&refund["affected"], "id", "KIOSK");
    with(&kiosk["needs"], "key", "KIOSK-5");
    // of one issue: the story, the bug and the test lead to the same capability
    for of in ["PAY-2", "PAY-5", "PAY-103"] {
        let v = c.get(&format!("/api/portfolio/impact?of={of}")).await;
        assert_eq!(list(&v["rows"]).len(), 1, "{of}: {v}");
        assert_eq!(v["rows"][0]["key"], "PAY-2");
    }
    let v = c.get("/api/portfolio/impact?of=PAY-999").await;
    assert_eq!(list(&v["rows"]).len(), 0);

    // the status report has them first
    let r = c.0.get(format!("{}/api/lead/report?format=md", c.1));
    let md = r.send().await.unwrap().text().await.unwrap();
    assert!(md.contains("Demo Store Kiosk"), "{md}");
    assert!(md.contains("Products and projects"), "{md}");
    assert!(md.contains("| Product | Affected capabilities |"), "{md}");
}

#[tokio::test]
async fn overview_shows_figures_instead_of_issues() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio").await;
    let impact = c.get("/api/portfolio/impact").await;
    // the problems of the products, added up as on the impact page
    assert_eq!(v["reach"], impact["products"]);
    assert_eq!(v["impact"], list(&impact["rows"]).len());
    let pay = with(&v["reach"], "item", "PAY");
    assert!(pay["projects"]["KIOSK"].as_u64() >= Some(1), "{pay}");
    assert!(pay["bugs"].as_u64() >= Some(1), "{pay}");
    let rows = list(&impact["rows"]).iter();
    let of_pay = rows.filter(|r| r["item"] == "PAY").count();
    assert_eq!(pay["capabilities"], of_pay);

    // every capability or requirement has one test result
    let sum = |t: &Value| -> u64 {
        let all = t.as_object().unwrap().values();
        all.map(|n| n.as_u64().unwrap()).sum()
    };
    let shop = with(&v["items"], "id", "SHOP");
    let kiosk = with(&v["items"], "id", "KIOSK");
    let caps = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let needs = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(
        sum(&shop["tested"]),
        list(&caps["capabilities"]).len() as u64
    );
    assert_eq!(sum(&kiosk["tested"]), list(&needs["needs"]).len() as u64);

    // the groups of a product, as on its own page
    let groups = c.get("/api/portfolio/groups?of=SHOP").await;
    let groups = with(&groups["products"], "id", "SHOP");
    let short = list(&shop["groups"]);
    assert_eq!(short.len(), list(&groups["groups"]).len());
    for g in short {
        let full = with(&groups["groups"], "name", g["name"].as_str().unwrap());
        for f in ["total", "used", "tested", "failed", "open", "troubled"] {
            assert_eq!(g[f], full[f], "{f} of {g}");
        }
        assert!(g["troubled"].as_u64() <= g["total"].as_u64());
    }
}

/// The kiosk and its desktop version, both for a customer.
fn variants() -> Value {
    let mut m = map();
    m["items"][2]["family"] = json!("Store Kiosk");
    m["items"][2]["customer"] = json!(" Example Stores ");
    // a product has no customer
    m["items"][0]["customer"] = json!("Example Stores");
    let desktop = json!({"id": "KDESK", "name": "Demo Store Kiosk Desktop", "kind": "project",
        "project": "KDESK", "family": "store kiosk"});
    m["items"].as_array_mut().unwrap().push(desktop);
    m
}

#[tokio::test]
async fn variants_of_a_family_side_by_side() {
    let c = Client::start().await;
    let pin = json!({"pin": {"key": "KDESK", "name": "Demo Store Kiosk Desktop", "pinned": true}});
    c.send("PUT", "/api/prefs", pin).await;
    c.run(json!({})).await;
    // the names differ only in the variant
    let v = c.get("/api/portfolio").await;
    let s = &v["suggestions"]["families"][0];
    assert_eq!(s["name"], "Demo Store Kiosk");
    assert_eq!(s["items"], json!(["KIOSK", "KDESK"]));

    let v = c.send("PUT", "/api/portfolio", variants()).await;
    assert_eq!(
        with(&v["items"], "id", "KIOSK")["customer"],
        "Example Stores"
    );
    assert_eq!(with(&v["items"], "id", "SHOP")["customer"], "");
    assert_eq!(list(&v["suggestions"]["families"]).len(), 0);
    let f = &v["families"][0];
    assert_eq!(f["items"], json!(["KDESK", "KIOSK"]));
    assert_eq!(f["to_compare"], 10);

    // only the family: the needs of the products are left for later
    let p = c
        .run(json!({"compare": true, "family": "Store Kiosk"}))
        .await;
    assert_eq!(p["note"], "10 stories of variants compared.");
    let v = c.get("/api/portfolio").await;
    assert_eq!(v["families"][0]["to_compare"], 0);
    assert!(list(&v["relations"]).iter().all(|r| r["to_compare"] != 0));

    let v = c.get("/api/portfolio/family?name=store%20kiosk").await;
    let row = |key: &str| {
        let has = |r: &&Value| {
            let cells = list(&r["cells"]).iter().filter(|c| !c.is_null());
            cells
                .flat_map(|c| list(&c["items"]))
                .any(|i| i["key"] == key)
        };
        list(&v["rows"]).iter().find(has).cloned().unwrap()
    };
    assert_eq!(row("KIOSK-1")["state"], "common");
    assert_eq!(row("KIOSK-8")["state"], "own");
    assert_eq!(row("KIOSK-4")["state"], "only");
    // both sell offline, tested only on the desktop, where it fails and has a bug
    let offline = row("KIOSK-6");
    assert_eq!(offline["state"], "differs");
    assert_eq!(offline["cells"][0]["items"][0]["key"], "KDESK-4");
    assert_eq!(offline["cells"][1]["take"], json!(["KDESK-102"]));
    assert_eq!(offline["concerns_others"], true);
    let found: Vec<&str> = list(&offline["issues"])
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert!(found.contains(&"KDESK-7") && found.contains(&"KDESK-102"));

    // the bug of one variant names the other one
    let v = c.get("/api/portfolio/impact?of=KDESK-7").await;
    assert_eq!(v["rows"][0]["variants"][0]["id"], "KIOSK");
    assert_eq!(v["rows"][0]["own_tests"], json!(["KDESK-102"]));

    // a test of the other variant is run in this one
    let run = json!({"summary": "Offline sales", "tests": ["KDESK-102"]});
    let r = c
        .send("POST", "/api/portfolio/items/KIOSK/execution", run)
        .await;
    assert!(r["key"].as_str().unwrap().starts_with("KIOSK-"), "{r}");

    // a result set manually is kept by a comparison of everything
    let own = json!({"from": "KIOSK", "to": "KDESK", "variant": true, "needs": ["KIOSK-1"],
        "status": "partial", "caps": ["KDESK-1"], "delta": "Shows pictures"});
    c.send("PUT", "/api/portfolio/match", own).await;
    let again = json!({"compare": true, "family": "Store Kiosk", "again": true});
    c.run(again).await;
    let v = c.get("/api/portfolio/family?name=Store%20Kiosk").await;
    let first = &v["rows"][0];
    assert_eq!(first["state"], "differs");
    assert_eq!(first["cells"][1]["items"][0]["delta"], "Shows pictures");
    // a relation of use is another thing
    let (status, _) = c
        .try_send(
            "PUT",
            "/api/portfolio/match",
            json!({"from": "KIOSK", "to": "KDESK", "needs": ["KIOSK-1"], "status": "missing"}),
        )
        .await;
    assert_eq!(status, 400);

    // everything: needs and variants
    let p = c.run(json!({"compare": true})).await;
    let note = p["note"].as_str().unwrap();
    assert!(note.contains("requirements compared."), "{note}");
    assert!(!note.contains("variants compared"), "{note}");

    // Excel and the status report
    let url = format!("{}/api/portfolio/family.xlsx?name={}", c.1, "Store%20Kiosk");
    let r = c.0.get(url).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.bytes().await.unwrap().starts_with(b"PK"));
    let r = c.0.get(format!("{}/api/portfolio/family?name=none", c.1));
    assert_eq!(r.send().await.unwrap().status(), 404);
}

/// A Jira with one story in every project but GONE, which it does not know.
/// SHOP, PAY, KIOSK, KDESK and PORTAL, compared.
async fn several() -> Client {
    let c = Client::start().await;
    for (key, name) in [
        ("KDESK", "Demo Store Kiosk Desktop"),
        ("PORTAL", "Demo Customer Portal"),
    ] {
        let pin = json!({"pin": {"key": key, "name": name, "pinned": true}});
        c.send("PUT", "/api/prefs", pin).await;
    }
    c.run(json!({})).await;
    let mut m = map();
    let desktop = json!({"id": "KDESK", "name": "Demo Store Kiosk Desktop", "kind": "project", "project": "KDESK"});
    let portal = json!({"id": "PORTAL", "name": "Demo Customer Portal", "kind": "project", "project": "PORTAL"});
    m["items"].as_array_mut().unwrap().extend([desktop, portal]);
    let uses = |from: &str| json!({"from": from, "to": "SHOP", "kind": "uses", "version": ""});
    m["relations"]
        .as_array_mut()
        .unwrap()
        .extend([uses("KDESK"), uses("PORTAL")]);
    c.send("PUT", "/api/portfolio", m).await;
    c.run(json!({"compare": true})).await;
    c
}

#[tokio::test]
async fn requests_of_several_projects() {
    let c = several().await;
    let v = c.get("/api/portfolio/requests").await;
    assert_eq!(v["checked"], true);
    let x = &list(&v["conflicts"])[0];
    assert_eq!(
        (&x["product"], &x["verdict"]),
        (&json!("SHOP"), &json!("conflict")),
        "{v}"
    );
    assert_eq!(x["cap"]["key"], "SHOP-3");
    assert_eq!(x["kind"], "interface");
    assert_eq!(with(&x["needs"], "key", "KDESK-2")["named"], true);
    // on the page of the product too, and counted in the overview
    let caps = c.get("/api/portfolio/items/SHOP/capabilities").await;
    assert_eq!(caps["conflicts"][0]["id"], x["id"]);
    let o = c.get("/api/portfolio").await;
    assert_eq!(list(&o["conflicts"]).len(), list(&v["conflicts"]).len());
    let md =
        c.0.get(format!("{}/api/lead/report?format=md&brief=1", c.1));
    let md = md.send().await.unwrap().text().await.unwrap();
    assert!(md.contains("Conflicting requests to products:"), "{md}");

    // the user knows better: gone, also after the next comparison, until the user takes it back
    let url = format!(
        "/api/portfolio/items/SHOP/conflicts/{}",
        x["id"].as_str().unwrap()
    );
    c.send("POST", &url, json!({})).await;
    let left = c.get("/api/portfolio/requests").await;
    assert_eq!(
        list(&left["conflicts"]).len(),
        list(&v["conflicts"]).len() - 1
    );
    for again in [false, true] {
        c.run(json!({"compare": true, "again": again})).await;
        let still = c.get("/api/portfolio/requests").await;
        assert_eq!(still["conflicts"], left["conflicts"]);
        assert_eq!(still["settled"][0]["id"], x["id"]);
    }
    c.send("DELETE", &url, json!({})).await;
    assert_eq!(
        c.get("/api/portfolio/requests").await["conflicts"],
        v["conflicts"]
    );
    let (status, _) = c
        .try_send(
            "POST",
            "/api/portfolio/items/SHOP/conflicts/none",
            json!({}),
        )
        .await;
    assert_eq!(status, 400);

    let r = c.0.get(format!("{}/api/portfolio/requests.xlsx", c.1));
    let bytes = r.send().await.unwrap().bytes().await.unwrap();
    assert!(bytes.starts_with(b"PK"));
}

#[tokio::test]
async fn similar_projects_and_their_tests() {
    let c = several().await;
    let v = c.get("/api/portfolio/items/KDESK/alike").await;
    let k = with(&v["items"], "id", "KIOSK");
    assert!(k["same"].as_u64() >= Some(2), "{v}");
    let v = c.get("/api/portfolio/items/KDESK/alike?with=KIOSK").await;
    let r = list(&v["rows"])
        .iter()
        .find(|r| r["mine"]["key"] == "KDESK-2");
    let r = r.unwrap_or_else(|| panic!("{v}"));
    assert_eq!(r["theirs"]["key"], "KIOSK-2");
    let test = &list(&r["theirs"]["tests"])[0]["key"];
    // its tests in an execution of this project
    let body = json!({"tests": [test], "of": "KIOSK"});
    let made = c
        .send("POST", "/api/portfolio/items/KDESK/execution", body)
        .await;
    assert!(
        made["key"].as_str().unwrap().starts_with("KDESK-"),
        "{made}"
    );
    let (status, _) = c
        .try_send(
            "GET",
            "/api/portfolio/items/KDESK/alike?with=NOPE",
            json!({}),
        )
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn test_effort_by_minutes_per_test() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let e = &v["effort"];
    let sum: u64 = list(&e["rows"])
        .iter()
        .map(|r| r["total"].as_u64().unwrap())
        .sum();
    assert!(sum > 0);
    assert_eq!(e["minutes"], sum);
    let o = c.get("/api/portfolio").await;
    assert_eq!(with(&o["items"], "id", "KIOSK")["minutes_left"], sum);
    assert!(with(&o["items"], "id", "SHOP")["minutes_left"].is_null());
    // other minutes
    let rates = json!({"run": 0, "delta": 0, "full": 30});
    c.send("PUT", "/api/portfolio/effort", rates).await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let left = |what| with(&v["effort"]["rows"], "what", what)["left"].as_u64();
    let to_write = left("full").unwrap() + left("untested").unwrap();
    assert_eq!(v["effort"]["minutes"], to_write * 30);
    let bad = json!({"run": 99999});
    assert_eq!(c.try_send("PUT", "/api/portfolio/effort", bad).await.0, 400);
}

async fn small_jira(req: axum::extract::Request) -> (StatusCode, Json<Value>) {
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let body = axum::body::to_bytes(req.into_body(), 1 << 20)
        .await
        .unwrap();
    let asked = query + &String::from_utf8_lossy(&body);
    if !path.ends_with("/search") {
        let none = if path.ends_with("/field") {
            json!([])
        } else {
            json!({})
        };
        return (StatusCode::OK, Json(none));
    }
    if asked.contains("GONE") {
        let why = "The value 'GONE' does not exist for the field 'project'.";
        let answer = json!({"errorMessages": [why], "errors": {}});
        return (StatusCode::BAD_REQUEST, Json(answer));
    }
    if !asked.contains("Story") {
        let none = json!({"startAt": 0, "maxResults": 100, "total": 0, "issues": []});
        return (StatusCode::OK, Json(none));
    }
    let of = ["AAA", "BBB", "CCC", "DDD"];
    let key = of.iter().find(|k| asked.contains(*k)).unwrap();
    let fields = json!({"summary": "Print the receipt", "issuetype": {"name": "Story"},
        "status": {"name": "Open", "statusCategory": {"key": "new"}}, "project": {"key": key}});
    let story = json!({"id": "1", "key": format!("{key}-1"), "fields": fields});
    let answer = json!({"startAt": 0, "maxResults": 100, "total": 1, "issues": [story]});
    (StatusCode::OK, Json(answer))
}

/// Projects are read side by side: one that cannot be read does not keep the others from it.
#[tokio::test]
async fn one_unreadable_project_does_not_stop_the_reading() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.jira_base_url = format!("http://{}", l.local_addr().unwrap());
    s.jira_deployment = JiraDeployment::Server;
    s.jira_api_token = "t".into();
    let jira = Router::new().fallback(small_jira);
    tokio::spawn(async move { axum::serve(l, jira).await.unwrap() });
    let keys = ["AAA", "BBB", "GONE", "CCC", "DDD"];
    let c = Client::with(s, &keys.map(|k| (k, k))).await;

    let p = c.run(json!({})).await;
    assert_eq!((&p["done"], &p["total"]), (&json!(5), &json!(5)), "{p}");
    let note = p["note"].as_str().unwrap();
    assert!(note.starts_with("GONE could not be read: "), "{note}");
    assert_eq!(note.lines().count(), 1, "{note}");
    let v = c.get("/api/portfolio").await;
    assert_eq!(v["unread"], json!(["GONE"]));
    for i in list(&v["items"]).iter().filter(|i| i["id"] != "GONE") {
        assert_eq!(i["stories"], 1, "{i}");
    }
}

#[tokio::test]
async fn groups_show_which_project_uses_which_part() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/groups").await;
    let users: Vec<&str> = list(&v["users"])
        .iter()
        .map(|u| u["id"].as_str().unwrap())
        .collect();
    assert_eq!(users, ["KIOSK"]);
    // the components of Jira
    let shop = with(&v["products"], "id", "SHOP");
    assert_eq!(shop["own"], false);
    let accounts = with(&shop["groups"], "name", "Accounts");
    assert_eq!(accounts["total"], 2);
    // what the project needs of it comes with the next version
    let kiosk = &accounts["by"]["KIOSK"];
    assert_eq!((&kiosk["used"], &kiosk["coming"]), (&json!(0), &json!(1)));
    // every capability is in one group, and counted as often as in the capabilities
    let caps = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let caps = list(&caps["capabilities"]).clone();
    let sum = |p: &Value, f: &str| -> u64 {
        let all = list(&p["groups"]).iter();
        all.map(|m| m[f].as_u64().unwrap()).sum()
    };
    assert_eq!(sum(shop, "total"), caps.len() as u64);
    let used = caps.iter().filter(|c| c["used"] != 0).count();
    assert_eq!(sum(shop, "used"), used as u64);

    // recognized by the AI, for one product only
    c.run(json!({"items": ["SHOP"], "groups": true})).await;
    let v = c.get("/api/portfolio/groups").await;
    assert_eq!(with(&v["products"], "id", "PAY")["own"], false);
    let shop = with(&v["products"], "id", "SHOP");
    assert_eq!((&shop["own"], &shop["new"]), (&json!(true), &json!(0)));
    assert_eq!(sum(shop, "total"), caps.len() as u64);
    assert_eq!(sum(shop, "used"), used as u64);
    let security = with(&shop["groups"], "name", "Security and accounts");
    assert_eq!(security["total"], 2);
    assert_ne!(security["what"], "");
    // the other pages use them as well
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let card = with(&v["products"], "id", "SHOP");
    let chip = with(&card["groups"], "name", "Catalogue and cart");
    assert_eq!((&chip["used"], &chip["total"]), (&json!(1), &json!(2)));
    let x = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let login = with(&x["capabilities"], "key", "SHOP-2");
    assert_eq!(login["area"], "Security and accounts");
    for of in ["", "SHOP"] {
        let url = format!("{}/api/portfolio/groups.xlsx?of={of}", c.1);
        let r = c.0.get(url).send().await.unwrap();
        assert!(r.bytes().await.unwrap().starts_with(b"PK"));
    }
}

/// The demo AI, which writes the group of a capability in a way of its own.
struct Naming(std::sync::Mutex<fn(Value) -> Value>);

#[async_trait::async_trait]
impl jira_test_assistant::ai::Ai for Naming {
    async fn complete(
        &self,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> anyhow::Result<String> {
        let said = jira_test_assistant::demo::DemoAi
            .complete(system, user, schema)
            .await?;
        if !system.starts_with("You sort the capabilities") {
            return Ok(said);
        }
        let way = *self.0.lock().unwrap();
        Ok(way(serde_json::from_str(&said)?).to_string())
    }
}

#[tokio::test]
async fn groups_are_made_however_the_model_names_them() {
    let c = Client::start().await;
    c.run(json!({})).await;
    c.send("PUT", "/api/portfolio", map()).await;
    let ai = Arc::new(Naming(std::sync::Mutex::new(|v| v)));
    // another model each time, so that no saved answer is used
    let set = |model: &str, way: fn(Value) -> Value| {
        *ai.0.lock().unwrap() = way;
        let a = c.2.get();
        let mut s = a.s.clone();
        s.ai_model = model.into();
        c.2.set_analyzer(jira_test_assistant::analyzer::Analyzer {
            s,
            jira: a.jira.clone(),
            ai: ai.clone(),
            store: a.store.clone(),
            embedder: a.embedder.clone(),
        });
    };
    let grouped = || async {
        let v = c.get("/api/portfolio/groups?of=SHOP").await;
        let all = list(&v["products"][0]["groups"]).clone();
        let of = |g: &Value| (g["name"].to_string(), g["total"].to_string());
        all.iter().map(of).collect::<Vec<_>>()
    };
    let again = json!({"items": ["SHOP"], "groups": true, "again": true});
    set("exact", |v| v);
    let p = c.run(again.clone()).await;
    let note = p["note"].as_str().unwrap();
    assert!(note.ends_with("of 1 product assigned to groups."), "{note}");
    let good = grouped().await;
    assert!(good.len() > 2, "{good:?}");

    fn each(v: Value, f: fn(&str) -> Value) -> Value {
        let mut v = v;
        for x in v["items"].as_array_mut().unwrap() {
            x["group"] = f(x["group"].as_str().unwrap());
        }
        v
    }
    set("bold", |v| each(v, |g| json!(format!("**{g}**"))));
    c.run(again.clone()).await;
    assert_eq!(grouped().await, good);
    set("number", |v| {
        each(v, |g| json!(g[1..].parse::<u32>().unwrap()))
    });
    c.run(again.clone()).await;
    assert_eq!(grouped().await, good);
    set("by group", |v| {
        let mut by = serde_json::Map::new();
        for x in list(&v["items"]) {
            let of = by.entry(x["group"].as_str().unwrap()).or_insert(json!([]));
            of.as_array_mut().unwrap().push(x["n"].clone());
        }
        Value::Object(by)
    });
    c.run(again.clone()).await;
    assert_eq!(grouped().await, good);

    // names that are none of the groups: it failed, says why, and keeps the groups there are
    set("own names", |v| each(v, |_| json!("Symbology")));
    c.send("POST", "/api/portfolio/run", again.clone()).await;
    let p = loop {
        let p = c.get("/api/portfolio/progress").await;
        if p["state"] != "running" {
            break p;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(p["state"], "failed", "{p}");
    let error = p["error"].as_str().unwrap();
    assert!(error.starts_with("no capability was assigned"), "{error}");
    let note = p["note"].as_str().unwrap();
    assert!(note.contains("such as Symbology."), "{note}");
    assert_eq!(grouped().await, good);
}

#[tokio::test]
async fn edited_groups_are_kept() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/items/SHOP/capabilities").await;
    let id = |k: &str| with(&v["capabilities"], "key", k)["id"].clone();
    let path = "/api/portfolio/items/SHOP/groups";
    for wrong in [
        json!([{"name": " ", "items": []}]),
        json!([{"name": "Search", "items": []}, {"name": "search ", "items": []}]),
    ] {
        let (status, _) = c.try_send("PUT", path, json!({"groups": wrong})).await;
        assert_eq!(status, 400);
    }
    let own = json!([{"name": "Find", "what": "Search", "items": [id("SHOP-6"), "SHOP-999"]}]);
    let v = c.send("PUT", path, json!({"groups": own})).await;
    let shop = &v["products"][0];
    assert_eq!(with(&shop["groups"], "name", "Find")["total"], 1);
    // the rest was left without a group on purpose: it is not new
    assert_ne!(with(&shop["groups"], "name", "")["total"], 0);
    assert_eq!(shop["new"], 0);
    // also where a comparison is shown step by step
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let need = json!({ "need": with(&v["needs"], "key", "KIOSK-1")["id"] });
    let steps = "/api/portfolio/items/KIOSK/steps";
    let s = c.send("POST", steps, need).await;
    assert_eq!(with(&s["shown"], "key", "SHOP-6")["area"], "Find", "{s}");
    // reading again and finding groups leave them alone, unless they are found again
    c.run(json!({"items": ["SHOP"]})).await;
    c.run(json!({"items": ["SHOP"], "groups": true})).await;
    let v = c.get("/api/portfolio/groups?of=SHOP").await;
    assert_eq!(v["products"][0], *shop);
    c.run(json!({"items": ["SHOP"], "groups": true, "again": true}))
        .await;
    let v = c.get("/api/portfolio/groups?of=SHOP").await;
    let names = |v: &Value| list(&v["products"][0]["groups"]).len();
    assert!(names(&v) > 2, "{v}");
    // no groups: the components of Jira
    let v = c.send("PUT", path, json!({"groups": []})).await;
    assert_eq!(v["products"][0]["own"], false);
    assert_eq!(
        with(&v["products"][0]["groups"], "name", "Accounts")["total"],
        2
    );
    let (status, _) = c
        .try_send("PUT", "/api/portfolio/items/NONE/groups", json!({}))
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn the_trend_starts_with_the_first_reading() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/trend").await;
    assert!(v["since"].is_null(), "one day is no trend: {v}");
    // as it was 40 days ago: fewer tests, more NCRs
    let key = "portfolio:trend:KIOSK";
    let kept = c.3.get_setting(key).unwrap().unwrap();
    let today = list(&kept)[0].clone();
    let ago = |n: i64| {
        let t = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * n);
        t.strftime("%Y-%m-%d").to_string()
    };
    let mut old = today.clone();
    old["day"] = json!(ago(40));
    old["with_test"] = json!(0);
    old["ncrs"] = json!(7);
    let both = json!([old, today]);
    c.3.put_setting(key, &both).unwrap();
    let v = c.get("/api/portfolio/trend").await;
    assert!(!v["since"].is_null() && v["since"].as_str().unwrap() > ago(40).as_str());
    assert_eq!(v["then"]["with_test_pct"], 0.0);
    assert_eq!(v["then"]["ncrs"], 7);
    assert_eq!(v["now"]["stories"], today["stories"]);
    assert_eq!(v["added"], 2, "the products have no figures from then");
    let v = c.get("/api/portfolio/trend?of=SHOP").await;
    assert!(v["since"].is_null());
    let r = c.0.get(format!("{}/api/lead/report", c.1)).send().await;
    let md = r.unwrap().text().await.unwrap();
    assert!(md.contains("open NCRs 7 → "), "{md}");
}

#[tokio::test]
async fn a_status_report_about_one_customer_product_or_project() {
    let c = Client::compared().await;
    let mut m = map();
    m["items"][2]["customer"] = json!("Nordic Retail");
    c.send("PUT", "/api/portfolio", m).await;
    let read = |scope: &'static str| {
        let r =
            c.0.get(format!("{}/api/lead/report?brief=1&scope={scope}", c.1));
        async move {
            let r = r.send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let (status, md) = read("customer:nordic%20retail").await;
    assert_eq!(status, 200);
    assert!(md.contains("Customer: Nordic Retail"), "{md}");
    assert!(md.contains("- 1 project:") && md.contains("Demo Store Kiosk"));
    assert!(!md.contains("\n## Products\n"), "{md}");
    let (_, md) = read("product:PAY").await;
    assert!(md.contains("Product: Demo Payment Service (used by 1)"));
    let made = md.split("\n## Products\n").nth(1).unwrap();
    assert!(md.contains("Demo Store Kiosk") && !made.contains("Demo Web Shop"));
    let (_, md) = read("project:KIOSK").await;
    assert!(
        md.contains("Project: Demo Store Kiosk") && !md.contains("SHOP"),
        "{md}"
    );
    assert_eq!(read("family:None").await.0, 404);
    assert_eq!(read("team:x").await.0, 400);
    let url = format!("{}/api/lead/report?format=xlsx&scope=project:KIOSK", c.1);
    let r = c.0.get(url).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.bytes().await.unwrap().starts_with(b"PK"));
}

#[tokio::test]
async fn a_baseline_tells_what_changed_since() {
    let c = Client::compared().await;
    let url = "/api/portfolio/items/KIOSK/baselines";
    assert_eq!(c.get(url).await, json!([]));
    let (status, _) = c.try_send("POST", url, json!({"name": " "})).await;
    assert_eq!(status, 400);
    let b = c.send("POST", url, json!({"name": "PDR"})).await;
    let (status, _) = c.try_send("POST", url, json!({"name": "pdr"})).await;
    assert_eq!(status, 400, "the name is taken");
    let one = format!("{url}/{}", b["id"].as_str().unwrap());
    let v = c.get(&one).await;
    assert_eq!(v["rows"], json!([]), "nothing changed yet");
    assert_eq!(v["then"], v["now"]);

    // a requirement gets another result, and the project moves to another version of a product
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let covered = with(&v["needs"], "status", "covered");
    let by = with(&covered["by"], "status", "covered");
    let id = covered["id"].clone();
    let d = json!({"from": "KIOSK", "to": by["to"], "needs": [id], "status": "missing"});
    c.send("PUT", "/api/portfolio/match", d).await;
    let mut m = map();
    m["relations"][1]["version"] = json!("");
    c.send("PUT", "/api/portfolio", m).await;
    let v = c.get(&one).await;
    let r = with(&v["rows"], "id", id.as_str().unwrap());
    assert_eq!(
        (&r["was"]["status"], &r["result"]),
        (&json!("covered"), &json!(-1))
    );
    assert_eq!(v["counts"]["worse"], 1);
    assert_eq!(
        v["baseline"]["products"][1],
        json!(["Demo Payment Service", "2.0"])
    );
    assert_eq!(v["products"][1], json!(["Demo Payment Service", ""]));
    let r = c.0.get(format!("{}{one}/changes.xlsx", c.1)).send().await;
    assert!(r.unwrap().bytes().await.unwrap().starts_with(b"PK"));

    c.send("DELETE", &one, json!({})).await;
    assert_eq!(c.try_send("GET", &one, json!({})).await.0, 404);
    assert_eq!(c.get(url).await, json!([]));
}

#[tokio::test]
async fn the_portfolio_is_updated_once_a_night() {
    let mut s = Settings::demo();
    s.portfolio_refresh = "compare".into();
    let demo = [("SHOP", "Shop"), ("PAY", "Pay"), ("KIOSK", "Kiosk")];
    let c = Client::with(s, &demo).await;
    let ran = |c: &Client| c.3.get_setting("portfolio:auto").unwrap();
    // never read: nobody uses it
    nightly_pass(&c.2).await.unwrap();
    assert!(ran(&c).is_none());
    c.run(json!({})).await;
    c.send("PUT", "/api/portfolio", map()).await;
    // read just now
    nightly_pass(&c.2).await.unwrap();
    assert!(ran(&c).is_none());
    // the app was not open for days: made up for, but relations never compared are left alone
    let days_ago = |n: i64| {
        let t = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * n);
        json!(t.to_string())
    };
    c.3.put_setting("portfolio:auto", &json!({"at": days_ago(3)}))
        .unwrap();
    nightly_pass(&c.2).await.unwrap();
    let p = c.get("/api/portfolio/progress").await;
    assert_eq!(
        (&p["state"], &p["about"]),
        (&json!("done"), &json!("read")),
        "{p}"
    );
    let kept = ran(&c).unwrap();
    assert!(kept["at"].as_str().unwrap() > days_ago(1).as_str().unwrap());
    // one of the two is compared by the user: that one is kept up to date
    let mut m = map();
    m["relations"].as_array_mut().unwrap().pop();
    c.send("PUT", "/api/portfolio", m).await;
    c.run(json!({"compare": true})).await;
    c.send("PUT", "/api/portfolio", map()).await;
    c.3.put_setting("portfolio:auto", &json!({"at": days_ago(3)}))
        .unwrap();
    nightly_pass(&c.2).await.unwrap();
    let p = c.get("/api/portfolio/progress").await;
    assert_eq!(
        (&p["state"], &p["about"]),
        (&json!("done"), &json!("compare")),
        "{p}"
    );
    let v = c.get("/api/portfolio").await;
    let of = |to: &str| with(&v["relations"], "to", to)["checked_at"].clone();
    assert!(!of("SHOP").is_null() && of("PAY").is_null(), "{v}");
    // switched off
    let off = json!({"portfolio_refresh": "off"});
    c.send("PUT", "/api/settings", off).await;
    c.3.put_setting("portfolio:auto", &json!({"at": days_ago(3)}))
        .unwrap();
    nightly_pass(&c.2).await.unwrap();
    assert!(ran(&c).unwrap()["tried"].is_null());
    let (status, _) = c
        .try_send("PUT", "/api/settings", json!({"portfolio_refresh": "x"}))
        .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn another_version_of_a_product_has_to_be_tested_again() {
    let c = Client::compared().await;
    let how = |v: &Value| {
        let kiosk = |n: usize| v["needs"][n]["verified"].as_str().unwrap().to_string();
        (kiosk(0), kiosk(1))
    };
    let before = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(how(&before), ("failed".into(), "passed".into()));
    assert_eq!(before["scope"]["repeat"], 0);
    // SHOP 2.4 from today on: what passed with 2.3 is to be repeated, what failed stays failed
    let mut m = map();
    let shop = m["relations"].as_array_mut().unwrap().iter_mut();
    let shop = shop.filter(|r| r["to"] == "SHOP");
    shop.for_each(|r| r["version"] = json!("2.4"));
    let v = c.send("PUT", "/api/portfolio", m.clone()).await;
    let since = with(&v["relations"], "to", "SHOP")["since"].clone();
    assert_eq!(
        since,
        json!(jira_test_assistant::dates::today().to_string())
    );
    assert_eq!(with(&v["relations"], "to", "PAY")["since"], "");
    c.run(json!({"items": ["KIOSK"]})).await;
    let after = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(how(&after), ("failed".into(), "repeat".into()));
    let item = c.get("/api/portfolio").await;
    let item = with(&item["items"], "id", "KIOSK");
    assert_eq!(item["tested"]["repeat"], 1, "{}", item["tested"]);
    // the day can be corrected: the test was run after it
    for r in m["relations"].as_array_mut().unwrap() {
        if r["to"] == "SHOP" {
            r["since"] = json!("2020-01-01");
        }
    }
    c.send("PUT", "/api/portfolio", m).await;
    let after = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(how(&after), how(&before));
}

#[tokio::test]
async fn the_limits_for_the_status_can_be_changed() {
    let c = Client::compared().await;
    let v = c.get("/api/lead/portfolio").await;
    assert_eq!(v["limits"], v["usual_limits"]);
    let level = |v: &Value| with(&v["projects"], "id", "KIOSK")["health"]["level"].clone();
    assert_eq!(level(&v), "risk", "{}", v["projects"]);
    let mut l = v["limits"].clone();
    l["critical_risk"] = json!(0);
    for k in ["coverage_risk", "coverage_watch"] {
        l[k] = json!(0.0);
    }
    for k in ["failed_risk", "failed_watch"] {
        l[k] = json!(100.0);
    }
    l["ncrs_watch"] = json!(9999);
    c.send("PUT", "/api/portfolio/limits", l.clone()).await;
    let v = c.get("/api/lead/portfolio").await;
    assert_eq!(v["limits"], l);
    assert_eq!(level(&v), "good", "{}", v["projects"]);
    // a limit for "at risk" that is reached before the one for "watch"
    l["coverage_risk"] = json!(90);
    let (status, e) = c.try_send("PUT", "/api/portfolio/limits", l).await;
    assert_eq!(status, 400, "{e}");
}

#[tokio::test]
async fn tests_are_drafted_for_deltas() {
    let c = Client::compared().await;
    let needs = "/api/portfolio/items/KIOSK/needs";
    let tests = "/api/portfolio/items/KIOSK/tests";
    let id = |v: &Value, key: &str| with(&v["needs"], "key", key)["id"].clone();
    let v = c.get(needs).await;
    let payment = id(&v, "KIOSK-4");
    let p = c.job(tests, json!({"needs": [payment]})).await;
    assert_eq!(p["note"], "2 test drafts created.", "{p}");
    assert_eq!(p["tokens"]["requests"], 1, "{p}");
    // they wait in the project, linked with the story, and nothing is in Jira yet
    let drafts = c.get("/api/projects/KIOSK/drafts").await;
    let of: Vec<&Value> = list(&drafts)
        .iter()
        .filter(|d| d["covers"] == "KIOSK-4")
        .collect();
    assert_eq!(of.len(), 2, "{drafts}");
    let d = of[0];
    assert_eq!(d["status"], "draft");
    assert!(
        d["test"]["scenario"]
            .as_str()
            .unwrap()
            .starts_with("Delta: "),
        "{d}"
    );
    assert!(d["test"]["steps"].as_array().unwrap().len() > 1, "{d}");
    // the pages say so
    let v = c.get(needs).await;
    assert_eq!(with(&v["needs"], "key", "KIOSK-4")["drafts"], 2);
    assert_eq!(with(&v["scope"]["delta"], "key", "KIOSK-4")["drafts"], 2);
    // asked again, there is nothing to add
    let p = c.job(tests, json!({"needs": [payment]})).await;
    let note = p["note"].as_str().unwrap();
    assert!(note.ends_with("No tests drafted for: KIOSK-4."), "{note}");
    let (status, e) = c.try_send("POST", tests, json!({"needs": ["none"]})).await;
    assert_eq!(status, 400, "{e}");
    let path = "/api/portfolio/items/NONE/tests";
    assert_eq!(c.try_send("POST", path, json!({"needs": []})).await.0, 404);
}

#[tokio::test]
async fn all_about_one_requirement() {
    let c = Client::compared().await;
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    let row = with(&v["needs"], "key", "KIOSK-4");
    let need = row["id"].as_str().unwrap();
    let path = format!("/api/portfolio/items/KIOSK/requirement?need={need}");
    let one = c.get(&path).await;
    assert_eq!(&one["need"], row, "the same as in the list");
    let pay = with(&one["products"], "to", "PAY");
    assert_eq!(pay["status"], "partial");
    assert_eq!(pay["how"], "ai");
    assert_ne!(pay["quote"], "");
    assert_eq!(pay["caps"][0]["key"], "PAY-1");
    let tests = pay["caps"][0]["tests"].as_array().unwrap();
    assert!(!tests.is_empty() && !tests[0]["summary"].is_null(), "{pay}");
    // of one that no product provides: what it was compared with
    let need = with(&v["needs"], "key", "KIOSK-6")["id"].as_str().unwrap();
    let path = format!("/api/portfolio/items/KIOSK/requirement?need={need}");
    let gone = c.get(&path).await;
    let seen = (gone["products"].as_array().unwrap().iter())
        .flat_map(|p| p["seen"].as_array().unwrap())
        .collect::<Vec<_>>();
    assert!(!seen.is_empty(), "{gone}");
    assert!(seen.iter().all(|c| c["key"] != "" && c["text"] != ""));
    assert_eq!(pay["seen"], json!([]));
    let told = |p: &Value| p["alike"].as_str().is_some_and(|t| t.contains("another"));
    assert!(gone["products"].as_array().unwrap().iter().any(told));
    assert_eq!(pay["alike"], Value::Null);
    let none = "/api/portfolio/items/KIOSK/requirement?need=none";
    let (status, _) = c.try_send("GET", none, json!(null)).await;
    assert!((400..500).contains(&status), "{status}");
}

#[tokio::test]
async fn the_user_chooses_when_a_capability_is_available() {
    let c = Client::start().await;
    c.send("PUT", "/api/portfolio", map()).await;
    c.run(json!({"compare": true})).await;
    let usage = |v: &Value, id: &str| with(&v["items"], "id", id)["usage"].clone();
    let was = usage(&c.get("/api/portfolio").await, "SHOP");
    assert!(was["unfinished"].as_u64() > Some(0), "{was}");

    // what can be chosen, with the stories of each
    let v = c.get("/api/portfolio/available").await;
    assert_eq!(v["all"]["by"], "");
    let shop = with(&v["items"], "id", "SHOP");
    let n: u64 = list(&shop["statuses"])
        .iter()
        .map(|s| s["stories"].as_u64().unwrap())
        .sum();
    assert_eq!(n, was["stories"].as_u64().unwrap(), "{shop}");
    assert!(list(&shop["versions"])
        .iter()
        .any(|x| x["name"] == "2.4" && x["released"] == false));

    // tried first: nothing is kept
    let every = json!({"all": {"by": "always"}, "items": {}});
    let path = "/api/portfolio/available/preview";
    let tried = c.send("POST", path, every.clone()).await;
    assert_eq!(tried["SHOP"]["available"], tried["SHOP"]["stories"]);
    assert_eq!(tried["SHOP"]["unfinished"], 0);
    assert_eq!(usage(&c.get("/api/portfolio").await, "SHOP"), was);

    // for all, and by version for one product; the relations are saved later and do not touch it
    let one = json!({"all": {"by": "always"}, "items": {"SHOP": {"by": "version", "versions": ["2.3", "2.4"]}}});
    let v = c.send("PUT", "/api/portfolio/available", one).await;
    // the project still uses 2.3, so what is finished in 2.4 is only in a later version
    let now = usage(&v, "SHOP");
    assert_eq!(
        [&now["used"], &now["later"], &now["unfinished"]],
        [&was["used"], &was["unfinished"], &json!(0)],
        "{was} {now}"
    );
    let mut m = map();
    m["relations"] = json!([{"from": "KIOSK", "to": "SHOP", "kind": "uses"}]);
    // without a version in use, all that is finished counts
    let v = c.send("PUT", "/api/portfolio", m).await;
    let now = usage(&v, "SHOP");
    assert!(now["used"].as_u64() > was["used"].as_u64(), "{was} {now}");
    let v = c.get("/api/portfolio/available").await;
    assert_eq!(v["all"]["by"], "always");
    assert_eq!(with(&v["items"], "id", "SHOP")["rule"]["by"], "version");

    // the rule of all again; a choice of nothing is refused
    let back = json!({"all": {"by": "jira"}, "items": {"SHOP": null}});
    c.send("PUT", "/api/portfolio/available", back).await;
    let v = c.get("/api/portfolio/available").await;
    assert_eq!(with(&v["items"], "id", "SHOP")["rule"], Value::Null);
    let none = json!({"all": {"by": "status", "statuses": []}});
    let (status, _) = c.try_send("PUT", "/api/portfolio/available", none).await;
    assert_eq!(status, 400);
}

/// The demo AI with a list of what is likely by its title, which keeps what it was asked.
#[derive(Default)]
struct Seer {
    /// A need, and what the title of the capability it names has in it
    names: std::sync::Mutex<Vec<(&'static str, &'static str)>>,
    broken: std::sync::atomic::AtomicBool,
    /// The questions with the list, and those with the capabilities in full
    short: std::sync::Mutex<Vec<String>>,
    full: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl jira_test_assistant::ai::Ai for Seer {
    async fn complete(
        &self,
        system: &str,
        user: &str,
        schema: Option<&Value>,
    ) -> anyhow::Result<String> {
        use jira_test_assistant::portfolio::{glance::GLANCE_SYSTEM, judge::NEED_SYSTEM};
        if system.starts_with(NEED_SYSTEM) {
            self.full.lock().unwrap().push(user.into());
        }
        if !system.starts_with(GLANCE_SYSTEM) {
            let ai = jira_test_assistant::demo::DemoAi;
            return ai.complete(system, user, schema).await;
        }
        self.short.lock().unwrap().push(user.into());
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
            anyhow::bail!("the list was not read");
        }
        let (list, needs) = user.split_once("=== Need ").unwrap();
        let names = self.names.lock().unwrap().clone();
        let answer = |(i, need): (usize, &str)| {
            let of = names
                .iter()
                .filter(|(k, _)| need.contains(&format!("[{k}]")));
            let line = of.filter_map(|(_, t)| list.lines().find(|l| l.contains(t)));
            let by: Vec<&str> = line.filter_map(|l| l.split(' ').next()).collect();
            json!({"n": i + 1, "act": "what it says", "by": by})
        };
        let needs = needs.split("=== Need ").enumerate();
        Ok(json!({"items": needs.map(answer).collect::<Vec<_>>()}).to_string())
    }
}

impl Client {
    async fn seeing(ai: &Arc<Seer>) -> Client {
        let c = Client::start().await;
        c.run(json!({})).await;
        c.send("PUT", "/api/portfolio", map()).await;
        let a = c.2.get();
        c.2.set_analyzer(jira_test_assistant::analyzer::Analyzer {
            ai: ai.clone(),
            s: a.s.clone(),
            jira: a.jira.clone(),
            store: a.store.clone(),
            embedder: a.embedder.clone(),
        });
        c
    }
    async fn to_compare(&self) -> u64 {
        let v = self.get("/api/portfolio").await;
        let kiosk = with(&v["items"], "id", "KIOSK");
        kiosk["to_compare"].as_u64().unwrap()
    }
}

/// The part of a question that is about a need.
fn asked(questions: &[String], key: &str) -> Option<String> {
    let mut all = questions.iter().flat_map(|q| q.split("=== Need ").skip(1));
    all.find(|b| b.lines().next().unwrap().ends_with(&format!("[{key}]")))
        .map(String::from)
}

#[tokio::test]
async fn what_other_words_hide_is_found_by_the_list_of_all_titles() {
    let ai = Arc::new(Seer::default());
    // it has no word in common with it
    ai.names
        .lock()
        .unwrap()
        .push(("KIOSK-6", "Confirm a payment"));
    let c = Client::seeing(&ai).await;
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(p["note"], "10 requirements compared.");
    {
        let short = ai.short.lock().unwrap();
        assert_eq!(short.len(), 1, "one short question for all of them");
        assert!(short[0].contains("Capabilities of Demo Payment Service (PAY):"));
        assert!(short[0].contains("Capabilities of Demo Web Shop (SHOP):"));
        let full = ai.full.lock().unwrap();
        let need = asked(&full, "KIOSK-6").unwrap();
        assert!(need.contains("- PAY-4: Confirm a payment"), "{need}");
    }
    assert_eq!(c.to_compare().await, 0);
    // nothing has changed: nothing is asked
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(p["note"], "No changes since the last comparison.");
    assert_eq!(ai.short.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn what_an_earlier_version_left_open_is_looked_for_again() {
    let ai = Arc::new(Seer::default());
    let c = Client::seeing(&ai).await;
    c.run(json!({"compare": true})).await;
    // as an earlier version has kept it
    for to in ["SHOP", "PAY"] {
        let key = format!("portfolio:fit:KIOSK>{to}");
        let mut f = c.3.get_setting(&key).unwrap().expect(&key);
        assert_eq!(f["wide"], true);
        f.as_object_mut().unwrap().remove("wide");
        c.3.put_setting(&key, &f).unwrap();
    }
    // terms there were before are no reason to compare everything again
    let terms = json!({"glossary": [{"term": "kiosk", "meaning": "a device with a screen"}]});
    c.send("PUT", "/api/projects/KIOSK/knowledge", terms).await;
    let open = c.to_compare().await;
    assert!((1..10).contains(&open), "missing and partial ones: {open}");
    ai.names
        .lock()
        .unwrap()
        .push(("KIOSK-6", "Confirm a payment"));
    let a = c.2.get();
    let mut s = a.s.clone();
    s.ai_model = "another one".into();
    c.2.set_analyzer(jira_test_assistant::analyzer::Analyzer {
        s,
        ai: ai.clone(),
        jira: a.jira.clone(),
        store: a.store.clone(),
        embedder: a.embedder.clone(),
    });
    ai.full.lock().unwrap().clear();
    let p = c.run(json!({"compare": true})).await;
    // only the one that something is likely for is compared
    assert_eq!(p["note"], "1 requirement compared.");
    let full = ai.full.lock().unwrap().clone();
    assert_eq!(full.len(), 1);
    assert!(asked(&full, "KIOSK-6").is_some() && asked(&full, "KIOSK-9").is_none());
    assert_eq!(c.to_compare().await, 0);
}

/// Versions before 0.98.2 called too much missing.
#[tokio::test]
async fn what_an_earlier_version_called_missing_is_compared_again() {
    let ai = Arc::new(Seer::default());
    let c = Client::seeing(&ai).await;
    c.run(json!({"compare": true})).await;
    assert_eq!(c.to_compare().await, 0);
    let mut missing = 0;
    for to in ["SHOP", "PAY"] {
        let key = format!("portfolio:fit:KIOSK>{to}");
        let mut f = c.3.get_setting(&key).unwrap().expect(&key);
        for m in f["needs"].as_object_mut().unwrap().values_mut() {
            let m = m.as_object_mut().unwrap();
            missing += u32::from(m.remove("asked").is_some());
        }
        c.3.put_setting(&key, &f).unwrap();
    }
    assert!(missing > 0);
    let open = c.to_compare().await;
    assert!((1..10).contains(&open), "only the missing ones: {open}");
    c.run(json!({"compare": true})).await;
    assert_eq!(c.to_compare().await, 0);
}

#[tokio::test]
async fn a_list_the_ai_did_not_check_is_checked_the_next_time() {
    let ai = Arc::new(Seer::default());
    ai.broken.store(true, std::sync::atomic::Ordering::Relaxed);
    let c = Client::seeing(&ai).await;
    let p = c.run(json!({"compare": true})).await;
    let note = p["note"].as_str().unwrap();
    assert!(note.starts_with("10 requirements compared."), "{note}");
    assert!(
        note.contains("the AI did not check the list of all capabilities: 10."),
        "{note}"
    );
    assert!(note.contains("the list was not read"), "{note}");
    // what has similar words was compared
    let v = c.get("/api/portfolio/items/KIOSK/needs").await;
    assert_eq!(with(&v["needs"], "key", "KIOSK-2")["status"], "partial");
    assert!(c.to_compare().await > 0);
    ai.broken.store(false, std::sync::atomic::Ordering::Relaxed);
    c.run(json!({"compare": true})).await;
    assert_eq!(c.to_compare().await, 0);
}

#[tokio::test]
async fn terms_tell_what_a_project_means() {
    let ai = Arc::new(Seer::default());
    let c = Client::seeing(&ai).await;
    c.run(json!({"compare": true})).await;
    assert_eq!(c.to_compare().await, 0);
    let terms = |all: &[(&str, &str)]| {
        let of = |(t, m): &(&str, &str)| json!({"term": t, "meaning": m});
        json!({"glossary": all.iter().map(of).collect::<Vec<_>>()})
    };
    // of the project, and of a product for all that use it
    let told = terms(&[("network connection", "confirmation by the bank")]);
    c.send("PUT", "/api/projects/KIOSK/knowledge", told).await;
    assert_eq!(c.to_compare().await, 1, "KIOSK-6 uses it");
    c.send(
        "PUT",
        "/api/projects/PAY/knowledge",
        terms(&[("badges", "card")]),
    )
    .await;
    assert_eq!(c.to_compare().await, 2, "and KIOSK-7");
    ai.full.lock().unwrap().clear();
    let p = c.run(json!({"compare": true})).await;
    assert_eq!(p["note"], "2 requirements compared.");
    let full = ai.full.lock().unwrap().clone();
    let need = asked(&full, "KIOSK-6").unwrap();
    assert!(
        need.contains("\nTerms: network connection: confirmation by the bank\n"),
        "{need}"
    );
    // its meaning finds what has similar words
    assert!(need.contains("- PAY-4: Confirm a payment"), "{need}");
    assert_eq!(c.to_compare().await, 0);
    // without the term it is compared once more
    c.send("PUT", "/api/projects/KIOSK/knowledge", terms(&[]))
        .await;
    assert_eq!(c.to_compare().await, 1);
}

/// KIOSK uses SHOP, and SHOP uses PAY.
fn chain() -> Value {
    let mut m = map();
    m["relations"] = json!([
        {"from": "KIOSK", "to": "SHOP", "kind": "uses", "version": "2.3"},
        {"from": "SHOP", "to": "PAY", "kind": "uses", "version": "2.0"},
    ]);
    m
}

#[tokio::test]
async fn what_a_product_leaves_open_is_looked_for_in_those_it_uses() {
    let ai = Arc::new(Seer::default());
    let c = Client::seeing(&ai).await;
    c.send("PUT", "/api/portfolio", chain()).await;
    // one project alone: what it uses is read as well
    let one = || c.run(json!({"compare": true, "items": ["KIOSK"]}));
    let p = one().await;
    assert!(
        p["note"]
            .as_str()
            .is_none_or(|n| !n.contains("Not checked")),
        "{p}"
    );
    let need = |v: &Value, k: &str| with(&v["needs"], "key", k).clone();
    let all = || c.get("/api/portfolio/items/KIOSK/needs");
    let v = all().await;
    // only PAY refunds a purchase: it may not be passed on by the shop
    let n = need(&v, "KIOSK-5");
    assert_eq!(n["status"], "check", "{n}");
    let by = with(&n["by"], "to", "PAY");
    assert_eq!(
        (&by["how"], &by["via"], &by["caps"][0]["key"]),
        (&json!("through"), &json!("Demo Web Shop"), &json!("PAY-2"))
    );
    // what the shop does itself, and what neither of them does
    let whole = |s: &Value| ["covered", "later", "unfinished"].contains(&s.as_str().unwrap());
    assert!(whole(&need(&v, "KIOSK-3")["status"]));
    assert_eq!(need(&v, "KIOSK-10")["status"], "partial");
    let n = need(&v, "KIOSK-6");
    assert_eq!(
        (&n["status"], list(&n["by"]).len()),
        (&json!("missing"), 1),
        "{n}"
    );
    // nothing has changed: the AI is not asked again
    let sent = |all: &std::sync::Mutex<Vec<String>>| std::mem::take(&mut *all.lock().unwrap());
    let first = sent(&ai.full);
    assert!(first.iter().any(|q| q.contains("PAY-2")), "{first:?}");
    let pay = first.iter().find(|q| q.contains("PAY-2")).unwrap();
    assert!(!pay.contains("[KIOSK-3]"), "only what is left: {pay}");
    one().await;
    assert!(sent(&ai.full).is_empty());

    // step by step, the products behind come last
    let id = need(&v, "KIOSK-5")["id"].clone();
    let path = "/api/portfolio/items/KIOSK/steps";
    let s = c.send("POST", path, json!({ "need": id })).await;
    assert_eq!(s["status"], "missing", "{s}");
    let t = &s["through"];
    assert_eq!(
        (&t["status"], &t["via"][0]),
        (&json!("covered"), &json!("Demo Web Shop"))
    );

    // to be checked is not in use; confirmed is
    let say = |status: &str| {
        let body =
            json!({"from": "KIOSK", "to": "PAY", "needs": [id], "status": status, "caps": []});
        c.send("PUT", "/api/portfolio/match", body)
    };
    let users = |v: Value| {
        let refund = with(&v["capabilities"], "key", "PAY-2").clone();
        let of: Vec<Value> = list(&v["users"]).iter().map(|u| u["id"].clone()).collect();
        (json!(of), refund["needs"].clone())
    };
    let pay = || c.get("/api/portfolio/items/PAY/capabilities");
    assert_eq!(users(pay().await), (json!(["SHOP"]), json!(0)));
    say("covered").await;
    let status = need(&all().await, "KIOSK-5")["status"].clone();
    assert!(whole(&status), "{status}");
    let (of, _) = users(pay().await);
    assert_eq!(of, json!(["SHOP", "KIOSK"]));
    one().await;
    assert!(whole(&need(&all().await, "KIOSK-5")["status"]), "it stays");
    // turned down, it is not in the products
    say("missing").await;
    assert_eq!(need(&all().await, "KIOSK-5")["status"], "missing");
    one().await;
    assert_eq!(need(&all().await, "KIOSK-5")["status"], "missing");
    say("auto").await;
    one().await;
    assert_eq!(need(&all().await, "KIOSK-5")["status"], "check");

    // used by the project itself, there is nothing left to check
    c.send("PUT", "/api/portfolio", map()).await;
    one().await;
    let n = need(&all().await, "KIOSK-5");
    assert!(whole(&n["status"]), "{n}");
    assert!(list(&n["by"]).iter().all(|b| b["how"] != "through"));
}
