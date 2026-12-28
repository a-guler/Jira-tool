//! The test repository (`crate::repository`): its folders, and one test to look at and change.
use super::*;
use crate::repository::{change_folders, Change, Edit};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{key}/repository/folders", post(folders))
        .route("/api/projects/{key}/repository/suggest", post(suggest))
        .route("/api/projects/{key}/repository/find", get(find))
        .route(
            "/api/projects/{key}/repository/tests/{test}",
            get(one).put(save),
        )
}

async fn folders(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut c): Json<Change>,
) -> ApiResult<Json<Value>> {
    if let Change::Put { tests, .. } = &mut c {
        *tests = project_keys(&key, tests)?;
    }
    let f = change_folders(&app.store, &key, c).map_err(told)?;
    Ok(Json(json!(f)))
}

#[derive(Deserialize)]
struct Places {
    tests: Vec<PlaceOf>,
}
#[derive(Deserialize)]
struct PlaceOf {
    test: String,
    #[serde(default)]
    component: String,
    #[serde(default)]
    epic: String,
}

/// Folders for these tests. Nothing is kept.
async fn suggest(Json(b): Json<Places>) -> ApiResult<Json<Value>> {
    let tests = b.tests.into_iter().map(|t| crate::repository::Place {
        test: t.test,
        component: t.component,
        epic: t.epic,
    });
    let tests: Vec<_> = tests.collect();
    Ok(Json(json!(crate::repository::suggest(&tests))))
}

#[derive(Deserialize)]
struct Words {
    q: String,
}

async fn find(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(w): Query<Words>,
) -> ApiResult<Json<Value>> {
    let l = app.get().tests_with(&key, &w.q).await.map_err(told)?;
    Ok(Json(json!(l)))
}

async fn one(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let test = project_keys(&key, &[test])?.remove(0);
    let v = app.get().repository_test(&test).await;
    Ok(Json(v.map_err(told)?))
}

#[derive(Deserialize)]
struct Save {
    #[serde(flatten)]
    edit: Edit,
    /// The change of the story that the test now follows
    #[serde(default)]
    stale: Option<StaleReviewed>,
}

/// Write the approved changes of a test to Jira.
async fn save(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
    Json(b): Json<Save>,
) -> ApiResult<Json<Value>> {
    let test = project_keys(&key, &[test])?.remove(0);
    let r = app.get().edit_test(&key, &test, b.edit).await;
    let r = r.map_err(told)?;
    if let (Some(s), Some(false)) = (&b.stale, r["dry_run"].as_bool()) {
        not_stale(&app, &key, s)?;
    }
    Ok(Json(r))
}
