//! Who may use a server others can reach, and the backup of everything the app keeps.
use std::path::PathBuf;
use std::sync::Arc;

use jira_test_assistant::config::Settings;
use jira_test_assistant::secrets::{MemorySecrets, SecretStore};
use jira_test_assistant::server::{router, App};
use jira_test_assistant::store::Store;
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::{json, Value};

/// A folder of its own for each test, removed at the end.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("jta-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn up(app: App) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    let r = router(Arc::new(app));
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    format!("http://{a}")
}

fn app(store: &Arc<Store>) -> App {
    App::new(Settings::demo(), store.clone(), None).unwrap()
}

fn http() -> reqwest::Client {
    jira_test_assistant::http::client()
}

async fn get(url: String) -> Value {
    http().get(url).send().await.unwrap().json().await.unwrap()
}

async fn send(m: &str, url: String, body: Value) -> (u16, Value) {
    let r = http().request(m.parse().unwrap(), url).json(&body);
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_password_protects_everything() {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let a = app(&store).with_password("correct horse", false).unwrap();
    let base = up(a).await;
    let c = http();
    // the page asks for the password; nothing else is told
    let r = c.get(&base).send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.text().await.unwrap().contains("current-password"));
    for path in ["/api/config", "/api/projects", "/api/backup", "/i18n/tr.js"] {
        let r = c.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(r.status(), 401, "{path}");
        assert_eq!(r.headers()["x-sign-in"], "1");
    }
    let body = json!({"pin": {"key": "SHOP", "name": "", "pinned": true}});
    assert_eq!(
        send("PUT", format!("{base}/api/prefs"), body.clone())
            .await
            .0,
        401
    );
    assert_eq!(store.get_setting("project_prefs").unwrap(), None);

    let sign_in = |p: &str| {
        c.post(format!("{base}/api/sign-in"))
            .json(&json!({ "password": p }))
            .send()
    };
    let r = sign_in("correct horsf").await.unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.headers().get(SET_COOKIE).is_none());
    let r = sign_in("correct horse").await.unwrap();
    let cookie = r.headers()[SET_COOKIE].to_str().unwrap().to_string();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
    assert!(!cookie.contains("Secure"), "plain http: {cookie}");
    let cookie = cookie.split(';').next().unwrap().to_string();
    let with = |cookie: String| {
        c.get(format!("{base}/api/config"))
            .header(COOKIE, format!("other=1; {cookie}"))
            .send()
    };
    let r = with(cookie.clone()).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["signed_in"], true);
    // a made-up session, and the kept digest used as one
    assert_eq!(with("jta_session=abc".into()).await.unwrap().status(), 401);
    let kept = store.get_setting("access_sessions").unwrap().unwrap();
    let id = kept.as_object().unwrap().keys().next().unwrap().clone();
    assert!(!cookie.contains(&id));
    let r = with(format!("jta_session={id}")).await.unwrap();
    assert_eq!(r.status(), 401);
    // scripts send the password itself
    let r = c
        .get(format!("{base}/api/config"))
        .bearer_auth("correct horse");
    assert_eq!(r.send().await.unwrap().status(), 200);

    // another password ends every session
    let other = up(app(&store).with_password("battery staple", false).unwrap()).await;
    let r = c.get(format!("{other}/api/config")).header(COOKIE, &cookie);
    assert_eq!(r.send().await.unwrap().status(), 401);

    // signed out: the cookie is worth nothing, also when it was copied
    let r = c.post(format!("{base}/api/sign-out"));
    let r = r.header(COOKIE, &cookie).send().await.unwrap();
    assert!(r.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(with(cookie).await.unwrap().status(), 401);
}

#[tokio::test]
async fn when_a_password_is_asked() {
    let store = Arc::new(Store::open(":memory:").unwrap());
    let status = |setting: &'static str, local: bool| {
        let store = store.clone();
        async move {
            let base = up(app(&store).with_password(setting, local).unwrap()).await;
            http().get(base).send().await.unwrap().status().as_u16()
        }
    };
    assert_eq!(status("", true).await, 200, "this computer only");
    assert_eq!(store.get_setting("access_password").unwrap(), None);
    assert_eq!(status("off", false).await, 200);
    assert_eq!(status("long enough", true).await, 401);
    // others can reach it and nothing was set: a password is made, and stays the same
    assert_eq!(status("", false).await, 401);
    let made = store.get_setting("access_password").unwrap().unwrap();
    assert!(made.as_str().unwrap().len() >= 16);
    let base = up(app(&store).with_password("", false).unwrap()).await;
    assert_eq!(
        store.get_setting("access_password").unwrap(),
        Some(made.clone())
    );
    let r = http().get(base).bearer_auth(made.as_str().unwrap());
    assert_eq!(r.send().await.unwrap().status(), 200);
    assert!(app(&store).with_password("short", false).is_err());
}

async fn download(base: &str) -> Vec<u8> {
    let r = http().get(format!("{base}/api/backup")).send().await;
    let r = r.unwrap();
    assert_eq!(r.status(), 200);
    let name = r.headers()["content-disposition"].to_str().unwrap();
    assert!(name.contains("jira-test-assistant-backup-20"), "{name}");
    let size: usize = r.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let b = r.bytes().await.unwrap().to_vec();
    assert_eq!(b.len(), size);
    b
}

async fn check(base: &str, file: Vec<u8>) -> (u16, Value) {
    let r = http().post(format!("{base}/api/backup/check")).body(file);
    let r = r.send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

fn contains(all: &[u8], part: &str) -> bool {
    all.windows(part.len()).any(|w| w == part.as_bytes())
}

/// A server with data and tokens, in `dir`.
async fn with_data(dir: &Dir) -> (Arc<Store>, String) {
    let store = Arc::new(Store::open(&dir.file("a.db")).unwrap());
    let base = up(app(&store).with_password("", true).unwrap()).await;
    let pin = json!({"pin": {"key": "SHOP", "name": "Shop", "pinned": true}});
    send("PUT", format!("{base}/api/prefs"), pin).await;
    let r = send(
        "POST",
        format!("{base}/api/projects/SHOP/analyze"),
        json!({}),
    )
    .await;
    assert_eq!(r.0, 200);
    let s = json!({"jira_base_url": "https://jira.example.com", "jira_api_token": "jira-secret-1",
                   "ai_base_url": "https://ai.example.com/v1", "ai_api_key": "ai-secret-1"});
    let r = send("PUT", format!("{base}/api/settings"), s).await;
    assert_eq!(r.0, 200, "{r:?}");
    let run = json!({"status": "PASS", "steps": []});
    store
        .put_run_result("SHOP", "SHOP-401", "SHOP-101", &run)
        .unwrap();
    (store, base)
}

#[tokio::test]
async fn a_backup_moves_everything_except_tokens() {
    let (d1, d2) = (Dir::new("from"), Dir::new("to"));
    let (store, base) = with_data(&d1).await;
    let file = download(&base).await;
    assert!(!contains(&file, "jira-secret-1") && !contains(&file, "ai-secret-1"));
    assert!(contains(&file, "https://jira.example.com"));
    // nothing is left next to the database
    assert_eq!(d1.names(), ["a.db"]);

    // left by an app that was stopped in the middle, and files of another database
    for n in ["b-backup-1.tmp", "c-backup-1.tmp", "c-before-restore-1.db"] {
        std::fs::write(d2.file(n), "x").unwrap();
    }
    // another computer, with data, tokens and a password of its own
    let there = Arc::new(Store::open(&d2.file("b.db")).unwrap());
    let a = app(&there)
        .with_password("its own password", false)
        .unwrap();
    there.put_setting("team", &json!([{"id": "old"}])).unwrap();
    there.set_ncr_mark("OLD", "OLD-1", Some("ok")).unwrap();
    drop(a);
    let to = up(app(&there)).await;
    let s = json!({"jira_base_url": "https://jira.example.com/", "jira_api_token": "jira-secret-2",
                   "ai_base_url": "https://other.example.com/v1", "ai_api_key": "ai-secret-2"});
    assert_eq!(send("PUT", format!("{to}/api/settings"), s).await.0, 200);
    there
        .put_setting("access_sessions", &json!({"x": 1}))
        .unwrap();

    let (code, v) = check(&to, file.clone()).await;
    assert_eq!(code, 200, "{v}");
    let b = &v["backup"];
    assert_eq!(b["projects"], json!(["SHOP"]));
    assert_eq!((&b["analyses"], &b["not_sent"]), (&json!(1), &json!(1)));
    assert_eq!(b["info"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["tokens_go"], json!(["ai_api_key"]));
    // nothing changed yet
    assert_eq!(there.ncr_marks("OLD").unwrap().len(), 1);
    // not the file that was checked
    let (code, _) = send(
        "POST",
        format!("{to}/api/backup/restore"),
        json!({"id": "1"}),
    )
    .await;
    assert_eq!(code, 409);

    let (_, v) = check(&to, file.clone()).await;
    let id = json!({"id": v["id"]});
    let (code, r) = send("POST", format!("{to}/api/backup/restore"), id.clone()).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["tokens_missing"], json!(["ai_api_key"]));
    assert_eq!(there.ncr_marks("OLD").unwrap().len(), 0);
    assert_eq!(there.get_setting("team").unwrap(), None);
    assert_eq!(
        there.unsent_runs("SHOP").unwrap(),
        [("SHOP-401".to_string(), 1)]
    );
    let (was, is) = (
        store.history("SHOP", 9).unwrap(),
        there.history("SHOP", 9).unwrap(),
    );
    assert_eq!(was, is);
    assert_eq!(
        store.list_drafts("SHOP", None).unwrap().len(),
        there.list_drafts("SHOP", None).unwrap().len()
    );
    // the Jira token stays: the same server. The one of another AI server does not go to this one
    let s = there.get_setting("ui_settings").unwrap().unwrap();
    assert_eq!(s["jira_api_token"], "jira-secret-2");
    assert_eq!(s["ai_base_url"], "https://ai.example.com/v1");
    assert!(s["ai_api_key"].is_null());
    let view = get(format!("{to}/api/settings")).await;
    assert_eq!(view["ai_base_url"], "https://ai.example.com/v1");
    // who may use this server is its own matter
    assert_eq!(
        there.get_setting("access_sessions").unwrap(),
        Some(json!({"x": 1}))
    );
    // the restore cannot be repeated by a second click
    let (code, _) = send("POST", format!("{to}/api/backup/restore"), id).await;
    assert_eq!(code, 409);

    // what was there is kept in a file, which can be restored
    let copy = r["copy"].as_str().unwrap();
    assert!(d2.names().iter().any(|n| copy.ends_with(n.as_str())));
    let names = d2.names();
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(names[0].starts_with("b-before-restore-20"), "{names:?}");
    assert_eq!(names[2..], ["c-backup-1.tmp", "c-before-restore-1.db"]);
    let old = std::fs::read(copy).unwrap();
    assert!(!contains(&old, "ai-secret-2"));
    let (_, v) = check(&to, old).await;
    let r = send(
        "POST",
        format!("{to}/api/backup/restore"),
        json!({"id": v["id"]}),
    )
    .await;
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(there.ncr_marks("OLD").unwrap().len(), 1);
}

#[tokio::test]
async fn other_files_are_refused() {
    let d = Dir::new("refused");
    let (_, base) = with_data(&d).await;
    let good = download(&base).await;
    let why = |r: (u16, Value)| {
        assert_eq!(r.0, 400, "{r:?}");
        r.1["detail"].as_str().unwrap().to_string()
    };
    assert!(why(check(&base, b"hello".to_vec()).await).contains("not a backup"));
    // cut off in the middle
    assert!(why(check(&base, good[..good.len() / 2].to_vec()).await).contains("damaged"));
    // another program's database
    let f = d.file("other.db");
    let db = rusqlite::Connection::open(&f).unwrap();
    db.execute_batch("CREATE TABLE x(a); INSERT INTO x VALUES (1)")
        .unwrap();
    drop(db);
    assert!(why(check(&base, std::fs::read(&f).unwrap()).await).contains("not a backup"));
    // the app's own database is not a backup: it holds tokens
    let own = std::fs::read(d.file("a.db")).unwrap();
    assert!(why(check(&base, own).await).contains("not a backup"));
    // of a newer version, or with something added
    let f = d.file("changed.db");
    let change = |sql: &str| {
        std::fs::write(&f, &good).unwrap();
        let db = rusqlite::Connection::open(&f).unwrap();
        db.execute_batch(sql).unwrap();
        drop(db);
        std::fs::read(&f).unwrap()
    };
    let newer = change(
        "UPDATE settings SET value = json_set(value, '$.version', '99.0.0') WHERE key = 'backup_info'",
    );
    assert!(why(check(&base, newer).await).contains("Update the app first"));
    let trigger = change("CREATE TRIGGER t AFTER INSERT ON drafts BEGIN DELETE FROM settings; END");
    assert!(why(check(&base, trigger).await).contains("not a backup"));
    // of an earlier version: a table and a column are missing
    let older = change("DROP TABLE run_results; ALTER TABLE jira_log DROP COLUMN undo");
    let (code, v) = check(&base, older).await;
    assert_eq!((code, &v["backup"]["not_sent"]), (200, &json!(0)));
    let r = send(
        "POST",
        format!("{base}/api/backup/restore"),
        json!({"id": v["id"]}),
    )
    .await;
    assert_eq!(r.0, 200, "{r:?}");
}

#[tokio::test]
async fn tokens_in_the_credential_manager_follow_the_same_rule() {
    let (d1, d2) = (Dir::new("cred1"), Dir::new("cred2"));
    let (_, base) = with_data(&d1).await;
    let file = download(&base).await;
    let there = Arc::new(Store::open(&d2.file("b.db")).unwrap());
    let sec = Arc::new(MemorySecrets::default());
    let to = up(app(&there).with_secrets(sec.clone()).unwrap()).await;
    let s = json!({"jira_base_url": "https://elsewhere.example.com", "jira_api_token": "j",
                   "ai_base_url": "https://ai.example.com/v1", "ai_api_key": "a"});
    assert_eq!(send("PUT", format!("{to}/api/settings"), s).await.0, 200);
    let (_, v) = check(&to, file).await;
    let r = send(
        "POST",
        format!("{to}/api/backup/restore"),
        json!({"id": v["id"]}),
    )
    .await;
    assert_eq!(r.1["tokens_missing"], json!(["jira_api_token"]));
    assert_eq!(sec.get("jira_api_token").unwrap(), None);
    assert_eq!(sec.get("ai_api_key").unwrap().as_deref(), Some("a"));
}
