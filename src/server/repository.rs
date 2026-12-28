//! The test repository (`crate::repository`): its folders, and one test to look at and change.
use super::*;
use crate::repository::{change_folders, Change, Edit, Many, Merge};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{key}/repository/folders", post(folders))
        .route("/api/projects/{key}/repository/suggest", post(suggest))
        .route("/api/projects/{key}/repository/find", get(find))
        .route("/api/projects/{key}/repository/change", post(change))
        .route("/api/projects/{key}/repository/merge", post(merge))
        .route("/api/projects/{key}/repository/ai", post(ai_edit_many))
        .route(
            "/api/projects/{key}/repository/tests/{test}",
            get(one).put(save),
        )
        .route(
            "/api/projects/{key}/repository/tests/{test}/ai",
            post(ai_edit),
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

/// The AI changes a test as the user says. Nothing is saved: the page shows it first.
async fn ai_edit(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
    Json(mut b): Json<crate::ai_edit::Ask>,
) -> ApiResult<Json<Value>> {
    let test = project_keys(&key, &[test])?.remove(0);
    let stories = b.stories.iter().map(|s| issue_key(s));
    b.stories = stories.collect::<ApiResult<Vec<_>>>()?;
    b.changed = any_key(&b.changed)?;
    let a = app.get();
    need_ai(&a)?;
    Ok(Json(a.ai_edit(&key, &test, &b).await.map_err(told)?))
}

#[derive(Deserialize)]
struct AskMany {
    text: String,
    tests: Vec<crate::ai_edit::Among>,
}

/// One message to the AI for several tests. Nothing is saved: the page shows the changes first.
async fn ai_edit_many(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut b): Json<AskMany>,
) -> ApiResult<Json<Value>> {
    const MANY: usize = crate::ai_edit::MANY;
    if b.tests.is_empty() || b.tests.len() > MANY {
        let why = format!("choose 1 to {MANY} tests");
        return Err(ApiError(StatusCode::BAD_REQUEST, why));
    }
    for t in &mut b.tests {
        t.test = project_keys(&key, std::slice::from_ref(&t.test))?.remove(0);
        let stories = t.stories.iter().map(|s| issue_key(s));
        t.stories = stories.collect::<ApiResult<Vec<_>>>()?;
        t.changed = any_key(&t.changed)?;
    }
    let a = app.get();
    need_ai(&a)?;
    let r = a.ai_edit_many(&key, &b.text, &b.tests).await;
    Ok(Json(r.map_err(told)?))
}

/// Tests changed with one call: the page sends more in parts and shows how far it is.
const MAX_AT_ONCE: usize = 50;

#[derive(Deserialize)]
struct ManyTests {
    tests: Vec<String>,
    #[serde(flatten)]
    change: Many,
}

/// Change several tests in the same way in Jira, as approved.
async fn change(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<ManyTests>,
) -> ApiResult<Json<Value>> {
    let tests = project_keys(&key, &b.tests)?;
    if tests.is_empty() || tests.len() > MAX_AT_ONCE {
        let why = format!("choose 1 to {MAX_AT_ONCE} tests");
        return Err(ApiError(StatusCode::BAD_REQUEST, why));
    }
    let r = app.get().edit_tests(&key, &tests, &b.change).await;
    Ok(Json(r.map_err(told)?))
}

/// Merge two tests in Jira, as approved.
async fn merge(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut m): Json<Merge>,
) -> ApiResult<Json<Value>> {
    m.keep = project_keys(&key, &[m.keep])?.remove(0);
    m.drop = project_keys(&key, &[m.drop])?.remove(0);
    m.stories = project_keys(&key, &m.stories)?;
    for (set, _) in &mut m.sets {
        *set = project_keys(&key, std::slice::from_ref(set))?.remove(0);
    }
    let a = app.get();
    let (keep, stories) = (m.keep.clone(), m.stories.clone());
    let r = a.merge_tests(&key, m).await.map_err(told)?;
    let linked = r["done"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == "stories"));
    if linked {
        let summary = a.issue(&keep).await.map(|i| i.summary).unwrap_or_default();
        let of = stories.iter().map(|s| {
            let test = crate::since::Linked {
                key: &keep,
                summary: &summary,
                draft: None,
            };
            (s.as_str(), test)
        });
        let of: Vec<_> = of.collect();
        crate::since::linked(&a.store, &a.s, &key, &of);
    }
    Ok(Json(r))
}
