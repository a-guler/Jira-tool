//! Specifications read from Confluence: Data Center with a personal access token, Cloud with an
//! email and a token; pages below a page, changes since, and a token that goes nowhere else.
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jira_test_assistant::config::{JiraDeployment, Settings};
use jira_test_assistant::confluence::{html_blocks, page_ref, PageRef};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::specread::{requirements, Block};
use jira_test_assistant::store::Store;
use serde_json::{json, Value};

type Params = std::collections::HashMap<String, String>;

#[derive(Default)]
struct Wiki {
    /// id, the page above it, title, version, text
    pages: Vec<(u64, u64, String, u64, String)>,
    /// Paths asked, with who asked
    asked: Vec<(String, String)>,
}
type Shared = Arc<Mutex<Wiki>>;

fn wiki() -> Shared {
    let page = |id, above, title: &str, text: &str| (id, above, title.into(), 1, text.into());
    let table = "<table><tr><th>No</th><th>Requirement</th></tr>\
                 <tr><td>REQ-10</td><td>The cart shall show the total.</td></tr></table>";
    Arc::new(Mutex::new(Wiki {
        pages: vec![
            page(
                1,
                0,
                "Shop &amp; more",
                &format!("<p>The user must log in.</p>{table}"),
            ),
            page(2, 1, "Payment", "<p>The shop shall take cards.</p>"),
            page(3, 2, "Refunds", "<p>A refund shall take 14 days.</p>"),
            page(4, 1, "Delivery", "<p>A parcel shall have a number.</p>"),
        ],
        asked: vec![],
    }))
}

async fn asked(State(w): State<Shared>, r: Request, next: axum::middleware::Next) -> Response {
    let who = r.headers().get("authorization");
    let who = who.map_or("", |v| v.to_str().unwrap()).to_string();
    let path = r.uri().path().to_string();
    w.lock().unwrap().asked.push((path, who.clone()));
    // "tess@example.com:key" in base 64
    if who != "Bearer pat" && who != "Basic dGVzc0BleGFtcGxlLmNvbTprZXk=" {
        let v = json!({"message": "sign in"});
        return (StatusCode::UNAUTHORIZED, Json(v)).into_response();
    }
    next.run(r).await
}

/// Data Center: /rest/api. Children of one page at a time, two on a page of answers.
fn data_center(w: &Shared) -> Router {
    let children = |State(w): State<Shared>, Path(id): Path<u64>, Query(q): Query<Params>| async move {
        let w = w.lock().unwrap();
        let below = |id: u64| w.pages.iter().filter(move |p| p.1 == id);
        let start: usize = q["start"].parse().unwrap();
        let all: Vec<Value> = below(id)
            .map(|p| {
                let kids: Vec<Value> = below(p.0).map(|k| json!({"id": k.0.to_string()})).collect();
                json!({"id": p.0.to_string(), "title": p.2, "version": {"number": p.3},
                       "children": {"page": {"results": kids}}})
            })
            .collect();
        let mut v =
            json!({"results": all.iter().skip(start).take(1).collect::<Vec<_>>(), "_links": {}});
        if all.len() > start + 1 {
            v["_links"]["next"] = json!("/rest/api/next");
        }
        Json(v)
    };
    let one = |State(w): State<Shared>, Path(id): Path<u64>, Query(q): Query<Params>| async move {
        let w = w.lock().unwrap();
        let Some(p) = w.pages.iter().find(|p| p.0 == id) else {
            return (StatusCode::NOT_FOUND, Json(json!({"message": "no"})));
        };
        let mut v = json!({"id": id.to_string(), "title": p.2, "version": {"number": p.3},
            "_links": {"webui": format!("/display/SPEC/{id}")}});
        if q["expand"].contains("body.view") {
            v["body"] = json!({"view": {"value": p.4}});
        }
        (StatusCode::OK, Json(v))
    };
    let find = |State(w): State<Shared>, Query(q): Query<Params>| async move {
        let w = w.lock().unwrap();
        let f = w
            .pages
            .iter()
            .filter(|p| p.2 == q["title"] && q["spaceKey"] == "SPEC");
        let f: Vec<Value> = f.map(|p| json!({"id": p.0.to_string()})).collect();
        Json(json!({ "results": f }))
    };
    let me = || async { Json(json!({"type": "known", "displayName": "Tess"})) };
    Router::new()
        .route("/confluence/rest/api/content", get(find))
        .route("/confluence/rest/api/content/{id}", get(one))
        .route(
            "/confluence/rest/api/content/{id}/child/page",
            get(children),
        )
        .route("/confluence/rest/api/user/current", get(me))
        .with_state(w.clone())
}

/// Cloud: /wiki/api/v2. All pages below at once, with a cursor and other things in between.
fn cloud(w: &Shared) -> Router {
    let below = |State(w): State<Shared>, Path(id): Path<u64>, Query(q): Query<Params>| async move {
        let w = w.lock().unwrap();
        let mut all: Vec<Value> = vec![json!({"id": "77", "type": "whiteboard", "parentId": "1"})];
        all.extend(w.pages.iter().filter(|p| p.0 != id).map(
            |p| json!({"id": p.0.to_string(), "type": "page", "title": p.2, "parentId": p.1.to_string()}),
        ));
        Json(match q.get("cursor") {
            None => {
                json!({"results": all[..2], "_links": {"next": "/wiki/api/v2/x?limit=100&cursor=a%3D%3D"}})
            }
            Some(c) => {
                assert_eq!(c, "a==");
                json!({"results": all[2..], "_links": {}})
            }
        })
    };
    let one = |State(w): State<Shared>, Path(id): Path<u64>, Query(q): Query<Params>| async move {
        let w = w.lock().unwrap();
        let p = w.pages.iter().find(|p| p.0 == id).unwrap();
        let mut v = json!({"id": id.to_string(), "title": p.2, "version": {"number": p.3},
            "_links": {"webui": format!("/spaces/SPEC/pages/{id}")}});
        if q.get("body-format").is_some_and(|f| f == "view") {
            v["body"] = json!({"view": {"value": p.4}});
        }
        Json(v)
    };
    Router::new()
        .route("/wiki/api/v2/pages/{id}", get(one))
        .route("/wiki/api/v2/pages/{id}/descendants", get(below))
        .with_state(w.clone())
}

async fn up(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{a}")
}

struct Up {
    base: String,
    wiki: Shared,
    at: String,
}

/// The app in demo mode with this Confluence.
async fn serve(on_cloud: bool, token: &str) -> Up {
    let wiki = wiki();
    let pages = if on_cloud {
        cloud(&wiki)
    } else {
        data_center(&wiki)
    };
    let layer = axum::middleware::from_fn_with_state(wiki.clone(), asked);
    let at = up(pages.layer(layer)).await;
    let mut s = Settings::demo();
    if on_cloud {
        s.jira_deployment = JiraDeployment::Cloud;
        s.jira_base_url = at.clone();
        s.jira_email = "tess@example.com".into();
        s.jira_api_token = token.into();
    } else {
        s.confluence_base_url = format!("{at}/confluence");
        s.confluence_api_token = token.into();
    }
    let app = App::new(s, Arc::new(Store::open(":memory:").unwrap()), None).unwrap();
    let base = up(router(Arc::new(app))).await;
    Up { base, wiki, at }
}

impl Up {
    async fn call(&self, m: &str, path: &str, b: Value) -> (u16, Value) {
        let r = jira_test_assistant::http::client()
            .request(m.parse().unwrap(), format!("{}{path}", self.base))
            .json(&b)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn read(&self, page: &str, children: bool) -> (u16, Value) {
        let b = json!({"page": page, "children": children});
        self.call("POST", "/api/projects/SHOP/specs/confluence", b)
            .await
    }
    async fn changes(&self, doc: &Value) -> Value {
        let id = doc["id"].as_str().unwrap();
        let path = format!("/api/projects/SHOP/specs/{id}/changes");
        let (code, v) = self.call("GET", &path, Value::Null).await;
        assert_eq!(code, 200, "{v}");
        v
    }
}

/// (section, text) of a document's requirements
fn found(doc: &Value) -> Vec<(String, String)> {
    let all = doc["requirements"].as_array().unwrap();
    let t = |r: &Value, f: &str| r[f].as_str().unwrap().to_string();
    all.iter()
        .map(|r| (t(r, "section"), t(r, "text")))
        .collect()
}

const ALL: [(&str, &str); 5] = [
    ("Shop & more", "The user must log in."),
    ("Shop & more", "The cart shall show the total."),
    ("Payment", "The shop shall take cards."),
    ("Refunds", "A refund shall take 14 days."),
    ("Delivery", "A parcel shall have a number."),
];

fn all() -> Vec<(String, String)> {
    ALL.iter()
        .map(|(s, t)| (s.to_string(), t.to_string()))
        .collect()
}

#[tokio::test]
async fn a_page_and_those_below_it_become_a_specification() {
    let up = serve(false, "pat").await;
    up.wiki.lock().unwrap().pages[0].2 = "Shop & more".into();
    let (code, d) = up
        .read(
            &format!("{}/confluence/display/SPEC/Shop+%26+more", up.at),
            true,
        )
        .await;
    assert_eq!(code, 200, "{d}");
    assert_eq!(
        (&d["name"], &d["kind"]),
        (&json!("Shop & more"), &json!("confluence"))
    );
    // in the order of the page tree
    assert_eq!(found(&d), all());
    assert_eq!(d["requirements"][1]["id"], "REQ-10");
    assert_eq!(d["source"]["pages"], 4);
    assert_eq!(
        d["source"]["url"],
        format!("{}/confluence/display/SPEC/1", up.at)
    );
    assert_eq!(
        up.changes(&d).await,
        json!({"changed": 0, "added": 0, "removed": 0})
    );

    // one is ignored, then the pages change
    let req = d["requirements"][3]["id"].as_str().unwrap();
    let path = format!(
        "/api/projects/SHOP/specs/{}/requirements/{req}",
        d["id"].as_str().unwrap()
    );
    let (code, _) = up.call("PUT", &path, json!({"ignored": true})).await;
    assert_eq!(code, 200);
    {
        let mut w = up.wiki.lock().unwrap();
        w.pages[1].3 = 2;
        w.pages[1].4 = "<p>The shop shall take cards and cash.</p>".into();
        w.pages.remove(3);
        w.pages
            .push((5, 1, "Tax".into(), 1, "<p>Tax shall be shown.</p>".into()));
    }
    assert_eq!(
        up.changes(&d).await,
        json!({"changed": 1, "added": 1, "removed": 1})
    );
    let (_, again) = up.read(d["source"]["page"].as_str().unwrap(), true).await;
    assert_eq!(again["id"], d["id"]);
    assert_eq!(again["notes"], json!([]));
    let ch = &again["changes"];
    assert_eq!(
        json!([ch["new"], ch["changed"], ch["removed"]]),
        json!([1, 1, 1]),
        "{ch}"
    );
    let ignored: Vec<&Value> = again["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["ignored"] == true)
        .collect();
    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0]["text"], "A refund shall take 14 days.");
    let (_, v) = up
        .call("GET", "/api/projects/SHOP/specs", Value::Null)
        .await;
    assert_eq!(v["docs"].as_array().unwrap().len(), 1);

    // without the pages below
    let (_, one) = up.read("1", false).await;
    assert_eq!(found(&one), all()[..2]);
}

#[tokio::test]
async fn cloud_uses_the_sign_in_of_jira() {
    let up = serve(true, "key").await;
    up.wiki.lock().unwrap().pages[0].2 = "Shop & more".into();
    let (code, d) = up
        .read(&format!("{}/wiki/spaces/SPEC/pages/1/Shop", up.at), true)
        .await;
    assert_eq!(code, 200, "{d}");
    assert_eq!(found(&d), all());
    up.wiki.lock().unwrap().pages[2].3 = 9;
    assert_eq!(up.changes(&d).await["changed"], 1);
}

#[tokio::test]
async fn problems_are_told_in_words_and_the_token_stays_home() {
    let up = serve(false, "old").await;
    let (code, e) = up.read("1", false).await;
    assert_eq!(code, 502);
    let e = e["detail"].as_str().unwrap();
    assert!(
        e.starts_with("Confluence did not accept the access token (401)."),
        "{e}"
    );
    let test = json!({"confluence_api_token": "old"});
    let (_, v) = up.call("POST", "/api/settings/test-confluence", test).await;
    assert_eq!(v["ok"], false);

    let up = serve(false, "pat").await;
    let (_, v) = up
        .call("POST", "/api/settings/test-confluence", json!({}))
        .await;
    assert_eq!(v["message"], "Connected as Tess.");
    let (code, e) = up.read("99", false).await;
    assert_eq!(
        (code, e["detail"].as_str().unwrap()),
        (
            404,
            "Confluence has no such page, or the token's owner may not read it"
        )
    );
    // another server is not asked at all
    let other = serve(false, "pat").await;
    let (code, e) = up
        .read(&format!("{}/confluence/display/SPEC/1", other.at), false)
        .await;
    assert_eq!(code, 400, "{e}");
    assert!(other.wiki.lock().unwrap().asked.is_empty());
    // the token is not shown
    let (_, v) = up.call("GET", "/api/settings", Value::Null).await;
    assert_eq!(v["confluence_api_token_set"], true);
    assert!(!v.to_string().contains("\"pat\""), "{v}");
}

#[test]
fn addresses_of_pages() {
    let base = "https://wiki.example.com/confluence";
    let r = |p: &str| page_ref(&format!("{base}{p}"), base).ok();
    let id = |n: &str| Some(PageRef::Id(n.into()));
    assert_eq!(page_ref(" 123 ", base).ok(), id("123"));
    assert_eq!(r("/pages/viewpage.action?pageId=12&x=1#Top"), id("12"));
    assert_eq!(r("/spaces/SPEC/pages/456/A+title"), id("456"));
    assert_eq!(r("/x/AQAB"), id("65537"));
    let title = PageRef::Title {
        space: "~tess".into(),
        title: "Ödeme & iade".into(),
    };
    assert_eq!(r("/display/~tess/%C3%96deme+%26+iade"), Some(title));
    assert_eq!(r("/dashboard.action"), None);
    assert_eq!(r("-other/display/A/B"), None);
    for other in [
        "https://evil.example.com/confluence/x/AQAB",
        "http://wiki.example.com/confluence/x/AQAB",
        "https://wiki.example.com/x/AQAB",
        "",
    ] {
        assert!(page_ref(other, base).is_err(), "{other}");
    }
}

#[test]
fn a_page_is_read_as_headings_paragraphs_and_tables() {
    let html = r#"<div class="toc-macro"><ul><li>1. Login</li></ul></div>
      <h2 id="a">1. <span>Login</span></h2><p>The user must<br/>log in&nbsp;with <b>SSO</b>.</p>
      <ul><li>First</li><li><p>Second</p><ul><li>Inner</li></ul></li></ul>
      <style>p { x }</style><!-- <p>no</p> -->
      <table><tr><td>a</td><td><table><tr><td>b</td><td>c</td></tr></table></td></tr></table>
      <ac:structured-macro ac:name="code"><ac:parameter ac:name="title">T</ac:parameter><ac:plain-text-body><![CDATA[if a < b]]></ac:plain-text-body></ac:structured-macro>"#;
    let p = |t: &str| Block::Para(t.into());
    let item = |t: &str| Block::Item(t.into());
    assert_eq!(
        html_blocks(html),
        [
            Block::Heading("1. Login".into()),
            p("The user must log in with SSO."),
            item("First"),
            item("Second"),
            item("Inner"),
            p("a b c"),
            p("if a < b"),
        ]
    );
    // a line break does not cut a sentence, but separates numbered items
    let one = html_blocks("<p>REQ-1 The user shall log in<br/>within 5 seconds.<br/>REQ-2 The user shall log out.</p>");
    let found: Vec<String> = requirements(&one)
        .reqs
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(
        found,
        [
            "The user shall log in within 5 seconds.",
            "The user shall log out."
        ]
    );
}
