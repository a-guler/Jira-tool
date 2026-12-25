//! Whether the app works as it should (`crate::diagnostics`): the last tasks, a check of all
//! connections, and a report for the developer.
use super::*;
use crate::diagnostics::plain::Names;
use crate::diagnostics::report::{report, Options, Source};
use crate::diagnostics::{self, log};

/// The last check of the connections: `{at, parts: [{name, ok, message, lines}]}`.
const CHECK_KEY: &str = "diagnostics:check";
const OF_PROJECT: &str = "Settings for the current project";
/// Lines of the log on the page.
const SHOWN: usize = 500;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/diagnostics", get(view).delete(clear))
        .route("/api/diagnostics/detailed", put(detailed))
        .route("/api/diagnostics/check", post(check))
        .route("/api/diagnostics/results", get(results))
        .route("/api/diagnostics/log", get(lines))
        .route("/api/diagnostics/report", post(make_report))
        .route("/api/diagnostics/page", post(page_error))
}

async fn view(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let mut v = diagnostics::view(&app.store)?;
    v["check"] = app.store.get_setting(CHECK_KEY)?.unwrap_or_default();
    Ok(Json(v))
}

async fn clear(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    diagnostics::clear(&app.store)?;
    app.store.put_setting(CHECK_KEY, &Value::Null)?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

async fn detailed(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(b): Json<Switch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    diagnostics::record_details(&app.store, b.on)?;
    Ok(Json(json!({ "detailed": b.on })))
}

#[derive(Deserialize)]
struct Which {
    id: u64,
}

/// How each result of a comparison came about.
async fn results(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Which>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (id, mut trails) = diagnostics::trails(&app.store)?;
    if id != q.id {
        trails.clear();
    }
    let paths = diagnostics::paths(&trails).into_iter();
    let paths: Vec<Value> = paths.map(|(p, n)| json!({"path": p, "n": n})).collect();
    Ok(Json(json!({ "paths": paths, "results": trails })))
}

/// What was written down of late, the last line first.
async fn lines(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let all = log::lines();
    let last: Vec<&log::Line> = all.iter().rev().take(SHOWN).collect();
    Ok(Json(json!({ "lines": last, "total": all.len() })))
}

/// The project that is open on the page.
#[derive(Deserialize)]
struct Open {
    #[serde(default)]
    project: String,
}

/// Try every connection with the saved settings.
async fn check(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(open): Json<Open>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let a = app.get();
    let saved = || Json(SettingsPatch::default());
    let (st, h) = (|| State(app.clone()), || headers.clone());
    let project = open.project;
    let of_project = Query(JiraCheckQuery {
        project: project.clone(),
    });
    let (jira_on, ai_on) = (
        crate::settings::jira_configured(&a.s),
        crate::settings::ai_configured(&a.s),
    );
    let (jira, project_check, ai, embedding, confluence) = tokio::join!(
        when(jira_on, test_jira(st(), h(), saved())),
        when(
            jira_on && !project.is_empty(),
            jira_check(st(), h(), of_project, saved())
        ),
        when(ai_on, test_ai(st(), h(), saved())),
        when(a.embedder.is_some(), test_embedding(st(), h(), saved())),
        when(
            !crate::confluence::base_of(&a.s).is_empty(),
            test_confluence(st(), h(), saved())
        ),
    );
    let parts = [
        part("Jira", jira),
        match jira_on && project.is_empty() {
            true => json!({ "name": OF_PROJECT, "ok": null, "message": "No project is open." }),
            false => part(OF_PROJECT, project_check.map(|r| r.map(of_check))),
        },
        part("AI server", ai),
        part("Embedding model", embedding),
        part("Confluence", confluence),
    ];
    let v = json!({ "at": crate::dates::stamp(), "project": project, "parts": parts });
    app.store.put_setting(CHECK_KEY, &v)?;
    Ok(Json(v))
}

type Answer = ApiResult<Json<Value>>;

async fn when(on: bool, work: impl std::future::Future<Output = Answer>) -> Option<Answer> {
    match on {
        true => Some(work.await),
        false => None,
    }
}

/// One line of the check; `ok` is null for what is not set up.
fn part(name: &str, r: Option<Answer>) -> Value {
    match r {
        None => json!({ "name": name, "ok": null, "message": "Not set up." }),
        Some(Err(e)) => json!({ "name": name, "ok": false, "message": e.1 }),
        Some(Ok(Json(v))) => {
            json!({ "name": name, "ok": v["ok"], "message": v["message"], "lines": v["lines"] })
        }
    }
}

/// The check of a project in short: what is wrong, or that nothing is.
fn of_check(Json(v): Json<Value>) -> Json<Value> {
    if v["ok"] != true {
        return Json(v);
    }
    let groups = v["groups"].as_array().into_iter().flatten();
    let rows: Vec<&Value> = groups
        .flat_map(|g| g["rows"].as_array().into_iter().flatten())
        .collect();
    let of = |state: &str| rows.iter().filter(|r| r["state"] == state).count();
    let (bad, warn) = (of("bad"), of("warn"));
    let wrong = rows
        .iter()
        .filter(|r| r["state"] == "bad" || r["state"] == "warn");
    let told = |r: &&Value| {
        let of = |f: &str| r[f].as_str().unwrap_or_default().to_string();
        let mark = if r["state"] == "bad" { "✕" } else { "⚠" };
        // a field that is needed has a type and a name of its own
        let about = ["name", "type", "field", "text"].map(of);
        let about: Vec<String> = about.into_iter().filter(|x| !x.is_empty()).collect();
        format!("{mark} {}", about.join(": "))
    };
    Json(json!({
        "ok": bad == 0,
        "message": match bad + warn {
            0 => format!("Everything the app needs was found ({} checks).", rows.len()),
            n => format!("{n} of {} checks need attention.", rows.len()),
        },
        "lines": wrong.map(told).collect::<Vec<_>>(),
    }))
}

/// What the user's projects are called: none of it may be in a report.
fn names(app: &App) -> Vec<String> {
    let prefs = app.prefs();
    let mut all: Vec<String> = prefs.last.into_iter().collect();
    for p in prefs.pinned {
        all.extend([p.key, p.name]);
    }
    let map = app.get().portfolio_map(&portfolio::followed(app));
    for i in map.unwrap_or_default().items {
        all.extend([i.id, i.name, i.customer, i.family]);
        all.extend(i.components);
    }
    all.extend(app.get().s.mask_words.iter().map(|w| w.text.clone()));
    all.sort_unstable();
    all.dedup();
    all
}

async fn make_report(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(o): Json<Options>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let a = app.get();
    let runs = diagnostics::runs(&app.store)?;
    let models = a.s.models_in_use().into_iter();
    let mut names = names(&app);
    names.extend(runs.iter().map(|r| r.project.clone()));
    let map = a.portfolio_map(&portfolio::followed(&app))?;
    let of = Source {
        s: &a.s,
        map: &map,
        app: match app.updater.is_some() {
            true => "Desktop app",
            false => "Server",
        },
        language: &app.prefs().lang,
        trails: diagnostics::trails(&app.store)?,
        runs,
        lines: log::lines(),
        check: app.store.get_setting(CHECK_KEY)?.unwrap_or_default(),
        answers: a.ai.meter().map_or(json!({}), |m| m.answers.view()),
        adapted: models.map(|(_, m)| a.ai.adapted(&m)).collect(),
        names: Names::of(&names),
    };
    Ok(Json(json!({ "text": report(&of, &o) })))
}

#[derive(Deserialize)]
struct PageError {
    text: String,
    /// "line 123"
    #[serde(default)]
    at: String,
}

/// Something went wrong in the page.
async fn page_error(Json(b): Json<PageError>) -> StatusCode {
    let clip = |t: &str, n: usize| t.chars().take(n).collect::<String>();
    let of_a_name = |c: &char| c.is_ascii_alphanumeric() || " _.$<>:".contains(*c);
    let at: String = b.at.chars().filter(of_a_name).take(60).collect();
    let place = format!("page {at}");
    tracing::error!(place = place.trim(), "{}", clip(&b.text, 500));
    StatusCode::NO_CONTENT
}
