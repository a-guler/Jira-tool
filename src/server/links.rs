//! Link rules: suggested from a project, and the issues that do not follow them
//! (`crate::linkrules`).
use super::*;
use crate::linkrules::LinkChange;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{key}/link-rules/check",
            get(check).post(change),
        )
        .route("/api/projects/{key}/link-rules/suggest", get(suggest))
}

/// Rules that describe the links the project has.
async fn suggest(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().suggest_link_rules(&key).await?))
}

/// Each rule with how many issues follow it, and those that do not.
async fn check(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().check_links(&key).await?))
}

/// Make the links that were approved.
async fn change(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(changes): Json<Vec<LinkChange>>,
) -> ApiResult<Json<Value>> {
    if changes.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "no link was selected".into(),
        ));
    }
    Ok(Json(app.get().change_links(&key, &changes).await?))
}
