//! Products and projects: relations, comparison, needs, capabilities and impact
//! (`crate::portfolio`).
use super::*;
use crate::portfolio::compare::{Decision, Which};
use crate::portfolio::groups::Wanted;
use crate::portfolio::views::World;
use crate::portfolio::{dismiss, save_map, Followed, Map};

/// One reading or comparison at a time, for all products and projects.
const JOB: &str = "portfolio:";

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/portfolio", get(overview).put(save))
        .route("/api/portfolio/dismiss", post(turn_down))
        .route("/api/portfolio/run", post(run))
        .route("/api/portfolio/progress", get(progress))
        .route("/api/portfolio/cancel", post(cancel))
        .route("/api/portfolio/items/{id}/needs", get(needs))
        .route("/api/portfolio/items/{id}/capabilities", get(capabilities))
        .route("/api/portfolio/items/{id}/portfolio.xlsx", get(xlsx))
        .route("/api/portfolio/items/{id}/execution", post(execution))
        .route("/api/portfolio/items/{id}/request", post(request))
        .route("/api/portfolio/items/{id}/reviewed", post(reviewed))
        .route("/api/portfolio/items/{id}/groups", put(save_groups))
        .route("/api/portfolio/groups", get(groups))
        .route("/api/portfolio/groups.xlsx", get(groups_xlsx))
        .route("/api/portfolio/family", get(family))
        .route("/api/portfolio/family.xlsx", get(family_xlsx))
        .route("/api/portfolio/match", put(decide))
        .route("/api/portfolio/impact", get(impact))
}

pub(super) fn followed(app: &App) -> Vec<Followed> {
    let pinned = app.prefs().pinned.into_iter();
    pinned.map(|p| (p.key, p.name)).collect()
}

fn world(app: &App) -> anyhow::Result<World> {
    World::load(&app.get(), &followed(app))
}

/// The lines of the status report.
pub(super) fn report(app: &App) -> anyhow::Result<Vec<String>> {
    Ok(crate::portfolio::export::markdown(&world(app)?))
}

/// What the user can put right is no fault of the server.
fn wrong(e: anyhow::Error) -> ApiError {
    if crate::trouble::of(&e).is_some() || crate::ai::from_ai(&e) || busy(&e).is_some() {
        return e.into();
    }
    let m = format!("{e:#}");
    let gone = ["no item ", "no need ", "no capability "];
    let status = match gone.iter().any(|p| m.starts_with(p)) {
        true => StatusCode::NOT_FOUND,
        false => StatusCode::BAD_REQUEST,
    };
    ApiError(status, m)
}

async fn overview(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let w = world(&app)?;
    let mut v = w.overview();
    // so that the page can say how many requests to the AI a comparison takes
    v["per_request"] = json!(crate::portfolio::compare::NEEDS_PER_CALL);
    let hit = w.impact("");
    v["impact"] = json!(hit["rows"].as_array().map_or(0, Vec::len));
    // the most urgent ones, for the overview page
    let first = hit["rows"].as_array().into_iter().flatten().take(6);
    v["impact_first"] = json!(first.collect::<Vec<_>>());
    Ok(Json(v))
}

async fn save(State(app): State<AppState>, Json(b): Json<Map>) -> ApiResult<Json<Value>> {
    save_map(&app.store, &b, &followed(&app)).map_err(wrong)?;
    overview(State(app)).await
}

#[derive(Deserialize)]
struct Pair {
    from: String,
    to: String,
}

async fn turn_down(State(app): State<AppState>, Json(b): Json<Pair>) -> ApiResult<Json<Value>> {
    dismiss(&app.store, &b.from, &b.to)?;
    overview(State(app)).await
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RunBody {
    /// The items to read or compare; empty: all
    items: Vec<String>,
    /// Compare only the variants of this family
    family: String,
    /// Compare them with what they use; else they are only read from Jira
    compare: bool,
    /// Put the capabilities of these items (none: of all products) into groups
    groups: bool,
    /// Compare also what has not changed, or find the groups again
    again: bool,
}

/// Read items from Jira, and compare them, in the background (202), or 409 if a job runs.
async fn run(State(app): State<AppState>, Json(b): Json<RunBody>) -> ApiResult<Response> {
    let a = app.get();
    let followed = followed(&app);
    let map = a.portfolio_map(&followed)?;
    if let Some(id) = b.items.iter().find(|id| map.item(id).is_none()) {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no item {id}")));
    }
    let concerns = |id: &String| b.items.is_empty() || b.items.contains(id);
    let related = match b.family.as_str() {
        "" => {
            map.relations.iter().any(|r| concerns(&r.from))
                || (b.items.is_empty() && !map.families().is_empty())
        }
        name => map.family(name).is_some(),
    };
    if b.compare && !related {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "no relation to compare: define the products in use first".into(),
        ));
    }
    let t = match app.new_job(JOB) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    t.set_about(match (b.groups, b.compare) {
        (true, _) => "groups",
        (_, true) => "compare",
        _ => "read",
    });
    let job = t.clone();
    let what = "comparing products and projects".to_string();
    run_background(t.clone(), what, async move {
        if b.groups {
            return a.find_groups(&followed, &b.items, b.again, &job).await;
        }
        if b.compare {
            let which = Which {
                ids: &b.items,
                family: &b.family,
                again: b.again,
            };
            return a.compare_portfolio(&followed, which, &job).await;
        }
        let items: Vec<_> = map
            .items
            .into_iter()
            .filter(|i| b.items.is_empty() || b.items.contains(&i.id))
            .collect();
        let (_, errors) = a.read_items(&items, &job).await?;
        let lines = errors.iter().map(|e| {
            let of = |f: &str| e[f].as_str().unwrap_or("").to_string();
            format!("{} could not be read: {}", of("project"), of("error"))
        });
        Ok(lines.collect::<Vec<_>>().join("\n"))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn progress(State(app): State<AppState>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(JOB) {
        Some(t) => json!(t.snapshot()),
        None => json!({"state": "idle"}),
    })
}

async fn cancel(State(app): State<AppState>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(JOB) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Only {
    /// Only with this product
    with: String,
    /// Only what this issue is about
    of: String,
}

async fn needs(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Only>,
) -> ApiResult<Json<Value>> {
    let only = (!q.with.is_empty()).then_some(q.with.as_str());
    let v = world(&app)?.needs_view(&id, only);
    Ok(Json(v.map_err(wrong)?))
}

async fn capabilities(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let v = world(&app)?.capabilities_view(&id);
    Ok(Json(v.map_err(wrong)?))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Named {
    name: String,
}

/// The variants of a family side by side.
async fn family(State(app): State<AppState>, Query(q): Query<Named>) -> ApiResult<Json<Value>> {
    let v = world(&app)?.family_view(&q.name);
    Ok(Json(v.map_err(wrong)?))
}

async fn family_xlsx(State(app): State<AppState>, Query(q): Query<Named>) -> ApiResult<Response> {
    let bytes = crate::portfolio::export::family(&world(&app)?, &q.name, browse(&app).as_deref())
        .map_err(wrong)?;
    Ok(workbook("family", &q.name, bytes))
}

/// The groups of a product (`of`; empty: of all products) by project.
async fn groups(State(app): State<AppState>, Query(q): Query<Only>) -> ApiResult<Json<Value>> {
    let v = world(&app)?.groups_view(&q.of);
    Ok(Json(v.map_err(wrong)?))
}

async fn groups_xlsx(State(app): State<AppState>, Query(q): Query<Only>) -> ApiResult<Response> {
    let bytes = crate::portfolio::export::groups(&world(&app)?, &q.of).map_err(wrong)?;
    Ok(workbook("capability-groups", &q.of, bytes))
}

/// Keep the groups of a product as the user wants them; none: those of Jira.
async fn save_groups(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<Wanted>,
) -> ApiResult<Json<Value>> {
    let map = app.get().portfolio_map(&followed(&app))?;
    crate::portfolio::groups::save_groups(&app.store, &map, &id, &b).map_err(wrong)?;
    Ok(Json(world(&app)?.groups_view(&id).map_err(wrong)?))
}

async fn impact(State(app): State<AppState>, Query(q): Query<Only>) -> ApiResult<Json<Value>> {
    Ok(Json(world(&app)?.impact(&q.of)))
}

async fn xlsx(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let bytes = crate::portfolio::export::workbook(&world(&app)?, &id, browse(&app).as_deref())
        .map_err(wrong)?;
    Ok(workbook("portfolio", &id, bytes))
}

/// The address of Jira for links in a workbook; none in demo mode.
fn browse(app: &App) -> Option<String> {
    let a = app.get();
    (!a.s.demo_mode && !a.s.jira_base_url.is_empty())
        .then(|| a.s.jira_base_url.trim_end_matches('/').to_string())
}

fn workbook(what: &str, name: &str, bytes: Vec<u8>) -> Response {
    let mut name: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
    if !name.is_empty() {
        name.push('-');
    }
    (
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"{what}-{name}{}.xlsx\"",
                    crate::dates::today()
                ),
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn decide(State(app): State<AppState>, Json(b): Json<Decision>) -> ApiResult<Json<Value>> {
    let v = app.get().decide_match(&followed(&app), &b);
    Ok(Json(v.map_err(wrong)?))
}

#[derive(Deserialize)]
struct Ids {
    ids: Vec<String>,
}

/// Changed capabilities were looked at: they are no longer listed as changed.
async fn reviewed(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<Ids>,
) -> ApiResult<Json<Value>> {
    app.get()
        .reviewed_change(&followed(&app), &id, &b.ids)
        .map_err(wrong)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct NewExecution {
    summary: String,
    tests: Vec<String>,
    /// The project's version ("": none)
    version: String,
}

/// Create a test execution in the project with tests of the products it uses.
async fn execution(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<NewExecution>,
) -> ApiResult<Json<Value>> {
    let w = world(&app)?;
    let item = w.map.item(&id);
    let item = item.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no item {id}")))?;
    // only tests that were read: of the project and of what it uses
    let known = |t: &String| {
        let of = |s: &str| w.side(s).is_some_and(|s| s.tests.contains_key(t));
        w.map.items.iter().any(|i| of(&i.id))
    };
    let mut tests = b.tests;
    tests.retain(known);
    tests.sort();
    tests.dedup();
    if tests.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no tests chosen".into()));
    }
    let summary: String = match b.summary.trim() {
        "" => format!("Product tests in {}", item.name),
        s => s.chars().take(250).collect(),
    };
    let versions: Vec<String> = match b.version.trim() {
        "" => vec![],
        v => vec![v.to_string()],
    };
    let of: Vec<String> = w
        .map
        .relations
        .iter()
        .filter(|r| r.from == id)
        .filter_map(|r| w.map.item(&r.to))
        .map(|p| p.name.clone())
        .collect();
    let description = format!(
        "Tests of {} for what {} uses of it ({} tests), selected with Jira Test Assistant.",
        of.join(", "),
        item.name,
        tests.len()
    );
    let a = app.get();
    let _writing = a
        .store
        .begin_write(&item.project, "creating a test execution")?;
    Ok(Json(
        a.create_execution_in(&item.project, &versions, &summary, &description, &tests, "")
            .await?,
    ))
}

#[derive(Deserialize)]
struct RequestBody {
    /// Needs of projects: item and need
    needs: Vec<RequestedNeed>,
}
#[derive(Deserialize)]
struct RequestedNeed {
    item: String,
    need: String,
}

/// Send needs the product does not cover to its Missing stories, to be drafted there.
async fn request(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<RequestBody>,
) -> ApiResult<Json<Value>> {
    let w = world(&app)?;
    let picked: Vec<(String, String)> = b.needs.into_iter().map(|n| (n.item, n.need)).collect();
    let gap = app.get().request_capability(&w, &id, &picked);
    Ok(Json(gap.map_err(wrong)?))
}
