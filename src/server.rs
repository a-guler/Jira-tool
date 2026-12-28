//! HTTP API and the embedded web UI.
use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::Context;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ai::{complete_json, Tier};
use crate::analyzer::{report_to_markdown, Analyzer};
use crate::config::ApiStyle;
use crate::config::Settings;
use crate::demo::DemoJira;
use crate::models::{Category, SuggestedTest};
use crate::progress::{State as JobState, Tracker};
use crate::review::Accept;
use crate::schedule::Ended;
use crate::secrets::{SecretStore, SECRET_KEYS};
use crate::settings::{build_backends, public_view, usable, SettingsPatch};
use crate::store::{Draft, Store};
use crate::sync::Locked;
use crate::updates::{Phase, Updater};

mod diagnostics;
mod links;
mod plan;
mod portfolio;
mod reading;
mod repository;
pub use portfolio::nightly_pass;
mod standards;
mod work;

const INDEX_HTML: &str = include_str!("../static/index.html");
/// Turkish interface text (see the language switch in the page).
const I18N_TR_JS: &str = include_str!("../static/i18n/tr.js");
/// The app logo (also the browser tab icon).
const LOGO_SVG: &str = include_str!("../static/logo.svg");
/// Asks for the password of a server others can reach.
const LOGIN_HTML: &str = include_str!("../static/login.html");

/// Shared state. The analyzer (settings + Jira/AI clients) is swapped when settings are saved.
pub struct App {
    analyzer: RwLock<Arc<Analyzer>>,
    store: Arc<Store>,
    demo_jira: Arc<DemoJira>,
    /// What was sent to the AI
    sent: Arc<crate::privacy::SentLog>,
    /// If set, saving settings requires this value in the `X-Admin-Token` header.
    admin_token: Option<String>,
    /// Settings from the environment, before UI overrides.
    env_settings: Settings,
    /// In-app updates (desktop build only).
    updater: Option<Arc<dyn Updater>>,
    /// Bound to 127.0.0.1 only: also reject requests whose Host is not local (DNS rebinding).
    loopback_only: bool,
    /// OS credential manager for tokens (desktop build). None = tokens live in the database.
    secrets: Option<Arc<dyn SecretStore>>,
    /// Latest analysis per project (running or finished), for progress and cancel.
    jobs: std::sync::Mutex<std::collections::HashMap<String, Arc<Tracker>>>,
    /// Lead view: releases and test plans read from Jira, with when (kept a few minutes).
    lead_cache: std::sync::Mutex<std::collections::HashMap<String, (Instant, Value)>>,
    /// Saved settings this version could not use (names), until settings are saved again.
    left_out: std::sync::Mutex<Vec<String>>,
    /// Asks for a password before anything else (None: everybody who can reach it may use it).
    access: Option<crate::access::Access>,
    /// The backup file that was uploaded and checked last, with its id.
    upload: std::sync::Mutex<Option<(String, crate::backup::TempFile)>>,
    pub notices: Arc<crate::notices::Notices>,
}

impl App {
    /// Test executions changed: the plans read before are out of date (the per-project copies
    /// stay as a fallback).
    fn plans_changed(&self) {
        self.lead_cache.locked().retain(|k, _| {
            !(k.starts_with("plans:") && !k.contains(":project:")) && !k.starts_with("work:")
        });
    }

    /// Start from environment settings plus any saved in the database.
    pub fn new(
        env_settings: Settings,
        store: Arc<Store>,
        admin_token: Option<String>,
    ) -> anyhow::Result<Self> {
        store.remove_temp_files();
        let demo_jira = Arc::new(DemoJira::default());
        let sent = Arc::new(crate::privacy::SentLog::new(store.clone()));
        let mut s = env_settings.clone();
        let mut left_out = vec![];
        if let Some(saved) = store.get_setting(SETTINGS_KEY)? {
            let (patch, bad) = usable(saved.clone(), &env_settings);
            if !bad.is_empty() {
                // the next save writes only what is usable: keep the settings as they were
                tracing::warn!("saved settings not used: {}", bad.join(", "));
                store.put_setting(UNUSED_SETTINGS_KEY, &saved)?;
                left_out = bad;
            }
            if let Err(e) = patch.apply(&mut s) {
                tracing::warn!("ignoring saved settings that are no longer valid: {e:#}");
                s = env_settings.clone();
            }
        }
        let (jira, ai) = build_backends(&s, &demo_jira, &sent)?;
        let jira = crate::audit::Audited::wrap(jira, store.clone());
        let embedder = crate::embed::build(&s, &sent)?;
        let analyzer = Analyzer {
            s,
            jira,
            ai,
            store: store.clone(),
            embedder,
        };
        Ok(Self {
            analyzer: RwLock::new(Arc::new(analyzer)),
            store,
            demo_jira,
            sent,
            admin_token,
            env_settings,
            updater: None,
            loopback_only: true,
            secrets: None,
            jobs: Default::default(),
            lead_cache: Default::default(),
            left_out: std::sync::Mutex::new(left_out),
            access: None,
            upload: Default::default(),
            notices: Default::default(),
        })
    }

    pub fn with_updater(mut self, u: Arc<dyn Updater>) -> Self {
        self.updater = Some(u);
        self
    }

    /// Set to false when the server listens on a non-loopback address (e.g. 0.0.0.0 in Docker).
    pub fn with_loopback_only(mut self, v: bool) -> Self {
        self.loopback_only = v;
        self
    }

    /// Ask for a password (see [`crate::access::Access::from_setting`]).
    pub fn with_password(mut self, setting: &str, local: bool) -> anyhow::Result<Self> {
        self.access = crate::access::Access::from_setting(setting, local, self.store.clone())?;
        Ok(self)
    }

    /// Keep tokens in `store` (e.g. the OS credential manager) instead of the database.
    /// Tokens already saved in the database are moved there.
    pub fn with_secrets(mut self, store: Arc<dyn SecretStore>) -> anyhow::Result<Self> {
        self.secrets = Some(store);
        let mut db = self.db_patch()?;
        if SECRET_KEYS
            .iter()
            .any(|k| db.secret_mut(k).is_some_and(|v| v.is_some()))
        {
            self.save_patch(&mut db)?;
            tracing::info!("moved saved tokens to {}", self.secret_storage());
        }
        self.read_settings()?;
        Ok(self)
    }

    /// Use the settings as they are saved now.
    fn read_settings(&self) -> anyhow::Result<()> {
        let mut s = self.env_settings.clone();
        if let Err(e) = self.saved_patch()?.apply(&mut s) {
            tracing::warn!("ignoring saved settings that are no longer valid: {e:#}");
            s = self.env_settings.clone();
        }
        let (jira, ai) = build_backends(&s, &self.demo_jira, &self.sent)?;
        let jira = crate::audit::Audited::wrap(jira, self.store.clone());
        let embedder = crate::embed::build(&s, &self.sent)?;
        *self.analyzer.write().unwrap() = Arc::new(Analyzer {
            s,
            jira,
            ai,
            store: self.store.clone(),
            embedder,
        });
        Ok(())
    }

    /// Where tokens are kept, for the UI.
    pub fn secret_storage(&self) -> String {
        match &self.secrets {
            Some(s) => s.name(),
            None => "the local database".into(),
        }
    }

    /// The patch as stored in the database (without tokens from the credential manager).
    fn db_patch(&self) -> anyhow::Result<SettingsPatch> {
        Ok(self
            .store
            .get_setting(SETTINGS_KEY)?
            .map(|v| usable(v, &self.env_settings).0)
            .unwrap_or_default())
    }

    /// Store a merged patch. With a credential manager, tokens go there and are removed from
    /// the patch written to the database; an empty token removes it from the credential manager.
    fn save_patch(&self, merged: &mut SettingsPatch) -> anyhow::Result<()> {
        if let Some(sec) = &self.secrets {
            for k in SECRET_KEYS {
                let field = merged.secret_mut(k).expect("known secret");
                match field.take() {
                    Some(v) if !v.is_empty() => sec
                        .set(k, &v)
                        .with_context(|| format!("could not save the token in {}", sec.name()))?,
                    Some(_) => sec.delete(k).with_context(|| {
                        format!("could not remove the token from {}", sec.name())
                    })?,
                    None => {}
                }
            }
        }
        self.store
            .put_setting(SETTINGS_KEY, &serde_json::to_value(&*merged)?)?;
        Ok(())
    }

    /// The tokens that belong to another server than the one the backup's settings name.
    fn tokens_for_others(&self, backup: &Value) -> Vec<&'static str> {
        let (now, env) = (&self.get().s, &self.env_settings);
        let same = |k: &str, of: fn(&Settings) -> &str| {
            let there = backup[k].as_str().unwrap_or(of(env));
            there.trim_end_matches('/') == of(now).trim_end_matches('/')
        };
        let ai = same("ai", |s| &s.ai_base_url);
        let jira = same("jira", |s| &s.jira_base_url);
        let all = [
            (&now.jira_api_token, jira),
            (&now.ai_api_key, ai),
            // without an address of its own it goes to the AI server
            (&now.emb_api_key, ai && same("emb", |s| &s.emb_base_url)),
            (&now.xray_client_secret, same("xray", |s| &s.xray_cloud_url)),
            // without an address of its own it goes to the Confluence next to Jira
            (
                &now.confluence_api_token,
                jira && same("confluence", |s| &s.confluence_base_url),
            ),
        ];
        let named = SECRET_KEYS.into_iter().zip(all);
        named
            .filter(|(_, (token, same))| !token.is_empty() && !same)
            .map(|(k, _)| k)
            .collect()
    }

    /// Replace everything with a checked backup file. Returns where a copy of what was there is
    /// kept, and which tokens have to be entered again; an error 409 while something runs.
    fn restore(&self, id: &str) -> ApiResult<(Option<std::path::PathBuf>, Vec<&'static str>)> {
        let conflict = |why: &str| ApiError(StatusCode::CONFLICT, why.into());
        // nobody saves settings meanwhile
        let mut left_out = self.left_out.locked();
        if self.jobs.locked().values().any(|t| t.running()) || !self.store.writes().is_empty() {
            return Err(conflict(
                "Another task is running. Wait until it has finished or cancel it, then restore.",
            ));
        }
        let checked = self.upload.locked().take_if(|u| u.0 == id);
        let Some((_, file)) = checked else {
            return Err(conflict("Choose the backup file again."));
        };
        let file = &file.0;
        let found = crate::backup::look_into(file)?;
        let lost = self.tokens_for_others(&found);
        let mut now = self.db_patch()?;
        let copy = self.store.copy_before_restore()?;
        self.store.restore(file, |k, v| {
            // never from a file: a token would be sent to the server the file names
            (![crate::backup::INFO_KEY, UNUSED_SETTINGS_KEY].contains(&k)).then_some(v)
        })?;
        let mut settings = self.db_patch()?;
        for k in SECRET_KEYS {
            let kept = now.secret_mut(k).expect("known secret").take();
            *settings.secret_mut(k).expect("known secret") = if !lost.contains(&k) {
                kept
            } else if self.secrets.is_some() {
                // removes it from the credential manager
                Some(String::new())
            } else {
                None
            };
        }
        self.save_patch(&mut settings)?;
        self.read_settings()?;
        self.jobs.locked().clear();
        self.lead_cache.locked().clear();
        left_out.clear();
        Ok((copy, lost))
    }

    /// Replace the analyzer (tests, or embedding the server with custom backends).
    pub fn set_analyzer(&self, a: Analyzer) {
        *self.analyzer.write().unwrap() = Arc::new(a);
    }

    pub fn get(&self) -> Arc<Analyzer> {
        self.analyzer.read().unwrap().clone()
    }

    /// Saved settings, with tokens filled in from the credential manager.
    fn saved_patch(&self) -> anyhow::Result<SettingsPatch> {
        let mut p = self.db_patch()?;
        if let Some(sec) = &self.secrets {
            for k in SECRET_KEYS {
                let field = p.secret_mut(k).expect("known secret");
                if field.is_none() {
                    match sec.get(k) {
                        Ok(v) => *field = v,
                        Err(e) => tracing::warn!("could not read {k} from {}: {e:#}", sec.name()),
                    }
                }
            }
        }
        Ok(p)
    }

    /// Settings = environment + saved + `patch` (not stored). Errors if a value is invalid.
    fn preview(&self, patch: SettingsPatch) -> anyhow::Result<(SettingsPatch, Settings)> {
        let merged = self.saved_patch()?.merge(patch);
        let mut s = self.env_settings.clone();
        merged.apply(&mut s)?;
        Ok((merged, s))
    }
}

const SETTINGS_KEY: &str = "ui_settings";
/// A copy of the saved settings from before this version left some of them out.
const UNUSED_SETTINGS_KEY: &str = "ui_settings_unused";
/// How each project's last analysis ended when it left no report: {project: {ended, at}}.
const RUNS_ENDED_KEY: &str = "runs_ended";

pub type AppState = Arc<App>;

/// Error type that turns into `{"detail": "..."}` with a status code.
pub struct ApiError(StatusCode, String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "detail": self.1 }))).into_response()
    }
}
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        let e = e.into();
        if let Some(b) = busy(&e).or_else(|| standards::known(&e)) {
            return b;
        }
        crate::diagnostics::log::told();
        tracing::error!("{e:#}");
        // Jira's fault is not one of this app, and neither is an issue that does not exist
        let what = e.root_cause().to_string();
        let status = if crate::trouble::of(&e).is_some() || crate::ai::from_ai(&e) {
            StatusCode::BAD_GATEWAY
        } else if e.is::<crate::progress::Cancelled>() {
            StatusCode::CONFLICT
        } else if what.ends_with(" was not found in Jira")
            || what.ends_with(" not found")
            || what.starts_with("Xray returned no test run")
        {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        ApiError(status, crate::trouble::text(&e))
    }
}
type ApiResult<T> = Result<T, ApiError>;

/// 409 when another Jira write of the project is running.
fn busy(e: &anyhow::Error) -> Option<ApiError> {
    e.downcast_ref::<crate::store::Busy>()
        .map(|b| ApiError(StatusCode::CONFLICT, b.to_string()))
        .or_else(|| {
            e.downcast_ref::<crate::audit::ChangedSince>()
                .map(|c| ApiError(StatusCode::CONFLICT, c.to_string()))
        })
        .or_else(|| {
            e.downcast_ref::<crate::privacy::StillHidden>()
                .map(|h| ApiError(StatusCode::BAD_REQUEST, h.to_string()))
        })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        // the desktop app shows a downloaded file in its folder on this address and never loads
        // it; anywhere else it leads back to the page
        .route("/__reveal", get(|| async { Redirect::to("/") }))
        .route(
            "/i18n/tr.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    I18N_TR_JS,
                )
            }),
        )
        .route(
            "/logo.svg",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "image/svg+xml"),
                        (header::CACHE_CONTROL, "max-age=86400"),
                    ],
                    LOGO_SVG,
                )
            }),
        )
        .route("/api/config", get(config))
        .route("/api/settings", get(get_settings).put(save_settings))
        .route("/api/settings/test-jira", post(test_jira))
        .route("/api/settings/test-confluence", post(test_confluence))
        .route("/api/settings/test-ai", post(test_ai))
        .route("/api/settings/ai-answers", get(ai_answers))
        .route("/api/settings/test-embedding", post(test_embedding))
        .route("/api/privacy/preview", post(privacy_preview))
        .route("/api/privacy/sent", get(sent_list).delete(sent_clear))
        .route("/api/privacy/sent/{id}", get(sent_text))
        .route("/api/ai/pictures", get(pictures_view))
        .route("/api/ai/wait", get(ai_wait))
        .route("/api/settings/models", post(list_models))
        .route("/api/settings/discover", post(discover_jira))
        .route("/api/settings/jira-lists", post(jira_lists))
        .route("/api/settings/jira-check", post(jira_check))
        .route(
            "/api/projects/{key}/new-issue",
            get(new_issue_fields).put(put_new_issue_values),
        )
        .route("/api/projects/{key}/links", post(link_test))
        .route("/api/projects", get(projects))
        .route("/api/prefs", get(get_prefs).put(put_prefs))
        .route("/api/overview", get(overview))
        .route("/api/waiting", get(waiting))
        .route("/api/news", get(news))
        .route("/api/news/done", post(news_done))
        .route("/api/lead/portfolio", get(lead_portfolio))
        .route("/api/lead/releases", get(lead_releases))
        .route("/api/lead/plans", get(lead_plans))
        .route("/api/lead/report", get(lead_report))
        .route("/api/team", get(team_get).put(team_put))
        .route("/api/jira/users", get(jira_users))
        .route("/api/jira/me", get(jira_me))
        .route(
            "/api/projects/{key}/issues/{issue}/date",
            put(set_plan_date),
        )
        .route(
            "/api/projects/{key}/issues/{issue}/assign",
            post(assign_issue),
        )
        .route("/api/projects/{key}/history", get(history))
        .route("/api/projects/{key}/analyze", post(analyze))
        .route("/api/projects/{key}/analyze/cancel", post(cancel_analysis))
        .route("/api/projects/{key}/progress", get(progress))
        .route("/api/projects/{key}/review", post(start_review))
        .route("/api/projects/{key}/review/progress", get(review_progress))
        .route("/api/projects/{key}/review/cancel", post(cancel_review))
        .route("/api/projects/{key}/suggestions", get(list_suggestions))
        .route(
            "/api/projects/{key}/suggestions/apply",
            post(apply_suggestions),
        )
        .route("/api/suggestions/{id}/apply", post(apply_one))
        .route("/api/suggestions/{id}/dismiss", post(dismiss_one))
        .route("/api/suggestions/{id}/reopen", post(reopen_one))
        .route(
            "/api/projects/{key}/verify",
            get(last_verify).post(start_verify),
        )
        .route("/api/projects/{key}/verify/progress", get(verify_progress))
        .route(
            "/api/projects/{key}/ai-compare",
            get(last_compare).post(start_compare),
        )
        .route(
            "/api/projects/{key}/ai-compare/progress",
            get(compare_progress),
        )
        .route(
            "/api/projects/{key}/ai-compare/cancel",
            post(cancel_compare),
        )
        .route("/api/ai/usage", get(ai_usage))
        .route("/api/projects/{key}/verify/cancel", post(cancel_verify))
        .route(
            "/api/projects/{key}/verify/{ncr}/mark",
            post(mark_ncr).delete(unmark_ncr),
        )
        .route(
            "/api/projects/{key}/verify/{ncr}/comment",
            post(comment_ncr),
        )
        .route(
            "/api/projects/{key}/testsets",
            get(test_sets).post(create_test_set),
        )
        .merge(diagnostics::routes())
        .merge(links::routes())
        .merge(portfolio::routes())
        .merge(reading::routes())
        .merge(repository::routes())
        .merge(standards::routes())
        .merge(work::routes())
        .merge(plan::routes())
        .route(
            "/api/projects/{key}/specs",
            get(specs_saved)
                .post(upload_spec)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::specs::MAX_UPLOAD + 4096,
                )),
        )
        .route("/api/projects/{key}/specs.xlsx", get(specs_xlsx))
        .route("/api/projects/{key}/specs/sample", post(sample_spec))
        .route("/api/projects/{key}/specs/stories", get(spec_stories))
        .route("/api/projects/{key}/specs/confluence", post(read_page))
        .route("/api/projects/{key}/specs/{doc}/changes", get(page_changes))
        .route("/api/projects/{key}/specs/progress", get(specs_progress))
        .route("/api/projects/{key}/specs/cancel", post(cancel_specs))
        .route(
            "/api/projects/{key}/specs/{doc}",
            axum::routing::delete(remove_spec),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/check",
            post(start_spec_check),
        )
        .route("/api/projects/{key}/specs/{doc}/gap", post(spec_gap))
        .route("/api/projects/{key}/specs/{doc}/plan", get(spec_plan))
        .route(
            "/api/projects/{key}/specs/{doc}/plan/run",
            post(run_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/review",
            post(review_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/clear",
            post(clear_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/create",
            post(create_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/items/{id}",
            put(edit_spec_plan).delete(drop_from_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/requirements/{req}",
            put(ignore_spec_req),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/requirements",
            put(judge_spec_reqs).post(change_spec_reqs),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/estimate",
            get(estimate_spec_plan),
        )
        .route(
            "/api/projects/{key}/specs/{doc}/plan/stories",
            post(draft_picked),
        )
        .route(
            "/api/projects/{key}/knowledge",
            get(knowledge_view).put(update_knowledge),
        )
        .route(
            "/api/projects/{key}/knowledge/proposals/{field}/{action}",
            post(brief_proposal),
        )
        .route(
            "/api/projects/{key}/knowledge/questions/ask",
            post(ask_questions),
        )
        .route(
            "/api/projects/{key}/knowledge/questions/{id}/answer",
            post(answer_question),
        )
        .route(
            "/api/projects/{key}/knowledge/questions/{id}/dismiss",
            post(dismiss_question),
        )
        .route(
            "/api/projects/{key}/knowledge/answers/{id}",
            put(edit_answer).delete(delete_answer),
        )
        .route(
            "/api/projects/{key}/knowledge/export",
            get(export_knowledge),
        )
        .route(
            "/api/projects/{key}/knowledge/lessons/learn",
            post(learn_lessons),
        )
        .route(
            "/api/projects/{key}/knowledge/lessons/{id}/{action}",
            post(lesson_action),
        )
        .route(
            "/api/projects/{key}/knowledge/import",
            post(import_knowledge).layer(axum::extract::DefaultBodyLimit::max(5 * 1024 * 1024)),
        )
        .route("/api/projects/{key}/stories", get(stories_saved))
        .route("/api/projects/{key}/stories/find", post(start_stories))
        .route(
            "/api/projects/{key}/stories/progress",
            get(stories_progress),
        )
        .route("/api/projects/{key}/stories/cancel", post(cancel_stories))
        .route("/api/projects/{key}/stories/{id}", put(edit_story))
        .route("/api/projects/{key}/epics", get(epic_groups))
        .route("/api/projects/{key}/epics/suggest", post(suggest_epics))
        .route(
            "/api/projects/{key}/epics/{id}/{action}",
            post(epic_group_action),
        )
        .route(
            "/api/projects/{key}/stories/{id}/merge",
            post(merge_stories),
        )
        .route(
            "/api/projects/{key}/stories/{id}/split/apply",
            post(apply_split),
        )
        .route(
            "/api/projects/{key}/stories/{id}/{action}",
            post(story_action),
        )
        .route("/api/projects/{key}/testsets/suggest", post(start_group))
        .route("/api/projects/{key}/testsets/progress", get(group_progress))
        .route("/api/projects/{key}/testsets/cancel", post(cancel_group))
        .route(
            "/api/projects/{key}/testsets/suggestions",
            get(group_suggestions),
        )
        .route(
            "/api/projects/{key}/testsets/suggestions/{id}/{action}",
            post(group_suggestion_status),
        )
        .route(
            "/api/projects/{key}/testsets/{set}/tests",
            post(change_set_tests),
        )
        .route("/api/projects/{key}/versions", get(versions))
        .route("/api/projects/{key}/components", get(components))
        .route("/api/projects/{key}/regression", get(regression))
        .route(
            "/api/projects/{key}/regression/execution",
            post(regression_execution),
        )
        .route("/api/jira-log", get(jira_log))
        .route("/api/jira-log/duplicates", get(jira_duplicates))
        .route(
            "/api/jira-log/duplicates/{id}/dismiss",
            post(dismiss_duplicate),
        )
        .route("/api/jira-log/{id}/undo", post(undo_change))
        .route("/api/projects/{key}/suite", get(test_suite))
        .route(
            "/api/projects/{key}/signoff",
            get(signoff_report).post(sign_off),
        )
        .route("/api/projects/{key}/signoff/standards", put(leave_out))
        .route("/api/projects/{key}/signoff/{id}", get(signoff_doc))
        .route(
            "/api/projects/{key}/signoff/{id}/comment",
            post(post_signoff),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/burndown",
            get(execution_burndown),
        )
        .route(
            "/api/projects/{key}/automation/{test}",
            post(automation_script),
        )
        .route("/api/projects/{key}/sprints", get(sprint_list))
        .route("/api/projects/{key}/sprints/{id}", get(sprint_view))
        .route("/api/projects/{key}/stories/{id}/chain", get(story_chain))
        .route(
            "/api/projects/{key}/readiness/{story}",
            post(check_readiness),
        )
        .route(
            "/api/projects/{key}/readiness/{story}/comment",
            post(readiness_comment),
        )
        .route("/api/projects/{key}/bugs/steps", get(bug_steps))
        .route("/api/projects/{key}/bugs/draft", post(draft_bug))
        .route("/api/projects/{key}/bugs/feedback", post(report_feedback))
        .route(
            "/api/projects/{key}/feedback",
            get(feedback_on).post(give_feedback),
        )
        .route("/api/projects/{key}/feedback/undo", post(undo_feedback))
        .route(
            "/api/projects/{key}/feedback/remember",
            post(remember_feedback),
        )
        .route("/api/projects/{key}/bugs", post(create_bug))
        .route("/api/projects/{key}/tracking", get(tracking))
        .route("/api/projects/{key}/executions", post(execution_for))
        .route("/api/projects/{key}/executions/{exec}", get(execution))
        .route(
            "/api/projects/{key}/executions/{exec}/retest",
            post(execution_retest),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/run",
            get(run_overview),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/run/{test}",
            get(run_test).put(record_result).delete(drop_result),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/run/{test}/report",
            get(run_report).put(keep_report).delete(drop_report),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/run/{test}/files",
            post(add_run_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::runs::MAX_FILE + 4096,
            )),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/results-file",
            post(read_results)
                .put(record_results)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::junit::MAX_FILE + 4096,
                )),
        )
        .route(
            "/api/projects/{key}/executions/{exec}/send",
            post(send_results),
        )
        .route(
            "/api/projects/{key}/run-files/{id}",
            get(run_file).delete(drop_run_file),
        )
        .route(
            "/api/projects/{key}/attachments/{issue}",
            post(attach_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::runs::MAX_FILE + 4096,
            )),
        )
        .route(
            "/api/projects/{key}/reset",
            get(stored_data).post(reset_project),
        )
        .route(
            "/api/storage/embeddings",
            get(embedding_storage).delete(clear_embeddings),
        )
        .route("/api/projects/{key}/traceability.xlsx", get(traceability))
        .route("/api/projects/{key}/drafts/export", get(export_drafts))
        .route("/api/projects/{key}/stale/reviewed", post(stale_reviewed))
        .route(
            "/api/projects/{key}/tests/{test}/update",
            post(propose_update).put(write_update),
        )
        .route(
            "/api/projects/{key}/issues/{issue}/status",
            get(status_changes).post(change_status),
        )
        .route("/api/projects/{key}/test-plans", get(open_plans))
        .route("/api/drafts/{id}/links", post(link_draft_again))
        .route("/api/jira-token", get(jira_token))
        .route("/api/projects/{key}/report", get(report))
        .route("/api/projects/{key}/drafts", get(drafts).post(add_draft))
        .route("/api/projects/{key}/drafts/bulk", post(bulk_edit_drafts))
        .route("/api/projects/{key}/drafts/fields", post(set_draft_fields))
        .route(
            "/api/projects/{key}/new-tests/defaults",
            get(new_test_defaults).put(put_new_test_defaults),
        )
        .route(
            "/api/projects/{key}/new-tests/suggestions",
            get(new_test_suggestions),
        )
        .route("/api/projects/{key}/publish", post(publish_drafts))
        .route("/api/drafts/{id}", put(edit_draft))
        .route("/api/drafts/{id}/approve", post(approve))
        .route("/api/drafts/{id}/reject", post(reject))
        .route("/api/drafts/{id}/reopen", post(reopen_draft))
        .route("/api/update", get(update_status))
        .route("/api/notices", get(notices))
        .route("/api/notify", post(notify))
        .route("/api/sign-in", post(sign_in))
        .route("/api/sign-out", post(sign_out))
        .route("/api/backup", get(download_backup))
        .route("/api/backup/check", post(check_backup))
        .route("/api/backup/restore", post(restore_backup))
        .route("/api/update/changes", get(update_changes))
        .route("/api/update/seen", post(update_seen))
        .route("/api/update/check", post(update_check))
        .route("/api/update/install", post(update_install))
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

fn host_only(h: &str) -> &str {
    let h = h.trim();
    if let Some(rest) = h.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default();
    }
    h.rsplit_once(':').map(|(a, _)| a).unwrap_or(h)
}

/// Protect the local server from other websites open in the user's browser:
/// - changing requests must come from this app's own page (Origin = Host), which blocks CSRF;
/// - when bound to loopback, the Host must be a loopback name, which blocks DNS rebinding.
async fn guard(
    State(app): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if app.loopback_only && !matches!(host_only(&host), "127.0.0.1" | "localhost" | "::1") {
        return ApiError(StatusCode::FORBIDDEN, "Host not allowed".into()).into_response();
    }
    if !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        if let Some(origin) = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            let origin_host = origin.split("://").nth(1).unwrap_or_default();
            if origin_host != host {
                return ApiError(StatusCode::FORBIDDEN, "Cross-site request blocked".into())
                    .into_response();
            }
        }
    }
    let path = req.uri().path();
    let open = ["/api/sign-in", "/logo.svg"].contains(&path);
    if let Some(a) = app.access.as_ref().filter(|_| !open) {
        if !a.allows(req.headers()) {
            let mut r = if path.starts_with("/api/") {
                let why = "You are signed out. Reload the page to sign in.";
                ApiError(StatusCode::UNAUTHORIZED, why.into()).into_response()
            } else {
                (StatusCode::UNAUTHORIZED, Html(LOGIN_HTML)).into_response()
            };
            let h = r.headers_mut();
            h.insert("x-sign-in", HeaderValue::from_static("1"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return r;
        }
    }
    // "Read Jira again": nothing kept from earlier reads is used (see jira_cache)
    if req.headers().contains_key("x-jira-fresh") {
        app.get().jira.forget();
    }
    {
        let what = crate::privacy::About {
            project: crate::privacy::project_in(req.uri().path()),
            ..Default::default()
        };
        // the pattern of the address: without the keys that are in it
        let path = req.extensions().get::<axum::extract::MatchedPath>();
        let path = path.map_or("(unknown)", |p| p.as_str());
        let request = format!("{} {path}", req.method());
        let work = crate::privacy::about(what, next.run(req));
        let work = crate::diagnostics::log::request(request, work, |r| r.status().as_u16());
        let (mut r, notes) = crate::fit::watch(work).await;
        // the page says so next to the answer
        for (name, told) in [
            ("x-ai-cut", notes.cut()),
            ("x-ai-addressed", notes.addressed()),
            ("x-ai-backup", notes.backup().replace('\n', " ")),
        ] {
            if let (false, Ok(v)) = (told.is_empty(), HeaderValue::from_str(&told)) {
                r.headers_mut().insert(name, v);
            }
        }
        r
    }
}

async fn config(State(app): State<AppState>) -> Json<Value> {
    let a = app.get();
    let s = &a.s;
    Json(json!({
        "demo_mode": s.demo_mode, "auto_publish": s.auto_publish, "dry_run": s.dry_run,
        "model": s.ai_model,
        "api_style": if s.ai_api_style == ApiStyle::Anthropic { "anthropic" } else { "openai" },
        "link_rules": s.link_rules.len(),
        "test_issue_type": s.test_issue_type, "link_type": s.test_link_type, "ncr_types": s.ncr_types,
        // most severe first (Settings → NCRs and severity); empty = worked out from the values
        "severity_values": s.severity_values,
        // for links to issues; none in demo mode
        "test_fix_version": s.test_fix_version, "test_steps_mode": s.test_steps_mode,
        "test_format": s.test_format, "test_labels": s.test_labels,
        "max_publish_per_run": s.max_publish_per_run,
        "jira_url": if s.demo_mode { String::new() } else { s.jira_base_url.trim_end_matches('/').to_string() },
        "jira_configured": crate::settings::jira_configured(s),
        "ai_configured": crate::settings::ai_configured(s),
        "confluence": !crate::confluence::base_of(s).is_empty(),
        "settings_need_token": app.admin_token.is_some(),
        // somebody signed in, and can sign out
        "signed_in": app.access.is_some(),
    }))
}

/// All Jira projects, each with `pinned` and `last_analysed` (null if never).
async fn projects(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let a = app.get();
    let pinned: HashSet<String> = app.prefs().pinned.into_iter().map(|p| p.key).collect();
    let analysed = app.store.last_analysed()?;
    let mut list = serde_json::to_value(a.jira.list_projects().await?)?;
    for p in list.as_array_mut().into_iter().flatten() {
        let key = p["key"].as_str().unwrap_or_default().to_string();
        p["pinned"] = json!(pinned.contains(&key));
        p["last_analysed"] = json!(analysed.get(&key));
    }
    Ok(Json(list))
}

#[derive(Deserialize, Default)]
struct AnalyzeQuery {
    /// Start the analysis and return at once; follow it with GET .../progress.
    background: Option<bool>,
    /// Ignore results from earlier runs and analyse every story again.
    fresh: Option<bool>,
}

/// Ends a job that its task left without a word: the task crashed, or the request it ran in was
/// dropped. A job left "running" would block the project until the app is restarted.
struct EndJob<'a>(&'a Tracker);
impl Drop for EndJob<'_> {
    fn drop(&mut self) {
        if self.0.running() {
            let why = if std::thread::panicking() {
                "The app stopped this because of an internal error. Completed work is kept; \
                 start it again. If it happens again, report it with the app's log."
            } else {
                "The connection was closed before this finished. Start it again."
            };
            self.0.finish(JobState::Failed, Some(why.into()));
        }
    }
}

/// How a job that returned an error ended.
fn end_with(t: &Tracker, e: &anyhow::Error) {
    if e.is::<crate::analyzer::Cancelled>() || t.cancelled() {
        t.finish(JobState::Cancelled, None)
    } else if e.is::<crate::analyzer::BudgetReached>() {
        t.finish(JobState::LimitReached, Some(format!("{e:#}")))
    } else {
        t.finish(JobState::Failed, Some(crate::trouble::text(e)))
    }
}

/// Run `work` in the background and record in `t` how it ended (Ok: the note to show). `what`:
/// for the log.
fn run_background<F>(t: Arc<Tracker>, what: String, work: F)
where
    F: std::future::Future<Output = anyhow::Result<String>> + Send + 'static,
{
    let about = crate::privacy::now_about();
    tokio::spawn(async move {
        let end = EndJob(&t);
        let work = async {
            let r = work.await;
            note_error(&what, &r);
            r
        };
        let work = crate::progress::job(&t, crate::privacy::about(about, work));
        let (done, notes) = crate::fit::watch(work).await;
        match done {
            Ok(note) => {
                let mut all = vec![note, notes.cut(), notes.addressed(), notes.backup()];
                all.retain(|t| !t.is_empty());
                t.set_note(&all.join("\n"));
                t.finish(JobState::Done, None);
            }
            Err(e) => end_with(&t, &e),
        }
        drop(end);
    });
}

/// What the AI left unchecked in a job that otherwise worked, and why.
fn not_checked(n: u64, why: &Value, more: &str) -> String {
    if n == 0 {
        return String::new();
    }
    let why = why.as_str().unwrap_or("it gave no answer about them");
    format!("\nNot checked by the AI: {n}.{more} Run the check again to add them.\nReason: {why}")
}

/// Remember that the project's analysis ended without a report (`None`: it left one, or it goes
/// on later), so the scheduler does not start it again at once.
fn note_run_ended(store: &Store, key: &str, ended: Option<Ended>) {
    let r = store.change_setting(RUNS_ENDED_KEY, |old| {
        let mut m = match old {
            Some(Value::Object(m)) => m,
            _ => Default::default(),
        };
        match ended {
            Some(e) => m.insert(key.into(), json!({"ended": e, "at": crate::store::now()})),
            None => m.remove(key),
        };
        Ok(Value::Object(m))
    });
    if let Err(e) = r {
        tracing::warn!("could not record how the analysis of {key} ended: {e:#}");
    }
}

/// How and when the project's last analysis ended, if it left no report.
fn run_ended(store: &Store, key: &str) -> Option<(Ended, jiff::Timestamp)> {
    let v = store.get_setting(RUNS_ENDED_KEY).ok().flatten()?;
    let r = v.get(key)?;
    Some((
        serde_json::from_value(r["ended"].clone()).ok()?,
        crate::dates::time(r["at"].as_str()?)?,
    ))
}

/// The outcome of the project's last analysis in a few words.
fn analysis_words(store: &Store, key: &str) -> String {
    let last = store.history(key, 1).unwrap_or_default().pop();
    let t = last.map(|h| h["totals"].clone()).unwrap_or_default();
    let n = |k: &str| t[k].as_f64().unwrap_or(0.0).round() as u64;
    let (all, tested) = match t["stories"].is_null() {
        true => (n("requirements"), n("covered")),
        false => (n("stories"), n("stories_covered")),
    };
    if n("requirements") == 0 {
        return String::new();
    }
    format!(
        "Stories with a test: {}% ({tested} of {all}). New test drafts: {}.",
        (100.0 * tested as f64 / all.max(1) as f64).round(),
        n("new_drafts")
    )
}

/// Write down why a job ended; to be called within it.
fn note_error<T>(what: &str, r: &anyhow::Result<T>) {
    match r {
        Err(e) if !e.is::<crate::analyzer::Cancelled>() => tracing::error!("{what}: {e:#}"),
        _ => {}
    }
}

/// Run an analysis and record its outcome in `t`.
async fn run_job(a: Arc<Analyzer>, key: &str, t: &Tracker, fresh: bool) -> anyhow::Result<Value> {
    let _end = EndJob(t);
    // until it ends otherwise: a crash counts as a failed run
    note_run_ended(&a.store, key, Some(Ended::Failed));
    // an analysis reads Jira as it is now
    a.jira.forget();
    let work = async {
        let r = a.run_tracked(key, t, fresh).await;
        note_error(&format!("analysis of {key}"), &r);
        r
    };
    let result = crate::progress::job(t, work).await;
    let ended = match &result {
        Ok(_) => None,
        Err(e) if e.is::<crate::analyzer::Cancelled>() => Some(Ended::Cancelled),
        Err(e) if e.is::<crate::analyzer::BudgetReached>() => Some(Ended::LimitReached),
        Err(_) => Some(Ended::Failed),
    };
    note_run_ended(&a.store, key, ended);
    if ended == Some(Ended::LimitReached) && t.snapshot().automatic {
        t.set_note(
            "Completed stories are kept. The analysis continues at the next automatic run, or when you analyze the project.",
        );
    }
    match &result {
        Ok(_) => t.finish(JobState::Done, None),
        Err(e) => end_with(t, e),
    }
    result
}

impl App {
    /// Register a new analysis of `key`, unless one is running (then that one is returned as Err).
    fn new_job(&self, key: &str) -> Result<Arc<Tracker>, Arc<Tracker>> {
        let mut jobs = self.jobs.locked();
        if let Some(running) = jobs.get(key).filter(|t| t.running()) {
            return Err(running.clone());
        }
        let t = Arc::new(Tracker::new(key));
        let a = self.get();
        // also of jobs without a budget
        t.attach_meter(a.ai.meter(), 0);
        let (store, this) = (self.store.clone(), Arc::downgrade(&t));
        t.when_ended(move |s| {
            let Some(t) = this.upgrade() else { return };
            match crate::diagnostics::keep(&store, s, t.job(), t.take_trails()) {
                Ok(run) => t.set_findings(run.findings()),
                Err(e) => tracing::warn!("what a task did was not recorded: {e:#}"),
            }
        });
        let s = &a.s;
        if s.notify_jobs {
            let (notices, store, after) =
                (self.notices.clone(), self.store.clone(), s.notify_after_s);
            t.when_ended(move |s| {
                if s.elapsed_s < after {
                    return;
                }
                if let Some(mut n) = crate::notices::of_job(s) {
                    if n.text.is_empty() && n.tab == "report" {
                        n.text = analysis_words(&store, &n.project);
                    }
                    notices.add(n);
                }
            });
        }
        jobs.insert(key.to_string(), t.clone());
        Ok(t)
    }

    /// Start an analysis in the background. Err(running job) if one is already running.
    pub fn start_job(&self, key: &str, fresh: bool) -> Result<Arc<Tracker>, Arc<Tracker>> {
        let t = self.new_job(key)?;
        let (a, job, key) = (self.get(), t.clone(), key.to_string());
        tokio::spawn(async move {
            let what = crate::privacy::About {
                project: key.clone(),
                ..Default::default()
            };
            // how it ended is in the job
            let _ = crate::privacy::about(what, run_job(a, &key, &job, fresh)).await;
        });
        Ok(t)
    }

    pub fn prefs(&self) -> Prefs {
        read_prefs(self.store.get_setting(PREFS_KEY).ok().flatten())
    }
}

/// Saved preferences; a value this version cannot read costs that one preference.
fn read_prefs(saved: Option<Value>) -> Prefs {
    let Some(v) = saved else {
        return Prefs::default();
    };
    if let Ok(p) = serde_json::from_value(v.clone()) {
        return p;
    }
    let fields = v.as_object().cloned().unwrap_or_default();
    let good: serde_json::Map<String, Value> = fields
        .into_iter()
        .filter(|(k, v)| serde_json::from_value::<Prefs>(json!({ k: v })).is_ok())
        .collect();
    serde_json::from_value(Value::Object(good)).unwrap_or_default()
}

async fn analyze(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<AnalyzeQuery>,
) -> ApiResult<Response> {
    let fresh = q.fresh.unwrap_or(false);
    let conflict = |running: Arc<Tracker>| {
        Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "An analysis of this project is already running.",
                "progress": running.snapshot(),
            })),
        )
            .into_response())
    };
    if q.background.unwrap_or(false) {
        return match app.start_job(&key, fresh) {
            Ok(t) => Ok((
                StatusCode::ACCEPTED,
                Json(json!({"progress": t.snapshot()})),
            )
                .into_response()),
            Err(running) => conflict(running),
        };
    }
    let t = match app.new_job(&key) {
        Ok(t) => t,
        Err(running) => return conflict(running),
    };
    Ok(Json(run_job(app.get(), &key, &t, fresh).await?).into_response())
}

// ---------------------------------------------------------------- my projects

const PREFS_KEY: &str = "project_prefs";

/// Per-user choices about projects, kept in the database.
#[derive(Clone, Debug, serde::Serialize, Deserialize)]
pub struct Prefs {
    /// "My projects": pinned to the top, shown in the overview and kept up to date.
    #[serde(default)]
    pub pinned: Vec<PinnedProject>,
    /// The project opened last.
    #[serde(default)]
    pub last: Option<String>,
    /// "system" (follow the OS), "light" or "dark".
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Snow and lights around New Year; the page knows the days.
    #[serde(default = "yes")]
    pub new_year: bool,
    /// "engineer" (one project at a time) or "lead" (all pinned projects).
    #[serde(default = "default_mode")]
    pub mode: String,
    /// Interface language: "en" or "tr"; empty = not chosen yet (the browser's language).
    #[serde(default)]
    pub lang: String,
    /// The setup assistant: "" = not seen, "done" or "skipped" (then it is not opened by itself).
    #[serde(default)]
    pub setup: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            pinned: vec![],
            last: None,
            theme: default_theme(),
            new_year: true,
            mode: default_mode(),
            lang: String::new(),
            setup: String::new(),
        }
    }
}

fn default_theme() -> String {
    "system".into()
}

fn default_mode() -> String {
    "engineer".into()
}

#[derive(Clone, Debug, serde::Serialize, Deserialize)]
pub struct PinnedProject {
    pub key: String,
    #[serde(default)]
    pub name: String,
}

async fn get_prefs(State(app): State<AppState>) -> Json<Prefs> {
    Json(app.prefs())
}

#[derive(Deserialize)]
struct PrefsPatch {
    /// Pin (true) or unpin (false) a project.
    pin: Option<PinChange>,
    /// Remember the project opened last.
    last: Option<String>,
    /// New order of the pinned projects (keys).
    order: Option<Vec<String>>,
    /// "system", "light" or "dark".
    theme: Option<String>,
    new_year: Option<bool>,
    /// "engineer" or "lead".
    mode: Option<String>,
    /// "en" or "tr".
    lang: Option<String>,
    /// "done", "skipped" or "" (show the setup assistant again).
    setup: Option<String>,
}

#[derive(Deserialize)]
struct PinChange {
    key: String,
    #[serde(default)]
    name: String,
    pinned: bool,
}

async fn put_prefs(
    State(app): State<AppState>,
    Json(p): Json<PrefsPatch>,
) -> ApiResult<Json<Prefs>> {
    for (v, allowed, what) in [
        (
            &p.theme,
            &["system", "light", "dark"][..],
            "theme must be system, light or dark",
        ),
        (
            &p.mode,
            &["engineer", "lead"][..],
            "mode must be engineer or lead",
        ),
        (&p.lang, &["en", "tr"][..], "lang must be en or tr"),
        (
            &p.setup,
            &["", "done", "skipped"][..],
            "setup must be done, skipped or empty",
        ),
    ] {
        if v.as_ref().is_some_and(|v| !allowed.contains(&v.as_str())) {
            return Err(ApiError(StatusCode::BAD_REQUEST, what.into()));
        }
    }
    // in one step, so two changes at the same time are both kept
    let saved = app.store.change_setting(PREFS_KEY, |old| {
        let mut prefs = read_prefs(old);
        if let Some(c) = p.pin {
            prefs.pinned.retain(|x| x.key != c.key);
            if c.pinned {
                prefs.pinned.push(PinnedProject {
                    key: c.key,
                    name: c.name,
                });
            }
        }
        if let Some(last) = p.last {
            prefs.last = Some(last).filter(|k| !k.is_empty());
        }
        if let Some(order) = p.order {
            prefs
                .pinned
                .sort_by_key(|x| order.iter().position(|k| *k == x.key).unwrap_or(usize::MAX));
        }
        prefs.new_year = p.new_year.unwrap_or(prefs.new_year);
        for (new, field) in [
            (p.theme, &mut prefs.theme),
            (p.mode, &mut prefs.mode),
            (p.lang, &mut prefs.lang),
            (p.setup, &mut prefs.setup),
        ] {
            if let Some(v) = new {
                *field = v;
            }
        }
        Ok(serde_json::to_value(prefs)?)
    })?;
    Ok(Json(serde_json::from_value(saved)?))
}

#[derive(Deserialize)]
struct NewsQuery {
    days: Option<i64>,
    /// Your own changes too
    #[serde(default)]
    own: bool,
    /// Ask Jira again
    #[serde(default)]
    fresh: bool,
}

/// What others added or changed in your projects and what to do about it, and your open issues.
/// A project that could not be read does not hide the others.
async fn news(State(app): State<AppState>, Query(q): Query<NewsQuery>) -> ApiResult<Json<Value>> {
    let a = app.get();
    if q.fresh {
        a.jira.forget();
    }
    let days = q.days.unwrap_or(7).clamp(1, crate::news::MAX_DAYS);
    let prefs = app.prefs();
    let mut keys: Vec<String> = prefs.pinned.iter().map(|p| p.key.clone()).collect();
    if keys.is_empty() {
        keys.extend(prefs.last);
    }
    // without your name every change counts as somebody else's
    let me = match a.jira.myself().await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("your Jira user not read: {e:#}");
            None
        }
    };
    let marks = crate::news::done_marks(&app.store)?;
    let now = jiff::Timestamp::now();
    let read = keys
        .iter()
        .map(|k| a.project_news(k, days, q.own, me.as_ref(), &marks, now));
    let (found, mine) = tokio::join!(futures::future::join_all(read), async {
        if keys.is_empty() || me.is_none() {
            return Ok(vec![]);
        }
        a.my_open_issues(&keys, crate::dates::today()).await
    });
    let (mut items, mut problems) = (vec![], vec![]);
    for (k, r) in keys.iter().zip(found) {
        match r {
            Ok(v) => items.extend(v),
            Err(e) => problems.push(json!({"project": k, "error": crate::trouble::text(&e)})),
        }
    }
    crate::news::sort(&mut items);
    let mine = mine.unwrap_or_else(|e| {
        problems.push(json!({"project": "", "error": crate::trouble::text(&e)}));
        vec![]
    });
    Ok(Json(json!({
        "days": days, "projects": keys, "items": items, "mine": mine, "problems": problems,
        "me": me.map(|m| m.name), "read_at": crate::dates::stamp(),
    })))
}

#[derive(Deserialize)]
struct NewsDone {
    /// issue -> the time of its last change that was seen; empty: not done after all
    marks: std::collections::BTreeMap<String, String>,
}

/// Mark news as done (kept in the app, Jira is not changed).
async fn news_done(State(app): State<AppState>, Json(b): Json<NewsDone>) -> ApiResult<Json<Value>> {
    let bad = |at: &String| !at.is_empty() && crate::dates::time(at).is_none();
    if b.marks.len() > 5000 || b.marks.keys().any(|k| k.len() > 100) || b.marks.values().any(bad) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "each mark needs an issue key and the time of its last change".into(),
        ));
    }
    crate::news::mark_done(&app.store, &b.marks, jiff::Timestamp::now())?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct OverviewOf {
    /// Only this project, pinned or not.
    project: Option<String>,
}

/// One card per pinned project, or for the one asked for: latest numbers, what changed, drafts
/// waiting, running analysis.
async fn overview(
    State(app): State<AppState>,
    Query(q): Query<OverviewOf>,
) -> ApiResult<Json<Value>> {
    let mut shown = app.prefs().pinned;
    if let Some(key) = q.project {
        shown.retain(|p| p.key == key);
        if shown.is_empty() {
            shown.push(PinnedProject {
                key,
                name: String::new(),
            });
        }
    }
    let mut out = Vec::new();
    for p in &shown {
        let long = app.store.history(&p.key, 12)?;
        let hist = &long[long.len().saturating_sub(2)..];
        let latest = hist.last().cloned();
        let drafts = app.store.draft_counts(&p.key)?;
        let job = app
            .jobs
            .locked()
            .get(&p.key)
            .filter(|t| t.running())
            .map(|t| json!(t.snapshot()));
        let attention = needs_work(&app, &p.key)?;
        let (stories, tests) = app.get().other_drafts_open(&p.key)?;
        out.push(json!({
            "key": p.key,
            "name": p.name,
            "latest": latest,
            // drafts to review that are no test drafts of an analysis or a standard
            "others": {"stories": stories, "tests": tests},
            "previous": (hist.len() == 2).then(|| hist[0].clone()),
            "trend": long.iter().map(|h| h["totals"]["coverage_pct"].clone()).collect::<Vec<_>>(),
            "score_trend": long.iter().map(|h| h["totals"]["avg_coverage_score"].clone()).collect::<Vec<_>>(),
            "drafts": drafts,
            "attention": attention,
            "running": job,
        }));
    }
    let next_window = {
        let s = &app.get().s;
        crate::schedule::Window::from_settings(&s.auto_analyze_from, &s.auto_analyze_to).map(|w| {
            let at = w.next_open(&jiff::ZonedDateTime::now());
            at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
        })
    };
    Ok(Json(json!({
        "projects": out,
        "auto_analyze_hours": app.get().s.auto_analyze_hours,
        "auto_analyze_from": app.get().s.auto_analyze_from,
        "auto_analyze_to": app.get().s.auto_analyze_to,
        "next_window": next_window,
    })))
}

// ---------------------------------------------------------------- team

/// Most team members kept.
const MAX_MEMBERS: usize = 100;

/// The lead's team: Jira users with an optional role, kept in the settings table.
fn team(app: &App) -> anyhow::Result<Value> {
    Ok(app.store.get_setting("team")?.unwrap_or_else(|| json!([])))
}

async fn team_get(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(team(&app)?))
}

#[derive(Deserialize)]
struct Member {
    id: String,
    name: String,
    #[serde(default)]
    role: String,
}

#[derive(Deserialize)]
struct TeamBody {
    members: Vec<Member>,
}

/// Replace the team.
async fn team_put(State(app): State<AppState>, Json(b): Json<TeamBody>) -> ApiResult<Json<Value>> {
    if b.members.len() > MAX_MEMBERS {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_MEMBERS} team members"),
        ));
    }
    let mut out: Vec<Value> = vec![];
    for m in b.members {
        let (id, name, role) = (m.id.trim(), m.name.trim(), m.role.trim());
        if id.is_empty() || id.len() > 200 || name.is_empty() || name.chars().count() > 100 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "each member needs a Jira user and a name (up to 100 characters)".into(),
            ));
        }
        if role.chars().count() > 60 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "a role is at most 60 characters".into(),
            ));
        }
        if !out.iter().any(|o| o["id"] == id) {
            out.push(json!({"id": id, "name": name, "role": role}));
        }
    }
    let v = json!(out);
    app.store.put_setting("team", &v)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct UserQuery {
    #[serde(default)]
    q: String,
}

/// Jira users matching a name or email, to add to the team.
async fn jira_users(
    State(app): State<AppState>,
    Query(q): Query<UserQuery>,
) -> ApiResult<Json<Value>> {
    let q = q.q.trim();
    if q.chars().count() < 2 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "type at least 2 letters".into(),
        ));
    }
    let q: String = q.chars().take(100).collect();
    Ok(Json(json!(app.get().jira.find_users(&q).await?)))
}

/// The Jira user of the app's token ({} when Jira does not say).
async fn jira_me(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let me = app.get().jira.myself().await?;
    Ok(Json(me.map_or(json!({}), |u| json!(u))))
}

#[derive(Deserialize)]
struct AssignBody {
    /// Jira id of the user; empty = unassign
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
}

/// Assign an issue of the project in Jira.
async fn assign_issue(
    State(app): State<AppState>,
    Path((key, issue)): Path<(String, String)>,
    Json(b): Json<AssignBody>,
) -> ApiResult<Json<Value>> {
    let issue = project_keys(&key, &[issue])?.remove(0);
    let (id, name) = (b.id.trim(), b.name.trim());
    if id.len() > 200 || name.chars().count() > 200 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "user id or name too long".into(),
        ));
    }
    let a = app.get();
    if a.s.dry_run {
        tracing::info!(
            "[dry-run] would assign {issue} to {}",
            if id.is_empty() { "nobody" } else { name }
        );
        return Ok(Json(json!({"ok": true, "dry_run": true})));
    }
    a.jira.assign(&issue, id, name).await?;
    app.plans_changed();
    Ok(Json(
        json!({"ok": true, "dry_run": false, "issue": issue, "assignee": if id.is_empty() { "" } else { name }}),
    ))
}

#[derive(Deserialize)]
struct PlanDateBody {
    /// YYYY-MM-DD; empty = no date of your own
    #[serde(default)]
    date: String,
}

/// The lead's own date for a test plan or execution, kept in the app (Jira is not changed).
/// Lists already read are updated in place, so nothing is read from Jira again.
async fn set_plan_date(
    State(app): State<AppState>,
    Path((key, issue)): Path<(String, String)>,
    Json(b): Json<PlanDateBody>,
) -> ApiResult<Json<Value>> {
    let issue = project_keys(&key, &[issue])?.remove(0);
    let date = b.date.trim();
    if !date.is_empty() && (date.len() != 10 || crate::dates::day(date).is_none()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the date must be YYYY-MM-DD".into(),
        ));
    }
    if !crate::lead::keep_date(&app.store, &issue, date)? {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "too many dates saved".into(),
        ));
    }
    let today = crate::dates::today();
    let mine = (!date.is_empty()).then_some(date);
    for (k, (_, v)) in app.lead_cache.locked().iter_mut() {
        if !k.starts_with("plans:") {
            continue;
        }
        let mut changed = false;
        for i in v["items"].as_array_mut().into_iter().flatten() {
            if i["key"] == issue.as_str() {
                crate::lead::retarget(i, mine, today);
                changed = true;
            }
        }
        if changed && v.get("workload").is_some() {
            let items = v["items"].as_array().cloned().unwrap_or_default();
            v["workload"] = json!(crate::lead::workload(&items));
        }
    }
    Ok(Json(json!({"ok": true, "issue": issue, "date": date})))
}

// ---------------------------------------------------------------- lead view

/// Every product and project of the Portfolio with its status, from what was read and analysed
/// before (nothing is fetched).
fn portfolio(app: &App) -> anyhow::Result<Value> {
    let world = portfolio::world(app)?;
    let limits = crate::lead::limits(&app.store)?;
    let a = app.get();
    let mut out = Vec::new();
    for p in &world.map.items {
        let key = &p.project;
        let hist = app.store.history(key, 12)?;
        let latest = hist.last().cloned();
        let previous = (hist.len() >= 2).then(|| hist[hist.len() - 2].clone());
        let attention = needs_work(app, key)?;
        let recurred = a
            .last_verification(key)?
            .and_then(|r| r["counts"]["recurred"].as_u64())
            .unwrap_or(0);
        let last = latest
            .as_ref()
            .and_then(|l| l["created_at"].as_str().map(String::from));
        let age = last
            .as_deref()
            .and_then(crate::dates::time)
            .map(|d| crate::dates::since(d).as_hours() / 24);
        let drafts = app.store.draft_counts(key)?;
        let running = app
            .jobs
            .locked()
            .get(key)
            .filter(|t| t.running())
            .map(|t| json!(t.snapshot()));
        // without a reading for the Portfolio, the last analysis says how the project stands
        let facts = world.facts(&p.id);
        let read = facts.is_some();
        let facts = facts.or_else(|| {
            let at = last.as_deref().unwrap_or_default();
            crate::lead::Facts::of_analysis(latest.as_ref(), &attention, at)
        });
        let health = crate::lead::project_health(
            facts.as_ref(),
            latest.as_ref(),
            previous.as_ref(),
            &attention,
            recurred,
            &limits,
        );
        let uses = world.map.relations.iter().filter(|r| r.from == p.id);
        out.push(json!({
            "id": p.id,
            "key": key,
            "name": p.name,
            "kind": p.kind,
            "customer": p.customer,
            "family": p.family,
            "uses": uses.map(|r| r.to.clone()).collect::<Vec<_>>(),
            "facts": facts,
            "read": read,
            "latest": latest,
            "previous": previous,
            "trend": hist.iter().map(|h| h["totals"]["coverage_pct"].clone()).collect::<Vec<_>>(),
            "last_analysed": last,
            "age_days": age,
            "attention": attention,
            "ncrs_recurred": recurred,
            "drafts_pending": drafts.get("draft").copied().unwrap_or(0),
            "drafts_approved": drafts.get("approved").copied().unwrap_or(0),
            "story_gaps": a.story_gap_summary(key)?,
            "health": health,
            "running": running,
        }));
    }
    Ok(json!({
        "projects": out,
        "limits": limits,
        "usual_limits": crate::lead::Limits::default(),
        "auto_analyze_hours": a.s.auto_analyze_hours,
        "refresh": a.s.portfolio_refresh,
    }))
}

async fn lead_portfolio(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(portfolio(&app)?))
}

#[derive(Deserialize)]
struct LeadQuery {
    /// 1 = read Jira again instead of the copy from the last few minutes
    fresh: Option<u8>,
    format: Option<String>,
    /// 1 = the status report without single test plans and executions
    brief: Option<u8>,
    /// What the status report is about, see `World::scope_of`; empty: everything
    #[serde(default)]
    scope: String,
}

/// An error of Jira or the AI server, at a length a page can show.
fn jira_error_text(e: &anyhow::Error) -> String {
    let long = if crate::ai::from_ai(e) { 900 } else { 500 };
    crate::trouble::text(e).chars().take(long).collect()
}

/// How long releases and test plans read from Jira are re-used.
const LEAD_CACHE_SECS: u64 = 300;

/// `what` ("releases" or "plans") for every pinned project, from the cache when fresh enough.
/// Projects Jira could not be read for are listed under `errors`.
async fn lead_data(app: &App, what: &str, fresh: bool) -> Value {
    let keys = app.prefs().pinned.into_iter().map(|p| p.key).collect();
    lead_data_of(app, what, keys, fresh).await
}

/// The same for these projects.
async fn lead_data_of(app: &App, what: &str, keys: Vec<String>, fresh: bool) -> Value {
    // a new analysis changes the coverage of releases: read again after one
    let analysed = app.store.last_analysed().unwrap_or_default();
    let stamps: Vec<&str> = keys
        .iter()
        .map(|k| analysed.get(k).map_or("", String::as_str))
        .collect();
    let cache_key = format!("{what}:{}:{}", keys.join(","), stamps.join(","));
    if fresh {
        app.get().jira.forget();
    } else if let Some((at, v)) = app.lead_cache.locked().get(&cache_key) {
        if at.elapsed().as_secs() < LEAD_CACHE_SECS {
            return v.clone();
        }
    }
    let a = app.get();
    let today = crate::dates::today();
    let days = a.s.lead_release_days as i64;
    let results: Vec<(String, anyhow::Result<Vec<Value>>)> = futures::stream::iter(keys)
        .map(|k| {
            let a = a.clone();
            let what = what.to_string();
            async move {
                let r = if what == "releases" {
                    a.upcoming_releases(&k, days, today).await
                } else {
                    a.test_plans(&k, today).await
                };
                (k, r)
            }
        })
        .buffered(4)
        .collect()
        .await;
    let read_at = crate::dates::stamp_exact();
    let mut items = Vec::new();
    let mut errors = Vec::new();
    // a project Jira could not be read for keeps its last good copy, marked as old
    let mut stale = Vec::new();
    for (k, r) in results {
        let keep = format!("{what}:project:{k}");
        match r {
            Ok(v) => {
                items.extend(v.iter().cloned());
                app.lead_cache.locked().insert(
                    keep,
                    (Instant::now(), json!({"items": v, "read_at": read_at})),
                );
            }
            Err(e) => {
                let error = jira_error_text(&e);
                let old = app.lead_cache.locked().get(&keep).cloned();
                match old {
                    Some((_, old)) => {
                        items.extend(old["items"].as_array().cloned().unwrap_or_default());
                        stale
                            .push(json!({"project": k, "error": error, "read_at": old["read_at"]}));
                    }
                    None => errors.push(json!({"project": k, "error": error})),
                }
            }
        }
    }
    let v = if what == "releases" {
        // overdue first, then by date; undated last
        items.sort_by_key(|r| r["days_left"].as_i64().unwrap_or(i64::MAX));
        json!({"releases": items, "errors": errors, "stale": stale, "days": days, "read_at": read_at})
    } else {
        crate::lead::newest_first(&mut items);
        let workload = crate::lead::workload(&items);
        json!({"items": items, "workload": workload, "errors": errors, "stale": stale, "read_at": read_at})
    };
    app.lead_cache
        .locked()
        .insert(cache_key, (Instant::now(), v.clone()));
    v
}

async fn lead_releases(State(app): State<AppState>, Query(q): Query<LeadQuery>) -> Json<Value> {
    Json(lead_data(&app, "releases", q.fresh == Some(1)).await)
}

async fn lead_plans(State(app): State<AppState>, Query(q): Query<LeadQuery>) -> Json<Value> {
    Json(lead_data(&app, "plans", q.fresh == Some(1)).await)
}

/// The status report of all pinned projects, or of a part of them (`scope`): Markdown (default) or
/// Excel (`format=xlsx`).
async fn lead_report(
    State(app): State<AppState>,
    Query(q): Query<LeadQuery>,
) -> ApiResult<Response> {
    let fresh = q.fresh == Some(1);
    let mut p = portfolio(&app)?;
    let scope = portfolio::scope(&app, &q.scope)?;
    let (mut r, mut t) = tokio::join!(
        lead_data(&app, "releases", fresh),
        lead_data(&app, "plans", fresh)
    );
    let today = crate::dates::today();
    let mut stamp = today.to_string();
    if let Some(scope) = &scope {
        crate::lead::narrow(&mut p, &mut r, &mut t, &scope.ids);
        let name = scope.title.chars().filter(char::is_ascii_alphanumeric);
        stamp = format!("{}-{today}", name.take(60).collect::<String>());
    }
    Ok(match q.format.as_deref().unwrap_or("md") {
        "md" => (
            [
                (
                    header::CONTENT_TYPE,
                    "text/markdown; charset=utf-8".to_string(),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    format!("inline; filename=\"test-status-{stamp}.md\""),
                ),
            ],
            crate::lead::status_markdown(
                &p,
                &r,
                &t,
                &crate::lead::ReportParts {
                    brief: q.brief == Some(1),
                    ..portfolio::report_parts(&app, scope.as_ref())?
                },
                today,
            ),
        )
            .into_response(),
        f @ ("docx" | "pdf") => {
            let more = portfolio::report_parts(&app, scope.as_ref())?;
            let d = crate::one_page::Portfolio {
                projects: &p,
                releases: &r,
                plans: &t,
                more: &more,
                scope: &q.scope,
            };
            let lang = crate::signoff::Lang::of(&app.get().s.output_language);
            let page = crate::one_page::of_portfolio(lang, &d, today);
            let f = crate::one_page::Format::of(f).unwrap_or(crate::one_page::Format::Pdf);
            one_page_file(&format!("test-status-{stamp}"), &page, f)?
        }
        "xlsx" => {
            let a = app.get();
            let browse = (!a.s.demo_mode && !a.s.jira_base_url.is_empty())
                .then(|| a.s.jira_base_url.trim_end_matches('/').to_string());
            let bytes = crate::lead::status_xlsx(&p, &r, &t, browse.as_deref())?;
            (
                [
                    (
                        header::CONTENT_TYPE,
                        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                            .to_string(),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"test-status-{stamp}.xlsx\""),
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "format must be md, xlsx, docx or pdf".into(),
            ))
        }
    })
}

/// What waits for the user in a project, from the last runs (nothing is fetched from Jira).
fn needs_work(app: &App, key: &str) -> anyhow::Result<Value> {
    let a = app.get();
    let fields = app.store.suggestions(key, Some("open"))?.len();
    let ncrs = a.last_verification(key)?.map_or(0, |r| {
        ["recurred", "weak_action", "no_test"]
            .iter()
            .map(|k| r["counts"][*k].as_u64().unwrap_or(0))
            .sum::<u64>()
    });
    let report = app.store.latest_report(key)?;
    let stale = report
        .as_ref()
        .and_then(|r| r["totals"]["tests_to_review"].as_u64())
        .unwrap_or(0);
    let open_ncrs = report
        .as_ref()
        .and_then(|r| r["ncr"]["open"].as_u64())
        .unwrap_or(0);
    let questions = a.knowledge_raw(key)?["questions"]
        .as_array()
        .map_or(0, Vec::len);
    let sets = a.test_set_suggestions(key)?.map_or(0, |v| {
        v["suggestions"]
            .as_array()
            .map_or(0, |x| x.iter().filter(|s| s["status"] == "open").count())
    });
    Ok(json!({
        "field_suggestions": fields, "ncrs_to_check": ncrs, "open_ncrs": open_ncrs,
        "tests_to_update": stale, "test_set_suggestions": sets, "questions": questions,
    }))
}

/// What waits in the test runs and releases of a project, or of every pinned one: failed tests,
/// test executions past their date and the next release. Read from Jira (kept for a few minutes),
/// so the pages ask for it after they are drawn.
async fn waiting(
    State(app): State<AppState>,
    Query(q): Query<OverviewOf>,
) -> ApiResult<Json<Value>> {
    let keys: Vec<String> = match q.project {
        Some(key) => vec![key],
        None => app.prefs().pinned.into_iter().map(|p| p.key).collect(),
    };
    let (plans, releases) = tokio::join!(
        lead_data_of(&app, "plans", keys.clone(), false),
        lead_data_of(&app, "releases", keys.clone(), false)
    );
    let out: serde_json::Map<String, Value> = keys
        .into_iter()
        .map(|k| {
            let of = |v: &Value| -> Vec<Value> {
                let l = v.as_array().into_iter().flatten();
                l.filter(|i| i["project"] == k).cloned().collect()
            };
            let v = crate::lead::waiting(&of(&plans["items"]), &of(&releases["releases"]));
            (k, v)
        })
        .collect();
    Ok(Json(Value::Object(out)))
}

#[derive(Deserialize)]
struct HistoryQuery {
    limit: Option<usize>,
}

/// A summary of every analysis of the project, oldest first.
async fn history(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app
        .store
        .history(&key, q.limit.unwrap_or(1000).min(100_000))?)))
}

/// Keep pinned projects up to date: every few minutes, start an analysis of each pinned project
/// whose last analysis is older than `auto_analyze_hours` (one project at a time). Unchanged
/// stories re-use earlier results, so a run only sends new or changed stories to the AI.
pub fn spawn_scheduler(app: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        loop {
            if let Err(e) = portfolio::nightly_pass(&app).await {
                tracing::warn!("automatic refresh of the portfolio: {e:#}");
            }
            if let Err(e) = scheduler_pass(&app).await {
                tracing::warn!("automatic analysis: {e:#}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    });
}

/// One pass of the scheduler (public for tests).
pub async fn scheduler_pass(app: &App) -> anyhow::Result<()> {
    let hours = app.get().s.auto_analyze_hours;
    if hours == 0 {
        return Ok(());
    }
    let a = app.get();
    if !(crate::settings::jira_configured(&a.s) && crate::settings::ai_configured(&a.s)) {
        return Ok(());
    }
    let window = || {
        let s = &app.get().s;
        crate::schedule::Window::from_settings(&s.auto_analyze_from, &s.auto_analyze_to)
    };
    let in_window = || window().is_none_or(|w| w.contains(jiff::ZonedDateTime::now().time()));
    for p in app.prefs().pinned {
        let now = jiff::ZonedDateTime::now();
        let last = app
            .store
            .history(&p.key, 1)?
            .pop()
            .and_then(|h| h["created_at"].as_str().map(String::from))
            .and_then(|ts| crate::dates::time(&ts));
        let every = jiff::SignedDuration::from_hours(hours as i64);
        if !crate::schedule::due(last, &now, every, window().as_ref()) {
            continue;
        }
        // the last run left no report: not again at once
        if run_ended(&app.store, &p.key).is_some_and(|(ended, at)| {
            crate::schedule::resting(ended, at, &now, every, window().as_ref())
        }) {
            continue;
        }
        tracing::info!("automatic analysis of {} (every {hours}h)", p.key);
        if let Ok(t) = app.start_job(&p.key, false) {
            t.set_automatic();
            let mut paused = false;
            while t.running() {
                if !in_window() {
                    paused = true;
                    // the quiet hours are over: stop; finished stories are re-used next time
                    let w = window().map(|w| w.from.strftime("%H:%M").to_string());
                    t.set_note(&format!(
                        "Paused at the end of the automatic-analysis window. Completed stories are kept; it continues{}.",
                        w.map(|f| format!(" at {f}")).unwrap_or_default()
                    ));
                    t.cancel();
                    tracing::info!("automatic analysis of {} paused: window closed", p.key);
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            if paused && t.snapshot().state == JobState::Cancelled {
                // it goes on when the window opens again
                note_run_ended(&app.store, &p.key, None);
            }
        }
    }
    Ok(())
}

async fn progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&key) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

/// Stop a running analysis. Stories finished so far are kept and re-used by the next run.
async fn cancel_analysis(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let jobs = app.jobs.locked();
    match jobs.get(&key).filter(|t| t.running()) {
        Some(t) => {
            t.cancel();
            Ok(Json(json!({"ok": true})))
        }
        None => Err(ApiError(
            StatusCode::NOT_FOUND,
            "No analysis is running for this project".into(),
        )),
    }
}

#[derive(Deserialize)]
struct ReportQuery {
    format: Option<String>,
    /// With `optional=1`, a project without a report answers `null` instead of 404 Not Found
    /// (the page asks before the first analysis; a 404 shows as an error in the browser console).
    optional: Option<String>,
    /// no_tests | weak | improvable | good | not_analysed (comma-separated for several)
    category: Option<String>,
}

async fn report(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<ReportQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    let latest = a.store.latest_report(&key)?;
    if latest.is_none()
        && q.optional
            .as_deref()
            .is_some_and(|v| v == "1" || v == "true")
    {
        return Ok(Json(Value::Null).into_response());
    }
    let mut rep = latest.ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "No report yet - run an analysis first".into(),
        )
    })?;
    crate::since::add_waiting(&a.store, &key, &mut rep)?;
    if let Some(cats) = q.category.as_deref().filter(|c| !c.is_empty()) {
        let wanted: Vec<&str> = cats.split(',').map(str::trim).collect();
        if let Some(bad) = wanted.iter().find(|c| Category::parse(c).is_none()) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("unknown category '{bad}'; use no_tests, weak, improvable, good or not_analysed"),
            ));
        }
        if let Some(rows) = rep["requirements"].as_array_mut() {
            rows.retain(|r| wanted.iter().any(|c| r["category"] == *c));
        }
    }
    Ok(if q.format.as_deref() == Some("md") {
        (
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            report_to_markdown(&rep),
        )
            .into_response()
    } else {
        Json(rep).into_response()
    })
}

#[derive(Deserialize)]
struct DraftQuery {
    status: Option<String>,
}

async fn drafts(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<DraftQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let a = app.get();
    let said = a.store.feedback_counts(&key)?;
    // each draft also as a Gherkin scenario, for teams that write Cucumber tests
    let out = a
        .store
        .list_drafts(&key, q.status.as_deref())?
        .into_iter()
        .map(|d| {
            let g = crate::gherkin::scenario(&d.test, &[], 0);
            let mut v = serde_json::to_value(&d).unwrap_or_default();
            v["gherkin"] = json!(g);
            v["feedback"] = json!(said.get(&format!("test:{}", d.id)).unwrap_or(&0));
            v
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct BulkEdit {
    ids: Vec<i64>,
    priority: Option<String>,
    #[serde(rename = "type")]
    test_type: Option<String>,
    #[serde(default)]
    add_labels: Vec<String>,
    #[serde(default)]
    remove_labels: Vec<String>,
    /// Replace the components (an empty list clears them).
    components: Option<Vec<String>>,
}

/// Change several drafts at once (priority, type, labels, components). Drafts already in Jira
/// are left as they are.
async fn bulk_edit_drafts(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<BulkEdit>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let clean = |v: &[String]| -> Vec<String> {
        v.iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let (add, remove) = (clean(&b.add_labels), clean(&b.remove_labels));
    let (mut changed, mut skipped) = (0, 0);
    for id in &b.ids {
        let Some(d) = a.store.get_draft(*id)? else {
            skipped += 1;
            continue;
        };
        if d.project != key || d.status == "published" {
            skipped += 1;
            continue;
        }
        let mut t = d.test.clone();
        if let Some(p) = b
            .priority
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            t.priority = p.to_string();
        }
        if let Some(ty) = b
            .test_type
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            t.test_type = ty.to_string();
        }
        t.labels.retain(|l| !remove.contains(l));
        for l in &add {
            if !t.labels.contains(l) {
                t.labels.push(l.clone());
            }
        }
        if let Some(c) = &b.components {
            t.components = clean(c);
        }
        if t != d.test {
            a.store.update_test(*id, &t)?;
            changed += 1;
        }
    }
    Ok(Json(json!({"changed": changed, "skipped": skipped})))
}

/// A choice of assignee or test set: "default" (the project's), "none", or "set" with its id
/// (a Jira user id or a test set key) and name.
#[derive(Deserialize)]
struct Choice {
    mode: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
}

impl Choice {
    /// (id, name) for "set", ("", "") for "none", None for "default".
    fn pick(&self) -> ApiResult<Option<(String, String)>> {
        let (id, name) = (self.id.trim(), self.name.trim());
        match self.mode.as_str() {
            "default" => Ok(None),
            "none" => Ok(Some((String::new(), String::new()))),
            "set" if !id.is_empty() && id.len() <= 200 && name.chars().count() <= 300 => {
                Ok(Some((id.to_string(), name.to_string())))
            }
            _ => Err(ApiError(
                StatusCode::BAD_REQUEST,
                "a choice is default, none, or set with an id".into(),
            )),
        }
    }
    fn user(&self) -> ApiResult<Option<crate::models::JiraUser>> {
        Ok(self.pick()?.map(|(id, name)| crate::models::JiraUser {
            id,
            name,
            email: String::new(),
        }))
    }
    fn set(&self) -> ApiResult<Option<crate::models::TestSetRef>> {
        Ok(self
            .pick()?
            .map(|(key, name)| crate::models::TestSetRef { key, name }))
    }
}

#[derive(Deserialize)]
struct DraftFields {
    id: i64,
    labels: Option<Vec<String>>,
    components: Option<Vec<String>>,
    assignee: Option<Choice>,
    test_set: Option<Choice>,
}

#[derive(Deserialize)]
struct FieldsBody {
    drafts: Vec<DraftFields>,
}

/// Set the Jira fields of drafts before they are created in Jira: labels, components, assignee
/// and test set (each only when given). Drafts already in Jira are left as they are.
async fn set_draft_fields(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<FieldsBody>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let clean = |v: &[String]| -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for x in v.iter().map(|x| x.trim()).filter(|x| !x.is_empty()) {
            if !out.iter().any(|o| o == x) {
                out.push(x.to_string());
            }
        }
        out
    };
    let (mut changed, mut skipped) = (0, 0);
    for f in &b.drafts {
        let Some(d) = a.store.get_draft(f.id)? else {
            skipped += 1;
            continue;
        };
        if d.project != key || d.status == "published" {
            skipped += 1;
            continue;
        }
        let mut t = d.test.clone();
        if let Some(l) = &f.labels {
            t.labels = clean(l);
        }
        if let Some(c) = &f.components {
            t.components = clean(c);
        }
        if let Some(c) = &f.assignee {
            t.assignee = c.user()?;
        }
        if let Some(c) = &f.test_set {
            t.test_set = c.set()?;
        }
        if t != d.test {
            a.store.update_test(f.id, &t)?;
            changed += 1;
        }
    }
    Ok(Json(json!({"changed": changed, "skipped": skipped})))
}

async fn new_test_defaults(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<crate::publish_fields::Defaults>> {
    Ok(Json(crate::publish_fields::defaults(&app.store, &key)?))
}

#[derive(Deserialize)]
struct DefaultsBody {
    assignee: Option<Choice>,
    test_set: Option<Choice>,
}

/// Change who new tests are assigned to and the test set they join (each only when given;
/// "default" and "none" both clear it).
async fn put_new_test_defaults(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<DefaultsBody>,
) -> ApiResult<Json<crate::publish_fields::Defaults>> {
    let mut d = crate::publish_fields::defaults(&app.store, &key)?;
    if let Some(c) = &b.assignee {
        d.assignee = c.user()?.filter(|u| !u.id.is_empty());
    }
    if let Some(c) = &b.test_set {
        d.test_set = c.set()?.filter(|s| !s.key.is_empty());
    }
    crate::publish_fields::put_defaults(&app.store, &key, &d)?;
    Ok(Json(d))
}

#[derive(Deserialize)]
struct SuggestQuery {
    /// Draft ids, comma-separated (default: the approved drafts).
    #[serde(default)]
    ids: String,
}

/// Suggested labels, test set, assignee and components for the stories of the drafts, with the
/// project's test sets and the people its tests are assigned to. Reads Jira.
async fn new_test_suggestions(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<SuggestQuery>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let ids: Vec<i64> = q
        .ids
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect();
    let mut stories: Vec<String> = a
        .store
        .list_drafts(
            &key,
            if ids.is_empty() {
                Some("approved")
            } else {
                None
            },
        )?
        .into_iter()
        .filter(|d| ids.is_empty() || ids.contains(&d.id))
        .map(|d| d.test.covers)
        .collect();
    stories.sort();
    stories.dedup();
    Ok(Json(a.field_suggestions(&key, &stories).await?))
}

/// Add a draft by hand, e.g. a suggestion the duplicate check skipped ("Create anyway").
async fn add_draft(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(t): Json<SuggestedTest>,
) -> ApiResult<Json<Value>> {
    if t.title.trim().is_empty() || (t.covers.trim().is_empty() && t.source.is_none()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A draft needs a title and the story it covers.".into(),
        ));
    }
    let id = app.get().store.add_draft(&key, &t)?;
    Ok(Json(json!({"id": id, "created": id.is_some()})))
}

fn editable(a: &Analyzer, id: i64) -> ApiResult<Draft> {
    let d = a
        .store
        .get_draft(id)?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Draft not found".into()))?;
    if d.status == "published" {
        return Err(ApiError(StatusCode::CONFLICT, "Already published".into()));
    }
    Ok(d)
}

async fn edit_draft(
    State(app): State<AppState>,
    Path(id): Path<i64>,
    Json(t): Json<SuggestedTest>,
) -> ApiResult<Json<Option<Draft>>> {
    let a = app.get();
    let d = editable(&a, id)?;
    a.store.update_test(id, &t)?;
    // how the team corrects drafts is something the AI can learn from
    if a.store.may_tell(&d.test) {
        if let Err(e) = a.note_edit(&d.project, id, &d.covers, &d.test, &t, "") {
            tracing::warn!("draft correction not noted: {e:#}");
        }
    }
    Ok(Json(a.store.get_draft(id)?))
}

#[derive(Deserialize, Default)]
struct Review {
    reviewer: Option<String>,
    note: Option<String>,
    /// Why a draft is rejected (see `knowledge::REJECT_REASONS`): the AI learns from it.
    reason: Option<String>,
}

async fn set(a: &Analyzer, id: i64, status: &str, r: Review) -> ApiResult<Json<Option<Draft>>> {
    editable(a, id)?;
    a.store
        .set_status(id, status, r.reviewer.as_deref(), r.note.as_deref())?;
    Ok(Json(a.store.get_draft(id)?))
}

async fn approve(
    State(app): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<Review>,
) -> ApiResult<Json<Option<Draft>>> {
    let a = app.get();
    set(&a, id, "approved", r).await
}

async fn reject(
    State(app): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<Review>,
) -> ApiResult<Json<Option<Draft>>> {
    let a = app.get();
    let d = editable(&a, id)?;
    let reason = r.reason.as_deref().filter(|x| !x.is_empty());
    if let Some(reason) = reason.filter(|_| a.store.may_tell(&d.test)) {
        a.note_rejection(
            &d.project,
            id,
            &d.covers,
            &d.test.title,
            reason,
            r.note.as_deref().unwrap_or(""),
        )
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    }
    let note = match (r.reason.as_deref(), r.note.as_deref().map(str::trim)) {
        (Some(c), Some(n)) if !c.is_empty() && !n.is_empty() => {
            Some(format!("{}: {n}", reject_label(c)))
        }
        (Some(c), _) if !c.is_empty() => Some(reject_label(c).to_string()),
        (_, n) => n.filter(|n| !n.is_empty()).map(String::from),
    };
    set(&a, id, "rejected", Review { note, ..r }).await
}

/// A rejection reason as the draft's note.
fn reject_label(code: &str) -> &'static str {
    match code {
        "duplicate" => "Duplicate",
        "out_of_scope" => "Out of scope",
        "wrong" => "Misunderstands the story",
        "trivial" => "Not worth a test",
        "not_testable" => "Not testable like this",
        _ => "Other",
    }
}

/// Back to pending review (undo approve / reject).
async fn reopen_draft(
    State(app): State<AppState>,
    Path(id): Path<i64>,
    Json(r): Json<Review>,
) -> ApiResult<Json<Option<Draft>>> {
    let a = app.get();
    let d = editable(&a, id)?;
    // undoing a rejection also forgets its reason
    let note = if d.status == "rejected" {
        a.forget_rejection(&d.project, id)?;
        Some(String::new())
    } else {
        r.note.clone()
    };
    set(&a, id, "draft", Review { note, ..r }).await
}

#[derive(Deserialize, Default)]
struct PublishRequest {
    draft_ids: Option<Vec<i64>>,
    /// "story" | "" (none) | a version name; default: the setting
    fix_version: Option<String>,
}

async fn publish_drafts(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(req): Json<PublishRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let r = crate::publisher::publish_with(
        &key,
        &a.s,
        a.jira.as_ref(),
        &a.store,
        req.draft_ids.as_deref(),
        req.fix_version.as_deref(),
    )
    .await?;
    Ok(Json(serde_json::to_value(r)?))
}

// ---------------------------------------------------------------- settings

async fn get_settings(State(app): State<AppState>) -> Json<Value> {
    let mut v = public_view(&app.get().s);
    v["secret_storage"] = json!(app.secret_storage());
    v["left_out"] = json!(*app.left_out.locked());
    Json(v)
}

fn check_admin(app: &App, headers: &HeaderMap) -> ApiResult<()> {
    if let Some(t) = &app.admin_token {
        let given = headers
            .get("x-admin-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if given != t {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Admin token missing or wrong".into(),
            ));
        }
    }
    Ok(())
}

fn bad_request(e: anyhow::Error) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, format!("{e:#}"))
}

async fn save_settings(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let s = keep_settings(&app, patch)?;
    let mut view = public_view(&s);
    view["secret_storage"] = json!(app.secret_storage());
    Ok(Json(view))
}

/// Save changed settings and use them from now on.
fn keep_settings(app: &App, patch: SettingsPatch) -> ApiResult<Settings> {
    // held while the settings are read, merged and saved: two saves are both kept
    let mut left_out = app.left_out.locked();
    let (mut merged, s) = app.preview(patch).map_err(bad_request)?;
    let (jira, ai) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    let jira = crate::audit::Audited::wrap(jira, app.store.clone());
    let embedder = crate::embed::build(&s, &app.sent).map_err(bad_request)?;
    app.save_patch(&mut merged)?;
    *app.analyzer.write().unwrap() = Arc::new(Analyzer {
        s: s.clone(),
        jira,
        ai,
        store: app.store.clone(),
        embedder,
    });
    app.lead_cache.locked().clear();
    left_out.clear();
    tracing::info!("settings saved from the web UI");
    Ok(s)
}

/// Try the Jira connection with the settings in the form (saved + unsaved changes).
async fn test_jira(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let (jira, _) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    let t = Instant::now();
    Ok(Json(
        match crate::polite::quick(jira.list_projects()).await {
            Ok(p) => json!({
                "ok": true,
                "message": format!("Connected. {} project(s) visible{}.", p.len(),
                    if p.is_empty() { String::new() } else {
                        format!(": {}", p.iter().take(8).map(|p| p.key.as_str()).collect::<Vec<_>>().join(", "))
                    }),
                "ms": t.elapsed().as_millis(),
                "projects": p.iter().map(|p| json!({"key": p.key, "name": p.name})).collect::<Vec<_>>(),
            }),
            Err(e) => json!({"ok": false, "message": explain(&e, "Jira", &s.jira_base_url)}),
        },
    ))
}

/// Turn common connection errors into advice; keep the technical detail after it.
fn explain(e: &anyhow::Error, what: &str, url: &str) -> String {
    if let Some(r) = crate::trouble::of(e) {
        return r.for_test();
    }
    let raw = format!("{e:#}");
    // the status, not any number in the text ("SHOP-401")
    let status = |n: u16| {
        [
            format!("returned {n}"),
            format!("({n})"),
            format!("answered {n}"),
        ]
        .iter()
        .any(|t| raw.contains(t))
    };
    let hint = if status(401) || raw.contains("Incorrect API key") {
        format!("{what} rejected the API key (401). Check the key, and the auth header and prefix.")
    } else if raw.contains("error sending request") || raw.contains("(Connect)") {
        format!("Could not reach {what} at {url}. Check the address, and that this machine can reach it (VPN, proxy, firewall).")
    } else if status(403) {
        format!("{what} refused access (403). The account may lack permission, or the auth header/prefix is wrong.")
    } else if raw.contains("the AI gateway") {
        return raw; // said in words already (ai_trouble.rs)
    } else if status(404) {
        format!("{what} answered 404. The address may be wrong (for AI servers it usually ends in /v1), or the model name is unknown.")
    } else {
        return raw;
    };
    format!("{hint}\n\nDetails: {raw}")
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Pong {
    reply: String,
}

/// A small job of the kind the app gives the model: an entry for each test, with fixed words
/// and a list.
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct TryOut {
    tests: Vec<TryTest>,
}
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct TryTest {
    /// The key of the test
    key: String,
    #[schemars(extend("enum" = ["High", "Medium", "Low"]))]
    priority: String,
    /// 2 short steps
    steps: Vec<String>,
}

const TRY_OUT: [(&str, &str); 3] = [
    ("TEST-1", "Log in with a valid password"),
    ("TEST-2", "Add a product to the cart"),
    ("TEST-3", "Change the colour of the logo"),
];

/// Whether the model's answers can be read, and what was adapted for it, in a few lines.
async fn try_out(ai: &dyn crate::ai::Ai) -> Vec<String> {
    let learned = Default::default();
    let question = crate::ai::Entries {
        ai,
        system:
            "You are a tester. For each test case give its key, its priority and 2 short steps.",
        head: "TEST CASES",
        entries: TRY_OUT
            .iter()
            .map(|(k, t)| (k.to_string(), format!("- {k}: {t}")))
            .collect(),
        learned: &learned,
        stop: &|| false,
    };
    let r = question
        .each(false, |t: TryOut| {
            t.tests.into_iter().map(|t| (t.key.clone(), t)).collect()
        })
        .await;
    let filled = |t: &&TryTest| !t.priority.is_empty() && !t.steps.is_empty();
    let good = r.found.values().filter(filled).count();
    let of = TRY_OUT.len();
    let mut lines = vec![if good == of {
        format!(
            "Its answers can be read: {good} of {of} test cases of a sample came back complete."
        )
    } else {
        let why = r.error.map_or_else(String::new, |e| format!(" ({e:#})"));
        format!(
            "⚠ Only {good} of {of} test cases of a sample came back complete{why}. Results of this \
             model may be incomplete: choose a larger model, or fewer stories per AI request."
        )
    }];
    lines.extend(
        ai.adapted(&ai.model_name(Tier::Main))
            .into_iter()
            .map(|a| format!("Adapted: {a}.")),
    );
    lines
}

/// How well the answers of the AI could be read since the app started, and the last ones that
/// could not at first.
async fn ai_answers(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let a = app.get();
    let mut v = a.ai.meter().map_or(json!({}), |m| m.answers.view());
    let models = a.s.models_in_use().into_iter();
    let adapted = models.map(|(_, m)| json!({"what": a.ai.adapted(&m), "model": m}));
    v["models"] = adapted.collect();
    Ok(Json(v))
}

/// How long the requests to the AI server still pause because it is busy; null: they do not.
async fn ai_wait(State(app): State<AppState>) -> Json<Value> {
    let busy = app.get().ai.meter().and_then(|m| m.paused_for());
    Json(json!({ "busy_wait_s": busy }))
}

/// Ask the model of `s` something small, then something of the kind the app asks: what came of it,
/// and whether it answers.
async fn test_model(ai: &dyn crate::ai::Ai, s: &Settings, which: &str) -> (Vec<String>, bool) {
    let (t, model) = (Instant::now(), &s.ai_model);
    let r: anyhow::Result<Pong> = if s.demo_mode {
        Ok(Pong {
            reply: "pong (demo AI)".into(),
        })
    } else {
        let user = "Set `reply` to the word pong.";
        complete_json(ai, "You are a connectivity check.", user).await
    };
    match r {
        Ok(p) => {
            let reply: String = p.reply.chars().take(80).collect();
            let took = t.elapsed().as_secs_f64();
            let mut lines = vec![format!(
                "{which} '{model}' answered in {took:.1}s: \"{reply}\""
            )];
            if !s.demo_mode {
                lines.extend(try_out(ai).await);
            }
            (lines, true)
        }
        Err(e) => {
            let msg = explain(&e, "the AI server", &s.ai_base_url);
            (vec![format!("{which} '{model}' failed: {msg}")], false)
        }
    }
}

/// Ask every model of the settings in the form something small.
async fn test_ai(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, mut s) = app.preview(patch).map_err(bad_request)?;
    // a quick check: report a busy gateway at once instead of waiting it out
    s.ai_busy_wait_minutes = 0;
    // what the server supports is found out again
    app.sent.servers.forget(&s);
    let mut tests = vec![];
    for (which, model) in s.models_in_use() {
        let s = s.only_model(&model);
        let (_, ai) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
        tests.push(async move { test_model(ai.as_ref(), &s, which).await });
    }
    let many = s.ai_concurrency.clamp(1, 3);
    let tests = futures::stream::iter(tests);
    let tests: Vec<_> = tests.buffered(many).collect().await;
    let (mut lines, mut ok) = (vec![], true);
    for (of_model, answers) in tests {
        lines.extend(of_model);
        ok &= answers;
    }
    if !ok {
        return Ok(Json(
            json!({"ok": false, "message": lines.join("\n"), "lines": lines}),
        ));
    }
    let (_, ai) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    if !s.demo_mode {
        lines.extend(crate::pictures::test_line(&app.store, ai.as_ref(), &s).await);
    }
    Ok(Json(
        json!({"ok": true, "message": lines.join("\n"), "lines": lines}),
    ))
}

#[derive(Deserialize)]
struct PreviewRequest {
    text: String,
    #[serde(default)]
    settings: SettingsPatch,
}

/// What the AI would get instead of a text, with the settings in the form. Nothing is sent.
async fn privacy_preview(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(r): Json<PreviewRequest>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(r.settings).map_err(bad_request)?;
    let text: String = r.text.chars().take(100_000).collect();
    Ok(Json(crate::privacy::preview(&s, &text)))
}

#[derive(Deserialize)]
struct SentQuery {
    #[serde(default)]
    before: i64,
    #[serde(default)]
    source: String,
}

/// The requests to the AI, newest first, 50 at a time.
async fn sent_list(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SentQuery>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    const PAGE: usize = 50;
    let mut items = app.store.sent(&q.source, q.before, PAGE + 1)?;
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    let with_text = app.sent.with_text();
    for v in &mut items {
        v["text"] = json!(v["id"].as_i64().is_some_and(|id| with_text.contains(&id)));
    }
    Ok(Json(json!({ "items": items, "more": more })))
}

async fn sent_text(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    match app.sent.text(id) {
        Some(t) => Ok(Json(json!({
            "text": t.question, "answer": t.answer, "error": t.error, "ms": t.ms,
        }))),
        None => Err(ApiError(
            StatusCode::NOT_FOUND,
            "The text of this request is no longer kept. Only the last 50 texts are, until the app closes.".into(),
        )),
    }
}

async fn sent_clear(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    Ok(Json(json!({ "removed": app.store.clear_sent()? })))
}

/// Whether the model in use reads pictures, as far as it is known.
async fn pictures_view(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(crate::pictures::view(
        &app.store,
        a.ai.as_ref(),
        &a.s,
    )?))
}

/// Send one short text to the embedding model with the settings in the form.
async fn test_embedding(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let Some(e) = crate::embed::build(&s, &app.sent).map_err(bad_request)? else {
        return Ok(Json(
            json!({"ok": false, "message": "No embedding model set: enter a model name (and an address, or set up the AI server)."}),
        ));
    };
    let t = Instant::now();
    let texts = [
        "User can reset a forgotten password by email".to_string(),
        "Reset password link is emailed and lets the user set a new password".to_string(),
        "Export monthly invoices as PDF".to_string(),
    ];
    Ok(Json(match e.embed(&texts).await {
        Ok(v) => {
            let v: Vec<Vec<f32>> = v.into_iter().map(crate::embed::normalize).collect();
            let close = crate::embed::cosine(&v[0], &v[1]);
            let far = crate::embed::cosine(&v[0], &v[2]);
            json!({
                "ok": true,
                "message": format!(
                    "Model '{}' answered in {:.1}s, {} dimensions. Similarity of related texts {:.2}, unrelated {:.2} \
                     (use these to judge the match threshold).",
                    e.model(), t.elapsed().as_secs_f64(), v[0].len(), close, far),
            })
        }
        Err(err) => {
            let url = if s.emb_base_url.is_empty() {
                &s.ai_base_url
            } else {
                &s.emb_base_url
            };
            json!({"ok": false, "message": explain(&err, "the embedding server", url)})
        }
    }))
}

#[derive(Deserialize)]
struct DiscoverQuery {
    project: String,
}

/// The setup assistant: what a project has in Jira and the settings that fit it, using the
/// settings in the form (saved + unsaved changes).
async fn discover_jira(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DiscoverQuery>,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let (jira, _) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    let key = q.project.trim().to_uppercase();
    if key.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "choose a project".into()));
    }
    Ok(Json(
        match crate::polite::quick(crate::setup::discover(jira.as_ref(), &key)).await {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v["project"] = json!(key);
                v
            }
            Err(e) => json!({"ok": false, "message": explain(&e, "Jira", &s.jira_base_url)}),
        },
    ))
}

#[derive(Deserialize)]
struct ListsQuery {
    /// Project keys, comma-separated: their issue types come first.
    #[serde(default)]
    projects: String,
}

/// Settings: what there is to choose from in Jira, using the settings in the form.
async fn jira_lists(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListsQuery>,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let (jira, _) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    let mut keys: Vec<String> = Vec::new();
    for k in q.projects.split(',').map(|k| k.trim().to_uppercase()) {
        if !k.is_empty() && !keys.contains(&k) && keys.len() < 12 {
            keys.push(k);
        }
    }
    let mut kinds = s.ncr_types.clone();
    kinds.extend(["Bug".to_string(), "Hata".to_string()]);
    Ok(Json(
        match crate::polite::quick(crate::setup::lists(jira.as_ref(), &keys, &kinds)).await {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(e) => json!({"ok": false, "message": explain(&e, "Jira", &s.jira_base_url)}),
        },
    ))
}

#[derive(Deserialize)]
struct JiraCheckQuery {
    #[serde(default)]
    project: String,
}

/// Settings: what the app needs from this Jira and what of it is there, using the settings in the
/// form.
async fn jira_check(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<JiraCheckQuery>,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let (jira, ai) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
    let url = s.jira_base_url.clone();
    let a = Analyzer {
        s,
        jira,
        ai,
        store: app.store.clone(),
        embedder: None,
    };
    let project = q.project.trim().to_uppercase();
    Ok(Json(
        match crate::polite::quick(a.check_jira(&project)).await {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(e) => json!({"ok": false, "message": explain(&e, "Jira", &url)}),
        },
    ))
}

#[derive(Deserialize)]
struct NewIssueQuery {
    /// What is created, by commas: test, precondition, story, epic, execution, set, report.
    #[serde(default)]
    kinds: String,
    /// The issue types of a report.
    #[serde(default, rename = "type")]
    issue_type: String,
}

/// The fields Jira requires for new issues that nothing in the app fills in.
async fn new_issue_fields(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<NewIssueQuery>,
) -> ApiResult<Json<Value>> {
    let kinds: Vec<_> = q
        .kinds
        .split(',')
        .filter_map(|k| crate::new_issue::Kind::parse(k.trim()))
        .collect();
    let a = app.get();
    let fields = a.new_issue_fields(&key, &kinds, &q.issue_type);
    Ok(Json(json!(crate::polite::quick(fields).await)))
}

#[derive(Deserialize)]
struct NewIssueValues {
    #[serde(rename = "type")]
    issue_type: String,
    /// Field id -> what was entered.
    values: serde_json::Map<String, Value>,
}

/// Keep the values of required fields for the next issues of a type.
async fn put_new_issue_values(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<NewIssueValues>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let kept = a.keep_new_issue_values(&key, &b.issue_type, &b.values);
    kept.await.map_err(bad_request)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ModelsQuery {
    /// "chat" (default) or "embedding"
    target: Option<String>,
}

/// List the models the AI (or embedding) server offers, using the settings in the form.
async fn list_models(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ModelsQuery>,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    use crate::catalog::{list_models, Target};
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let target = match q.target.as_deref() {
        Some("embedding") => Target::Embedding,
        _ => Target::Chat,
    };
    if s.demo_mode {
        return Ok(Json(json!({"ok": true, "source": "demo", "models": [
            {"id": "demo-ai", "embedding": false}, {"id": "demo-embedding", "embedding": true}]})));
    }
    let url = if target == Target::Embedding && !s.emb_base_url.is_empty() {
        s.emb_base_url.clone()
    } else {
        s.ai_base_url.clone()
    };
    Ok(Json(match list_models(&s, target).await {
        Ok((source, models)) => json!({"ok": true, "source": source, "models": models}),
        Err(e) => json!({"ok": false, "message": explain(&e, "the server", &url)}),
    }))
}

#[derive(Deserialize)]
struct LinkRequest {
    test: String,
    requirement: String,
}

/// Link an existing (unlinked) test to a story, after the user clicked "Link" in the report.
async fn link_test(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(req): Json<LinkRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let prefix = format!("{key}-");
    if !req.test.starts_with(&prefix) || !req.requirement.starts_with(&prefix) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("both issues must belong to project {key}"),
        ));
    }
    if a.s.dry_run {
        tracing::info!("[dry-run] would link {} to {}", req.test, req.requirement);
        return Ok(Json(json!({"ok": true, "dry_run": true})));
    }
    make_test_link(&a, &req.test, &req.requirement).await?;
    tracing::info!("linked {} to {}", req.test, req.requirement);
    let test = crate::since::Linked {
        key: &req.test,
        summary: &possible_test(&a, &key, &req.test),
        draft: None,
    };
    crate::since::linked(&a.store, &a.s, &key, &[(&req.requirement, test)]);
    Ok(Json(json!({"ok": true, "dry_run": false})))
}

/// The title of a test that the last report offered as possibly covering a story.
fn possible_test(a: &Analyzer, project: &str, key: &str) -> String {
    let rep = a.store.latest_report(project).ok().flatten();
    let rows = rep.as_ref().and_then(|r| r["requirements"].as_array());
    let mut all = rows
        .into_iter()
        .flatten()
        .filter_map(|r| r["possible_tests"].as_array())
        .flatten();
    let found = all.find(|t| t["key"] == key);
    let title = found.and_then(|t| t["summary"].as_str());
    title.unwrap_or_default().to_string()
}

/// Link a test with what it covers, as the link rules or the setting say.
async fn make_test_link(a: &Analyzer, test: &str, to: &str) -> anyhow::Result<()> {
    a.link_test(test, to).await
}

// ---------------------------------------------------------------- field review

fn review_job(key: &str) -> String {
    format!("review:{key}")
}

/// Start a field review of the project in the background (202), or 409 if one is running.
async fn start_review(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Response> {
    let t = match app.new_job(&review_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let (a, job) = (app.get(), t.clone());
    let what = format!("field review of {key}");
    run_background(t.clone(), what, async move {
        let r = a.review_fields(&key, &job).await?;
        let failed = r["failed"].as_u64().unwrap_or(0);
        Ok(format!(
            "Checked {} issues: {} suggestion{}.{}",
            r["issues_checked"].as_u64().unwrap_or(0) - failed,
            r["suggestions"],
            if r["suggestions"] == 1 { "" } else { "s" },
            not_checked(failed, &r["why"], " Their earlier suggestions are kept.")
        ))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn review_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&review_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_review(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&review_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

#[derive(Deserialize)]
struct SuggestionQuery {
    status: Option<String>,
}

async fn list_suggestions(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<SuggestionQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app
        .store
        .suggestions(&key, q.status.as_deref())?)))
}

/// What came of accepting a suggestion.
enum Accepted {
    Done(Option<String>),
    /// The field was changed in Jira since the check: its value now.
    AskAgain(String),
}

/// Apply one suggestion to Jira. Returns the updated suggestion.
async fn apply(
    a: &Analyzer,
    store: &Store,
    id: i64,
) -> anyhow::Result<crate::store::FieldSuggestion> {
    let (_, s) = store
        .suggestion(id)?
        .ok_or_else(|| anyhow::anyhow!("suggestion {id} not found"))?;
    if s.status == "applied" {
        return Ok(s);
    }
    if a.s.dry_run {
        tracing::info!(
            "[dry-run] would set {} of {} to {}",
            s.field,
            s.issue_key,
            s.suggested
        );
        store.set_suggestion_status(id, "applied", Some("dry run: Jira was not changed"))?;
        return Ok(store.suggestion(id)?.map(|x| x.1).unwrap_or(s));
    }
    let work = async {
        if s.field == "link" {
            // the test should also cover this story
            make_test_link(a, &s.issue_key, &s.suggested).await?;
            return Ok(Accepted::Done(Some(
                "linked; remove a wrong old link in Jira if there is one".into(),
            )));
        }
        // the suggestion was made some time ago: start from the issue as it is now
        let issue = a
            .jira
            .search(&format!("key in ({})", s.issue_key), 1)
            .await?
            .into_iter()
            .find(|i| i.key == s.issue_key)
            .with_context(|| format!("{} was not found in Jira", s.issue_key))?;
        anyhow::Ok(match crate::review::accept(&s, &issue) {
            Some(Accept::Set(change, note)) => {
                a.jira.set_field(&s.issue_key, &change).await?;
                Accepted::Done(note)
            }
            Some(Accept::Already) => Accepted::Done(Some(
                "Jira already has this value: nothing was changed".into(),
            )),
            Some(Accept::Changed(now)) => Accepted::AskAgain(now),
            None => anyhow::bail!("unknown field {}", s.field),
        })
    };
    match work.await {
        Ok(Accepted::Done(note)) => store.set_suggestion_status(id, "applied", note.as_deref())?,
        Ok(Accepted::AskAgain(now)) => store.refresh_suggestion(
            id,
            &now,
            "Not applied: this field was changed in Jira since the check. The current value is shown now; accept again to change it.",
        )?,
        Err(e) => store.set_suggestion_status(id, "failed", Some(&format!("{e:#}")))?,
    }
    Ok(store.suggestion(id)?.map(|x| x.1).unwrap_or(s))
}

async fn apply_one(State(app): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(json!(apply(&a, &app.store, id).await?)))
}

#[derive(Deserialize)]
struct ApplyRequest {
    ids: Vec<i64>,
}

async fn apply_suggestions(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(r): Json<ApplyRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let mut out = vec![];
    for id in r.ids {
        match app.store.suggestion(id)? {
            Some((project, _)) if project == key => out.push(apply(&a, &app.store, id).await?),
            _ => {}
        }
    }
    let count = |status: &str| out.iter().filter(|s| s.status == status).count();
    Ok(Json(json!({
        "applied": count("applied"), "failed": count("failed"),
        // changed in Jira since the check: they ask again
        "changed": count("open"), "suggestions": out,
    })))
}

async fn dismiss_one(State(app): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    app.store.set_suggestion_status(id, "dismissed", None)?;
    Ok(Json(json!(app.store.suggestion(id)?.map(|x| x.1))))
}

async fn reopen_one(State(app): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    app.store.set_suggestion_status(id, "open", None)?;
    Ok(Json(json!(app.store.suggestion(id)?.map(|x| x.1))))
}

// ---------------------------------------------------------------- updates

async fn update_status(State(app): State<AppState>) -> Json<Value> {
    let news = matches!(changed_since(&app), Ok(Some(_)));
    Json(match &app.updater {
        None => json!({"supported": false, "current_version": env!("CARGO_PKG_VERSION")}),
        Some(u) => {
            let s = &app.get().s;
            json!({"supported": true, "current_version": u.current_version(), "status": u.status().get(),
                   "channel": s.update_channel, "auto_update": s.auto_update, "updated": news})
        }
    })
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The version whose changes were shown last, if this one is newer: "" when it is not known.
fn changed_since(app: &App) -> anyhow::Result<Option<String>> {
    let seen = app.store.get_setting("changes_seen")?;
    match seen.as_ref().and_then(Value::as_str) {
        Some(v) => Ok(crate::changes::newer(VERSION, v).then(|| v.to_string())),
        None if app.store.is_used()? => Ok(Some(String::new())),
        // a new installation: nothing changed for its user
        None => {
            app.store.put_setting("changes_seen", &json!(VERSION))?;
            Ok(None)
        }
    }
}

/// What this version changed, and what the one that waits will change.
async fn update_changes(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let available = app
        .updater
        .as_ref()
        .and_then(|u| u.status().get().available);
    let coming = available.as_ref().map(|a| {
        let notes = a.notes.as_deref().unwrap_or_default();
        crate::changes::coming(notes, &a.version, VERSION)
    });
    Ok(Json(json!({
        "version": VERSION, "changes": crate::changes::installed(), "since": changed_since(&app)?,
        "available": available.map(|a| a.version), "coming": coming,
    })))
}

async fn update_seen(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    app.store.put_setting("changes_seen", &json!(VERSION))?;
    Ok(Json(json!({"ok": true})))
}

fn updater(app: &App) -> ApiResult<Arc<dyn Updater>> {
    app.updater.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "Updates are only available in the desktop app".into(),
        )
    })
}

/// Check now on the chosen channel; with automatic updates on, an update found starts
/// downloading in the background.
async fn update_check(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let u = updater(&app)?;
    let (channel, auto) = {
        let s = &app.get().s;
        (s.update_channel.clone(), s.auto_update)
    };
    crate::updates::check_and_record(u.as_ref(), &channel).await;
    let st = u.status().get();
    if auto && st.phase == Phase::Available {
        let u2 = u.clone();
        tokio::spawn(async move { crate::updates::download_and_record(u2.as_ref()).await });
    }
    Ok(Json(json!({"status": st, "auto_update": auto})))
}

/// Desktop app: look for updates shortly after start and then every few hours, on the channel
/// and with the automatic setting chosen in Settings (read each time).
pub fn spawn_update_checks(app: AppState) {
    let Some(u) = app.updater.clone() else { return };
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        loop {
            let (channel, auto) = {
                let s = &app.get().s;
                (s.update_channel.clone(), s.auto_update)
            };
            if auto {
                crate::updates::auto_update(u.as_ref(), &channel).await;
            } else {
                crate::updates::check_and_record(u.as_ref(), &channel).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(
                crate::updates::AUTO_CHECK_HOURS * 3600,
            ))
            .await;
        }
    });
}

/// Look for new critical NCRs of the pinned projects while the app is open.
pub fn spawn_ncr_watch(app: AppState) {
    tokio::spawn(async move {
        let mut last: Option<std::time::Instant> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let every = app.get().s.ncr_watch_minutes as u64 * 60;
            if every == 0 || last.is_some_and(|t| t.elapsed().as_secs() < every) {
                continue;
            }
            last = Some(std::time::Instant::now());
            ncr_watch_pass(&app).await;
        }
    });
}

/// One look at the NCRs of the pinned projects (public for tests).
pub async fn ncr_watch_pass(app: &App) {
    use crate::notices::{of_ncrs, Watched, WATCH_KEY};
    let a = app.get();
    if !crate::settings::jira_configured(&a.s) {
        return;
    }
    for p in app.prefs().pinned {
        let now = jiff::Timestamp::now();
        let saved = app.store.get_setting(WATCH_KEY).ok().flatten();
        let mut w: Watched = saved
            .and_then(|v| serde_json::from_value(v[&p.key].clone()).ok())
            .unwrap_or_default();
        // Jira cannot be reached or is busy: the next look goes back to the last one that worked
        let ncrs = match a.open_ncrs_since(&p.key, w.days(now)).await {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("{}: no look at the NCRs: {e:#}", p.key);
                continue;
            }
        };
        let mut new = w.check(&ncrs, &a.s.critical_severities, now);
        // you know the ones you reported here
        new.retain(|i| !app.store.created_by_app(&i.key).unwrap_or(false));
        let kept = app.store.change_setting(WATCH_KEY, |old| {
            let mut all = old.filter(Value::is_object).unwrap_or_else(|| json!({}));
            all[&p.key] = serde_json::to_value(&w)?;
            Ok(all)
        });
        if let Err(e) = kept {
            tracing::warn!("{}: {e:#}", p.key);
        }
        for n in of_ncrs(&p.key, &new) {
            app.notices.add(n);
        }
    }
}

#[derive(Deserialize)]
struct After {
    after: Option<i64>,
}

/// What happened since the page asked last.
async fn notices(State(app): State<AppState>, Query(q): Query<After>) -> Json<Value> {
    let (last, new) = app.notices.after(q.after);
    Json(json!({"last": last, "notices": new}))
}

#[derive(Deserialize)]
struct NotifyBody {
    title: String,
    #[serde(default)]
    text: String,
}

/// Desktop app: show a notification of the computer, in the words (and language) of the page.
async fn notify(State(app): State<AppState>, Json(b): Json<NotifyBody>) -> ApiResult<Json<Value>> {
    let short = |s: &str| s.chars().take(300).collect::<String>();
    updater(&app)?.notify(&short(&b.title), &short(&b.text))?;
    Ok(Json(json!({"ok": true})))
}

/// Starts the download and install in the background; the UI polls `GET /api/update`.
async fn update_install(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(_): Json<Value>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let u = updater(&app)?;
    let st = u.status().get();
    if st.available.is_none() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "No update available: check for updates first".into(),
        ));
    }
    if matches!(
        st.phase,
        Phase::Downloading | Phase::Installing | Phase::Restarting
    ) {
        return Ok(Json(json!({"status": st})));
    }
    u.status().update(|s| {
        if s.phase == Phase::Ready {
            // already downloaded by automatic updates
            s.phase = Phase::Installing;
        } else {
            s.phase = Phase::Downloading;
            s.downloaded = 0;
            s.total = None;
        }
        s.error = None;
    });
    let u2 = u.clone();
    tokio::spawn(async move {
        if let Err(e) = u2.install().await {
            tracing::error!("update failed: {e:#}");
            u2.status().fail(&e);
        }
    });
    Ok(Json(json!({"status": u.status().get()})))
}

// ---------------------------------------------------------------- NCR verification

fn verify_job(key: &str) -> String {
    format!("verify:{key}")
}

/// Check the resolved NCRs in the background (202), or 409 if a check is running.
async fn start_verify(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Response> {
    let t = match app.new_job(&verify_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let (a, job) = (app.get(), t.clone());
    let what = format!("NCR verification of {key}");
    run_background(t.clone(), what, async move {
        let r = a.verify_ncrs(&key, &job).await?;
        let c = &r["counts"];
        let attention = ["recurred", "weak_action", "no_test"]
            .iter()
            .map(|k| c[*k].as_u64().unwrap_or(0))
            .sum::<u64>();
        Ok(format!(
            "Checked {} resolved NCRs: {attention} need attention, {} new verification test draft{}.{}",
            r["resolved"],
            r["new_drafts"],
            if r["new_drafts"] == 1 { "" } else { "s" },
            not_checked(r["not_checked_by_ai"].as_u64().unwrap_or(0), &r["why"], "")
        ))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn verify_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&verify_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_verify(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&verify_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

/// The last verification result (null when the project was never checked).
async fn last_verify(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().last_verification(&key)?.unwrap_or(Value::Null),
    ))
}

#[derive(Deserialize)]
struct NoteBody {
    #[serde(default)]
    note: String,
}

// ---------------------------------------------------------------- two models side by side

fn compare_job(key: &str) -> String {
    format!("ai-compare:{key}")
}

#[derive(Deserialize)]
struct CompareBody {
    models: [String; 2],
    /// Keys; none: the app picks some
    #[serde(default)]
    stories: Vec<String>,
}

/// Have two models analyse the same stories, in the background (202), or 409 if that is going on.
async fn start_compare(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<CompareBody>,
) -> ApiResult<Response> {
    let models = b.models.map(|m| m.trim().to_string());
    if models.iter().any(String::is_empty) || models[0] == models[1] {
        return Err(bad_request(anyhow::anyhow!("Choose two different models.")));
    }
    let mut stories: Vec<String> = b.stories.iter().map(|k| k.trim().to_uppercase()).collect();
    stories.retain(|k| !k.is_empty());
    let most = crate::ai_compare::MOST;
    if stories.len() > most {
        return Err(bad_request(anyhow::anyhow!(
            "Choose at most {most} stories."
        )));
    }
    let a = app.get();
    let mut clients = vec![];
    for m in &models {
        let s = a.s.only_model(m);
        let (_, ai) = build_backends(&s, &app.demo_jira, &app.sent).map_err(bad_request)?;
        clients.push((m.clone(), ai));
    }
    let t = match app.new_job(&compare_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let job = t.clone();
    let what = format!("comparison of two models in {key}");
    run_background(t.clone(), what, async move {
        a.compare_models(&key, &clients, &stories, &job).await?;
        Ok(format!("Compared {} and {}.", models[0], models[1]))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn compare_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&compare_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_compare(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&compare_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

/// The last comparison in the project, or null.
async fn last_compare(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().last_comparison(&key)?.unwrap_or(Value::Null),
    ))
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default)]
    days: Option<i64>,
}

/// How much the AI was used in the last days (30).
async fn ai_usage(
    State(app): State<AppState>,
    Query(q): Query<UsageQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(crate::usage::view(&app.store, q.days.unwrap_or(30))?))
}

/// Mark an NCR verified (e.g. "SHOP-103 passed on 2026-12-01 in build 2.4.1").
async fn mark_ncr(
    State(app): State<AppState>,
    Path((key, ncr)): Path<(String, String)>,
    Json(b): Json<NoteBody>,
) -> ApiResult<Json<Value>> {
    let note = if b.note.trim().is_empty() {
        "Verified"
    } else {
        b.note.trim()
    };
    app.store.set_ncr_mark(&key, &ncr, Some(note))?;
    Ok(Json(json!({"ok": true})))
}

async fn unmark_ncr(
    State(app): State<AppState>,
    Path((key, ncr)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.store.set_ncr_mark(&key, &ncr, None)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct CommentBody {
    text: String,
}

/// Add the verification findings as a comment on the NCR in Jira.
async fn comment_ncr(
    State(app): State<AppState>,
    Path((key, ncr)): Path<(String, String)>,
    Json(b): Json<CommentBody>,
) -> ApiResult<Json<Value>> {
    if !ncr.starts_with(&format!("{key}-")) || b.text.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "comment text and an NCR of this project are needed".into(),
        ));
    }
    let a = app.get();
    if a.s.dry_run {
        tracing::info!("[dry-run] would comment on {ncr}");
        return Ok(Json(json!({"ok": true, "dry_run": true})));
    }
    a.jira.add_comment(&ncr, b.text.trim()).await?;
    Ok(Json(json!({"ok": true, "dry_run": false})))
}

// ---------------------------------------------------------------- missing stories

fn stories_job(key: &str) -> String {
    format!("stories:{key}")
}

/// A short reason for the user: 404 for an unknown gap, 400 for what the user can fix.
fn story_error(e: anyhow::Error) -> ApiError {
    if let Some(b) = busy(&e) {
        return b;
    }
    let m = format!("{e:#}");
    let user = [
        "no gap",
        "create a draft of the story first",
        "already in Jira",
        "the summary",
        "too long",
        "needs a summary",
        "search for missing stories first",
        "has no evidence",
        "can be split",
        "cannot be split",
        "split into 2 to",
        "can be merged",
        "needs a title",
        "give the stories",
        "is not split",
        "already drafted or created",
    ];
    if m.starts_with("no gap") {
        ApiError(StatusCode::NOT_FOUND, m)
    } else if user.iter().any(|u| m.contains(u)) {
        ApiError(StatusCode::BAD_REQUEST, m)
    } else {
        tracing::warn!("missing stories: {m}");
        ApiError(StatusCode::BAD_GATEWAY, jira_error_text(&e))
    }
}

async fn stories_saved(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().missing_stories(&key)?.unwrap_or(Value::Null),
    ))
}

/// Look for missing stories in the background (202), or 409 if it is running.
async fn start_stories(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Response> {
    let t = match app.new_job(&stories_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let (a, job) = (app.get(), t.clone());
    let what = format!("missing stories for {key}");
    run_background(t.clone(), what, async move {
        let r = a.find_missing_stories(&key, &job).await?;
        let n = r["counts"]["open"].as_u64().unwrap_or(0);
        Ok(format!(
            "{n} possible missing stor{}.",
            if n == 1 { "y" } else { "ies" }
        ))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn stories_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&stories_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_stories(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&stories_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

/// draft (AI), publish (to Jira), dismiss, reopen.
async fn epic_groups(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().epic_groups(&key)?))
}

/// Ask the AI where the stories and gaps without an epic belong (a proposal only).
async fn suggest_epics(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    if !(crate::settings::jira_configured(&a.s) && crate::settings::ai_configured(&a.s)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira and the AI first".into(),
        ));
    }
    Ok(Json(a.suggest_epics(&key).await?))
}

/// apply (body: {items, name}), dismiss or reopen an epic suggestion.
async fn epic_group_action(
    State(app): State<AppState>,
    Path((key, id, action)): Path<(String, String, String)>,
    body: Option<Json<Value>>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let body = body.map(|Json(b)| b).unwrap_or(Value::Null);
    let r = match action.as_str() {
        "apply" => a.apply_epic_group(&key, &id, &body).await,
        "dismiss" => a.set_epic_group_status(&key, &id, true),
        "reopen" => a.set_epic_group_status(&key, &id, false),
        _ => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "use apply, dismiss or reopen".into(),
            ))
        }
    };
    r.map(Json).map_err(|e| {
        if let Some(b) = busy(&e) {
            return b;
        }
        let m = format!("{e:#}");
        let code = if m.contains("no epic suggestion") {
            StatusCode::NOT_FOUND
        } else if m.contains("already")
            || m.contains("choose at least")
            || m.contains("needs a name")
        {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::BAD_GATEWAY
        };
        ApiError(code, m)
    })
}

#[derive(Deserialize)]
struct MergeRequest {
    with: String,
    #[serde(default)]
    title: String,
}

/// Merge two stories of the same split.
async fn merge_stories(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(m): Json<MergeRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    Ok(Json(
        a.merge_split(&key, &id, &m.with, &m.title)
            .map_err(story_error)?,
    ))
}

async fn story_action(
    State(app): State<AppState>,
    Path((key, id, action)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let r = match action.as_str() {
        "draft" => a.draft_missing_story(&key, &id).await,
        "publish" => a.publish_missing_story(&key, &id).await,
        "dismiss" => a.set_gap_status(&key, &id, true),
        "reopen" => a.set_gap_status(&key, &id, false),
        // a proposal only: nothing changes until it is applied
        "split" => a.propose_split(&key, &id).await,
        "unsplit" => a.undo_split(&key, &id),
        _ => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "use draft, publish, dismiss, reopen, split or unsplit".into(),
            ))
        }
    };
    Ok(Json(r.map_err(story_error)?))
}

/// Split a gap into the stories the user confirmed: `{stories: [{title, behaviour, evidence}],
/// group, epic}`. Returns all missing stories.
async fn apply_split(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().apply_split(&key, &id, &b).map_err(story_error)?,
    ))
}

async fn edit_story(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(d): Json<crate::stories::StoryDraft>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .edit_missing_story(&key, &id, d)
            .await
            .map_err(story_error)?,
    ))
}

// ---------------------------------------------------------------- specification documents

/// 404 for an unknown question or answer, 400 for what the user can fix.
fn knowledge_error(e: anyhow::Error) -> ApiError {
    let m = format!("{e:#}");
    if m.starts_with("no question ") || m.starts_with("no answer ") || m.starts_with("no lesson ") {
        return ApiError(StatusCode::NOT_FOUND, m);
    }
    let user = [
        "unknown brief field",
        "must be a",
        "at most",
        "too long",
        "write an answer",
        "is there twice",
        "not a project knowledge file",
        "no proposal",
        "analyse the project first",
        "reject at least",
    ];
    if user.iter().any(|u| m.contains(u)) {
        ApiError(StatusCode::BAD_REQUEST, m)
    } else {
        tracing::warn!("project knowledge: {m}");
        ApiError(StatusCode::BAD_GATEWAY, jira_error_text(&e))
    }
}

async fn knowledge_view(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().knowledge_view(&key).map_err(knowledge_error)?,
    ))
}

async fn update_knowledge(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .update_knowledge(&key, &b)
            .map_err(knowledge_error)?,
    ))
}

async fn brief_proposal(
    State(app): State<AppState>,
    Path((key, field, action)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let accept = match action.as_str() {
        "accept" => true,
        "dismiss" => false,
        _ => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "use accept or dismiss".into(),
            ))
        }
    };
    Ok(Json(
        app.get()
            .brief_proposal(&key, &field, accept)
            .map_err(knowledge_error)?,
    ))
}

/// Ask the AI for questions now (otherwise asked at the end of each analysis).
async fn ask_questions(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .ask_questions_now(&key)
            .await
            .map_err(knowledge_error)?,
    ))
}

#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
    /// Also post the answer as a comment on the stories the question is about.
    #[serde(default)]
    comment: bool,
}

async fn answer_question(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<AnswerBody>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let mut out = a
        .answer_question(&key, &id, &b.answer, b.comment)
        .await
        .map_err(knowledge_error)?;
    out["knowledge"] = a.knowledge_view(&key).map_err(knowledge_error)?;
    Ok(Json(out))
}

async fn dismiss_question(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .dismiss_question(&key, &id)
            .map_err(knowledge_error)?,
    ))
}

#[derive(Deserialize)]
struct EditAnswer {
    answer: String,
}

async fn edit_answer(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
    Json(b): Json<EditAnswer>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .edit_answer(&key, &id, Some(&b.answer))
            .map_err(knowledge_error)?,
    ))
}

async fn delete_answer(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .edit_answer(&key, &id, None)
            .map_err(knowledge_error)?,
    ))
}

/// Ask the AI which rules would have avoided the rejected test drafts.
async fn learn_lessons(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .learn_lessons(&key)
            .await
            .map_err(knowledge_error)?,
    ))
}

async fn lesson_action(
    State(app): State<AppState>,
    Path((key, id, action)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let accept = match action.as_str() {
        "accept" => true,
        "dismiss" => false,
        _ => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "use accept or dismiss".into(),
            ))
        }
    };
    Ok(Json(
        app.get()
            .lesson(&key, &id, accept)
            .map_err(knowledge_error)?,
    ))
}

async fn export_knowledge(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Response> {
    let v = app
        .get()
        .knowledge_file(&key)
        .await
        .map_err(knowledge_error)?;
    let day = crate::dates::today();
    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{key}-project-knowledge-{day}.json\""),
            ),
        ],
        serde_json::to_string_pretty(&v).unwrap_or_default(),
    )
        .into_response())
}

#[derive(Deserialize)]
struct ImportBody {
    data: Value,
    /// `preview`: what importing would change; `merge` (the default): merge it into yours;
    /// `replace`: the file's knowledge instead of yours.
    #[serde(default)]
    mode: String,
}

/// Import a colleague's knowledge file (see `sharing`).
async fn import_knowledge(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<ImportBody>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let r = match b.mode.as_str() {
        "preview" => a.import_preview(&key, &b.data),
        "" | "merge" => a.import_file(&key, &b.data, false),
        "replace" => a.import_file(&key, &b.data, true),
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "mode must be preview, merge or replace".into(),
            ))
        }
    };
    Ok(Json(r.map_err(knowledge_error)?))
}

fn specs_job(key: &str) -> String {
    format!("specs:{key}")
}

/// 404 for an unknown document or requirement, 400 for what the user can fix.
fn spec_error(e: anyhow::Error) -> ApiError {
    let m = format!("{e:#}");
    if ["no document ", "no requirement ", "no item "]
        .iter()
        .any(|p| m.starts_with(p))
    {
        return ApiError(StatusCode::NOT_FOUND, m);
    }
    let user = [
        "use a PDF",
        "is empty",
        "too large",
        "No requirements were found",
        "could not read",
        "not a Word",
        "has no text",
        "at most",
        "pick 1-20",
        "upload a specification",
        "is already in Jira",
        "is already drafted",
        "needs a",
        "the verdict is",
        "pick ",
        "no story ",
        "was not changed by hand",
        "another requirement has",
        "a review is",
    ];
    if user.iter().any(|u| m.contains(u)) {
        ApiError(StatusCode::BAD_REQUEST, m)
    } else {
        tracing::warn!("specifications: {m}");
        ApiError(StatusCode::BAD_GATEWAY, jira_error_text(&e))
    }
}

/// What went wrong with Confluence, in words the user can act on.
fn page_error(e: anyhow::Error) -> ApiError {
    use crate::trouble::{of, text, Kind};
    let m = format!("{e:#}");
    let (code, text) = if let Some(r) = of(&e) {
        if r.kind == Kind::Missing {
            let t = "Confluence has no such page, or the token's owner may not read it";
            (StatusCode::NOT_FOUND, t.to_string())
        } else {
            tracing::warn!("Confluence: {m}");
            (StatusCode::BAD_GATEWAY, text(&e))
        }
    } else if m.starts_with("Confluence has no page") {
        (StatusCode::NOT_FOUND, m)
    } else if m.contains("address") || m.contains("Confluence in Settings") {
        (StatusCode::BAD_REQUEST, m)
    } else {
        return spec_error(e);
    };
    ApiError(code, text)
}

#[derive(Deserialize)]
struct PageBody {
    /// The page's address, or its id.
    page: String,
    #[serde(default)]
    children: bool,
}

/// Read a specification from Confluence.
async fn read_page(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<PageBody>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let docs = a.specs(&key)?;
    for d in docs["docs"].as_array().into_iter().flatten() {
        if d["source"]["page"]
            .as_str()
            .is_some_and(|p| b.page.contains(p))
        {
            not_in_use(&app, &key, d["id"].as_str().unwrap_or(""))?;
        }
    }
    let doc = a.add_page(&key, &b.page, b.children).await;
    Ok(Json(doc.map_err(page_error)?))
}

/// Whether a specification's pages changed in Confluence since they were read.
async fn page_changes(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let c = a.page_changes(&key, &doc).await;
    Ok(Json(json!(c.map_err(page_error)?)))
}

async fn test_confluence(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let (_, s) = app.preview(patch).map_err(bad_request)?;
    let Some(c) = crate::confluence::Confluence::new(&s).map_err(bad_request)? else {
        return Ok(Json(
            json!({"ok": false, "message": "Enter the address of Confluence."}),
        ));
    };
    let t = Instant::now();
    Ok(Json(match crate::polite::quick(c.who()).await {
        Ok(who) => json!({
            "ok": true, "ms": t.elapsed().as_millis(),
            "message": match who {
                Some(name) => format!("Connected as {name}."),
                None => "Connected without signing in: only pages open to everyone can be read.".into(),
            },
        }),
        Err(e) => {
            json!({"ok": false, "message": explain(&e, "Confluence", &crate::confluence::base_of(&s))})
        }
    }))
}

async fn specs_saved(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().specs(&key)?))
}

#[derive(Deserialize)]
struct UploadQuery {
    name: String,
    /// The document this file is a new version of
    #[serde(default)]
    replaces: String,
    /// "new": a document of its own; "ask": name the document it looks like
    #[serde(default, rename = "as")]
    kind: String,
}

/// What runs on specifications works on one document (`about`): it is not replaced meanwhile.
fn not_in_use(app: &AppState, key: &str, doc: &str) -> ApiResult<()> {
    let jobs = app.jobs.locked();
    match jobs.get(&specs_job(key)) {
        Some(t) if t.running() && t.about() == doc => Err(ApiError(
            StatusCode::CONFLICT,
            "This document is currently being processed. Wait until this has finished or stop it, then read the new version.".into(),
        )),
        _ => Ok(()),
    }
}

/// The file is the request body; its name is in `?name=`. Reading a PDF can take a while, so it
/// runs off the async threads.
async fn upload_spec(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    use crate::specs::Into;
    let a = app.get();
    let to = match (q.replaces.as_str(), q.kind.as_str()) {
        ("", "new") => Into::New,
        ("", "ask") => Into::Ask,
        ("", _) => Into::SameName,
        (doc, _) => Into::Version(doc.to_string()),
    };
    let docs = a.specs(&key)?;
    let docs = docs["docs"].as_array().into_iter().flatten();
    let same = |d: &&Value| match &to {
        Into::Version(id) => d["id"] == id.as_str(),
        Into::New => false,
        _ => d["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(q.name.trim())),
    };
    if let Some(d) = docs.clone().find(same) {
        not_in_use(&app, &key, d["id"].as_str().unwrap_or(""))?;
    }
    let r = tokio::task::spawn_blocking(move || a.add_spec_to(&key, &q.name, &body, to))
        .await
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "could not read this file".into()))?;
    Ok(Json(r.map_err(spec_error)?))
}

/// Demo only: a small specification to try the feature with.
async fn sample_spec(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    if !a.s.demo_mode {
        return Err(ApiError(StatusCode::NOT_FOUND, "only in the demo".into()));
    }
    Ok(Json(
        a.add_spec(
            &key,
            "Shop requirements v1.2.txt",
            crate::demo::SAMPLE_SPEC.as_bytes(),
        )
        .map_err(spec_error)?,
    ))
}

async fn remove_spec(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.get().remove_spec(&key, &doc).map_err(spec_error)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct IgnoreBody {
    ignored: bool,
}

async fn ignore_spec_req(
    State(app): State<AppState>,
    Path((key, doc, req)): Path<(String, String, String)>,
    Json(b): Json<IgnoreBody>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .ignore_spec_req(&key, &doc, &req, b.ignored)
            .map_err(spec_error)?,
    ))
}

/// The project's stories, to pick from.
async fn spec_stories(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let v = app.get().spec_stories(&key).await;
    Ok(Json(v.map_err(spec_error)?))
}

/// What the user says about requirements: left out, or how the stories cover them.
async fn judge_spec_reqs(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<crate::specs::Verdict>,
) -> ApiResult<Json<Value>> {
    let v = app.get().judge_spec_reqs(&key, &doc, &b).await;
    Ok(Json(v.map_err(spec_error)?))
}

/// Edit, split, merge, add or put back requirements.
async fn change_spec_reqs(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<crate::specdoc::HandChange>,
) -> ApiResult<Json<Value>> {
    let v = app.get().change_spec_reqs(&key, &doc, &b);
    Ok(Json(v.map_err(spec_error)?))
}

#[derive(Deserialize)]
struct EstimateQuery {
    /// Separated by commas
    steps: String,
}

async fn estimate_spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Query(q): Query<EstimateQuery>,
) -> ApiResult<Json<Value>> {
    let steps: Vec<String> = q.steps.split(',').map(|s| s.trim().to_string()).collect();
    let v = app.get().estimate_spec_plan(&key, &doc, &steps);
    Ok(Json(v.map_err(spec_error)?))
}

/// Draft one story from picked requirements, in the background (202), or 409 if a job runs.
async fn draft_picked(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<GapBody>,
) -> ApiResult<Response> {
    let a = app.get();
    let t = match app.new_job(&specs_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    t.set_about(&doc);
    let id = match a.plan_picked(&key, &doc, &b.ids) {
        Ok(id) => id,
        Err(e) => {
            // nothing started: the next one can
            app.jobs.locked().remove(&specs_job(&key));
            return Err(spec_error(e));
        }
    };
    let job = t.clone();
    let what = format!("drafting a story from a specification in {key}");
    let only = vec![id];
    run_background(t.clone(), what, async move {
        a.run_spec_plan(&key, &doc, &["stories".to_string()], &only, &job)
            .await
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

#[derive(Deserialize)]
struct GapBody {
    ids: Vec<String>,
}

async fn spec_gap(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<GapBody>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get()
            .spec_to_gap(&key, &doc, &b.ids)
            .map_err(spec_error)?,
    ))
}

async fn specs_xlsx(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Response> {
    let bytes = app.get().specs_xlsx(&key).map_err(spec_error)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{key}-specification-coverage.xlsx\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct CheckQuery {
    /// "open": only requirements that are not checked yet
    #[serde(default)]
    only: String,
}

/// Check a document in the background (202), or 409 if a check of the project is running.
async fn start_spec_check(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Query(q): Query<CheckQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    if !a.specs(&key)?["docs"]
        .as_array()
        .is_some_and(|d| d.iter().any(|d| d["id"] == doc.as_str()))
    {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("no document {doc}"),
        ));
    }
    let t = match app.new_job(&specs_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let job = t.clone();
    t.set_about(&doc);
    let what = format!("specification check for {key}");
    run_background(t.clone(), what, async move {
        let d = a.check_spec(&key, &doc, q.only == "open", &job).await?;
        let c = &d["counts"];
        Ok(format!(
            "{} covered, {} partly, {} not covered.",
            c["covered"], c["partial"], c["missing"]
        ))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

// The plan of a document: draft stories, tests, end-to-end tests and test sets (`specplan.rs`).

async fn spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let v = app.get().spec_plan_view(&key, &doc);
    Ok(Json(v.map_err(spec_error)?))
}

#[derive(Deserialize)]
struct RunPlan {
    steps: Vec<String>,
    /// Only these stories: written again, or their tests
    #[serde(default)]
    only: OneOrMore,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMore {
    One(String),
    More(Vec<String>),
}
impl Default for OneOrMore {
    fn default() -> Self {
        Self::More(vec![])
    }
}

/// Run steps of the process in the background (202), or 409 if a job of the project is running.
async fn run_spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<RunPlan>,
) -> ApiResult<Response> {
    let a = app.get();
    let known = |s: &String| crate::specplan::STEPS.contains(&s.as_str());
    if b.steps.is_empty() || !b.steps.iter().all(known) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "unknown step".into()));
    }
    a.spec_plan_view(&key, &doc).map_err(spec_error)?;
    let t = match app.new_job(&specs_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let job = t.clone();
    t.set_about(&doc);
    let what = format!("specification plan for {key}");
    let only = match b.only {
        OneOrMore::One(id) => vec![id],
        OneOrMore::More(ids) => ids,
    };
    run_background(t.clone(), what, async move {
        a.run_spec_plan(&key, &doc, &b.steps, &only, &job).await
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

#[derive(Deserialize)]
struct PlanReview {
    ids: Vec<String>,
    /// "draft", "approved" or "rejected"
    status: String,
}

async fn review_spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<PlanReview>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    a.review_spec_plan(&key, &doc, &b.ids, &b.status)
        .and_then(|()| a.spec_plan_view(&key, &doc))
        .map(Json)
        .map_err(spec_error)
}

async fn edit_spec_plan(
    State(app): State<AppState>,
    Path((key, doc, id)): Path<(String, String, String)>,
    Json(b): Json<Value>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    a.edit_spec_plan(&key, &doc, &id, &b)
        .and_then(|()| a.spec_plan_view(&key, &doc))
        .map(Json)
        .map_err(spec_error)
}

async fn drop_from_spec_plan(
    State(app): State<AppState>,
    Path((key, doc, id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    a.drop_from_spec_plan(&key, &doc, &id)
        .and_then(|()| a.spec_plan_view(&key, &doc))
        .map(Json)
        .map_err(spec_error)
}

async fn clear_spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    a.clear_spec_plan(&key, &doc)
        .and_then(|()| a.spec_plan_view(&key, &doc))
        .map(Json)
        .map_err(spec_error)
}

#[derive(Deserialize, Default)]
struct CreatePlan {
    /// "story" | "" (none) | a version name; default: the setting
    fix_version: Option<String>,
    /// Also more tests than the limit per run
    #[serde(default)]
    all: bool,
}

/// Create what is approved in Jira, in the background.
async fn create_spec_plan(
    State(app): State<AppState>,
    Path((key, doc)): Path<(String, String)>,
    Json(b): Json<CreatePlan>,
) -> ApiResult<Response> {
    let a = app.get();
    let v = a.spec_plan_view(&key, &doc).map_err(spec_error)?;
    let any = ["stories", "tests", "sets"]
        .iter()
        .any(|k| v["ready"][k].as_array().is_some_and(|x| !x.is_empty()));
    if !any {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Nothing is approved yet: approve stories or tests first.".into(),
        ));
    }
    let t = match app.new_job(&specs_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let job = t.clone();
    t.set_about(&doc);
    let what = format!("creating the plan of a specification in {key}");
    run_background(t.clone(), what, async move {
        a.create_spec_plan(&key, &doc, b.fix_version.as_deref(), b.all, &job)
            .await
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn specs_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&specs_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_specs(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&specs_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

// ---------------------------------------------------------------- test sets

fn group_job(key: &str) -> String {
    format!("testsets:{key}")
}

async fn test_sets(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().test_sets_view(&key).await?))
}

/// Suggest groupings in the background (202), or 409 if it is running.
async fn start_group(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Response> {
    let t = match app.new_job(&group_job(&key)) {
        Ok(t) => t,
        Err(running) => {
            return Ok((StatusCode::CONFLICT, Json(json!(running.snapshot()))).into_response())
        }
    };
    let (a, job) = (app.get(), t.clone());
    let what = format!("test set suggestions for {key}");
    run_background(t.clone(), what, async move {
        let r = a.suggest_test_sets(&key, &job).await?;
        let n = r["suggestions"].as_array().map_or(0, Vec::len);
        let sets = r["sets"].as_u64().unwrap_or(0);
        Ok(format!(
            "{n} suggestion{} for {} tests in {sets} set{}.",
            if n == 1 { "" } else { "s" },
            r["tests"],
            if sets == 1 { "" } else { "s" }
        ))
    });
    Ok((StatusCode::ACCEPTED, Json(json!(t.snapshot()))).into_response())
}

async fn group_progress(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    let jobs = app.jobs.locked();
    Json(match jobs.get(&group_job(&key)) {
        Some(t) => json!(t.snapshot()),
        None => json!({"project": key, "state": "idle"}),
    })
}

async fn cancel_group(State(app): State<AppState>, Path(key): Path<String>) -> Json<Value> {
    if let Some(t) = app.jobs.locked().get(&group_job(&key)) {
        t.cancel();
    }
    Json(json!({"ok": true}))
}

async fn group_suggestions(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        app.get().test_set_suggestions(&key)?.unwrap_or(Value::Null),
    ))
}

async fn group_suggestion_status(
    State(app): State<AppState>,
    Path((key, id, action)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let status = match action.as_str() {
        "dismiss" => "dismissed",
        "reopen" => "open",
        _ => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "use dismiss or reopen".into(),
            ))
        }
    };
    if !app.get().set_test_set_suggestion(&key, &id, status)? {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("no suggestion {id}"),
        ));
    }
    Ok(Json(json!({"ok": true})))
}

/// Test keys of this project, upper-cased and without repeats; an error names a foreign key.
fn project_keys(key: &str, keys: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = vec![];
    for k in keys {
        let k = k.trim().to_uppercase();
        if !k.starts_with(&format!("{key}-"))
            || !k[key.len() + 1..].chars().all(|c| c.is_ascii_digit())
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("{k} is not an issue of {key}"),
            ));
        }
        if !out.contains(&k) {
            out.push(k);
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
struct NewSet {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tests: Vec<String>,
    /// The suggestion this applies, marked applied on success
    suggestion: Option<String>,
}

/// Create a test set in Jira with the given tests.
async fn create_test_set(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<NewSet>,
) -> ApiResult<Json<Value>> {
    let tests = project_keys(&key, &b.tests)?;
    if b.name.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the set needs a name".into(),
        ));
    }
    let a = app.get();
    let _writing = a.store.begin_write(&key, "creating a test set")?;
    let mark = |a: &Analyzer| -> ApiResult<()> {
        if let Some(id) = &b.suggestion {
            a.set_test_set_suggestion(&key, id, "applied")?;
        }
        Ok(())
    };
    if a.s.dry_run {
        tracing::info!(
            "[dry-run] would create test set \"{}\" with {} tests",
            b.name.trim(),
            tests.len()
        );
        mark(&a)?;
        return Ok(Json(json!({"ok": true, "dry_run": true, "key": null})));
    }
    let new = a
        .create_test_set(&key, b.name.trim(), b.description.trim(), &tests)
        .await?;
    mark(&a)?;
    Ok(Json(json!({"ok": true, "dry_run": false, "key": new})))
}

#[derive(Deserialize)]
struct SetChange {
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
    suggestion: Option<String>,
}

/// Add tests to a set and take tests out of it.
async fn change_set_tests(
    State(app): State<AppState>,
    Path((key, set)): Path<(String, String)>,
    Json(b): Json<SetChange>,
) -> ApiResult<Json<Value>> {
    let set = project_keys(&key, &[set])?.remove(0);
    let (add, remove) = (project_keys(&key, &b.add)?, project_keys(&key, &b.remove)?);
    if add.is_empty() && remove.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "nothing to change".into(),
        ));
    }
    let a = app.get();
    if a.s.dry_run {
        tracing::info!(
            "[dry-run] would add {} and remove {} tests in {set}",
            add.len(),
            remove.len()
        );
    } else {
        a.jira.change_test_set(&set, &add, &remove).await?;
    }
    if let Some(id) = &b.suggestion {
        a.set_test_set_suggestion(&key, id, "applied")?;
    }
    Ok(Json(json!({"ok": true, "dry_run": a.s.dry_run})))
}

// ---------------------------------------------------------------- releases, traceability, stale tests

async fn versions(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app.get().jira.versions(&key).await?)))
}

async fn components(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app.get().jira.components(&key).await?)))
}

// ---------------------------------------------------------------- stored data and reset

/// How many embedding vectors are stored, their size and models.
async fn embedding_storage(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let (count, bytes, models) = app.store.embedding_stats()?;
    Ok(Json(
        json!({"count": count, "bytes": bytes, "models": models}),
    ))
}

/// Delete the stored embedding vectors; they are computed again at the next analysis.
async fn clear_embeddings(
    State(app): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let removed = app.store.clear_embeddings()?;
    tracing::info!("cleared {removed} stored embeddings");
    Ok(Json(json!({"removed": removed})))
}

#[derive(Deserialize)]
struct SignIn {
    password: String,
}

/// Whether the browser came over HTTPS, through a proxy in front of this server.
fn over_https(h: &HeaderMap) -> bool {
    h.get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.trim_start().starts_with("https"))
}

async fn sign_in(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(b): Json<SignIn>,
) -> ApiResult<Response> {
    let Some(a) = &app.access else {
        return Ok(Json(json!({"ok": true})).into_response());
    };
    match a.sign_in(&b.password, over_https(&headers)).await? {
        Some(cookie) => {
            Ok(([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response())
        }
        None => Err(ApiError(
            StatusCode::FORBIDDEN,
            "The password is not right.".into(),
        )),
    }
}

async fn sign_out(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    let ok = Json(json!({"ok": true}));
    Ok(match &app.access {
        Some(a) => {
            let cookie = a.sign_out(&headers, over_https(&headers))?;
            ([(header::SET_COOKIE, cookie)], ok).into_response()
        }
        None => ok.into_response(),
    })
}

/// Work with files and the whole database, away from the threads that answer requests.
async fn on_disk<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(f).await?
}

/// Everything the app keeps, as one file (without tokens).
async fn download_backup(State(app): State<AppState>) -> ApiResult<Response> {
    let store = app.store.clone();
    let (file, size) = on_disk(move || {
        let temp = store.temp_file();
        store.back_up(&temp.0)?;
        // the open file stays readable without its name
        let file = std::fs::File::open(&temp.0)?;
        let size = file.metadata()?.len();
        Ok((file, size))
    })
    .await?;
    let parts = futures::stream::unfold(Some(file), |f| async move {
        use std::io::Read;
        let mut f = f?;
        let mut part = vec![0; 1 << 18];
        match f.read(&mut part) {
            Ok(0) => None,
            Ok(n) => {
                part.truncate(n);
                Some((Ok(axum::body::Bytes::from(part)), Some(f)))
            }
            Err(e) => Some((Err(e), None)),
        }
    });
    let name = format!(
        "attachment; filename=\"jira-test-assistant-backup-{}.db\"",
        crate::dates::today()
    );
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
        (header::CONTENT_DISPOSITION, name),
        (header::CONTENT_LENGTH, size.to_string()),
    ];
    Ok((headers, axum::body::Body::from_stream(parts)).into_response())
}

/// Take a backup file and tell what is in it; nothing is changed yet.
async fn check_backup(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult<Json<Value>> {
    use std::io::Write;
    check_admin(&app, &headers)?;
    let temp = app.store.temp_file();
    let mut file = std::fs::File::create(&temp.0)?;
    let mut size = 0;
    let mut parts = body.into_data_stream();
    while let Some(part) = parts.next().await {
        let part = part.map_err(|e| bad_request(e.into()))?;
        size += part.len() as u64;
        if size > crate::backup::MOST {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the file is too large".into(),
            ));
        }
        file.write_all(&part)?;
    }
    drop(file);
    let store = app.store.clone();
    let (found, here, temp) = on_disk(move || {
        let found = crate::backup::look_into(&temp.0);
        Ok((found, store.look_here()?, temp))
    })
    .await?;
    let found = found.map_err(bad_request)?;
    let id = jiff::Timestamp::now().as_nanosecond().to_string();
    *app.upload.locked() = Some((id.clone(), temp));
    Ok(Json(json!({
        "id": id, "size": size, "backup": found, "here": here,
        "tokens_go": app.tokens_for_others(&found),
    })))
}

#[derive(Deserialize)]
struct RestoreBody {
    /// The checked file (see [`check_backup`])
    id: String,
}

/// Replace everything the app keeps with the checked backup. Tokens stay, unless they belong to
/// a server the backup does not use.
async fn restore_backup(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(b): Json<RestoreBody>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    // a large file takes seconds; other requests go on meanwhile
    let a = app.clone();
    let (copy, lost) = tokio::task::spawn_blocking(move || a.restore(&b.id)).await??;
    tracing::info!("a backup was restored");
    Ok(Json(json!({
        "ok": true,
        "copy": copy.map(|p| p.to_string_lossy().into_owned()),
        "tokens_missing": lost,
    })))
}

/// What the app keeps about a project (what a reset would delete).
async fn stored_data(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app.store.project_counts(&key)?)))
}

#[derive(Deserialize, Default)]
struct ResetBody {
    /// Keep the coverage history (the trend over time).
    #[serde(default)]
    keep_history: bool,
    /// Keep NCRs marked verified by hand.
    #[serde(default)]
    keep_ncr_marks: bool,
    /// Keep tests checked against a changed story.
    #[serde(default)]
    keep_test_reviews: bool,
    /// Start a full analysis right after.
    #[serde(default)]
    analyze: bool,
}

/// Forget what the app stored about a project and, if asked, analyse it again from nothing.
/// 409 while an analysis, field check, NCR check or grouping of the project runs.
async fn reset_project(
    State(app): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    Json(b): Json<ResetBody>,
) -> ApiResult<Json<Value>> {
    check_admin(&app, &headers)?;
    let busy = {
        let jobs = app.jobs.locked();
        [
            key.clone(),
            review_job(&key),
            verify_job(&key),
            group_job(&key),
        ]
        .iter()
        .any(|j| jobs.get(j).is_some_and(|t| t.running()))
    };
    if busy {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Another task is running for this project. Wait until it has finished or cancel it, then reset."
                .into(),
        ));
    }
    let keep: Vec<&str> = [
        (b.keep_history, "history"),
        (b.keep_ncr_marks, "ncr_marks"),
        (b.keep_test_reviews, "test_reviews"),
    ]
    .into_iter()
    .filter_map(|(k, name)| k.then_some(name))
    .collect();
    let removed = app.store.reset_project(&key, &keep)?;
    app.lead_cache.locked().clear();
    tracing::info!("reset {key}: {removed:?}");
    let progress = if b.analyze {
        match app.start_job(&key, true) {
            Ok(t) => Some(t.snapshot()),
            Err(t) => Some(t.snapshot()),
        }
    } else {
        None
    };
    Ok(Json(json!({"removed": removed, "progress": progress})))
}

#[derive(Deserialize)]
struct TrackingQuery {
    /// The period in days (default 30)
    days: Option<i64>,
    /// Only the test plans and executions of this fix version
    version: Option<String>,
}

/// Execution and NCR tracking of one project.
async fn tracking(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<TrackingQuery>,
) -> ApiResult<Json<Value>> {
    let days = q.days.unwrap_or(30);
    if !(1..=crate::tracking::MAX_DAYS).contains(&days) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("days must be 1 to {}", crate::tracking::MAX_DAYS),
        ));
    }
    let version = q
        .version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let today = crate::dates::today();
    Ok(Json(app.get().tracking(&key, days, version, today).await?))
}

/// The execution key in the path: an issue of the project.
fn exec_key(key: &str, exec: &str) -> Result<String, ApiError> {
    Ok(project_keys(key, &[exec.to_string()])?.remove(0))
}

/// A story of a sprint or a test of an execution: it may belong to another project, as a
/// sprint or an execution can hold issues of several projects.
fn issue_key(issue: &str) -> Result<String, ApiError> {
    let k = any_key(issue)?;
    if k.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "an issue key is needed".into(),
        ));
    }
    Ok(k)
}

/// One test execution with each test's result.
async fn execution(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    let today = crate::dates::today();
    match app.get().execution_detail(&key, &exec, today).await? {
        Ok(v) => Ok(Json(v)),
        Err(crate::tracking::ExecProblem::NotFound(m)) => Err(ApiError(StatusCode::NOT_FOUND, m)),
        Err(crate::tracking::ExecProblem::NotExecution(m)) => {
            Err(ApiError(StatusCode::BAD_REQUEST, m))
        }
    }
}

/// What is recorded in the app for an execution, and the results to choose from.
async fn run_overview(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    Ok(Json(app.get().run_overview(&key, &exec).await?))
}

/// One test of an execution, to run it.
async fn run_test(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    Ok(Json(app.get().run_test(&key, &exec, &test).await?))
}

/// Keep what the tester recorded for a test; nothing goes to Jira.
async fn record_result(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
    Json(r): Json<crate::runs::Recorded>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    let long = |t: &String, n: usize| t.chars().count() > n;
    if r.steps.len() > 500
        || long(&r.comment, 20_000)
        || long(&r.status, 60)
        || r.steps
            .iter()
            .any(|s| long(&s.note, 10_000) || long(&s.status, 60))
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the text is too long".into(),
        ));
    }
    let v = serde_json::to_value(&r).map_err(anyhow::Error::from)?;
    app.store.put_run_result(&key, &exec, &test, &v)?;
    Ok(Json(json!({"ok": true})))
}

/// What a JUnit results file says about the tests of an execution (the request's body is the
/// file). Nothing is kept.
async fn read_results(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
    Query(q): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    let a = app.get();
    // what is wrong with the file is the user's to fix, what Jira answers is not
    crate::junit::parse(&body).map_err(bad_request)?;
    Ok(Json(a.read_results(&key, &exec, &q.name, &body).await?))
}

#[derive(Deserialize)]
struct AutoResults {
    file: String,
    results: Vec<crate::junit::AutoResult>,
}

/// Keep the results the user accepted from a results file; nothing goes to Jira.
async fn record_results(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
    Json(mut b): Json<AutoResults>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    if b.results.len() > crate::junit::MAX_RECORD {
        return Err(bad_request(anyhow::anyhow!(
            "at most {} tests at a time",
            crate::junit::MAX_RECORD
        )));
    }
    for r in &mut b.results {
        r.test = issue_key(&r.test)?;
    }
    let a = app.get();
    Ok(Json(
        a.record_results(&key, &exec, &b.file, &b.results).await?,
    ))
}

/// Forget what was recorded for a test; nothing changes in Jira.
async fn drop_result(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    app.store.drop_run_result(&key, &exec, &test)?;
    Ok(Json(json!({"ok": true})))
}

/// The draft of a bug or NCR report left for later while running a test.
async fn run_report(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    let kept = app.store.run_reports(&key, &exec)?.remove(&test);
    kept.map(Json).ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "this report draft is not there any more".into(),
        )
    })
}

/// Keep the draft as the page has it; nothing goes to Jira.
async fn keep_report(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
    Json(v): Json<Value>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    if !v["d"]["draft"].is_object() {
        return Err(bad_request(anyhow::anyhow!("no draft given")));
    }
    app.store.put_run_report(&key, &exec, &test, &v)?;
    Ok(Json(json!({"ok": true})))
}

async fn drop_report(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    app.store.drop_run_report(&key, &exec, &test)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct FileQuery {
    name: String,
    #[serde(default)]
    step: i64,
}

/// Keep a screenshot or log taken while running a test (the request's body is the file).
async fn add_run_file(
    State(app): State<AppState>,
    Path((key, exec, test)): Path<(String, String, String)>,
    Query(q): Query<FileQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let (exec, test) = (exec_key(&key, &exec)?, issue_key(&test)?);
    let limit = app.get().file_limit().await;
    let bad = |e: anyhow::Error| ApiError(StatusCode::BAD_REQUEST, e.to_string());
    let f = crate::runs::new_file(&q.name, body.to_vec(), Some(limit)).map_err(bad)?;
    if app.store.run_files(&key, &exec, &test)?.len() >= 30 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a test can have 30 files at most".into(),
        ));
    }
    let id = app
        .store
        .add_run_file(&key, &exec, &test, q.step.clamp(0, 500), &f)?;
    Ok(Json(json!({
        "id": id, "test": test, "step": q.step, "name": f.name, "mime": f.mime, "size": f.data.len(),
    })))
}

/// A file taken while running a test. Pictures are shown; everything else is only downloaded, so
/// a file can never run as a page of this app.
async fn run_file(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, i64)>,
) -> ApiResult<Response> {
    let Some(f) = app.store.run_file(&key, id)? else {
        return Err(ApiError(StatusCode::NOT_FOUND, "file not found".into()));
    };
    let picture = ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&f.mime.as_str());
    let (mime, how) = if picture {
        (f.mime.as_str(), "inline")
    } else {
        ("application/octet-stream", "attachment")
    };
    let name: String = f
        .name
        .chars()
        .map(|c| if c.is_ascii() && c != '"' { c } else { '_' })
        .collect();
    let headers = [
        (header::CONTENT_TYPE, mime.to_string()),
        (
            header::CONTENT_DISPOSITION,
            format!("{how}; filename=\"{name}\""),
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
    ];
    Ok((headers, f.data).into_response())
}

async fn drop_run_file(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    app.store.drop_run_file(&key, id)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct SendBody {
    tests: Vec<String>,
    /// Tests whose result is written although Xray has another one since they were opened
    #[serde(default)]
    replace: Vec<String>,
}

/// Write recorded results to the test runs in Xray.
async fn send_results(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
    Json(b): Json<SendBody>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    let keys = |v: &[String]| {
        v.iter()
            .map(|t| issue_key(t))
            .collect::<Result<Vec<_>, _>>()
    };
    let (tests, replace) = (keys(&b.tests)?, keys(&b.replace)?);
    if tests.is_empty() || tests.len() > crate::runs::MAX_SEND {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("choose 1 to {} tests", crate::runs::MAX_SEND),
        ));
    }
    let sent = app
        .get()
        .send_results(&key, &exec, &tests, &replace)
        .await?;
    app.plans_changed();
    Ok(Json(sent))
}

#[derive(Deserialize)]
struct AttachQuery {
    #[serde(default)]
    name: String,
    /// A file taken while running a test, in place of the request's body
    #[serde(default)]
    file: Option<i64>,
}

/// Attach a file to an issue in Jira.
async fn attach_file(
    State(app): State<AppState>,
    Path((key, issue)): Path<(String, String)>,
    Query(q): Query<AttachQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let issue = issue_key(&issue)?;
    let a = app.get();
    let f = match q.file {
        Some(id) => app
            .store
            .run_file(&key, id)?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "file not found".into()))?,
        None => {
            let limit = a.file_limit().await;
            crate::runs::new_file(&q.name, body.to_vec(), Some(limit))
                .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?
        }
    };
    Ok(Json(a.attach_file(&key, &issue, &f).await?))
}

#[derive(Deserialize)]
struct RetestBody {
    tests: Vec<String>,
    #[serde(default)]
    summary: String,
    #[serde(flatten)]
    more: crate::release::ExecChoices,
}

/// Create a test execution that runs tests of an execution again (usually the failed ones).
async fn execution_retest(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
    Json(b): Json<RetestBody>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    let tests = project_keys(&key, &b.tests)?;
    if tests.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no tests chosen".into()));
    }
    let summary = match b.summary.trim() {
        "" => format!("Re-test of {exec}"),
        s => s.chars().take(250).collect(),
    };
    let more = exec_choices(b.more)?;
    let made = app
        .get()
        .create_retest(&key, &exec, &summary, &tests, &more)
        .await?;
    app.plans_changed();
    Ok(Json(made))
}

/// What was chosen for a new test execution, checked.
fn exec_choices(
    mut c: crate::release::ExecChoices,
) -> Result<crate::release::ExecChoices, ApiError> {
    c.plan = any_key(&c.plan)?;
    c.due = c.due.trim().to_string();
    let bad = |m: &str| Err(ApiError(StatusCode::BAD_REQUEST, m.into()));
    if !c.due.is_empty() && (c.due.len() != 10 || crate::dates::day(&c.due).is_none()) {
        return bad("the date must be YYYY-MM-DD");
    }
    c.assignee = c.assignee.filter(|u| !u.id.trim().is_empty());
    let long = |u: &crate::models::JiraUser| u.id.len() > 200 || u.name.chars().count() > 200;
    if c.assignee.as_ref().is_some_and(long) {
        return bad("user id or name too long");
    }
    Ok(c)
}

#[derive(Deserialize)]
struct ExecutionFor {
    tests: Vec<String>,
    /// The open test execution they are added to; empty: a new one
    #[serde(default)]
    into: String,
    #[serde(default)]
    summary: String,
    /// The fix version of a new one ("": none)
    #[serde(default)]
    version: String,
    #[serde(flatten)]
    more: crate::release::ExecChoices,
}

/// Put tests into a test execution: a new one, or one that is open. For tests that were just
/// created, and to test a resolved NCR again.
async fn execution_for(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<ExecutionFor>,
) -> ApiResult<Json<Value>> {
    let tests = b
        .tests
        .iter()
        .map(|t| issue_key(t))
        .collect::<Result<Vec<_>, _>>()?;
    if tests.is_empty() || tests.len() > crate::tracking::EXEC_TESTS {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no tests chosen".into()));
    }
    let a = app.get();
    if !b.into.trim().is_empty() {
        let into = exec_key(&key, &b.into)?;
        let _writing = a.store.begin_write(&key, "adding tests to an execution")?;
        let added = a.add_to_execution(&into, &tests).await?;
        app.plans_changed();
        return Ok(Json(added));
    }
    let summary: String = match b.summary.trim() {
        "" => "Test execution".into(),
        s => s.chars().take(250).collect(),
    };
    let versions: Vec<String> = match b.version.trim() {
        "" => vec![],
        v => vec![v.to_string()],
    };
    let description = format!(
        "Test execution with {} test{}, created by Jira Test Assistant.",
        tests.len(),
        if tests.len() == 1 { "" } else { "s" }
    );
    let more = exec_choices(b.more)?;
    let _writing = a.store.begin_write(&key, "creating a test execution")?;
    let made = a
        .create_execution_in(&key, &versions, &summary, &description, &tests, &more)
        .await?;
    app.plans_changed();
    Ok(Json(made))
}

#[derive(Deserialize)]
struct ExecutionBody {
    version: String,
    tests: Vec<String>,
    #[serde(default)]
    summary: String,
    #[serde(flatten)]
    more: crate::release::ExecChoices,
}

/// Create a test execution in Jira for a release with the chosen regression tests.
async fn regression_execution(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<ExecutionBody>,
) -> ApiResult<Json<Value>> {
    let version = b.version.trim();
    if version.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "choose a version".into()));
    }
    let tests = project_keys(&key, &b.tests)?;
    if tests.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no tests chosen".into()));
    }
    let summary = match b.summary.trim() {
        "" => format!("Regression {version}"),
        s => s.chars().take(250).collect(),
    };
    let more = exec_choices(b.more)?;
    let a = app.get();
    let _writing = a.store.begin_write(&key, "creating a test execution")?;
    let made = a
        .create_execution(&key, version, &summary, &tests, &more)
        .await?;
    app.plans_changed();
    Ok(Json(made))
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default)]
    project: String,
    limit: Option<usize>,
}

/// What the app changed in Jira, newest first.
async fn jira_log(
    State(app): State<AppState>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    Ok(Json(json!(app.store.jira_log(q.project.trim(), limit)?)))
}

const DISMISSED_DUPLICATES: &str = "jira-log:dismissed-duplicates";

fn dismissed_duplicates(store: &Store) -> anyhow::Result<HashSet<String>> {
    Ok(store
        .get_setting(DISMISSED_DUPLICATES)?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

/// Issues the app created twice or more (same type, summary and links).
async fn jira_duplicates(
    State(app): State<AppState>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Json<Value>> {
    let rows = app.store.jira_log(q.project.trim(), 100_000)?;
    let groups = crate::audit::duplicates(&rows, &dismissed_duplicates(&app.store)?);
    Ok(Json(json!({ "groups": groups })))
}

/// "Handled": the group is not shown again (a new copy makes a new group).
async fn dismiss_duplicate(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    app.store.change_setting(DISMISSED_DUPLICATES, |old| {
        let mut d: HashSet<String> = old
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        d.insert(id.chars().take(40).collect());
        Ok(json!(d))
    })?;
    Ok(Json(json!({ "ok": true })))
}

/// Put a change the app made in Jira back as it was.
async fn undo_change(State(app): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let Some((project, undo, undone)) = app.store.jira_change(id)? else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such change".into()));
    };
    if undone.is_some() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "this change was already undone".into(),
        ));
    }
    let Some(u) = undo else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "this change cannot be undone here: change it in Jira".into(),
        ));
    };
    let a = app.get();
    if a.s.dry_run {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Dry run is on (Settings → Creating tests in Jira): nothing is changed in Jira.".into(),
        ));
    }
    let _writing = a.store.begin_write(&project, "undoing a change")?;
    let done = crate::audit::undo(a.jira.as_ref(), &u).await?;
    app.store.mark_undone(id)?;
    if let ("unlink", Some(x), Some(y)) = (
        u["kind"].as_str().unwrap_or_default(),
        u["a"].as_str(),
        u["b"].as_str(),
    ) {
        crate::since::unlinked(&app.store, &a.s, &project, x, y);
    }
    Ok(Json(json!({ "ok": true, "done": done })))
}

#[derive(Deserialize)]
struct SignoffQuery {
    version: String,
    format: Option<String>,
}

/// A release's sign-off report (JSON, `format=md` as a Markdown file, or `docx` / `pdf` as the
/// status on one page).
async fn signoff_report(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<SignoffQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    if !crate::settings::jira_configured(&a.s) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira first".into(),
        ));
    }
    let today = crate::dates::today();
    let docs = work::results(&app, &key, a.document_tests(&key, today)?);
    let Some(r) = a.signoff_with(&key, &q.version, today, docs).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("{key} has no version {}", q.version),
        ));
    };
    match q.format.as_deref() {
        Some("md") => Ok(markdown_file(
            &format!("test-signoff-{key}-{}.md", file_part(&q.version)),
            crate::signoff::render(
                &r,
                None,
                crate::signoff::Fmt::Markdown,
                crate::signoff::Lang::of(&a.s.output_language),
            ),
        )),
        Some(f @ ("docx" | "pdf")) => {
            let f = crate::one_page::Format::of(f).unwrap_or(crate::one_page::Format::Pdf);
            let lang = crate::signoff::Lang::of(&a.s.output_language);
            let name = project_name(&a, &key).await;
            let signed = app.store.signoffs(&key, &q.version, true)?;
            let page = crate::one_page::of_release(lang, &r, &name, signed.first(), today);
            let file = format!("release-status-{key}-{}", file_part(&q.version));
            Ok(one_page_file(&file, &page, f)?)
        }
        // for comparing releases
        Some("numbers") => Ok(Json(crate::signoff::in_numbers(&r)).into_response()),
        _ => Ok(Json(r).into_response()),
    }
}

#[derive(Deserialize)]
struct SignOffBody {
    version: String,
    decision: String,
    #[serde(default)]
    notes: String,
    signed_by: String,
}

/// Sign a release off: the decision, the tester's name and notes, and the report as it is now.
async fn sign_off(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<SignOffBody>,
) -> ApiResult<Json<Value>> {
    let by = b.signed_by.trim();
    if by.is_empty() || by.chars().count() > 100 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "enter the name of the person signing off (at most 100 characters)".into(),
        ));
    }
    if b.notes.chars().count() > 10_000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the notes are too long (10 000 characters at most)".into(),
        ));
    }
    if !crate::signoff::DECISIONS.contains(&b.decision.as_str()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "decision must be go, go_with_risks or no_go".into(),
        ));
    }
    let a = app.get();
    let docs = work::results(&app, &key, a.document_tests(&key, crate::dates::today())?);
    let signed = a.sign_off(&key, &b.version, &b.decision, &b.notes, by, docs);
    match signed.await {
        Ok(v) => Ok(Json(v)),
        Err(e) if format!("{e:#}").starts_with(&format!("{key} has no version ")) => {
            Err(ApiError(StatusCode::NOT_FOUND, format!("{e:#}")))
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct LeaveOut {
    version: String,
    standard: String,
    /// It does not count for this release; false: it counts again
    out: bool,
}

/// Leave a standard out of one release, or count it again. Kept in the app only.
async fn leave_out(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<LeaveOut>,
) -> ApiResult<Json<Value>> {
    app.store.the_standard(&b.standard)?;
    app.store
        .leave_standard_out(&key, &b.version, &b.standard, b.out)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct DocQuery {
    format: Option<String>,
}

/// A saved sign-off: JSON, or `format=md` / `wiki` as a file.
async fn signoff_doc(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, i64)>,
    Query(q): Query<DocQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    let Some(so) = a.store.signoff(&key, id)? else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such sign-off".into()));
    };
    let name = format!(
        "test-signoff-{key}-{}",
        file_part(so["version"].as_str().unwrap_or_default())
    );
    Ok(match q.format.as_deref() {
        Some("md") => markdown_file(
            &format!("{name}.md"),
            crate::signoff::render(
                &so["report"],
                Some(&so),
                crate::signoff::Fmt::Markdown,
                crate::signoff::Lang::of(&a.s.output_language),
            ),
        ),
        Some("wiki") => markdown_file(
            &format!("{name}.txt"),
            crate::signoff::render(
                &so["report"],
                Some(&so),
                crate::signoff::Fmt::Wiki,
                crate::signoff::Lang::of(&a.s.output_language),
            ),
        ),
        _ => Json(so).into_response(),
    })
}

#[derive(Deserialize)]
struct SignoffComment {
    issue: String,
}

/// Post a sign-off as a comment in Jira (e.g. on the release's test plan).
async fn post_signoff(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, i64)>,
    Json(b): Json<SignoffComment>,
) -> ApiResult<Json<Value>> {
    let issue = exec_key(&key, &b.issue)?;
    let a = app.get();
    if a.store.signoff(&key, id)?.is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such sign-off".into()));
    }
    Ok(Json(a.post_signoff(&key, id, &issue).await?))
}

/// The burndown of one test execution: tests not run yet per day, and the plan.
async fn execution_burndown(
    State(app): State<AppState>,
    Path((key, exec)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let exec = exec_key(&key, &exec)?;
    let today = crate::dates::today();
    match app.get().execution_burndown(&key, &exec, today).await {
        Ok(v) => Ok(Json(v)),
        Err(e) if format!("{e:#}").ends_with("was not found in Jira") => {
            Err(ApiError(StatusCode::NOT_FOUND, format!("{e:#}")))
        }
        Err(e) => Err(e.into()),
    }
}

/// A text download.
fn markdown_file(name: &str, body: String) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "text/markdown; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response()
}

/// The one-page status as a file.
fn one_page_file(
    name: &str,
    page: &crate::one_page::Page,
    f: crate::one_page::Format,
) -> anyhow::Result<Response> {
    let name = format!("attachment; filename=\"{name}.{}\"", f.ending());
    let head = [
        (header::CONTENT_TYPE, f.mime().to_string()),
        (header::CONTENT_DISPOSITION, name),
    ];
    Ok((head, crate::one_page::file(page, f)?).into_response())
}

/// What a project is called in Jira; its key when that cannot be read.
async fn project_name(a: &Analyzer, key: &str) -> String {
    let all = a.jira.list_projects().await.unwrap_or_default();
    let name = all.into_iter().find(|p| p.key == key).map(|p| p.name);
    name.unwrap_or_else(|| key.to_string())
}

/// A version name as part of a file name.
fn file_part(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The test suite's health checks and the tests worth automating first.
async fn test_suite(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    if !crate::settings::jira_configured(&a.s) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira first".into(),
        ));
    }
    Ok(Json(a.test_suite(&key).await?))
}

#[derive(Deserialize)]
struct AutomationRequest {
    framework: String,
}

/// A first draft of an automated test for one test case.
async fn automation_script(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
    Json(b): Json<AutomationRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    if !(crate::settings::jira_configured(&a.s) && crate::settings::ai_configured(&a.s)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira and the AI first".into(),
        ));
    }
    let test = exec_key(&key, &test)?;
    if !crate::hygiene::FRAMEWORKS
        .iter()
        .any(|(id, _, _)| *id == b.framework)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("unknown framework {}", b.framework),
        ));
    }
    Ok(Json(a.automation_script(&key, &test, &b.framework).await?))
}

/// The sprints of the project (Jira Software boards).
async fn sprint_list(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(app.get().sprint_list(&key).await?))
}

/// A sprint's stories from the tester's side ("open": the stories not done yet).
/// From a story to its release: its tests with their last result, NCRs, bugs and versions.
async fn story_chain(
    State(app): State<AppState>,
    Path((key, story)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let story = issue_key(&story)?;
    let today = crate::dates::today();
    Ok(Json(app.get().chain(&key, &story, today).await?))
}

async fn sprint_view(
    State(app): State<AppState>,
    Path((key, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    if id != "open" && id.parse::<u64>().is_err() && !id.starts_with(crate::sprints::RELEASE) {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such sprint".into()));
    }
    let today = crate::dates::today();
    Ok(Json(app.get().sprint_view(&key, &id, today).await?))
}

#[derive(Deserialize)]
struct ForceQuery {
    #[serde(default)]
    force: bool,
}

/// The AI's readiness check of a story (saved; an unchanged story is not sent again).
async fn check_readiness(
    State(app): State<AppState>,
    Path((key, story)): Path<(String, String)>,
    Query(q): Query<ForceQuery>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    if !(crate::settings::jira_configured(&a.s) && crate::settings::ai_configured(&a.s)) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira and the AI first".into(),
        ));
    }
    let story = issue_key(&story)?;
    Ok(Json(a.check_readiness(&key, &story, q.force).await?))
}

/// Post the tester's questions about a story as a comment in Jira.
async fn readiness_comment(
    State(app): State<AppState>,
    Path((key, story)): Path<(String, String)>,
    Json(b): Json<CommentBody>,
) -> ApiResult<Json<Value>> {
    let story = issue_key(&story)?;
    let text = b.text.trim();
    if text.is_empty() || text.chars().count() > 10_000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "enter a comment (at most 10 000 characters)".into(),
        ));
    }
    Ok(Json(
        app.get()
            .post_readiness_questions(&key, &story, text)
            .await?,
    ))
}

/// An issue key of any project ("" stays "").
fn any_key(k: &str) -> Result<String, ApiError> {
    let k = k.trim().to_uppercase();
    let ok = k.is_empty()
        || k.split_once('-').is_some_and(|(p, n)| {
            p.starts_with(|c: char| c.is_ascii_alphabetic())
                && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !n.is_empty()
                && n.chars().all(|c| c.is_ascii_digit())
        });
    if !ok || k.len() > 40 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("{k} is not an issue key"),
        ));
    }
    Ok(k)
}

#[derive(Deserialize)]
struct StepsQuery {
    test: String,
}

/// The steps of a test, to say which one failed.
async fn bug_steps(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<StepsQuery>,
) -> ApiResult<Json<Value>> {
    let test = issue_key(&q.test)?;
    let a = app.get();
    // the draft needs these: read them while the tester writes
    let warm = a.clone();
    tokio::spawn(async move { warm.warm_bug_dialog(&key).await });
    let (found, limit) = tokio::join!(a.steps_of(&test), a.file_limit());
    let (t, steps) = found?;
    Ok(Json(
        json!({"test": t.key, "summary": t.summary, "steps": steps, "file_limit": limit}),
    ))
}

/// Draft a bug report for a failed test (AI); nothing is written to Jira.
async fn draft_bug(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut b): Json<crate::bugs::BugRequest>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let ai = b.manual || crate::settings::ai_configured(&a.s);
    if !(crate::settings::jira_configured(&a.s) && ai) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "connect Jira and the AI first".into(),
        ));
    }
    if b.test.trim().is_empty() || b.actual.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "enter the failed test and what happened".into(),
        ));
    }
    if b.actual.chars().count() > 4000 || b.environment.chars().count() > 500 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the text is too long".into(),
        ));
    }
    b.test = issue_key(&b.test)?;
    b.execution = any_key(&b.execution)?;
    Ok(Json(a.draft_bug(&key, &b).await?))
}

/// 404 for a draft that is not there, 409 when it cannot be changed (any more), 400 for the message.
fn feedback_error(e: anyhow::Error) -> ApiError {
    let m = format!("{e:#}");
    let of = |list: &[&str]| list.iter().any(|x| m.contains(x));
    let status = if of(&["no draft ", "no gap ", "no item ", "no document "]) {
        StatusCode::NOT_FOUND
    } else if of(&["already in Jira", "in the meantime", "edited after this"]) {
        StatusCode::CONFLICT
    } else if of(&[
        "write what to change",
        "is too long",
        "create a draft of the story first",
        "nothing to undo",
        "an entry has",
        "unknown knowledge list",
        "at most 300 entries",
    ]) {
        StatusCode::BAD_REQUEST
    } else {
        tracing::warn!("feedback on a draft: {m}");
        return ApiError(StatusCode::BAD_GATEWAY, jira_error_text(&e));
    };
    ApiError(status, m)
}

#[derive(Deserialize)]
struct FeedbackOn {
    on: String,
}

/// What was said about a draft: `on` is test:12, story:<gap> or plan:<document>:<item>.
async fn feedback_on(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<FeedbackOn>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let v = a.feedback_on(&key, &q.on).await.map_err(feedback_error)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct FeedbackText {
    on: String,
    text: String,
}

/// The reviewer says what to change; the AI changes the draft (never anything in Jira).
async fn give_feedback(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<FeedbackText>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    need_ai(&a)?;
    let v = a.feedback(&key, &b.on, &b.text).await;
    Ok(Json(v.map_err(feedback_error)?))
}

#[derive(Deserialize)]
struct UndoFeedback {
    on: String,
    /// Also when the draft was edited by hand after the change
    #[serde(default)]
    edited: bool,
}

async fn undo_feedback(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<UndoFeedback>,
) -> ApiResult<Json<Value>> {
    let v = app.get().undo_feedback(&key, &b.on, b.edited).await;
    Ok(Json(v.map_err(feedback_error)?))
}

#[derive(Deserialize)]
struct RememberFeedback {
    kind: String,
    text: String,
}

/// Keep something the reviewer said in the project knowledge.
async fn remember_feedback(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<RememberFeedback>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    a.remember(&key, &b.kind, &b.text).map_err(feedback_error)?;
    Ok(Json(json!({"saved": true})))
}

/// Feedback on a bug or NCR in the dialog: nothing is stored.
async fn report_feedback(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut b): Json<crate::feedback::ReportFeedback>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    need_ai(&a)?;
    b.test = issue_key(&b.test)?;
    b.story = any_key(&b.story)?;
    let v = a.revise_report(&key, &b).await;
    Ok(Json(v.map_err(feedback_error)?))
}

fn need_ai(a: &Analyzer) -> ApiResult<()> {
    if crate::settings::ai_configured(&a.s) {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::BAD_REQUEST,
        "connect the AI first".into(),
    ))
}

/// Create the reviewed bug in Jira.
async fn create_bug(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(mut b): Json<crate::bugs::NewBug>,
) -> ApiResult<Json<Value>> {
    if b.test.trim().is_empty() || b.draft.summary.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the bug needs a summary and the test it was found by".into(),
        ));
    }
    if b.draft.summary.chars().count() > 250 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "the summary is too long (250 characters at most)".into(),
        ));
    }
    b.test = issue_key(&b.test)?;
    b.execution = any_key(&b.execution)?;
    b.story = any_key(&b.story)?;
    if b.draft.steps.len() > 50 || b.draft.components.len() > 20 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "too many steps or components".into(),
        ));
    }
    let made = app.get().create_bug(&key, &b).await?;
    if made["key"].is_string() {
        // it is in Jira now: the draft left for later is done
        app.store.drop_run_report(&key, &b.execution, &b.test)?;
    }
    Ok(Json(made))
}

#[derive(Deserialize)]
struct RegressionQuery {
    #[serde(default)]
    version: String,
    /// The number of a sprint, in place of a version
    sprint: Option<u64>,
    format: Option<String>,
}

async fn regression(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<RegressionQuery>,
) -> ApiResult<Response> {
    use crate::release::Scope;
    let a = app.get();
    let scope = match (q.sprint, q.version.trim()) {
        (Some(id), _) => {
            let all = a.jira.sprints(&key).await.unwrap_or_default();
            let name = all.into_iter().find(|s| s.id == id).map(|s| s.name);
            Scope::Sprint(id, name.unwrap_or_else(|| format!("sprint {id}")))
        }
        (None, "") => return Err(ApiError(StatusCode::BAD_REQUEST, "choose a version".into())),
        (None, version) => Scope::Release(version.into()),
    };
    let set = a.regression_for(&key, &scope).await?;
    Ok(if q.format.as_deref() == Some("csv") {
        let of = set["version"].as_str().unwrap_or_default();
        let name = format!(
            "regression-{key}-{}.csv",
            of.replace(['"', '/', '\\', ' '], "_")
        );
        (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
            ],
            // a BOM so Excel reads UTF-8
            format!("\u{feff}{}", crate::release::to_csv(&set)),
        )
            .into_response()
    } else {
        Json(set).into_response()
    })
}

async fn traceability(State(app): State<AppState>, Path(key): Path<String>) -> ApiResult<Response> {
    let bytes = app.get().traceability_xlsx(&key).await?;
    let name = format!("traceability-{key}-{}.xlsx", crate::dates::today());
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct ExportQuery {
    /// csv | xlsx
    format: Option<String>,
    /// all | open | draft | approved | rejected | published
    status: Option<String>,
}

/// Drafts as CSV (one row per step, for the Xray / Zephyr importers) or Excel.
async fn export_drafts(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Response> {
    let a = app.get();
    let all = a.store.list_drafts(&key, None)?;
    let drafts = crate::export::select(&all, q.status.as_deref().unwrap_or("all"));
    let date = crate::dates::today();
    let (ctype, name, body): (&str, String, Vec<u8>) = match q.format.as_deref() {
        Some("csv") => (
            "text/csv; charset=utf-8",
            format!("test-cases-{key}-{date}.csv"),
            // a BOM so Excel reads UTF-8
            format!("\u{feff}{}", crate::export::to_csv(&drafts)).into_bytes(),
        ),
        Some("xlsx") | None => {
            let browse = (!a.s.demo_mode && !a.s.jira_base_url.is_empty())
                .then_some(a.s.jira_base_url.trim_end_matches('/'));
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                format!("test-cases-{key}-{date}.xlsx"),
                crate::export::to_xlsx(&drafts, browse)?,
            )
        }
        Some("feature") => {
            let tests: Vec<&crate::models::SuggestedTest> =
                drafts.iter().map(|d| &d.test).collect();
            let stories: std::collections::BTreeSet<String> =
                tests.iter().map(|t| crate::gherkin::about(t)).collect();
            let name = match (stories.len(), stories.first()) {
                (1, Some(s)) => format!("Test cases for {s}"),
                _ => format!("{key} test cases"),
            };
            (
                "text/plain; charset=utf-8",
                format!("test-cases-{key}-{date}.feature"),
                crate::gherkin::feature(&name, &tests).into_bytes(),
            )
        }
        Some(f) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("format must be csv, xlsx or feature, not {f}"),
            ))
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, ctype.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
struct StaleReviewed {
    test: String,
    story: String,
    hash: String,
}

/// The user checked a test against its changed story: do not flag it again for this change.
async fn stale_reviewed(
    State(app): State<AppState>,
    Path(key): Path<String>,
    Json(b): Json<StaleReviewed>,
) -> ApiResult<Json<Value>> {
    not_stale(&app, &key, &b)?;
    Ok(Json(json!({"ok": true})))
}

/// The test fits its story again.
fn not_stale(app: &AppState, key: &str, b: &StaleReviewed) -> anyhow::Result<()> {
    app.store
        .mark_test_reviewed(key, &b.test, &b.story, &b.hash)?;
    // drop it from the latest report too, so the page stays in step
    if let Some(mut rep) = app.store.latest_report(key)? {
        if let Some(list) = rep["stale_tests"].as_array_mut() {
            list.retain(|s| !(s["test"] == b.test.as_str() && s["story"] == b.story.as_str()));
            let n = list.len();
            rep["totals"]["tests_to_review"] = json!(n);
            for r in rep["requirements"].as_array_mut().into_iter().flatten() {
                if r["key"] == b.story.as_str() {
                    if let Some(t) = r["tests_to_review"].as_array_mut() {
                        t.retain(|x| x != b.test.as_str());
                    }
                }
            }
            app.store.replace_latest_report(key, &rep)?;
        }
    }
    Ok(())
}

/// What the user can put right comes as 400, with the reason.
fn told(e: anyhow::Error) -> ApiError {
    if let Some(b) = busy(&e) {
        return b;
    }
    match crate::trouble::of(&e) {
        // trouble with Jira or the AI keeps its own explanation
        Some(_) => e.into(),
        None => ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct ProposeBody {
    story: String,
    /// false: the steps as they are, to change them by hand
    #[serde(default = "yes")]
    ai: bool,
}
fn yes() -> bool {
    true
}

/// The steps of a test now, and how they could follow the change of its story.
async fn propose_update(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
    Json(b): Json<ProposeBody>,
) -> ApiResult<Json<Value>> {
    let (test, story) = (issue_key(&test)?, issue_key(&b.story)?);
    let a = app.get();
    let p = a.propose_test_update(&key, &test, &story, b.ai).await;
    Ok(Json(p.map_err(told)?))
}

#[derive(Deserialize)]
struct UpdateBody {
    was: Vec<crate::models::TestStep>,
    steps: Vec<crate::models::TestStep>,
    #[serde(flatten)]
    stale: StaleReviewed,
}

/// Write the approved steps of a test to Jira; it is no longer listed as outdated then.
async fn write_update(
    State(app): State<AppState>,
    Path((key, test)): Path<(String, String)>,
    Json(b): Json<UpdateBody>,
) -> ApiResult<Json<Value>> {
    let test = project_keys(&key, &[test])?.remove(0);
    let a = app.get();
    let r = a.update_test(&key, &test, &b.was, b.steps).await;
    let r = r.map_err(told)?;
    if r["dry_run"] == false {
        not_stale(&app, &key, &b.stale)?;
    }
    Ok(Json(r))
}

/// The status of an issue and the changes Jira offers for it.
async fn status_changes(
    State(app): State<AppState>,
    Path((key, issue)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let issue = project_keys(&key, &[issue])?.remove(0);
    Ok(Json(app.get().status_changes(&issue).await?))
}

#[derive(Deserialize)]
struct StatusBody {
    id: String,
    #[serde(default)]
    fields: serde_json::Map<String, Value>,
}

/// Change the status of an issue in Jira.
async fn change_status(
    State(app): State<AppState>,
    Path((key, issue)): Path<(String, String)>,
    Json(b): Json<StatusBody>,
) -> ApiResult<Json<Value>> {
    let issue = project_keys(&key, &[issue])?.remove(0);
    let a = app.get();
    let _writing = a.store.begin_write(&key, "changing a status")?;
    let r = a.change_status_of(&issue, &b.id, &b.fields).await;
    Ok(Json(r.map_err(told)?))
}

/// The open test plans of a project.
async fn open_plans(
    State(app): State<AppState>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!(app.get().open_plans(&key).await?)))
}

/// Make the links of a created test that Jira refused before.
async fn link_draft_again(
    State(app): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let a = app.get();
    let Some(d) = a.store.get_draft(id)? else {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such draft".into()));
    };
    let r = crate::publisher::link_again(a.jira.as_ref(), &a.s, &a.store, &d).await;
    Ok(Json(r.map_err(told)?))
}

/// When the Jira access token ends, if that is known and soon.
async fn jira_token(State(app): State<AppState>) -> Json<Value> {
    let a = app.get();
    if a.s.demo_mode || !crate::settings::jira_configured(&a.s) {
        return Json(Value::Null);
    }
    let left = a.token_left().await;
    Json(left.map_or(Value::Null, |mut t| {
        t["soon"] = json!(t["days"].as_i64().unwrap_or(0) <= crate::jira_check::TOKEN_SOON);
        t
    }))
}
