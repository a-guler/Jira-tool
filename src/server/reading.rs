//! How statuses and versions of Jira are read (`crate::reading`): the rules, what they can be
//! chosen from, and what a choice would change.
use super::portfolio::followed;
use super::*;
use crate::reading::Reading;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/reading", get(view).put(save))
        .route("/api/reading/preview", post(preview))
        .route("/api/reading/projects/{key}", post(read))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Of {
    /// Project keys, comma-separated: those of the Portfolio are always shown
    projects: String,
}

/// The projects whose figures are shown.
fn projects(app: &App, more: &str) -> anyhow::Result<Vec<String>> {
    let map = app.get().portfolio_map(&followed(app))?;
    let mut out: Vec<String> = map.items.into_iter().map(|i| i.project).collect();
    let more = more.split(',').map(|k| k.trim().to_uppercase());
    out.extend(more.filter(|k| !k.is_empty()));
    out.sort();
    out.dedup();
    Ok(out)
}

/// Add how many capabilities are only in a later version than the one a project uses.
fn with_later(app: &App, figures: &mut Value, rules: &Reading) -> anyhow::Result<()> {
    let a = app.get();
    let later = a.later_by(rules, a.portfolio_map(&followed(app))?)?;
    for (project, f) in figures.as_object_mut().into_iter().flatten() {
        f["later"] = json!(later.get(project).copied().unwrap_or(0));
    }
    Ok(())
}

async fn view(State(app): State<AppState>, Query(q): Query<Of>) -> ApiResult<Json<Value>> {
    let a = app.get();
    let mut v = a.reading_view(&projects(&app, &q.projects)?)?;
    with_later(&app, &mut v["now"], &a.s.reading)?;
    let map = a.portfolio_map(&followed(&app))?;
    let whole = map.items.iter().filter(|i| i.components.is_empty());
    let names = whole.map(|i| (i.project.clone(), json!(i.name)));
    v["names"] = Value::Object(names.collect());
    Ok(Json(v))
}

/// Read the statuses, resolutions and versions of one project from Jira.
async fn read(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    app.get().read_tally(&key).await?;
    Ok(Json(json!({"ok": true})))
}

/// What other rules would give. Nothing is kept.
async fn preview(
    State(app): State<AppState>,
    Query(q): Query<Of>,
    Json(rules): Json<Reading>,
) -> ApiResult<Json<Value>> {
    let rules = rules.clean().map_err(bad_request)?;
    let mut v = app
        .get()
        .try_reading(&rules, &projects(&app, &q.projects)?)?;
    with_later(&app, &mut v, &rules)?;
    Ok(Json(v))
}

async fn save(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(rules): Json<Reading>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let before = app.get().s.reading.clone();
    let patch = SettingsPatch {
        reading: Some(rules),
        ..Default::default()
    };
    let now = keep_settings(&app, patch)?.reading;
    // what was read for the Portfolio before was read by the old rules
    let again = before.closed != now.closed || before.cancelled != now.cancelled;
    Ok(Json(json!({"rules": now, "read_again": again})))
}
