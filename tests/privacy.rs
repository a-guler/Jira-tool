//! What leaves the computer: names stay here and come back in the answer, for the AI and the
//! embedding model alike; requests are listed; and whether a model reads pictures is tried out.
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};

use jira_test_assistant::ai::complete_json;
use jira_test_assistant::config::{ApiStyle, Settings};
use jira_test_assistant::http::client;
use jira_test_assistant::models::ProjectBrief;
use jira_test_assistant::pictures;
use jira_test_assistant::privacy::{about, About, MaskWord};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;

type Seen = Arc<Mutex<Vec<(String, Value)>>>;
type Answer = Arc<dyn Fn(&str, &Value) -> Response + Send + Sync>;

async fn listen(r: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    url
}

async fn server(f: impl Fn(&str, &Value) -> Response + Send + Sync + 'static) -> (String, Seen) {
    async fn handle(
        State((seen, f)): State<(Seen, Answer)>,
        uri: Uri,
        Json(body): Json<Value>,
    ) -> Response {
        let r = f(uri.path(), &body);
        seen.lock().unwrap().push((uri.path().into(), body));
        r
    }
    let seen: Seen = Default::default();
    let state = (seen.clone(), Arc::new(f) as Answer);
    let r = Router::new().fallback(handle).with_state(state);
    (listen(r).await, seen)
}

fn settings(url: &str) -> Settings {
    let mut s = Settings::demo();
    s.demo_mode = false;
    s.ai_base_url = url.into();
    s.ai_model = "m".into();
    s
}

async fn app(s: Settings) -> (Arc<App>, Arc<Store>, String) {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let a = Arc::new(App::new(s, store.clone(), None).unwrap());
    (a.clone(), store, listen(router(a)).await)
}

fn chat(text: &str) -> Response {
    Json(json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}]}))
        .into_response()
}

fn word(text: &str, kind: &str) -> MaskWord {
    MaskWord {
        text: text.into(),
        kind: kind.into(),
    }
}

#[tokio::test]
async fn names_stay_here_and_come_back_in_the_answer() {
    let (url, seen) = server(|path, b| {
        if path.ends_with("/embeddings") {
            let n = b["input"].as_array().unwrap().len();
            let one = |i| json!({"index": i, "embedding": [1.0, 0.5]});
            return Json(json!({"data": (0..n).map(one).collect::<Vec<_>>()})).into_response();
        }
        chat(r#"{"summary": "[CUSTOMER_1] orders [PROJECT_1]", "modules": ["Cart"]}"#)
    })
    .await;
    let mut s = settings(&url);
    s.mask_words = vec![word("Acme Naval", "customer"), word("Sea Fox", "project")];
    s.emb_model = "e".into();
    let (a, _, base) = app(s).await;
    let backends = a.get();
    let what = About {
        project: "SHOP".into(),
        source: "STD-1 · 5.2".into(),
    };
    let system = "The brief: ACME  NAVAL builds it. Clause 5.3.1.1 applies.";
    let user = "Sea Fox, contact ann@example.com, server 10.20.30.40. Clause 5.3.1.2 too.";
    let r: ProjectBrief = about(what, complete_json(backends.ai.as_ref(), system, user))
        .await
        .unwrap();
    assert_eq!(r.summary, "Acme Naval orders Sea Fox");
    let e = backends.embedder.as_ref().unwrap();
    e.embed(&["Acme Naval's Sea Fox at 10.20.30.40".into()])
        .await
        .unwrap();

    let sent = json!(*seen.lock().unwrap()).to_string();
    for hidden in ["Acme", "ACME", "Naval", "Sea Fox", "ann@", "10.20.30.40"] {
        assert!(!sent.contains(hidden), "{hidden} was sent: {sent}");
    }
    for kept in ["5.3.1.1", "5.3.1.2", "[CUSTOMER_1b]", "[PROJECT_1]"] {
        assert!(sent.contains(kept), "{kept} is missing: {sent}");
    }

    // the list says what was sent for which document
    let get = |path: String| async move { client().get(path).send().await.unwrap() };
    let list: Value = get(format!("{base}/api/privacy/sent"))
        .await
        .json()
        .await
        .unwrap();
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{list}");
    assert_eq!(items[0]["purpose"], "Similarity search");
    let first = &items[1];
    assert_eq!(
        (&first["purpose"], &first["project"], &first["source"]),
        (
            &json!("Project brief"),
            &json!("SHOP"),
            &json!("STD-1 · 5.2")
        )
    );
    assert_eq!(first["masked"]["words"], 2, "{first}");
    assert!(first["server"].as_str().unwrap().starts_with("127.0.0.1"));
    let id = first["id"].as_i64().unwrap();
    let text: Value = get(format!("{base}/api/privacy/sent/{id}"))
        .await
        .json()
        .await
        .unwrap();
    let text = text["text"].as_str().unwrap();
    assert!(text.contains("[CUSTOMER_1b]") && !text.contains("Naval"));
    let none = get(format!("{base}/api/privacy/sent?source=other")).await;
    assert_eq!(none.json::<Value>().await.unwrap()["items"], json!([]));

    let cleared = client().delete(format!("{base}/api/privacy/sent"));
    let r: Value = cleared.send().await.unwrap().json().await.unwrap();
    assert_eq!(r["removed"], 2);
}

#[tokio::test]
async fn the_preview_uses_the_settings_of_the_form() {
    let (_, _, base) = app(Settings::demo()).await;
    let ask = |settings: Value| {
        let body = json!({"text": "Acme at 10.0.0.7, see 4.2.1.3", "settings": settings});
        let r = client()
            .post(format!("{base}/api/privacy/preview"))
            .json(&body);
        async move { r.send().await.unwrap() }
    };
    let r: Value = ask(json!({"mask_words": [{"text": "Acme", "kind": "customer"}]}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r["masked"], "[CUSTOMER_1] at [IP_1], see 4.2.1.3", "{r}");
    let r: Value = ask(json!({"redact_pii": false}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r["masked"], "Acme at 10.0.0.7, see 4.2.1.3");
    let r = ask(json!({"mask_words": [{"text": "a", "kind": "customer"}]})).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

/// The colours of the picture in a request, as a model that sees it would name them.
fn looked_at(body: &Value) -> Option<Value> {
    fn find(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => match s.strip_prefix("data:image/png;base64,") {
                Some(d) => Some(d.to_string()),
                None => s.starts_with("iVBORw0KGgo").then(|| s.clone()),
            },
            Value::Array(a) => a.iter().find_map(find),
            Value::Object(o) => o.values().find_map(find),
            _ => None,
        }
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(find(body)?)
        .unwrap();
    let mut r = png::Decoder::new(std::io::Cursor::new(data))
        .read_info()
        .unwrap();
    let mut px = vec![0; r.output_buffer_size().unwrap()];
    let w = r.next_frame(&mut px).unwrap().width as usize;
    let name = |x: usize| {
        let at = (10 * w + x) * 3;
        match (px[at] > 128, px[at + 1] > 128, px[at + 2] > 128) {
            (true, false, false) => "Red",
            (false, true, false) => "Green",
            (false, false, true) => "Blue",
            (true, true, false) => "Yellow",
            (false, false, false) => "Black",
            _ => "White",
        }
    };
    let (left, middle, right) = (name(w / 6), name(w / 2), name(w * 5 / 6));
    Some(json!({"seen": true, "left": left, "middle": middle, "right": right}))
}

fn said(path: &str, v: &Value) -> Response {
    let text = v.to_string();
    if path.ends_with("/messages") {
        let content = json!([{"type": "text", "text": text}]);
        return Json(json!({"content": content, "stop_reason": "end_turn"})).into_response();
    }
    if path.ends_with("/responses") {
        let content = json!([{"type": "output_text", "text": text}]);
        let output = json!([{"type": "message", "content": content}]);
        return Json(json!({"status": "completed", "output": output})).into_response();
    }
    chat(&text)
}

#[tokio::test]
async fn a_model_that_reads_pictures_is_found_in_every_format() {
    for style in ["chat", "responses", "anthropic"] {
        let (url, seen) = server(move |path, b| {
            if style == "responses" && path.ends_with("/chat/completions") {
                let e = json!({"error": {"message": "Use v1/responses instead."}});
                return (StatusCode::NOT_FOUND, Json(e)).into_response();
            }
            said(path, &looked_at(b).unwrap_or(json!({"seen": false})))
        })
        .await;
        let mut s = settings(&url);
        s.ai_picture_model = "sees".into();
        if style == "anthropic" {
            s.ai_api_style = ApiStyle::Anthropic;
        }
        let (a, store, _) = app(s.clone()).await;
        let ai = a.get().ai.clone();
        assert_eq!(pictures::known(&store, ai.as_ref(), &s).unwrap(), None);
        assert!(
            pictures::readable(&store, ai.as_ref(), &s).await.unwrap(),
            "{style}"
        );
        let asked = seen.lock().unwrap().len();
        assert_eq!(seen.lock().unwrap()[asked - 1].1["model"], "sees");
        // the result is kept for this model only
        assert!(pictures::readable(&store, ai.as_ref(), &s).await.unwrap());
        assert_eq!(seen.lock().unwrap().len(), asked, "{style}: asked again");
        let mut other = s.clone();
        other.ai_base_url = "http://other.example".into();
        assert_eq!(pictures::known(&store, ai.as_ref(), &other).unwrap(), None);
    }
}

#[tokio::test]
async fn a_model_that_does_not_read_pictures() {
    // it refuses them, says so, guesses, or the server is not there
    let refuses = |_: &str, b: &Value| match looked_at(b) {
        Some(_) => {
            let e = json!({"error": {"message": "image input is not supported by this model"}});
            (StatusCode::BAD_REQUEST, Json(e)).into_response()
        }
        None => chat(r#"{"reply": "pong"}"#),
    };
    let unaware = |_: &str, _: &Value| chat(r#"{"seen": false}"#);
    let guesses = |_: &str, _: &Value| {
        chat(r#"{"seen": true, "left": "red", "middle": "red", "right": "red"}"#)
    };
    let all = [
        server(refuses).await.0,
        server(unaware).await.0,
        server(guesses).await.0,
    ];
    for url in all {
        let s = settings(&url);
        let (a, store, _) = app(s.clone()).await;
        let ai = a.get().ai.clone();
        assert!(!pictures::readable(&store, ai.as_ref(), &s).await.unwrap());
        assert_eq!(
            pictures::known(&store, ai.as_ref(), &s).unwrap(),
            Some(false)
        );
        let mut yes = s.clone();
        yes.ai_pictures = "yes".into();
        assert_eq!(
            pictures::known(&store, ai.as_ref(), &yes).unwrap(),
            Some(true)
        );
    }
    let s = settings("http://127.0.0.1:9");
    let (a, store, _) = app(s.clone()).await;
    let ai = a.get().ai.clone();
    assert!(pictures::readable(&store, ai.as_ref(), &s).await.is_err());
    assert_eq!(pictures::known(&store, ai.as_ref(), &s).unwrap(), None);
}
