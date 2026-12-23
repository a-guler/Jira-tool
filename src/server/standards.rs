//! Standards: the library of all projects, and what a project uses of it (`crate::standards`).
use axum::extract::DefaultBodyLimit;

use super::*;
use crate::progress::Stage;
use crate::standards::leftover::Going;
use crate::standards::work::{Wanted, Whole};
use crate::standards::{Correction, Missing, Scope, Sending, Way, Wrong, MAX_UPLOAD};

/// One standard is read at a time, for all projects.
const LIBRARY: &str = "library:";

fn job(key: &str) -> String {
    format!("standards:{key}")
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/standards",
            get(list)
                .post(import)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD + 4096)),
        )
        .route("/api/standards/sample", post(sample))
        .route("/api/standards/progress", get(reading))
        .route("/api/standards/cancel", post(cancel_reading))
        .route("/api/standards/{id}", get(view).delete(remove))
        .route("/api/standards/{id}/drafts", get(its_drafts))
        .route("/api/standards/{id}/reread", post(reread))
        .route("/api/standards/{id}/chapter", get(chapter))
        .route(
            "/api/standards/{id}/items/{item}",
            get(one_item).patch(correct),
        )
        .route(
            "/api/standards/{id}/items/{item}/table",
            get(table)
                .post(put_table)
                .layer(DefaultBodyLimit::max(crate::specs::MAX_UPLOAD + 4096)),
        )
        .route("/api/standards/{id}/page/{page}", get(page))
        .route("/api/standards/{id}/search", get(search))
        .route("/api/standards/{id}/sending", post(sending))
        .route("/api/standards/{id}/checked", post(checked))
        .route("/api/standards/{id}/shape", get(shape))
        .route("/api/standards/{id}/compare/{other}", get(compare))
        .route(
            "/api/projects/{key}/standards/leftover-drafts",
            get(leftovers).post(clear_leftovers),
        )
        .route("/api/projects/{key}/standards/progress", get(progress))
        .route("/api/projects/{key}/standards/cancel", post(cancel))
        .route("/api/projects/{key}/standards/{id}/scope", post(scope))
        .route(
            "/api/projects/{key}/standards/{id}/design",
            get(preview).post(design),
        )
        .route("/api/projects/{key}/standards/{id}/answer", post(answer))
        .route("/api/projects/{key}/standards/{id}/matrix", get(matrix))
        .route(
            "/api/projects/{key}/standards/{id}/matrix.xlsx",
            get(matrix_xlsx),
        )
        .route("/api/projects/{key}/standards/{id}/cases.json", get(cases))
        .route("/api/projects/{key}/standards/{id}/link", post(link))
        .route(
            "/api/projects/{key}/standards/{id}/takeover",
            post(take_over),
        )
}

/// 400 for what the user can put right, 404 for what is not there.
pub(super) fn known(e: &anyhow::Error) -> Option<ApiError> {
    if let Some(w) = e.downcast_ref::<Wrong>() {
        return Some(ApiError(StatusCode::BAD_REQUEST, w.to_string()));
    }
    let m = e.downcast_ref::<Missing>()?;
    Some(ApiError(StatusCode::NOT_FOUND, m.to_string()))
}

/// Work with files and big tables off the threads that answer requests.
async fn apart<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|e| Err(anyhow::anyhow!("this could not be read: {e}")))
}

fn running(t: &Tracker) -> Response {
    (StatusCode::CONFLICT, Json(json!(t.snapshot()))).into_response()
}

fn started(t: &Tracker) -> Response {
    (StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response()
}

fn file(ctype: &str, name: &str, body: Vec<u8>) -> Response {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let disposition = format!("attachment; filename=\"{name}\"");
    (
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response()
}

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

#[derive(Deserialize, Default)]
struct For {
    #[serde(default)]
    project: String,
}

async fn list(State(app): State<AppState>, Query(q): Query<For>) -> ApiResult<Json<Value>> {
    let a = app.get();
    let mut v = a.store.standards_view(&q.project)?;
    v["default"] = json!(a.s.standards_sending);
    v["demo"] = json!(a.s.demo_mode);
    v["pictures"] = json!(crate::pictures::known(&a.store, a.ai.as_ref(), &a.s)?);
    v["reading"] = app
        .jobs
        .locked()
        .get(LIBRARY)
        .map_or(Value::Null, |t| json!(t.snapshot()));
    Ok(Json(v))
}

#[derive(Deserialize)]
struct ImportQuery {
    name: String,
    /// Read this standard again from the new file
    #[serde(default)]
    over: String,
    /// The project it is imported for, and what its product does with it ("shows,reads")
    #[serde(default)]
    project: String,
    #[serde(default)]
    ways: String,
    /// What may be sent of it; empty: as in the settings
    #[serde(default)]
    sending: String,
}

/// Read a document in the background (202), or 409 if another one is being read.
async fn import(
    State(app): State<AppState>,
    Query(q): Query<ImportQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    if !q.over.is_empty() {
        app.get().store.the_standard(&q.over)?;
    }
    let ways: Result<std::collections::BTreeSet<Way>, _> = q
        .ways
        .split(',')
        .filter(|w| !w.is_empty())
        .map(|w| serde_json::from_value(json!(w)))
        .collect();
    let ways = ways.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "unknown use of the standard".into(),
        )
    })?;
    let sending = Sending::parse(&q.sending);
    let used = Some((q.project, ways)).filter(|(p, w)| !p.is_empty() && !w.is_empty());
    read(
        app,
        q.name,
        body.to_vec(),
        Some(q.over).filter(|o| !o.is_empty()),
        sending,
        used,
    )
}

/// Read the kept file of a standard again: a newer version of the app may find more in it.
async fn reread(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let a = app.get();
    let s = a.store.the_standard(&id)?;
    let doc = a.store.standard_file(&s).ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "The document is not on this computer. Import the file again.".into(),
        )
    })?;
    read(app, s.file, doc, Some(id), None, None)
}

type Used = Option<(String, std::collections::BTreeSet<Way>)>;

fn read(
    app: AppState,
    name: String,
    bytes: Vec<u8>,
    over: Option<String>,
    sending: Option<Sending>,
    used: Used,
) -> ApiResult<Response> {
    let a = app.get();
    let t = match app.new_job(LIBRARY) {
        Ok(t) => t,
        Err(t) => return Ok(running(&t)),
    };
    t.stage(Stage::StandardRead);
    t.set_about(&name);
    let (job, reading) = (t.clone(), t.clone());
    run_background(
        t.clone(),
        format!("reading the standard {name}"),
        async move {
            let sending = sending
                .or(Sending::parse(&a.s.standards_sending))
                .unwrap_or_default();
            let s = apart(move || {
                let s =
                    a.store
                        .import_standard(&name, bytes, over.as_deref(), sending, &reading)?;
                if let Some((project, ways)) = used {
                    a.store.change_scope(
                        &project,
                        &s.id,
                        Scope {
                            ways: Some(ways),
                            ..Default::default()
                        },
                    )?;
                }
                Ok(s)
            })
            .await?;
            job.set_about(&s.id);
            let n = |k: &str| s.counts.get(k).copied().unwrap_or(0);
            let mut note = format!(
                "{}: {} chapters, {} clauses, {} tables, {} figures.",
                s.name,
                s.chapters.len(),
                n("clause"),
                n("table"),
                n("figure")
            );
            if s.lost > 0 {
                note.push_str(&format!(
                    "\nCorrections not kept, as the text is different in this file: {}.",
                    s.lost
                ));
            }
            Ok(note)
        },
    );
    Ok(started(&t))
}

/// Demo only: a small standard to try the feature with.
async fn sample(State(app): State<AppState>, Query(q): Query<For>) -> ApiResult<Response> {
    if !app.get().s.demo_mode {
        return Err(ApiError(StatusCode::NOT_FOUND, "only in the demo".into()));
    }
    // a second time: its next edition, to compare them
    let have = app
        .get()
        .store
        .all_standards()?
        .iter()
        .any(|s| s.file == crate::demo::SAMPLE_STANDARD.0);
    if have {
        return read(
            app,
            crate::demo::NEXT_STANDARD.0.into(),
            crate::demo::NEXT_STANDARD.1.to_vec(),
            None,
            None,
            None,
        );
    }
    let used = Some((q.project, [Way::Shows, Way::Reads].into())).filter(|u| !u.0.is_empty());
    read(
        app,
        crate::demo::SAMPLE_STANDARD.0.into(),
        crate::demo::SAMPLE_STANDARD.1.to_vec(),
        None,
        None,
        used,
    )
}

fn snapshot(app: &App, job: &str) -> Value {
    match app.jobs.locked().get(job) {
        Some(t) => json!(t.snapshot()),
        None => json!({"state": "idle"}),
    }
}

async fn reading(State(app): State<AppState>) -> Json<Value> {
    Json(snapshot(&app, LIBRARY))
}

async fn cancel_reading(State(app): State<AppState>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(LIBRARY) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

async fn progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    Json(snapshot(&app, &job(&key)))
}

async fn cancel(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

async fn view(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<For>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || a.store.standard_view(&id, &q.project)).await?,
    ))
}

/// Which drafts are deleted: "none", "untouched" (nobody has edited, approved or rejected them) or
/// "all". Never those that are in Jira.
#[derive(Deserialize)]
struct Drafts {
    #[serde(default)]
    drafts: String,
}

impl Drafts {
    fn going(&self) -> ApiResult<Going> {
        let bad = || {
            ApiError(
                StatusCode::BAD_REQUEST,
                "drafts: none, untouched or all".into(),
            )
        };
        Going::parse(&self.drafts).ok_or_else(bad)
    }
}

async fn remove(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Drafts>,
) -> ApiResult<Json<Value>> {
    let going = q.going()?;
    // a design that runs would go on adding tests
    let about = |k: &str| {
        let t = app.jobs.locked().get(k).filter(|t| t.running()).cloned();
        t.is_some_and(|t| t.about() == id)
    };
    let a = app.get();
    let projects = a.store.standard_projects(&id)?;
    if let Some(p) = projects.iter().find(|p| about(&job(p))) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("Tests are being designed from this standard in {p}. Stop that first, or wait until it has finished."),
        ));
    }
    let n = apart(move || a.store.remove_standard_with(&id, going)).await?;
    Ok(Json(json!({"ok": true, "deleted": n})))
}

/// The drafts of a standard that are not in Jira, before it is removed.
async fn its_drafts(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(apart(move || a.store.standard_drafts(&id)).await?))
}

/// The drafts of a project whose standard is not in the app any more.
async fn leftovers(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(apart(move || a.store.leftover_drafts(&key)).await?))
}

async fn clear_leftovers(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<Drafts>,
) -> ApiResult<Json<Value>> {
    let (a, going) = (app.get(), b.going()?);
    let n = apart(move || a.store.clear_leftovers(&key, going)).await?;
    Ok(Json(json!({"ok": true, "deleted": n})))
}

#[derive(Deserialize)]
struct ChapterQuery {
    id: String,
    #[serde(default)]
    project: String,
}

async fn chapter(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ChapterQuery>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || a.store.standard_chapter(&id, &q.id, &q.project)).await?,
    ))
}

async fn one_item(
    State(app): State<AppState>,
    Path((id, item)): Path<(String, u32)>,
    Query(q): Query<For>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().store.standard_item_view(&id, item, &q.project)?,
    ))
}

async fn correct(
    State(app): State<AppState>,
    Path((id, item)): Path<(String, u32)>,
    Json(c): Json<Correction>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || {
            a.store.correct_standard(&id, item, c)?;
            a.store.standard_item_view(&id, item, "")
        })
        .await?,
    ))
}

/// The table of an item as an Excel file, to correct it there.
async fn table(
    State(app): State<AppState>,
    Path((id, item)): Path<(String, u32)>,
) -> ApiResult<Response> {
    let a = app.get();
    let (s, i) = (a.store.the_standard(&id)?, a.store.the_item(&id, item)?);
    let t = i
        .table
        .as_ref()
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "this entry has no table".into()))?;
    let cases = crate::models::Cases {
        columns: t.columns.iter().map(|c| c.name.clone()).collect(),
        rows: t.rows.iter().map(|r| r.cells.clone()).collect(),
    };
    let name = format!("{}-{}.xlsx", s.name, s.number_of(&i));
    Ok(file(XLSX, &name, crate::export::cases_xlsx(&cases)?))
}

#[derive(Deserialize)]
struct TableQuery {
    name: String,
    /// Only add the rows that are missing
    #[serde(default)]
    fill: bool,
}

async fn put_table(
    State(app): State<AppState>,
    Path((id, item)): Path<(String, u32)>,
    Query(q): Query<TableQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let n = apart(move || a.store.standard_table(&id, item, &q.name, &body, q.fill)).await?;
    Ok(Json(json!({"rows": n})))
}

#[derive(Deserialize)]
struct PageQuery {
    scale: Option<f32>,
    /// "x0,y0,x1,y1": only this part
    #[serde(default)]
    part: String,
}

async fn page(
    State(app): State<AppState>,
    Path((id, page)): Path<(String, u32)>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    let part: Vec<f32> = q
        .part
        .split(',')
        .filter_map(|n| n.trim().parse().ok())
        .filter(|n: &f32| n.is_finite())
        .collect();
    let part = <[f32; 4]>::try_from(part).ok();
    let scale = q
        .scale
        .filter(|s| s.is_finite())
        .unwrap_or(1.5)
        .clamp(0.3, 4.0);
    let png = apart(move || {
        let s = a.store.the_standard(&id)?;
        if page == 0 || page as usize > s.pages {
            return Err(crate::standards::missing(
                "this page is not in the document",
            ));
        }
        a.store.standard_picture(&s, (page, part), scale)
    })
    .await?;
    let kept = "private, max-age=3600";
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, kept),
        ],
        png,
    )
        .into_response())
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default)]
    project: String,
}

async fn search(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || a.store.search_standard(&id, &q.q, &q.project)).await?,
    ))
}

#[derive(Deserialize)]
struct SendingBody {
    sending: Option<Sending>,
    #[serde(default)]
    chapters: Vec<String>,
    #[serde(default)]
    on: bool,
    /// Allow (or forbid again) sending a document whose marking locks it
    allow: Option<bool>,
    #[serde(default)]
    by: String,
}

async fn sending(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<SendingBody>,
) -> ApiResult<Json<Value>> {
    let allow = b.allow.map(|a| (a, b.by));
    app.get()
        .store
        .change_sending(&id, b.sending, &b.chapters, b.on, allow)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct CheckedBody {
    chapters: Vec<String>,
    on: bool,
}

/// Note that the reading of chapters was compared with the document.
async fn checked(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<CheckedBody>,
) -> ApiResult<Json<Value>> {
    app.get().store.change_the_standard(&id, |s| {
        for c in b
            .chapters
            .iter()
            .flat_map(|c| s.below(c))
            .collect::<Vec<_>>()
        {
            match b.on {
                true => s.checked.insert(c),
                false => s.checked.remove(&c),
            };
        }
        Ok(())
    })?;
    Ok(Json(json!({"ok": true})))
}

async fn shape(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        json!({"text": apart(move || a.store.standard_shape(&id)).await?}),
    ))
}

async fn compare(
    State(app): State<AppState>,
    Path((id, other)): Path<(String, String)>,
    Query(q): Query<For>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || a.store.compare_standards(&id, &other, &q.project)).await?,
    ))
}

// ---------------------------------------------------------------- in a project

async fn scope(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<Scope>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    apart(move || a.store.change_scope(&key, &id, b)).await?;
    Ok(Json(json!({"ok": true})))
}

async fn preview(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        apart(move || a.standard_design_preview(&key, &id)).await?,
    ))
}

#[derive(Deserialize, Default)]
struct DesignBody {
    /// Design the tests of these items again
    #[serde(default)]
    only: Vec<u32>,
    /// Written rules: by the AI, or as templates
    #[serde(default)]
    ai: bool,
    /// The tests for the standard as a whole
    #[serde(default)]
    whole: Whole,
}

/// Design tests in the background (202), or 409 if it is running in the project.
async fn design(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<DesignBody>,
) -> ApiResult<Response> {
    let a = app.get();
    let name = a.store.the_standard(&id)?.name;
    let t = match app.new_job(&job(&key)) {
        Ok(t) => t,
        Err(t) => return Ok(running(&t)),
    };
    t.set_about(&id);
    let job = t.clone();
    run_background(
        t.clone(),
        format!("tests of {name} for {key}"),
        async move {
            let what = Wanted {
                only: &b.only,
                ai: b.ai,
                whole: b.whole,
            };
            a.design_standard(&key, &id, what, &job).await
        },
    );
    Ok(started(&t))
}

#[derive(Deserialize)]
struct AnswerBody {
    question: String,
    #[serde(default)]
    answer: String,
}

async fn answer(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<AnswerBody>,
) -> ApiResult<Json<Value>> {
    app.get()
        .store
        .answer_standard(&key, &id, &b.question, &b.answer)?;
    Ok(Json(json!({"ok": true})))
}

async fn matrix(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().standard_matrix(&key, &id).await?))
}

async fn matrix_xlsx(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let a = app.get();
    let browse = (!a.s.demo_mode && !a.s.jira_base_url.is_empty())
        .then_some(a.s.jira_base_url.trim_end_matches('/'));
    let body = a.standard_matrix_xlsx(&key, &id, browse).await?;
    let name = format!("conformance-{key}-{}.xlsx", a.store.the_standard(&id)?.name);
    Ok(file(XLSX, &name, body))
}

async fn cases(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let a = app.get();
    let v = a.store.standard_cases(&key, &id)?;
    let name = format!("cases-{key}-{}.json", a.store.the_standard(&id)?.name);
    Ok(file(
        "application/json",
        &name,
        serde_json::to_vec_pretty(&v)?,
    ))
}

#[derive(Deserialize)]
struct LinkBody {
    item: u32,
    key: String,
    on: bool,
}

/// Say that a test in Jira checks a clause. Nothing is changed in Jira.
async fn link(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<LinkBody>,
) -> ApiResult<Json<Value>> {
    app.get()
        .store
        .link_to_clause(&key, &id, b.item, &b.key, b.on)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct TakeOver {
    from: String,
}

async fn take_over(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<TakeOver>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let (tests, left) = apart(move || a.store.take_over_standard(&key, &b.from, &id)).await?;
    Ok(Json(json!({"tests": tests, "left": left})))
}
