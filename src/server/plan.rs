//! Planning a test run in one place: the tests that were picked, divided between several people,
//! and the executions created for them; and what is to do now, for the start page.
use super::*;
use crate::run_plan::{Plan, MOST_PEOPLE};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{key}/plan", post(create))
        .route("/api/projects/{key}/plan/tests", post(picked))
        .route("/api/projects/{key}/plan/split", post(split))
        .route("/api/my-work", get(my_work))
}

fn bad(why: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, why.into())
}

/// The keys of tests, once each: an execution can hold tests of other projects.
fn tests_of(keys: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = vec![];
    for k in keys {
        let k = issue_key(k)?;
        if !out.contains(&k) {
            out.push(k);
        }
    }
    if out.is_empty() {
        return Err(bad("no tests chosen"));
    }
    if out.len() > crate::tracking::EXEC_TESTS {
        let most = crate::tracking::EXEC_TESTS;
        return Err(bad(format!("at most {most} tests go into one plan")));
    }
    Ok(out)
}

#[derive(Deserialize)]
struct Picked {
    tests: Vec<String>,
    /// People the tests are divided between
    #[serde(default)]
    people: usize,
}

/// What is known of the tests that were picked.
async fn picked(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<Picked>,
) -> ApiResult<Json<Value>> {
    let tests = tests_of(&b.tests)?;
    Ok(Json(app.get().picked_tests(&key, &tests).await?))
}

/// The tests divided between several people. Nothing is created.
async fn split(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<Picked>,
) -> ApiResult<Json<Value>> {
    let tests = tests_of(&b.tests)?;
    if !(2..=MOST_PEOPLE).contains(&b.people) {
        return Err(bad(format!("choose 2 to {MOST_PEOPLE} people")));
    }
    let stories = app.get().stories_of(&key, &tests).await;
    let parts = crate::run_plan::divide(&tests, &stories, b.people);
    Ok(Json(json!({ "parts": parts })))
}

/// Create the planned executions in Jira.
async fn create(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut p): Json<Plan>,
) -> ApiResult<Json<Value>> {
    if p.runs.is_empty() || p.runs.len() > MOST_PEOPLE {
        return Err(bad("no tests chosen"));
    }
    for r in &mut p.runs {
        r.tests = tests_of(&r.tests)?;
        r.summary = r.summary.trim().chars().take(250).collect();
        if r.summary.is_empty() {
            r.summary = "Test execution".into();
        }
        let of = crate::release::ExecChoices {
            plan: p.plan.clone(),
            assignee: r.assignee.take(),
            due: p.due.clone(),
        };
        // the same checks as for every new execution
        let of = exec_choices(of)?;
        (r.assignee, p.plan, p.due) = (of.assignee, of.plan, of.due);
    }
    p.about = p.about.trim().chars().take(1000).collect();
    let a = app.get();
    let _writing = a.store.begin_write(&key, "creating a test execution")?;
    let made = a.create_plan(&key, &p).await?;
    app.plans_changed();
    Ok(Json(made))
}

#[derive(Deserialize)]
struct Again {
    /// Read Jira again, also what is kept for a few minutes
    #[serde(default)]
    fresh: bool,
}

/// What is to do now in the pinned projects: your open test executions, your failed tests whose
/// NCR or bug is fixed, and the drafts to review.
async fn my_work(State(app): State<AppState>, Query(q): Query<Again>) -> ApiResult<Json<Value>> {
    let a = app.get();
    let prefs = app.prefs();
    let mut keys: Vec<String> = prefs.pinned.iter().map(|p| p.key.clone()).collect();
    if keys.is_empty() {
        keys.extend(prefs.last);
    }
    let mut drafts = vec![];
    for k in &keys {
        let n = app
            .store
            .draft_counts(k)?
            .get("draft")
            .copied()
            .unwrap_or(0);
        if n > 0 {
            drafts.push(json!({"project": k, "n": n}));
        }
    }
    let (me, plans) = tokio::join!(
        a.jira.myself(),
        lead_data_of(&app, "plans", keys.clone(), q.fresh)
    );
    let me = me.unwrap_or_else(|e| {
        tracing::warn!("your Jira user not read: {e:#}");
        None
    });
    let mut out = match &me {
        Some(me) => a.my_work(&plans["items"], me).await?,
        None => json!({"runs": [], "again": []}),
    };
    out["drafts"] = json!(drafts);
    out["me"] = json!(me.is_some());
    out["errors"] = plans["errors"].clone();
    out["read_at"] = plans["read_at"].clone();
    Ok(Json(out))
}
