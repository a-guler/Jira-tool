//! What is in work in a project, for its overview: sprints, releases and documents, each read by
//! itself so that one part is not waited for by the others; where a document stands; and the
//! tasks that run in the background, of all projects.
use super::*;
use crate::steps::Results;

/// Ended tasks are listed for so many seconds.
const ENDED_FOR: i64 = 60 * 60;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{key}/work/sprints", get(sprints))
        .route("/api/projects/{key}/work/releases", get(releases))
        .route("/api/projects/{key}/work/documents", get(documents))
        .route("/api/projects/{key}/work/finished", get(finished))
        .route("/api/projects/{key}/documents/search", get(find_text))
        .route("/api/projects/{key}/other-drafts", get(other_drafts))
        .route("/api/projects/{key}/questions", get(questions))
        .route("/api/projects/{key}/documents/{kind}/{id}", get(document))
        .route("/api/projects/{key}/standards/{id}/fits", post(fits))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/cancel", post(cancel_job))
}

/// What was kept under `key` for a few minutes, unless the app changed something in Jira or read
/// it anew since.
fn kept(app: &App, key: &str) -> Option<Value> {
    let now = app.get().jira.changes();
    let all = app.lead_cache.locked();
    let (at, v) = all.get(key)?;
    let fresh = at.elapsed().as_secs() < LEAD_CACHE_SECS && v["changes"] == now;
    fresh.then(|| v["v"].clone())
}

/// Keep `v`, read when Jira had seen `changes` changes.
fn keep(app: &App, key: String, changes: u64, v: &Value) {
    let v = json!({"changes": changes, "v": v});
    app.lead_cache.locked().insert(key, (Instant::now(), v));
}

fn unread(e: &anyhow::Error) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, jira_error_text(e))
}

/// The active sprints of the project.
async fn sprints(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let at = format!("work:sprints:{key}");
    if let Some(v) = kept(&app, &at) {
        return Ok(Json(v));
    }
    let a = app.get();
    let changes = a.jira.changes();
    let mut v = a
        .sprints_in_work(&key, crate::dates::today())
        .await
        .map_err(|e| unread(&e))?;
    v["read_at"] = json!(crate::dates::stamp_exact());
    if v["unread"] != true {
        keep(&app, at, changes, &v);
    }
    Ok(Json(v))
}

/// The open releases of the project: those the Portfolio reads, and the names of the others.
async fn releases(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let at = format!("work:releases:{key}");
    if let Some(v) = kept(&app, &at) {
        return Ok(Json(v));
    }
    let a = app.get();
    let changes = a.jira.changes();
    {
        // what the Portfolio keeps does not know of changes in Jira
        let mut all = app.lead_cache.locked();
        let old = all.get(&at).is_some_and(|(_, v)| v["changes"] != changes);
        if old {
            let of = format!("releases:{key}:");
            all.retain(|k, _| !k.starts_with(&of));
        }
    }
    let read = lead_data_of(&app, "releases", vec![key.clone()], false).await;
    if let Some(e) = read["errors"][0]["error"].as_str() {
        return Err(ApiError(StatusCode::BAD_GATEWAY, e.into()));
    }
    let today = crate::dates::today();
    let mut rows = vec![];
    for r in read["releases"].as_array().into_iter().flatten() {
        let name = r["version"].as_str().unwrap_or_default();
        let signed = !app.store.signoffs(&key, name, false)?.is_empty();
        rows.push(crate::in_work::release_row(r, signed, today));
    }
    let more = a.other_releases(&key, &rows).await.unwrap_or_else(|e| {
        tracing::warn!("versions of {key} not read: {e:#}");
        vec![]
    });
    let v = json!({
        "releases": rows, "more": more, "days": read["days"], "read_at": read["read_at"],
        // the last good copy is shown when Jira does not answer
        "stale": read["stale"][0],
    });
    if read["stale"].as_array().is_none_or(Vec::is_empty) {
        keep(&app, at, changes, &v);
    }
    Ok(Json(v))
}

/// The sprints that ended and the versions that were released last, with how they were signed off.
async fn finished(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let at = format!("work:finished:{key}");
    let with_signoffs = |mut v: Value| -> ApiResult<Json<Value>> {
        // a sign-off is recorded in the app: it is never older than now
        for r in v["releases"].as_array_mut().into_iter().flatten() {
            let name = r["name"].as_str().unwrap_or_default();
            r["signed"] = json!(app.store.signoffs(&key, name, false)?.first());
        }
        Ok(Json(v))
    };
    if let Some(v) = kept(&app, &at) {
        return with_signoffs(v);
    }
    let a = app.get();
    let changes = a.jira.changes();
    let today = crate::dates::today();
    let most = crate::in_work::MOST_FINISHED;
    let (sprints, releases) = tokio::join!(
        a.finished_sprints(&key, today),
        a.finished_releases(&key, most, today)
    );
    let (read, more) = releases.map_err(|e| unread(&e))?;
    let rows = read.iter();
    let rows: Vec<Value> = rows
        .map(|r| crate::in_work::release_row(r, true, today))
        .collect();
    let v = json!({
        "sprints": sprints.map_err(|e| unread(&e))?, "releases": rows, "more": more,
        "read_at": crate::dates::stamp_exact(),
    });
    keep(&app, at, changes, &v);
    with_signoffs(v)
}

#[derive(Deserialize)]
struct Words {
    #[serde(default)]
    q: String,
}

/// The requirements and clauses with these words, in all documents of the project.
async fn find_text(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<Words>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let today = crate::dates::today();
    Ok(Json(a.search_documents(&key, &q.q, today)?))
}

/// The drafts of specifications and missing stories, for the list of all drafts.
async fn other_drafts(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().other_drafts(&key)?))
}

/// The open questions of the documents.
async fn questions(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().document_questions(&key)?))
}

/// The last results of these tests: kept for a few minutes, as the pages of documents ask for
/// them after every change.
pub(super) async fn results(app: &App, key: &str, tests: Vec<String>) -> Results {
    let at = format!("work:results:{key}");
    let known = kept(app, &at).and_then(|v| serde_json::from_value::<Results>(v).ok());
    if let Some(r) = known.filter(|r| tests.iter().all(|t| r.asked.contains(t))) {
        return r;
    }
    let a = app.get();
    let changes = a.jira.changes();
    let r = a.results_of(key, &tests).await;
    if !tests.is_empty() && r.note.is_none() {
        keep(app, at, changes, &json!(r));
    }
    r
}

/// The specifications and standards in work, with the step each one is at.
async fn documents(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let a = app.get();
    let today = crate::dates::today();
    let r = results(&app, &key, a.document_tests(&key, today)?).await;
    Ok(Json(a.documents_view(&key, &r, today)?))
}

/// Where one document stands: `kind` is "spec" or "standard".
async fn document(
    State(app): State<AppState>,
    Path((key, kind, id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let r = results(&app, &key, a.tests_of_document(&key, &kind, &id)?).await;
    let v = a.document_view(&key, &kind, &id, &r)?;
    let gone = || ApiError(StatusCode::NOT_FOUND, "no such document".into());
    Ok(Json(v.ok_or_else(gone)?))
}

#[derive(Deserialize)]
struct FitsBody {
    item: u32,
}

/// The tests of a clause that was changed still check it.
async fn fits(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<FitsBody>,
) -> ApiResult<Json<Value>> {
    let n = app.get().store.tests_fit(&key, &id, b.item)?;
    Ok(Json(json!({"ok": true, "tests": n})))
}

/// The document a task works on, by its name.
fn about(a: &Analyzer, job: &str, project: &str, about: &str) -> String {
    let name = match job {
        "standards" | "library" => a.store.the_standard(about).ok().map(|s| s.name),
        "specs" => a.spec_doc(project, about).ok().and_then(|d| {
            let name = d["name"].as_str();
            name.map(String::from)
        }),
        _ => None,
    };
    name.unwrap_or_else(|| match job {
        // the file, while it is read
        "library" => about.to_string(),
        _ => String::new(),
    })
}

/// All tasks in the background: those that run, and those that ended a short time ago.
async fn jobs(State(app): State<AppState>) -> Json<Value> {
    let a = app.get();
    let all: Vec<(String, crate::progress::Snapshot, u64)> = {
        let jobs = app.jobs.locked();
        let of = jobs.iter().map(|(k, t)| (k.clone(), t.snapshot(), t.job()));
        of.collect()
    };
    let now = jiff::Timestamp::now();
    let (mut running, mut ended) = (vec![], vec![]);
    for (at, s, number) in all {
        let (job, project) = at.split_once(':').unwrap_or(("analysis", &at));
        let Some((name, tab)) = crate::notices::job_name(job) else {
            continue;
        };
        let mut v = json!({
            "job": at, "id": number, "kind": job, "project": project, "name": name, "tab": tab,
            "about": about(&a, job, project, &s.about), "on": s.about, "state": s.state,
            "stage": s.stage_label, "done": s.done, "total": s.total, "eta_s": s.eta_s,
            "elapsed_s": s.elapsed_s, "error": s.error, "automatic": s.automatic,
        });
        if s.state == JobState::Running {
            running.push((s.started_at, v));
            continue;
        }
        let since = crate::dates::time(&s.started_at).map(|t| now.duration_since(t).as_secs());
        let ago = since.unwrap_or(0) - s.elapsed_s as i64;
        if ago <= ENDED_FOR {
            v["ago_s"] = json!(ago.max(0));
            ended.push((ago, v));
        }
    }
    running.sort_by(|a, b| a.0.cmp(&b.0));
    ended.sort_by_key(|e| e.0);
    let values = |l: Vec<(String, Value)>| l.into_iter().map(|x| x.1).collect::<Vec<_>>();
    Json(json!({
        "running": values(running),
        "ended": ended.into_iter().map(|x| x.1).take(5).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
struct CancelBody {
    job: String,
}

async fn cancel_job(State(app): State<AppState>, Json(b): Json<CancelBody>) -> Json<Value> {
    let t = app.jobs.locked().get(&b.job).cloned();
    if let Some(t) = t.filter(|t| t.running()) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}
