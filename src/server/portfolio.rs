//! Products and projects: relations, comparison, needs, capabilities and impact
//! (`crate::portfolio`).
use super::*;
use crate::lead::Limits;
use crate::portfolio::compare::{Decision, Which};
use crate::portfolio::effort::Rates;
use crate::portfolio::groups::Wanted;
use crate::portfolio::ready::Rules;
use crate::portfolio::scope::Scope;
use crate::portfolio::views::World;
use crate::portfolio::{dismiss, save_map, Followed, Map};

/// One reading or comparison at a time, for all products and projects.
const JOB: &str = "portfolio:";

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/portfolio", get(overview).put(save))
        .route("/api/portfolio/dismiss", post(turn_down))
        .route("/api/portfolio/available", get(rules).put(save_rules))
        .route("/api/portfolio/available/preview", post(try_rules))
        .route("/api/portfolio/run", post(run))
        .route("/api/portfolio/progress", get(progress))
        .route("/api/portfolio/cancel", post(cancel))
        .route("/api/portfolio/items/{id}/needs", get(needs))
        .route("/api/portfolio/items/{id}/requirement", get(requirement))
        .route("/api/portfolio/items/{id}/steps", post(steps))
        .route("/api/portfolio/items/{id}/tests", post(draft_tests))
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
        .route("/api/portfolio/requests", get(requests))
        .route("/api/portfolio/requests.xlsx", get(requests_xlsx))
        .route("/api/portfolio/effort", put(save_effort))
        .route("/api/portfolio/limits", put(save_limits))
        .route("/api/portfolio/items/{id}/alike", get(alike))
        .route(
            "/api/portfolio/items/{id}/conflicts/{of}",
            post(settle).delete(reopen),
        )
        .route("/api/portfolio/trend", get(trend))
        .route(
            "/api/portfolio/items/{id}/baselines",
            get(baselines).post(save_baseline),
        )
        .route(
            "/api/portfolio/items/{id}/baselines/{base}",
            get(since_baseline).delete(delete_baseline),
        )
        .route(
            "/api/portfolio/items/{id}/baselines/{base}/changes.xlsx",
            get(baseline_xlsx),
        )
}

pub(super) fn followed(app: &App) -> Vec<Followed> {
    let pinned = app.prefs().pinned.into_iter();
    pinned.map(|p| (p.key, p.name)).collect()
}

pub(super) fn world(app: &App) -> anyhow::Result<World> {
    World::load(&app.get(), &followed(app))
}

/// What the user can put right is no fault of the server.
fn wrong(e: anyhow::Error) -> ApiError {
    if crate::trouble::of(&e).is_some() || crate::ai::from_ai(&e) || busy(&e).is_some() {
        return e.into();
    }
    let m = format!("{e:#}");
    let gone = ["no item ", "no need ", "no capability ", "no baseline "];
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
    let (full, short) = (
        crate::portfolio::judge::NEEDS_PER_CALL,
        crate::portfolio::glance::GLANCES_PER_CALL,
    );
    v["per_request"] = json!(full * short / (full + short));
    let hit = w.impact("");
    v["impact"] = json!(hit["rows"].as_array().map_or(0, Vec::len));
    v["reach"] = hit["products"].clone();
    let mut projects: Vec<String> = w.map.items.iter().map(|i| i.project.clone()).collect();
    projects.sort();
    projects.dedup();
    v["reading"] = crate::reading::hints(&app.store, &app.get().s.reading, &projects)?;
    Ok(Json(v))
}

async fn save(State(app): State<AppState>, Json(b): Json<Map>) -> ApiResult<Json<Value>> {
    save_map(&app.store, &b, &followed(&app)).map_err(wrong)?;
    overview(State(app)).await
}

/// When the capabilities of the products are available, and what it can be decided by.
async fn rules(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(world(&app)?.rules_view()))
}

async fn save_rules(State(app): State<AppState>, Json(b): Json<Rules>) -> ApiResult<Json<Value>> {
    crate::portfolio::ready::save_rules(&app.store, &b, &followed(&app)).map_err(wrong)?;
    overview(State(app)).await
}

/// What other rules would give. Nothing is kept.
async fn try_rules(State(app): State<AppState>, Json(b): Json<Rules>) -> ApiResult<Json<Value>> {
    let v = app.get().try_rules(&b, &followed(&app));
    Ok(Json(v.map_err(wrong)?))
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
        let which = b.compare.then_some(Which {
            ids: &b.items,
            family: &b.family,
            again: b.again,
            known: false,
        });
        a.refresh_portfolio(&followed, &b.items, which, &job).await
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

/// Where the last automatic refresh is kept: `at`, when it last worked, and `tried`.
const AUTO_KEY: &str = "portfolio:auto";
/// The hours it runs in when Settings name none.
const NIGHT: crate::schedule::Window = crate::schedule::Window {
    from: jiff::civil::Time::constant(22, 0, 0, 0),
    to: jiff::civil::Time::constant(6, 0, 0, 0),
};
/// Outside these hours it is only made up for: when the last one is older than this, because the
/// app was not open at night.
const OVERDUE_HOURS: i64 = 30;

/// Whether the portfolio is to be refreshed now, given when it was last done: once a night, or
/// when that was missed.
fn refresh_due(
    last: jiff::Timestamp,
    now: &jiff::ZonedDateTime,
    night: &crate::schedule::Window,
) -> bool {
    match night.opened(now) {
        Some(opened) => last < opened.timestamp(),
        None => {
            let late = jiff::SignedDuration::from_hours(OVERDUE_HOURS);
            last.duration_until(now.timestamp()) >= late
        }
    }
}

/// Read the portfolio from Jira every night, and compare what is new or changed when Settings say
/// so. A portfolio that was never read is left alone: nobody uses it.
pub async fn nightly_pass(app: &App) -> anyhow::Result<()> {
    let a = app.get();
    let how = a.s.portfolio_refresh.clone();
    if how == "off" || !crate::settings::jira_configured(&a.s) {
        return Ok(());
    }
    let followed = followed(app);
    let world = World::load(&a, &followed)?;
    let read = world.map.items.iter().filter_map(|i| {
        let at = &world.side(&i.id)?.read_at;
        crate::dates::time(at)
    });
    let Some(read) = read.min() else {
        return Ok(());
    };
    let kept = app.store.get_setting(AUTO_KEY)?.unwrap_or(Value::Null);
    let time = |f: &str| kept[f].as_str().and_then(crate::dates::time);
    let hour = jiff::SignedDuration::from_hours(crate::schedule::RETRY_FAILED);
    if time("tried").is_some_and(|t| crate::dates::since(t) < hour) {
        return Ok(());
    }
    let last = time("at");
    let night =
        crate::schedule::Window::from_settings(&a.s.auto_analyze_from, &a.s.auto_analyze_to)
            .unwrap_or(NIGHT);
    let now = jiff::ZonedDateTime::now();
    if !refresh_due(last.unwrap_or(read), &now, &night) {
        return Ok(());
    }
    // relations that were never compared are left to the user: they can take many requests
    let known = |r: &&crate::portfolio::Relation| world.was_compared(r);
    let variants = world.map.families();
    let mut variants = variants.iter().flat_map(|f| f.relations());
    let any = world.map.relations.iter().any(|r| known(&r)) || variants.any(|r| known(&&r));
    let compare = how == "compare" && any && crate::settings::ai_configured(&a.s);
    let Ok(t) = app.new_job(JOB) else {
        return Ok(());
    };
    tracing::info!("automatic refresh of the portfolio ({how})");
    t.set_automatic();
    t.set_about(if compare { "compare" } else { "read" });
    let job = t.clone();
    let what = "refreshing the portfolio".to_string();
    run_background(t.clone(), what, async move {
        let which = compare.then_some(Which {
            known: true,
            ..Default::default()
        });
        a.refresh_portfolio(&followed, &[], which, &job).await
    });
    let (inside, started) = (night.contains(now.time()), now.timestamp());
    while t.running() {
        if inside && !night.contains(jiff::ZonedDateTime::now().time()) {
            t.set_note("Stopped at the end of the quiet hours. Results so far are kept; it continues the next night.");
            t.cancel();
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    // Jira out of reach at night (no VPN): tried again later. Cancelled by the user: it is not.
    let after = World::load(&app.get(), &self::followed(app))?;
    let read = |i: &crate::portfolio::Item| {
        let at = after
            .side(&i.id)
            .and_then(|s| crate::dates::time(&s.read_at));
        at.is_some_and(|t| t >= started)
    };
    let cancelled = t.snapshot().state == JobState::Cancelled;
    let stamp = crate::dates::stamp_exact();
    let at = match cancelled || after.map.items.iter().any(read) {
        true => json!(stamp),
        false => kept["at"].clone(),
    };
    app.store
        .put_setting(AUTO_KEY, &json!({"at": at, "tried": stamp}))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Since {
    /// Compared with so many days ago (30)
    days: Option<i64>,
    /// Only this item
    of: String,
}

/// How the figures of the products and projects changed.
async fn trend(State(app): State<AppState>, Query(q): Query<Since>) -> ApiResult<Json<Value>> {
    let map = app.get().portfolio_map(&followed(&app))?;
    let about = |i: &&crate::portfolio::Item| q.of.is_empty() || i.id == q.of;
    let items: Vec<_> = map.items.iter().filter(about).collect();
    let all = crate::portfolio::trend::load(&app.store, &map)?;
    let days = q.days.unwrap_or(LAST_MONTH).clamp(1, 730);
    let today = crate::dates::today();
    Ok(Json(crate::portfolio::trend::view(
        &all, &items, days, today,
    )))
}

/// The status report says what changed in so many days.
const LAST_MONTH: i64 = 30;

/// What the status report says of the portfolio, about the items of `scope`.
pub(super) fn report_parts(
    app: &App,
    scope: Option<&Scope>,
) -> anyhow::Result<crate::lead::ReportParts> {
    let w = world(app)?;
    let ids = scope.map(|s| &s.ids);
    let about = |i: &&crate::portfolio::Item| ids.is_none_or(|o| o.contains(&i.id));
    let items: Vec<_> = w.map.items.iter().filter(about).collect();
    let all = crate::portfolio::trend::load(&app.store, &w.map)?;
    let v = crate::portfolio::trend::view(&all, &items, LAST_MONTH, crate::dates::today());
    Ok(crate::lead::ReportParts {
        scope: scope.map(|s| s.title.clone()),
        products: crate::portfolio::export::markdown(&w, ids),
        trend: crate::portfolio::trend::line(&v),
        changes: v,
        brief: false,
    })
}

pub(super) fn scope(app: &App, scope: &str) -> ApiResult<Option<Scope>> {
    world(app)?.scope_of(scope).map_err(wrong)
}

async fn baselines(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().baselines(&id)?))
}

async fn save_baseline(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<Named>,
) -> ApiResult<Json<Value>> {
    let v = app.get().save_baseline(&world(&app)?, &id, &b.name);
    Ok(Json(v.map_err(wrong)?))
}

async fn since_baseline(
    State(app): State<AppState>,
    Path((id, base)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let v = app.get().since_baseline(&world(&app)?, &id, &base);
    Ok(Json(v.map_err(wrong)?))
}

async fn delete_baseline(
    State(app): State<AppState>,
    Path((id, base)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.get().delete_baseline(&id, &base).map_err(wrong)?;
    Ok(Json(json!({"ok": true})))
}

async fn baseline_xlsx(
    State(app): State<AppState>,
    Path((id, base)): Path<(String, String)>,
) -> ApiResult<Response> {
    let v = app
        .get()
        .since_baseline(&world(&app)?, &id, &base)
        .map_err(wrong)?;
    let bytes = crate::portfolio::export::changes(&v, browse(&app).as_deref())?;
    Ok(workbook("changes", &id, bytes))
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

#[derive(Deserialize)]
struct OneNeed {
    need: String,
}

/// All there is about one requirement: `?need=` its id.
async fn requirement(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<OneNeed>,
) -> ApiResult<Json<Value>> {
    let v = world(&app)?.requirement(&id, &q.need);
    Ok(Json(v.map_err(wrong)?))
}

/// The comparison of one requirement step by step. It changes no result.
async fn steps(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<OneNeed>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let t = Tracker::new("portfolio:steps");
    let v = a.need_steps(&followed(&app), &id, &b.need, &t).await;
    Ok(Json(v.map_err(wrong)?))
}

#[derive(Deserialize)]
struct NeedList {
    needs: Vec<String>,
}

/// Draft tests for requirements of an item in the background (202), or 409 if a job runs. The
/// drafts are kept in the app; nothing is created in Jira.
async fn draft_tests(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<NeedList>,
) -> ApiResult<Response> {
    let w = world(&app)?;
    if w.map.item(&id).is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no item {id}")));
    }
    if !b.needs.iter().any(|n| w.story_of(&id, n).is_some()) {
        let why = "no story in Jira describes these requirements: create it first";
        return Err(ApiError(StatusCode::BAD_REQUEST, why.into()));
    }
    let (a, followed) = (app.get(), followed(&app));
    let t = match app.new_job(JOB) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    t.set_about("tests");
    let job = t.clone();
    let what = "drafting tests for requirements".to_string();
    run_background(t.clone(), what, async move {
        a.draft_delta_tests(&followed, &id, &b.needs, &job).await
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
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

/// What several projects develop, and which of their requests contradict each other.
async fn requests(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(world(&app)?.requests_view()))
}

async fn requests_xlsx(State(app): State<AppState>) -> ApiResult<Response> {
    let v = world(&app)?.requests_view();
    let bytes = crate::portfolio::export::requests(&v, browse(&app).as_deref())?;
    Ok(workbook("requests", "", bytes))
}

/// The user found that these requests to a product do not contradict each other.
async fn settle(
    State(app): State<AppState>,
    Path((id, of)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let done = app.get().decide_conflict(&world(&app)?, &id, &of, true);
    done.map_err(wrong)?;
    Ok(Json(json!({"ok": true})))
}

/// They contradict each other after all.
async fn reopen(
    State(app): State<AppState>,
    Path((id, of)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let done = app.get().decide_conflict(&world(&app)?, &id, &of, false);
    done.map_err(wrong)?;
    Ok(Json(json!({"ok": true})))
}

/// The minutes per test that the test effort is estimated with.
async fn save_effort(State(app): State<AppState>, Json(b): Json<Rates>) -> ApiResult<Json<Value>> {
    crate::portfolio::effort::save_rates(&app.store, b).map_err(wrong)?;
    Ok(Json(json!(b)))
}

/// From where on a project is to be watched or at risk.
async fn save_limits(State(app): State<AppState>, Json(b): Json<Limits>) -> ApiResult<Json<Value>> {
    crate::lead::save_limits(&app.store, b).map_err(wrong)?;
    Ok(Json(json!(b)))
}

/// The projects that resemble one, or (`with`) its requirements next to those of one of them.
async fn alike(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Only>,
) -> ApiResult<Json<Value>> {
    let w = world(&app)?;
    let v = match q.with.as_str() {
        "" => w.alike(&id),
        other => w.alike_with(&id, other),
    };
    Ok(Json(v.map_err(wrong)?))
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
    /// The similar project the tests are taken over from; empty: they are of the products
    of: String,
    #[serde(flatten)]
    more: crate::release::ExecChoices,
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
    let description = match w.map.item(&b.of) {
        Some(other) => format!(
            "Tests of {} for similar requirements of {} ({} tests), selected with Jira Test Assistant.",
            other.name,
            item.name,
            tests.len()
        ),
        None => format!(
            "Tests of {} for what {} uses of it ({} tests), selected with Jira Test Assistant.",
            of.join(", "),
            item.name,
            tests.len()
        ),
    };
    let more = exec_choices(b.more)?;
    let a = app.get();
    let _writing = a
        .store
        .begin_write(&item.project, "creating a test execution")?;
    let made = a
        .create_execution_in(
            &item.project,
            &versions,
            &summary,
            &description,
            &tests,
            &more,
        )
        .await?;
    app.plans_changed();
    Ok(Json(made))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_night_without_the_app_is_made_up_for() {
        let at = |d: i8, h: i8| {
            let t = jiff::civil::date(2026, 12, d).at(h, 0, 0, 0);
            t.to_zoned_datetime(jiff::tz::TimeZone::UTC).unwrap()
        };
        let due = |last: jiff::ZonedDateTime, now: jiff::ZonedDateTime| {
            refresh_due(last.timestamp(), &now, &NIGHT)
        };
        // every night once, also when the last one was read during the day
        assert!(due(at(1, 15), at(1, 22)) && due(at(1, 22), at(2, 22)));
        assert!(!due(at(1, 23), at(2, 5)));
        // not by day, unless the app was closed at night
        assert!(!due(at(1, 23), at(2, 21)) && !due(at(1, 23), at(2, 9)));
        assert!(due(at(1, 23), at(3, 9)));
    }
}
