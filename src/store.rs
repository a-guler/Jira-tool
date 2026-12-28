//! SQLite store for reports and test-case drafts.
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::{json, Value};

use crate::models::SuggestedTest;
use crate::sync::Locked;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    created_at TEXT NOT NULL,
    body TEXT NOT NULL
);
-- One small row per analysis, kept forever (full reports are trimmed to the latest few).
CREATE TABLE IF NOT EXISTS report_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    created_at TEXT NOT NULL,
    report_id INTEGER,
    summary TEXT NOT NULL        -- totals, counts per group, changes since the previous run
);
CREATE INDEX IF NOT EXISTS report_history_project ON report_history(project, id);
CREATE TABLE IF NOT EXISTS analysis_cache (
    project TEXT NOT NULL,
    item TEXT NOT NULL,          -- story key, or '__brief__'
    fingerprint TEXT NOT NULL,   -- hash of everything the AI was sent for it
    body TEXT NOT NULL,          -- the AI's result (JSON)
    created_at TEXT NOT NULL,
    PRIMARY KEY (project, item)
);
CREATE TABLE IF NOT EXISTS embeddings (
    model TEXT NOT NULL,
    text_key TEXT NOT NULL,
    vector BLOB NOT NULL,       -- little-endian f32, normalised
    PRIMARY KEY (model, text_key)
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS drafts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    covers TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,                      -- SuggestedTest JSON
    status TEXT NOT NULL DEFAULT 'draft',    -- draft | approved | rejected | published | failed
    jira_key TEXT,
    reviewer TEXT,
    note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(project, covers, title)
);
-- Field review: suggested corrections of component, priority, severity, labels or test links.
CREATE TABLE IF NOT EXISTS field_suggestions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    issue_key TEXT NOT NULL,
    issue_type TEXT NOT NULL,
    summary TEXT NOT NULL,
    field TEXT NOT NULL,                   -- component | priority | severity | labels | link
    current TEXT NOT NULL,
    suggested TEXT NOT NULL,
    reason TEXT NOT NULL,
    confidence INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',   -- open | applied | dismissed | failed
    note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS field_suggestions_project ON field_suggestions(project, status);
-- The text of each story as last analysed, to notice when it changes (tests may need updating).
CREATE TABLE IF NOT EXISTS story_text (
    project TEXT NOT NULL,
    key TEXT NOT NULL,
    hash TEXT NOT NULL,
    body TEXT NOT NULL,
    prev_body TEXT,              -- the text before the last change
    changed_at TEXT,             -- when it changed (NULL: unchanged since first seen)
    PRIMARY KEY (project, key)
);
-- Tests the user checked against a changed story (story text hash), so they are not flagged again.
CREATE TABLE IF NOT EXISTS test_reviews (
    project TEXT NOT NULL,
    test TEXT NOT NULL,
    story TEXT NOT NULL,
    hash TEXT NOT NULL,
    reviewed_at TEXT NOT NULL,
    PRIMARY KEY (project, test, story, hash)
);
-- NCR verification: manual marks (verified after a test passed) and the last check results.
CREATE TABLE IF NOT EXISTS ncr_marks (
    project TEXT NOT NULL,
    key TEXT NOT NULL,
    note TEXT NOT NULL,
    marked_at TEXT NOT NULL,
    PRIMARY KEY (project, key)
);
-- Everything the app wrote to Jira (kept when a project is reset: it is the audit trail).
CREATE TABLE IF NOT EXISTS jira_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    project TEXT NOT NULL,
    action TEXT NOT NULL,
    issue TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS jira_log_project ON jira_log(project, id);
-- The AI's readiness check of a story (`fp`: its text when checked).
CREATE TABLE IF NOT EXISTS readiness (
    project TEXT NOT NULL,
    key TEXT NOT NULL,
    fp TEXT NOT NULL,
    result TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (project, key)
);
-- Results recorded in the app while running an execution's tests (`data`: runs::Recorded), sent to
-- the test tool on request (`sent_at`: when).
CREATE TABLE IF NOT EXISTS run_results (
    project TEXT NOT NULL,
    execution TEXT NOT NULL,
    test TEXT NOT NULL,
    data TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    sent_at TEXT,
    PRIMARY KEY (project, execution, test)
);
-- Screenshots and logs taken while running a test (`step`: 0 = the whole test).
CREATE TABLE IF NOT EXISTS run_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    execution TEXT NOT NULL,
    test TEXT NOT NULL,
    step INTEGER NOT NULL,
    name TEXT NOT NULL,
    mime TEXT NOT NULL,
    data BLOB NOT NULL,
    added_at TEXT NOT NULL,
    sent_at TEXT
);
-- Drafts of bug and NCR reports left for later while running a test (`data`: as the page has them).
CREATE TABLE IF NOT EXISTS run_reports (
    project TEXT NOT NULL,
    execution TEXT NOT NULL,
    test TEXT NOT NULL,
    data TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project, execution, test)
);
CREATE INDEX IF NOT EXISTS run_files_test ON run_files(project, execution, test);
-- What reviewers told the AI about a draft and what it changed. `draft` names the draft:
-- test:12, story:<gap>, plan:<document>:<item>.
CREATE TABLE IF NOT EXISTS draft_feedback (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    draft TEXT NOT NULL,
    body TEXT NOT NULL,                      -- JSON, see feedback.rs
    at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS draft_feedback_draft ON draft_feedback(project, draft);
-- A test execution's results as read on a day: the burndown when runs carry no dates.
CREATE TABLE IF NOT EXISTS run_days (
    project TEXT NOT NULL,
    execution TEXT NOT NULL,
    day TEXT NOT NULL,
    total INTEGER NOT NULL,
    todo INTEGER NOT NULL,
    pass INTEGER NOT NULL,
    fail INTEGER NOT NULL,
    PRIMARY KEY (project, execution, day)
);
-- Every request to the AI: what for, to which server and model, how long, what was masked. Its text
-- is not kept.
CREATE TABLE IF NOT EXISTS ai_sent (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    project TEXT NOT NULL,
    source TEXT NOT NULL,
    body TEXT NOT NULL                       -- JSON, see privacy.rs
);
CREATE INDEX IF NOT EXISTS ai_sent_source ON ai_sent(source, id);
-- How much the AI is used: numbers only, see usage.rs.
CREATE TABLE IF NOT EXISTS ai_usage (
  day       TEXT NOT NULL,
  project   TEXT NOT NULL,
  feature   TEXT NOT NULL,
  model     TEXT NOT NULL,
  requests  INTEGER NOT NULL DEFAULT 0,
  failed    INTEGER NOT NULL DEFAULT 0,
  busy      INTEGER NOT NULL DEFAULT 0,
  unread    INTEGER NOT NULL DEFAULT 0,
  backup    INTEGER NOT NULL DEFAULT 0,
  input     INTEGER NOT NULL DEFAULT 0,
  output    INTEGER NOT NULL DEFAULT 0,
  cached    INTEGER NOT NULL DEFAULT 0,
  estimated INTEGER NOT NULL DEFAULT 0,
  ms        INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (day, project, feature, model)
);
-- Release sign-offs: the decision, who signed, and the report as it was then.
CREATE TABLE IF NOT EXISTS signoffs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    version TEXT NOT NULL,
    decision TEXT NOT NULL,
    notes TEXT NOT NULL,
    signed_by TEXT NOT NULL,
    signed_at TEXT NOT NULL,
    report TEXT NOT NULL
);
-- Standards: what was read from each document (standards/mod.rs), for all projects.
CREATE TABLE IF NOT EXISTS standards (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL                       -- JSON: name, chapters, what may be sent
);
-- The clauses, tables, figures and definitions of a standard.
CREATE TABLE IF NOT EXISTS standard_items (
    standard TEXT NOT NULL,
    id INTEGER NOT NULL,
    chapter TEXT NOT NULL,
    words TEXT NOT NULL,                     -- lower case, to search in
    body TEXT NOT NULL,                      -- JSON
    PRIMARY KEY (standard, id)
);
-- How a project uses a standard: what applies, and the tests designed from it.
CREATE TABLE IF NOT EXISTS standard_use (
    project TEXT NOT NULL,
    standard TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY (project, standard)
);
"#;

/// A change in the Jira history: (project, how to undo it, when it was undone).
pub type JiraChange = (String, Option<serde_json::Value>, Option<String>);

/// A project's data in the store, by kind: `FROM …` clauses that take the project as `?1`.
/// Drafts already added to Jira are kept (they remember which Jira test each became).
const PROJECT_DATA: &[(&str, &str)] = &[
    ("reports", "reports WHERE project = ?1"),
    ("history", "report_history WHERE project = ?1"),
    ("ai_results", "analysis_cache WHERE project = ?1"),
    (
        "drafts",
        "drafts WHERE project = ?1 AND status != 'published'",
    ),
    ("field_suggestions", "field_suggestions WHERE project = ?1"),
    ("story_texts", "story_text WHERE project = ?1"),
    ("test_reviews", "test_reviews WHERE project = ?1"),
    ("ncr_marks", "ncr_marks WHERE project = ?1"),
    ("readiness", "readiness WHERE project = ?1"),
    ("run_days", "run_days WHERE project = ?1"),
    ("signoffs", "signoffs WHERE project = ?1"),
    ("run_results", "run_results WHERE project = ?1"),
    ("run_files", "run_files WHERE project = ?1"),
    ("run_reports", "run_reports WHERE project = ?1"),
    ("draft_feedback", "draft_feedback WHERE project = ?1"),
    ("standard_use", "standard_use WHERE project = ?1"),
];

/// A result recorded in the app: what was recorded, when, and when it was sent.
pub type RecordedRow = (Value, String, Option<String>);

/// A file taken while running a test, without its content.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RunFile {
    pub id: i64,
    pub test: String,
    pub step: i64,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub added_at: String,
    pub sent_at: Option<String>,
}

/// Requests to the AI that are listed.
const KEEP_SENT: i64 = 20_000;

/// Days a file is kept after it was sent.
const KEEP_SENT_FILES: i64 = 30;

/// One day of an execution's results: (day, total, to do, passed, failed).
pub type RunDay = (String, usize, usize, usize, usize);

/// A story whose text changed after it was first analysed.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct StoryChange {
    pub hash: String,
    pub changed_at: String,
    pub before: String,
    pub after: String,
}

/// A suggested correction of an issue field.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq)]
pub struct FieldSuggestion {
    #[serde(default)]
    pub id: i64,
    pub issue_key: String,
    pub issue_type: String,
    pub summary: String,
    pub field: String,
    pub current: String,
    pub suggested: String,
    pub reason: String,
    pub confidence: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// A test draft that is not in Jira yet.
pub struct WaitingDraft {
    pub id: i64,
    pub project: String,
    /// The key of the story
    pub covers: String,
    pub title: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Draft {
    pub id: i64,
    pub project: String,
    pub covers: String,
    pub status: String,
    pub jira_key: Option<String>,
    pub reviewer: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub test: SuggestedTest,
}

/// Full reports kept per project; older runs live on in `report_history`.
const KEEP_FULL_REPORTS: i64 = 20;

/// The history summary of a report row (`body`), built in SQL.
const SUMMARY_SQL: &str = "json_object(\
    'totals', json_extract(body, '$.totals'), \
    'categories', json_extract(body, '$.categories'), \
    'changes', json_object(\
        'new', json_array_length(json_extract(body, '$.changes.new')), \
        'removed', json_array_length(json_extract(body, '$.changes.removed')), \
        'worse', json_array_length(json_extract(body, '$.changes.worse')), \
        'better', json_array_length(json_extract(body, '$.changes.better'))))";

pub fn now() -> String {
    crate::dates::stamp()
}

pub struct Store {
    db: Mutex<Connection>,
    /// The database file (None: in memory).
    path: Option<std::path::PathBuf>,
    /// Projects with a Jira write running (what it is), so a double click or a second window
    /// cannot create the same issues twice.
    writing: Mutex<std::collections::HashMap<String, String>>,
    /// What was created in Jira a moment ago: the request -> (when, the new issue).
    made: Mutex<std::collections::HashMap<String, (std::time::Instant, String)>>,
}

/// The same request within this time is a repeated click, not a second wish.
const REPEAT: std::time::Duration = std::time::Duration::from_secs(60);

/// Another Jira write of the project is running (the API answers 409).
#[derive(Debug)]
pub struct Busy(pub String);
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Busy {}

/// Held while a Jira write of a project runs; dropping it lets the next one start.
pub struct WriteGuard<'a> {
    store: &'a Store,
    project: String,
}
impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.store.writing.locked().remove(&self.project);
    }
}

impl Store {
    pub fn open(path: &str) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            if let Some(dir) = std::path::Path::new(path).parent() {
                std::fs::create_dir_all(dir)?;
            }
            let conn = Connection::open(path)?;
            // The database holds saved tokens: keep it readable by the owner only.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
            conn
        };
        conn.execute_batch(SCHEMA)?;
        // 0.39: how to undo a Jira change, and when it was undone
        for col in ["undo", "undone_at"] {
            let has: bool = conn.query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('jira_log') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute(&format!("ALTER TABLE jira_log ADD COLUMN {col} TEXT"), [])?;
            }
        }
        // Reports saved before the history table existed get their history row.
        conn.execute(
            &format!(
                "INSERT INTO report_history(project, created_at, report_id, summary) \
                 SELECT project, created_at, id, {SUMMARY_SQL} FROM reports \
                 WHERE id NOT IN (SELECT report_id FROM report_history WHERE report_id IS NOT NULL) ORDER BY id"
            ),
            [],
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            path: (path != ":memory:").then(|| path.into()),
            writing: Mutex::new(Default::default()),
            made: Mutex::new(Default::default()),
        })
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// The Jira writes that run now.
    pub fn writes(&self) -> Vec<String> {
        self.writing.locked().keys().cloned().collect()
    }

    /// Copy everything except the search vectors to (`out`) or from another database file with
    /// this app's tables, in one step. What was there is replaced. Settings go through
    /// `setting`; on the way in, those of [`crate::backup::OWN_KEYS`] stay as they are here.
    pub fn copy_all(
        &self,
        file: &str,
        out: bool,
        setting: impl Fn(&str, Value) -> Option<Value>,
    ) -> Result<()> {
        let mut db = self.db.locked();
        // the other file may come from anywhere: nothing in it is run
        db.pragma_update(None, "trusted_schema", false)?;
        db.execute("ATTACH DATABASE ?1 AS other", [file])?;
        let copied = (|| {
            let (from, to) = if out {
                ("main", "other")
            } else {
                ("other", "main")
            };
            let tx = db.transaction()?;
            let names = |sql: &str| -> Result<Vec<String>> {
                let mut st = tx.prepare(sql)?;
                let rows = st.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            };
            for t in names(&format!(
                "SELECT name FROM {to}.sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' AND name NOT IN ('embeddings', 'settings')"
            ))? {
                tx.execute(&format!("DELETE FROM {to}.{t}"), [])?;
                // columns both have: the other file may be of an earlier version
                let cols = names(&format!(
                    "SELECT a.name FROM pragma_table_info('{t}', '{to}') a \
                     JOIN pragma_table_info('{t}', '{from}') b ON a.name = b.name"
                ))?
                .join(", ");
                if !cols.is_empty() {
                    tx.execute(
                        &format!("INSERT INTO {to}.{t}({cols}) SELECT {cols} FROM {from}.{t}"),
                        [],
                    )?;
                }
            }
            let settings: Vec<(String, String, String)> = {
                let mut st = tx.prepare(&format!(
                    "SELECT key, value, updated_at FROM {from}.settings"
                ))?;
                let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let own = crate::backup::OWN_KEYS;
            tx.execute(
                &format!("DELETE FROM {to}.settings WHERE key NOT IN (?1, ?2)"),
                own,
            )?;
            for (k, v, at) in settings {
                let Some(v) = setting(&k, serde_json::from_str(&v)?) else {
                    continue;
                };
                if own.contains(&k.as_str()) {
                    continue;
                }
                tx.execute(
                    &format!(
                        "INSERT INTO {to}.settings(key, value, updated_at) VALUES (?1, ?2, ?3)"
                    ),
                    params![k, v.to_string(), at],
                )?;
            }
            tx.commit()?;
            anyhow::Ok(())
        })();
        db.execute("DETACH DATABASE other", [])?;
        copied
    }

    /// Check a database file from elsewhere and tell what is in it (see [`crate::backup`]).
    pub fn look_at(file: &std::path::Path) -> Result<Value> {
        let db = Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "cell_size_check", true)?;
        let sound: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if sound != "ok" {
            anyhow::bail!("{sound}");
        }
        let strange: i64 = db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('view', 'trigger') \
             OR sql LIKE 'CREATE VIRTUAL%'",
            [],
            |r| r.get(0),
        )?;
        if strange > 0 {
            anyhow::bail!("it holds something this app does not make");
        }
        Self::content(&db)
    }

    /// What is kept here, as [`Self::look_at`] tells it of a file.
    pub fn look_here(&self) -> Result<Value> {
        Self::content(&self.db.locked())
    }

    fn content(db: &Connection) -> Result<Value> {
        let text = |sql: &str| -> Result<Vec<String>> {
            let mut st = db.prepare(sql)?;
            let rows = st.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let count = |sql: &str| -> Result<i64> {
            Ok(db.query_row(&format!("SELECT COUNT(*) FROM {sql}"), [], |r| r.get(0))?)
        };
        let setting = |k: &str| -> Result<Value> {
            let v: Option<String> = db
                .query_row("SELECT value FROM settings WHERE key = ?1", [k], |r| {
                    r.get(0)
                })
                .optional()?;
            Ok(v.map(|v| serde_json::from_str(&v))
                .transpose()?
                .unwrap_or_default())
        };
        let ui = setting("ui_settings")?;
        Ok(json!({
            "info": setting(crate::backup::INFO_KEY)?,
            "projects": text(
                "SELECT project FROM report_history UNION SELECT project FROM drafts ORDER BY 1",
            )?,
            "analyses": count("report_history")?,
            "drafts": count("drafts")?,
            "changes": count("jira_log")?,
            "signoffs": count("signoffs")?,
            // files of an earlier version do not have them
            "not_sent": count("run_results WHERE sent_at IS NULL").unwrap_or(0),
            "jira": ui["jira_base_url"],
            "ai": ui["ai_base_url"],
            "emb": ui["emb_base_url"],
            "xray": ui["xray_cloud_url"],
            "confluence": ui["confluence_base_url"],
        }))
    }

    /// Fail with [`Busy`] when the same request (`what`: everything the user chose) created an
    /// issue less than a minute ago: a double click must not create it twice. Call it after
    /// [`Self::begin_write`].
    pub fn not_just_made(&self, what: &str) -> Result<()> {
        let mut m = self.made.locked();
        m.retain(|_, (at, _)| at.elapsed() < REPEAT);
        match m.get(what) {
            Some((_, key)) => Err(Busy(format!(
                "{key} was created from the same choice a moment ago, so nothing was created now. \
                 To create another one, wait a minute and try again."
            ))
            .into()),
            None => Ok(()),
        }
    }

    /// Remember that the request `what` created `key` (see [`Self::not_just_made`]).
    pub fn just_made(&self, what: &str, key: &str) {
        self.made.locked().insert(
            what.to_string(),
            (std::time::Instant::now(), key.to_string()),
        );
    }

    /// Start a Jira write of `project` (`what`: shown to whoever has to wait), or fail with
    /// [`Busy`] while another one runs. Check what was already done after this, not before.
    pub fn begin_write(&self, project: &str, what: &str) -> Result<WriteGuard<'_>> {
        let mut w = self.writing.locked();
        if let Some(running) = w.get(project) {
            return Err(Busy(format!(
                "Still busy in Jira for {project} ({running}). Try again when it has finished."
            ))
            .into());
        }
        w.insert(project.to_string(), what.to_string());
        Ok(WriteGuard {
            store: self,
            project: project.to_string(),
        })
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<Value>> {
        let v: Option<String> = self
            .db
            .locked()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(v.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    pub fn put_setting(&self, key: &str, value: &Value) -> Result<()> {
        self.db.locked().execute(
            "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value.to_string(), now()],
        )?;
        Ok(())
    }

    /// Whether anything was ever saved in Settings: the app was used before.
    pub fn is_used(&self) -> Result<bool> {
        let db = self.db.locked();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0))?;
        Ok(n > 0)
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        let db = self.db.locked();
        db.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Change a setting from the value it has now, in one step: two changes at the same time are
    /// both kept. `change` must not use the store. Returns the new value.
    pub fn change_setting(
        &self,
        key: &str,
        change: impl FnOnce(Option<Value>) -> Result<Value>,
    ) -> Result<Value> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let old: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        let new = change(old.map(|v| serde_json::from_str(&v)).transpose()?)?;
        tx.execute(
            "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, new.to_string(), now()],
        )?;
        tx.commit()?;
        Ok(new)
    }

    pub fn get_embeddings(
        &self,
        model: &str,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<f32>>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT vector FROM embeddings WHERE model = ?1 AND text_key = ?2")?;
        let mut out = std::collections::HashMap::new();
        for k in keys {
            let blob: Option<Vec<u8>> = st.query_row(params![model, k], |r| r.get(0)).optional()?;
            if let Some(b) = blob {
                out.insert(
                    k.clone(),
                    b.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect(),
                );
            }
        }
        Ok(out)
    }

    pub fn put_embeddings(&self, model: &str, rows: &[(String, Vec<f32>)]) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        for (k, v) in rows {
            let blob: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
            tx.execute(
                "INSERT OR REPLACE INTO embeddings(model, text_key, vector) VALUES (?1, ?2, ?3)",
                params![model, k, blob],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// An earlier AI result for `item`, if it was made from the same input (`fingerprint`).
    pub fn cached_result(
        &self,
        project: &str,
        item: &str,
        fingerprint: &str,
    ) -> Result<Option<Value>> {
        let body: Option<String> = self
            .db
            .locked()
            .query_row(
                "SELECT body FROM analysis_cache WHERE project = ?1 AND item = ?2 AND fingerprint = ?3",
                params![project, item, fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
    }

    pub fn put_cached_result(
        &self,
        project: &str,
        item: &str,
        fingerprint: &str,
        body: &Value,
    ) -> Result<()> {
        self.db.locked().execute(
            "INSERT OR REPLACE INTO analysis_cache(project, item, fingerprint, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, item, fingerprint, body.to_string(), now()],
        )?;
        Ok(())
    }

    /// The last AI result for `item`, whatever it was made from.
    pub fn last_result(&self, project: &str, item: &str) -> Result<Option<Value>> {
        let body: Option<String> = self
            .db
            .locked()
            .query_row(
                "SELECT body FROM analysis_cache WHERE project = ?1 AND item = ?2",
                params![project, item],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str(&b).ok()))
    }

    /// Record the story text seen now. Returns its last change, if it changed since it was first
    /// seen; `updated` (Jira's last update time) dates a change noticed now.
    pub fn story_seen(
        &self,
        project: &str,
        key: &str,
        body: &str,
        updated: &str,
    ) -> Result<Option<StoryChange>> {
        let hash = crate::analyzer::fingerprint(&[body]);
        let db = self.db.locked();
        let row: Option<(String, String, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT hash, body, prev_body, changed_at FROM story_text WHERE project = ?1 AND key = ?2",
                params![project, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        match row {
            None => {
                db.execute(
                    "INSERT INTO story_text(project, key, hash, body) VALUES (?1, ?2, ?3, ?4)",
                    params![project, key, hash, body],
                )?;
                Ok(None)
            }
            Some((h, _, prev, Some(at))) if h == hash => Ok(Some(StoryChange {
                hash,
                changed_at: at,
                before: prev.unwrap_or_default(),
                after: body.to_string(),
            })),
            Some((h, _, _, None)) if h == hash => Ok(None),
            Some((_, old, _, _)) => {
                let at = if updated.is_empty() {
                    now()
                } else {
                    updated.to_string()
                };
                db.execute(
                    "UPDATE story_text SET hash = ?3, body = ?4, prev_body = ?5, changed_at = ?6 \
                     WHERE project = ?1 AND key = ?2",
                    params![project, key, hash, body, old, at],
                )?;
                Ok(Some(StoryChange {
                    hash,
                    changed_at: at,
                    before: old,
                    after: body.to_string(),
                }))
            }
        }
    }

    /// The last change of a story's text (None: not changed since the app knows it).
    pub fn story_change(&self, project: &str, key: &str) -> Result<Option<StoryChange>> {
        let change = self.db.locked().query_row(
            "SELECT hash, changed_at, prev_body, body FROM story_text \
             WHERE project = ?1 AND key = ?2 AND changed_at IS NOT NULL",
            params![project, key],
            |r| {
                Ok(StoryChange {
                    hash: r.get(0)?,
                    changed_at: r.get(1)?,
                    before: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    after: r.get(3)?,
                })
            },
        );
        Ok(change.optional()?)
    }

    /// The tests already checked against a story version: (test, story, story hash).
    pub fn test_reviews(
        &self,
        project: &str,
    ) -> Result<std::collections::HashSet<(String, String, String)>> {
        let db = self.db.locked();
        let mut st = db.prepare("SELECT test, story, hash FROM test_reviews WHERE project = ?1")?;
        let rows = st.query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_test_reviewed(
        &self,
        project: &str,
        test: &str,
        story: &str,
        hash: &str,
    ) -> Result<()> {
        self.db.locked().execute(
            "INSERT OR REPLACE INTO test_reviews(project, test, story, hash, reviewed_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, test, story, hash, now()],
        )?;
        Ok(())
    }

    /// NCRs marked as verified by hand: key -> (note, marked at).
    pub fn ncr_marks(
        &self,
        project: &str,
    ) -> Result<std::collections::HashMap<String, (String, String)>> {
        let db = self.db.locked();
        let mut st = db.prepare("SELECT key, note, marked_at FROM ncr_marks WHERE project = ?1")?;
        let rows = st.query_map([project], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Record a change the app made in Jira.
    pub fn log_jira_write(
        &self,
        project: &str,
        action: &str,
        issue: &str,
        detail: &str,
    ) -> Result<()> {
        self.log_jira_change(project, action, issue, detail, None)
    }

    /// Record a change the app made in Jira, with how to undo it (see `audit::undo`).
    pub fn log_jira_change(
        &self,
        project: &str,
        action: &str,
        issue: &str,
        detail: &str,
        undo: Option<&serde_json::Value>,
    ) -> Result<()> {
        let db = self.db.locked();
        db.execute(
            "INSERT INTO jira_log(at, project, action, issue, detail, undo) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now(), project, action, issue, detail, undo.map(|u| u.to_string())],
        )?;
        Ok(())
    }

    /// The app itself created this issue.
    pub fn created_by_app(&self, issue: &str) -> Result<bool> {
        Ok(self.db.locked().query_row(
            "SELECT EXISTS(SELECT 1 FROM jira_log WHERE issue = ?1 AND action = 'created')",
            [issue],
            |r| r.get(0),
        )?)
    }

    /// One change in the Jira history with its undo data.
    pub fn jira_change(&self, id: i64) -> Result<Option<JiraChange>> {
        let db = self.db.locked();
        let row = db
            .query_row(
                "SELECT project, undo, undone_at FROM jira_log WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(p, u, at)| (p, u.and_then(|u| serde_json::from_str(&u).ok()), at)))
    }

    /// Save the readiness check of a story.
    pub fn put_readiness(&self, project: &str, key: &str, fp: &str, result: &Value) -> Result<()> {
        self.db.locked().execute(
            "INSERT OR REPLACE INTO readiness(project, key, fp, result, checked_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, key, fp, result.to_string(), now()],
        )?;
        Ok(())
    }

    /// The saved readiness checks of a project: key -> (fp, result with `checked_at`).
    pub fn readiness(&self, project: &str) -> Result<HashMap<String, (String, Value)>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT key, fp, result, checked_at FROM readiness WHERE project = ?1")?;
        let rows = st.query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = HashMap::new();
        for r in rows {
            let (k, fp, res, at) = r?;
            let mut v: Value = serde_json::from_str(&res).unwrap_or_default();
            v["checked_at"] = json!(at);
            out.insert(k, (fp, v));
        }
        Ok(out)
    }

    /// Record an execution's results as read today (one row per day; the last read wins).
    /// `counts`: (total, to do, passed, failed).
    pub fn put_run_day(
        &self,
        project: &str,
        execution: &str,
        day: &str,
        counts: (usize, usize, usize, usize),
    ) -> Result<()> {
        let (total, todo, pass, fail) = counts;
        self.db.locked().execute(
            "INSERT OR REPLACE INTO run_days(project, execution, day, total, todo, pass, fail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![project, execution, day, total as i64, todo as i64, pass as i64, fail as i64],
        )?;
        Ok(())
    }

    /// An execution's recorded days, oldest first: (day, total, to do, passed, failed).
    pub fn run_days(&self, project: &str, execution: &str) -> Result<Vec<RunDay>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT day, total, todo, pass, fail FROM run_days WHERE project = ?1 AND execution = ?2 ORDER BY day",
        )?;
        let rows = st.query_map(params![project, execution], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as usize,
                r.get::<_, i64>(2)? as usize,
                r.get::<_, i64>(3)? as usize,
                r.get::<_, i64>(4)? as usize,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Keep the result recorded for a test of an execution. It counts as not sent.
    pub fn put_run_result(
        &self,
        project: &str,
        execution: &str,
        test: &str,
        data: &Value,
    ) -> Result<()> {
        self.db.locked().execute(
            "INSERT OR REPLACE INTO run_results(project, execution, test, data, updated_at, sent_at) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![project, execution, test, data.to_string(), now()],
        )?;
        Ok(())
    }

    /// The results recorded for an execution, by test.
    pub fn run_results(
        &self,
        project: &str,
        execution: &str,
    ) -> Result<std::collections::BTreeMap<String, RecordedRow>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT test, data, updated_at, sent_at FROM run_results WHERE project = ?1 AND execution = ?2",
        )?;
        let rows = st.query_map(params![project, execution], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut out = std::collections::BTreeMap::new();
        for r in rows {
            let (test, data, at, sent) = r?;
            out.insert(
                test,
                (serde_json::from_str(&data).unwrap_or_default(), at, sent),
            );
        }
        Ok(out)
    }

    /// The executions of a project with results that were not sent: (execution, how many).
    pub fn unsent_runs(&self, project: &str) -> Result<Vec<(String, i64)>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT execution, COUNT(*) FROM run_results WHERE project = ?1 AND sent_at IS NULL GROUP BY execution ORDER BY MAX(updated_at) DESC",
        )?;
        let rows = st.query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Mark a recorded result as sent. `was`: what was sent; a result changed since stays unsent.
    /// `data`: what to keep of it.
    pub fn run_result_sent(
        &self,
        project: &str,
        execution: &str,
        test: &str,
        was: &Value,
        data: &Value,
    ) -> Result<()> {
        self.db.locked().execute(
            "UPDATE run_results SET sent_at = ?5, data = ?6 WHERE project = ?1 AND execution = ?2 AND test = ?3 AND data = ?4",
            params![project, execution, test, was.to_string(), now(), data.to_string()],
        )?;
        Ok(())
    }

    /// Keep the draft of a report for a test of an execution; there is one per test.
    pub fn put_run_report(
        &self,
        project: &str,
        execution: &str,
        test: &str,
        data: &Value,
    ) -> Result<()> {
        self.db.locked().execute(
            "INSERT OR REPLACE INTO run_reports(project, execution, test, data, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, execution, test, data.to_string(), now()],
        )?;
        Ok(())
    }

    /// The drafts of reports left for later in an execution, by test.
    pub fn run_reports(
        &self,
        project: &str,
        execution: &str,
    ) -> Result<std::collections::BTreeMap<String, Value>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT test, data FROM run_reports WHERE project = ?1 AND execution = ?2")?;
        let rows = st.query_map(params![project, execution], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = std::collections::BTreeMap::new();
        for r in rows {
            let (test, data) = r?;
            out.insert(test, serde_json::from_str(&data).unwrap_or_default());
        }
        Ok(out)
    }

    pub fn drop_run_report(&self, project: &str, execution: &str, test: &str) -> Result<()> {
        self.db.locked().execute(
            "DELETE FROM run_reports WHERE project = ?1 AND execution = ?2 AND test = ?3",
            params![project, execution, test],
        )?;
        Ok(())
    }

    /// Forget a recorded result with its files that were not sent and its report draft.
    pub fn drop_run_result(&self, project: &str, execution: &str, test: &str) -> Result<()> {
        let db = self.db.locked();
        let key = params![project, execution, test];
        db.execute(
            "DELETE FROM run_results WHERE project = ?1 AND execution = ?2 AND test = ?3",
            key,
        )?;
        db.execute(
            "DELETE FROM run_files WHERE project = ?1 AND execution = ?2 AND test = ?3 AND sent_at IS NULL",
            key,
        )?;
        db.execute(
            "DELETE FROM run_reports WHERE project = ?1 AND execution = ?2 AND test = ?3",
            key,
        )?;
        Ok(())
    }

    /// Keep a file taken while running a test; returns its id.
    pub fn add_run_file(
        &self,
        project: &str,
        execution: &str,
        test: &str,
        step: i64,
        f: &crate::models::NewFile,
    ) -> Result<i64> {
        let db = self.db.locked();
        // files that were sent long ago are in the test tool
        let long_ago =
            jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * KEEP_SENT_FILES);
        let old = crate::dates::seconds(long_ago);
        db.execute("DELETE FROM run_files WHERE sent_at < ?1", [old])?;
        db.execute(
            "INSERT INTO run_files(project, execution, test, step, name, mime, data, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![project, execution, test, step, f.name, f.mime, f.data, now()],
        )?;
        Ok(db.last_insert_rowid())
    }

    /// The files taken while running an execution's tests (`test` "": of every test).
    pub fn run_files(&self, project: &str, execution: &str, test: &str) -> Result<Vec<RunFile>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, test, step, name, mime, LENGTH(data), added_at, sent_at FROM run_files \
             WHERE project = ?1 AND execution = ?2 AND (?3 = '' OR test = ?3) ORDER BY id",
        )?;
        let rows = st.query_map(params![project, execution, test], |r| {
            Ok(RunFile {
                id: r.get(0)?,
                test: r.get(1)?,
                step: r.get(2)?,
                name: r.get(3)?,
                mime: r.get(4)?,
                size: r.get(5)?,
                added_at: r.get(6)?,
                sent_at: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A file with its content.
    pub fn run_file(&self, project: &str, id: i64) -> Result<Option<crate::models::NewFile>> {
        Ok(self
            .db
            .locked()
            .query_row(
                "SELECT name, mime, data FROM run_files WHERE project = ?1 AND id = ?2",
                params![project, id],
                |r| {
                    Ok(crate::models::NewFile {
                        name: r.get(0)?,
                        mime: r.get(1)?,
                        data: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn run_file_sent(&self, id: i64) -> Result<()> {
        self.db.locked().execute(
            "UPDATE run_files SET sent_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    pub fn drop_run_file(&self, project: &str, id: i64) -> Result<()> {
        self.db.locked().execute(
            "DELETE FROM run_files WHERE project = ?1 AND id = ?2",
            params![project, id],
        )?;
        Ok(())
    }

    /// Save a release sign-off; returns its id.
    pub fn add_signoff(
        &self,
        project: &str,
        version: &str,
        decision: &str,
        notes: &str,
        signed_by: &str,
        report: &Value,
    ) -> Result<i64> {
        let db = self.db.locked();
        db.execute(
            "INSERT INTO signoffs(project, version, decision, notes, signed_by, signed_at, report) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![project, version, decision, notes, signed_by, now(), report.to_string()],
        )?;
        Ok(db.last_insert_rowid())
    }

    /// A release's sign-offs, newest first (`with_report`: with the report as it was then).
    pub fn signoffs(&self, project: &str, version: &str, with_report: bool) -> Result<Vec<Value>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, decision, notes, signed_by, signed_at, report FROM signoffs WHERE project = ?1 AND version = ?2 ORDER BY id DESC",
        )?;
        let rows = st.query_map(params![project, version], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        let mut out = vec![];
        for r in rows {
            let (id, decision, notes, by, at, report) = r?;
            let mut v = json!({"id": id, "version": version, "decision": decision, "notes": notes, "signed_by": by, "signed_at": at});
            if with_report {
                v["report"] = serde_json::from_str(&report).unwrap_or_default();
            }
            out.push(v);
        }
        Ok(out)
    }

    /// One sign-off with its report.
    pub fn signoff(&self, project: &str, id: i64) -> Result<Option<Value>> {
        let version: Option<String> = self
            .db
            .locked()
            .query_row(
                "SELECT version FROM signoffs WHERE project = ?1 AND id = ?2",
                params![project, id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(version) = version else {
            return Ok(None);
        };
        Ok(self
            .signoffs(project, &version, true)?
            .into_iter()
            .find(|s| s["id"] == id))
    }

    /// Mark a change as undone.
    pub fn mark_undone(&self, id: i64) -> Result<()> {
        let db = self.db.locked();
        db.execute(
            "UPDATE jira_log SET undone_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// The changes the app made in Jira, newest first; `project` "" = all projects.
    pub fn jira_log(&self, project: &str, limit: usize) -> Result<Vec<serde_json::Value>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            // knowledge shared in Jira (0.43, 0.44) cannot be undone any more: sharing is by file now
            "SELECT id, at, project, action, issue, detail, \
             undo IS NOT NULL AND instr(undo, '\"kind\":\"shared_knowledge\"') = 0, undone_at FROM jira_log \
             WHERE ?1 = '' OR project = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![project, limit as i64], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?, "at": r.get::<_, String>(1)?, "project": r.get::<_, String>(2)?,
                "action": r.get::<_, String>(3)?, "issue": r.get::<_, String>(4)?, "detail": r.get::<_, String>(5)?,
                "undoable": r.get::<_, bool>(6)?, "undone_at": r.get::<_, Option<String>>(7)?,
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Write a request to the AI down; the oldest ones are dropped.
    pub fn note_sent(&self, s: &crate::privacy::Sent) -> Result<i64> {
        let db = self.db.locked();
        db.execute(
            "INSERT INTO ai_sent(at, project, source, body) VALUES (?1, ?2, ?3, ?4)",
            params![s.at, s.project, s.source, serde_json::to_string(s)?],
        )?;
        let id = db.last_insert_rowid();
        if id % 100 == 0 {
            db.execute("DELETE FROM ai_sent WHERE id <= ?1", [id - KEEP_SENT])?;
        }
        Ok(id)
    }

    /// The requests to the AI, newest first; `before` 0 = from the newest, `source` "" = all.
    pub fn sent(&self, source: &str, before: i64, limit: usize) -> Result<Vec<Value>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, body FROM ai_sent WHERE (?1 = '' OR source = ?1) AND (?2 = 0 OR id < ?2) \
             ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![source, before, limit as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = vec![];
        for row in rows {
            let (id, body) = row?;
            let mut v: Value = serde_json::from_str(&body)?;
            v["id"] = json!(id);
            out.push(v);
        }
        Ok(out)
    }

    /// Add to the usage of a day.
    pub fn add_usage(&self, day: &str, project: &str, u: &crate::usage::Used) -> Result<()> {
        let n = |v: u64| v as i64;
        self.db.locked().execute(
            "INSERT INTO ai_usage(day, project, feature, model, requests, failed, busy, unread, \
             backup, input, output, cached, estimated, ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14) \
             ON CONFLICT(day, project, feature, model) DO UPDATE SET \
             requests = requests + excluded.requests, failed = failed + excluded.failed, \
             busy = busy + excluded.busy, unread = unread + excluded.unread, \
             backup = backup + excluded.backup, input = input + excluded.input, \
             output = output + excluded.output, cached = cached + excluded.cached, \
             estimated = estimated + excluded.estimated, ms = ms + excluded.ms",
            params![
                day,
                project,
                u.feature,
                u.model,
                n(u.requests),
                n(u.failed),
                n(u.busy),
                n(u.unread),
                n(u.backup),
                n(u.input),
                n(u.output),
                n(u.cached),
                n(u.estimated),
                n(u.ms)
            ],
        )?;
        Ok(())
    }

    /// The usage from a day on, by day.
    pub fn usage_since(&self, day: &str) -> Result<Vec<Value>> {
        const NUMBERS: [&str; 10] = [
            "requests",
            "failed",
            "busy",
            "unread",
            "backup",
            "input",
            "output",
            "cached",
            "estimated",
            "ms",
        ];
        let db = self.db.locked();
        let mut st = db.prepare(&format!(
            "SELECT day, project, feature, model, {} FROM ai_usage WHERE day >= ?1 \
             ORDER BY day, project, feature, model",
            NUMBERS.join(", ")
        ))?;
        let rows = st.query_map([day], |r| {
            let mut v = json!({
                "day": r.get::<_, String>(0)?, "project": r.get::<_, String>(1)?,
                "feature": r.get::<_, String>(2)?, "model": r.get::<_, String>(3)?,
            });
            for (i, k) in NUMBERS.iter().enumerate() {
                v[*k] = json!(r.get::<_, i64>(4 + i)?);
            }
            Ok(v)
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn drop_usage_before(&self, day: &str) -> Result<usize> {
        let db = self.db.locked();
        Ok(db.execute("DELETE FROM ai_usage WHERE day < ?1", [day])?)
    }

    pub fn clear_sent(&self) -> Result<usize> {
        Ok(self.db.locked().execute("DELETE FROM ai_sent", [])?)
    }

    /// Mark an NCR as verified (`note`: e.g. which test passed), or clear the mark (None).
    pub fn set_ncr_mark(&self, project: &str, key: &str, note: Option<&str>) -> Result<()> {
        let db = self.db.locked();
        match note {
            Some(n) => db.execute(
                "INSERT OR REPLACE INTO ncr_marks(project, key, note, marked_at) VALUES (?1, ?2, ?3, ?4)",
                params![project, key, n, now()],
            )?,
            None => db.execute(
                "DELETE FROM ncr_marks WHERE project = ?1 AND key = ?2",
                params![project, key],
            )?,
        };
        Ok(())
    }

    /// Stored embedding vectors: how many, their size in bytes, and the models they belong to.
    pub fn embedding_stats(&self) -> Result<(u64, u64, Vec<String>)> {
        let db = self.db.locked();
        let (n, bytes) = db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(vector)), 0) FROM embeddings",
            [],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?;
        let mut st = db.prepare("SELECT DISTINCT model FROM embeddings ORDER BY model")?;
        let models = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((n, bytes, models))
    }

    /// Delete every stored embedding vector (they are computed again when needed). Returns how
    /// many were deleted.
    pub fn clear_embeddings(&self) -> Result<usize> {
        Ok(self.db.locked().execute("DELETE FROM embeddings", [])?)
    }

    /// What is stored for a project, per kind (see [`Store::reset_project`]).
    pub fn project_counts(
        &self,
        project: &str,
    ) -> Result<std::collections::BTreeMap<&'static str, u64>> {
        let db = self.db.locked();
        let mut out = std::collections::BTreeMap::new();
        for (name, sql) in PROJECT_DATA {
            let n: i64 = db.query_row(&format!("SELECT COUNT(*) FROM {sql}"), [project], |r| {
                r.get(0)
            })?;
            out.insert(*name, n as u64);
        }
        let results: i64 = db.query_row(
            "SELECT COUNT(*) FROM settings WHERE key IN ('verify:' || ?1, 'testsets:' || ?1, 'stories:' || ?1, 'specs:' || ?1, 'ai_compare:' || ?1, 'release_docs:' || ?1) \
             OR substr(key, 1, length('specplan:' || ?1 || ':')) = 'specplan:' || ?1 || ':' \
             OR key IN ('portfolio:side:' || ?1, 'portfolio:asks:' || ?1) \
             OR substr(key, 1, length('portfolio:side:' || ?1 || '.')) = 'portfolio:side:' || ?1 || '.' \
             OR substr(key, 1, length('portfolio:fit:' || ?1 || '>')) = 'portfolio:fit:' || ?1 || '>'",
            [project],
            |r| r.get(0),
        )?;
        out.insert("check_results", results as u64);
        Ok(out)
    }

    /// Forget what the app stored about a project, so the next analysis starts from nothing:
    /// reports, the AI's earlier results, drafts not yet in Jira, field suggestions, story texts,
    /// and the last NCR verification, test set suggestions and missing stories. `keep` names kinds to keep (from
    /// `history`, `ncr_marks`, `test_reviews`). Nothing in Jira changes. Returns what was deleted.
    pub fn reset_project(
        &self,
        project: &str,
        keep: &[&str],
    ) -> Result<std::collections::BTreeMap<&'static str, u64>> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let mut out = std::collections::BTreeMap::new();
        for (name, sql) in PROJECT_DATA {
            if keep.contains(name) {
                continue;
            }
            let n = tx.execute(&format!("DELETE FROM {sql}"), [project])?;
            out.insert(*name, n as u64);
        }
        let n = tx.execute(
            "DELETE FROM settings WHERE key IN ('verify:' || ?1, 'testsets:' || ?1, 'stories:' || ?1, 'specs:' || ?1, 'ai_compare:' || ?1, 'release_docs:' || ?1) \
             OR substr(key, 1, length('specplan:' || ?1 || ':')) = 'specplan:' || ?1 || ':' \
             OR key IN ('portfolio:side:' || ?1, 'portfolio:asks:' || ?1) \
             OR substr(key, 1, length('portfolio:side:' || ?1 || '.')) = 'portfolio:side:' || ?1 || '.' \
             OR substr(key, 1, length('portfolio:fit:' || ?1 || '>')) = 'portfolio:fit:' || ?1 || '>'",
            [project],
        )?;
        out.insert("check_results", n as u64);
        tx.commit()?;
        Ok(out)
    }

    /// Do not re-use earlier AI results of a project, so the next run analyses everything again.
    /// They are kept as [`Self::last_result`], for stories the AI then fails to analyse.
    pub fn outdate_results(&self, project: &str) -> Result<()> {
        self.db.locked().execute(
            "UPDATE analysis_cache SET fingerprint = 'outdated' WHERE project = ?1",
            params![project],
        )?;
        Ok(())
    }

    /// Do not re-use the AI results of any project whose item starts with this.
    pub fn forget_result(&self, start: &str) -> Result<()> {
        self.db.locked().execute(
            "DELETE FROM analysis_cache WHERE substr(item, 1, ?2) = ?1",
            params![start, start.chars().count() as i64],
        )?;
        Ok(())
    }

    /// Save a report, add its summary to the project's history, and keep only the latest
    /// `KEEP_FULL_REPORTS` full reports (the history keeps every run).
    pub fn save_report(&self, project: &str, report: &Value) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let created = now();
        tx.execute(
            "INSERT INTO reports(project, created_at, body) VALUES (?1, ?2, ?3)",
            params![project, created, report.to_string()],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            &format!(
                "INSERT INTO report_history(project, created_at, report_id, summary) \
                 SELECT project, created_at, id, {SUMMARY_SQL} FROM reports WHERE id = ?1"
            ),
            [id],
        )?;
        tx.execute(
            "DELETE FROM reports WHERE project = ?1 AND id NOT IN \
             (SELECT id FROM reports WHERE project = ?1 ORDER BY id DESC LIMIT ?2)",
            params![project, KEEP_FULL_REPORTS],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Summaries of a project's analyses, oldest first (at most `limit`, the most recent).
    pub fn history(&self, project: &str, limit: usize) -> Result<Vec<Value>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT created_at, summary FROM report_history WHERE project = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let mut rows: Vec<Value> = st
            .query_map(params![project, limit as i64], |r| {
                let created: String = r.get(0)?;
                let summary: String = r.get(1)?;
                Ok((created, summary))
            })?
            .filter_map(|r| r.ok())
            .map(|(created, summary)| {
                let mut v: Value = serde_json::from_str(&summary).unwrap_or_default();
                v["created_at"] = Value::String(created);
                v
            })
            .collect();
        rows.reverse();
        Ok(rows)
    }

    /// When each project was last analysed.
    pub fn last_analysed(&self) -> Result<std::collections::HashMap<String, String>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT project, MAX(created_at) FROM report_history GROUP BY project")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// The test drafts of all projects that are not in Jira yet, without their texts.
    pub fn waiting_drafts(&self) -> Result<Vec<WaitingDraft>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, project, covers, title, status FROM drafts \
             WHERE status IN ('draft', 'approved', 'failed') ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(WaitingDraft {
                id: r.get(0)?,
                project: r.get(1)?,
                covers: r.get(2)?,
                title: r.get(3)?,
                status: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Number of drafts per status for a project.
    pub fn draft_counts(&self, project: &str) -> Result<std::collections::BTreeMap<String, i64>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT status, COUNT(*) FROM drafts WHERE project = ?1 GROUP BY status")?;
        let rows = st.query_map([project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Replace the open suggestions of a project with `new`. Suggestions the user dismissed or
    /// applied before (same issue, field and value) are not offered again. Returns how many were
    /// saved.
    pub fn replace_suggestions(
        &self,
        project: &str,
        new: &[FieldSuggestion],
        unchecked: &[String],
    ) -> Result<usize> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM field_suggestions WHERE project = ?1 AND status IN ('open', 'failed') \
             AND issue_key NOT IN (SELECT value FROM json_each(?2))",
            params![project, serde_json::to_string(unchecked)?],
        )?;
        let mut saved = 0;
        for s in new {
            let seen: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM field_suggestions WHERE project = ?1 AND issue_key = ?2 \
                 AND field = ?3 AND suggested = ?4 AND status IN ('dismissed', 'applied'))",
                params![project, s.issue_key, s.field, s.suggested],
                |r| r.get(0),
            )?;
            if seen {
                continue;
            }
            tx.execute(
                "INSERT INTO field_suggestions(project, issue_key, issue_type, summary, field, current, \
                 suggested, reason, confidence, status, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10, ?10)",
                params![
                    project, s.issue_key, s.issue_type, s.summary, s.field, s.current, s.suggested,
                    s.reason, s.confidence, now()
                ],
            )?;
            saved += 1;
        }
        tx.commit()?;
        Ok(saved)
    }

    /// Suggestions of a project, optionally only those with `status`; most confident first.
    pub fn suggestions(&self, project: &str, status: Option<&str>) -> Result<Vec<FieldSuggestion>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, issue_key, issue_type, summary, field, current, suggested, reason, confidence, \
             status, note FROM field_suggestions WHERE project = ?1 AND (?2 IS NULL OR status = ?2) \
             ORDER BY status = 'open' DESC, confidence DESC, issue_key, field",
        )?;
        let rows = st.query_map(params![project, status], |r| {
            Ok(FieldSuggestion {
                id: r.get(0)?,
                issue_key: r.get(1)?,
                issue_type: r.get(2)?,
                summary: r.get(3)?,
                field: r.get(4)?,
                current: r.get(5)?,
                suggested: r.get(6)?,
                reason: r.get(7)?,
                confidence: r.get(8)?,
                status: r.get(9)?,
                note: r.get(10)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn suggestion(&self, id: i64) -> Result<Option<(String, FieldSuggestion)>> {
        let project: Option<String> = self
            .db
            .locked()
            .query_row(
                "SELECT project FROM field_suggestions WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(project) = project else {
            return Ok(None);
        };
        let s = self
            .suggestions(&project, None)?
            .into_iter()
            .find(|s| s.id == id);
        Ok(s.map(|s| (project, s)))
    }

    pub fn set_suggestion_status(&self, id: i64, status: &str, note: Option<&str>) -> Result<()> {
        self.db.locked().execute(
            "UPDATE field_suggestions SET status = ?2, note = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, status, note, now()],
        )?;
        Ok(())
    }

    /// Jira has another value now than when the suggestion was made: show that one and ask again.
    pub fn refresh_suggestion(&self, id: i64, current: &str, note: &str) -> Result<()> {
        self.db.locked().execute(
            "UPDATE field_suggestions SET status = 'open', current = ?2, note = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, current, note, now()],
        )?;
        Ok(())
    }

    /// Set the AI token totals of the project's latest report (and its history entry): the steps
    /// after the report is saved, such as the questions for the team, use tokens too.
    /// The run's totals at its very end (tokens, step times) in the latest report.
    pub fn set_report_run(&self, project: &str, tokens: &Value, timings: &Value) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let id: Option<i64> = tx
            .query_row(
                "SELECT id FROM reports WHERE project = ?1 ORDER BY id DESC LIMIT 1",
                [project],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            tx.execute(
                "UPDATE reports SET body = json_set(body, '$.totals.tokens', json(?2), \
                 '$.totals.timings', json(?3)) WHERE id = ?1",
                params![id, tokens.to_string(), timings.to_string()],
            )?;
            tx.execute(
                &format!(
                    "UPDATE report_history SET summary = (SELECT {SUMMARY_SQL} FROM reports WHERE id = ?1) \
                     WHERE report_id = ?1"
                ),
                [id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn latest_report(&self, project: &str) -> Result<Option<Value>> {
        let body: Option<String> = self
            .db
            .locked()
            .query_row(
                "SELECT body FROM reports WHERE project = ?1 ORDER BY id DESC LIMIT 1",
                [project],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Overwrite the latest report of a project (small corrections such as a reviewed test).
    pub fn replace_latest_report(&self, project: &str, report: &Value) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE reports SET body = ?2 WHERE id = (SELECT MAX(id) FROM reports WHERE project = ?1)",
            params![project, report.to_string()],
        )?;
        // the summary that the overview and the Portfolio read
        tx.execute(
            &format!(
                "UPDATE report_history SET summary = (SELECT {SUMMARY_SQL} FROM reports WHERE id = report_id) \
                 WHERE report_id = (SELECT MAX(id) FROM reports WHERE project = ?1)"
            ),
            [project],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------ standards

    pub fn standards(&self) -> Result<Vec<(String, Value)>> {
        let db = self.db.locked();
        let mut st = db.prepare("SELECT id, body FROM standards ORDER BY rowid")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        let mut out = vec![];
        for r in rows {
            let (id, body) = r?;
            out.push((id, serde_json::from_str(&body)?));
        }
        Ok(out)
    }

    pub fn standard(&self, id: &str) -> Result<Option<Value>> {
        let db = self.db.locked();
        let sql = "SELECT body FROM standards WHERE id = ?1";
        let body: Option<String> = db.query_row(sql, [id], |r| r.get(0)).optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Save a standard, with all its items when they were read anew: (id, chapter, words to
    /// search in, the item).
    pub fn put_standard(
        &self,
        id: &str,
        body: &Value,
        items: Option<&[(u32, String, String, String)]>,
    ) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO standards(id, body) VALUES (?1, ?2) \
             ON CONFLICT(id) DO UPDATE SET body = excluded.body",
            params![id, body.to_string()],
        )?;
        if let Some(items) = items {
            tx.execute("DELETE FROM standard_items WHERE standard = ?1", [id])?;
            let mut st = tx.prepare(
                "INSERT INTO standard_items(standard, id, chapter, words, body) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (n, chapter, words, body) in items {
                st.execute(params![id, n, chapter, words, body])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Change a standard in one step: nothing written meanwhile is lost.
    pub fn change_standard(
        &self,
        id: &str,
        change: impl FnOnce(Value) -> Result<Value>,
    ) -> Result<bool> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let sql = "SELECT body FROM standards WHERE id = ?1";
        let old: Option<String> = tx.query_row(sql, [id], |r| r.get(0)).optional()?;
        let Some(old) = old else { return Ok(false) };
        let new = change(serde_json::from_str(&old)?)?;
        let sql = "UPDATE standards SET body = ?2 WHERE id = ?1";
        tx.execute(sql, params![id, new.to_string()])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn drop_standard(&self, id: &str) -> Result<bool> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let n = tx.execute("DELETE FROM standards WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM standard_items WHERE standard = ?1", [id])?;
        tx.execute("DELETE FROM standard_use WHERE standard = ?1", [id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// The items of a standard as they were saved, in the order of the document. `chapters`: only
    /// those of them.
    pub fn standard_items(&self, id: &str, chapters: Option<&[String]>) -> Result<Vec<String>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT chapter, body FROM standard_items WHERE standard = ?1 ORDER BY id")?;
        let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
        let mut out = vec![];
        for r in rows {
            let (chapter, body) = r?;
            if chapters.is_none_or(|c| c.contains(&chapter)) {
                out.push(body);
            }
        }
        Ok(out)
    }

    pub fn standard_item(&self, id: &str, item: u32) -> Result<Option<String>> {
        let db = self.db.locked();
        let sql = "SELECT body FROM standard_items WHERE standard = ?1 AND id = ?2";
        Ok(db
            .query_row(sql, params![id, item], |r| r.get(0))
            .optional()?)
    }

    pub fn put_standard_item(
        &self,
        id: &str,
        (n, chapter, words, body): &(u32, String, String, String),
    ) -> Result<()> {
        self.db.locked().execute(
            "INSERT INTO standard_items(standard, id, chapter, words, body) \
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(standard, id) DO UPDATE SET \
             chapter = excluded.chapter, words = excluded.words, body = excluded.body",
            params![id, n, chapter, words, body],
        )?;
        Ok(())
    }

    /// The items whose words `hit` accepts: their ids, in the order of the document.
    pub fn standard_hits(&self, id: &str, hit: impl Fn(&str) -> bool) -> Result<Vec<u32>> {
        let db = self.db.locked();
        let mut st =
            db.prepare("SELECT id, words FROM standard_items WHERE standard = ?1 ORDER BY id")?;
        let rows = st.query_map([id], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        let mut out = vec![];
        for r in rows {
            let (n, words) = r?;
            if hit(&words) {
                out.push(n);
            }
        }
        Ok(out)
    }

    pub fn standard_use(&self, project: &str, id: &str) -> Result<Option<Value>> {
        let db = self.db.locked();
        let sql = "SELECT body FROM standard_use WHERE project = ?1 AND standard = ?2";
        let body: Option<String> = db
            .query_row(sql, params![project, id], |r| r.get(0))
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// The tests in Jira that check a clause of a standard: designed here, or named as such.
    pub fn tests_of_standards(&self, project: &str) -> Result<BTreeSet<String>> {
        let bodies: Vec<String> = {
            let db = self.db.locked();
            let mut st = db.prepare("SELECT body FROM standard_use WHERE project = ?1")?;
            let rows = st.query_map([project], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let (mut drafts, mut out) = (BTreeSet::new(), BTreeSet::new());
        for b in &bodies {
            let u: crate::standards::Use = serde_json::from_str(b)?;
            drafts.extend(u.tests.values().map(|t| t.draft));
            out.extend(u.also.into_values().flatten());
        }
        if !drafts.is_empty() {
            let all = self.list_drafts(project, None)?.into_iter();
            out.extend(
                all.filter(|d| drafts.contains(&d.id))
                    .filter_map(|d| d.jira_key),
            );
        }
        Ok(out)
    }

    /// The projects that use a standard.
    pub fn standard_projects(&self, id: &str) -> Result<Vec<String>> {
        let db = self.db.locked();
        let sql = "SELECT project FROM standard_use WHERE standard = ?1 ORDER BY project";
        let mut st = db.prepare(sql)?;
        let rows = st.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn change_standard_use(
        &self,
        project: &str,
        id: &str,
        change: impl FnOnce(Option<Value>) -> Result<Value>,
    ) -> Result<()> {
        let mut db = self.db.locked();
        let tx = db.transaction()?;
        let sql = "SELECT body FROM standard_use WHERE project = ?1 AND standard = ?2";
        let old: Option<String> = tx
            .query_row(sql, params![project, id], |r| r.get(0))
            .optional()?;
        let old = old.map(|b| serde_json::from_str(&b)).transpose()?;
        tx.execute(
            "INSERT INTO standard_use(project, standard, body) VALUES (?1, ?2, ?3) \
             ON CONFLICT(project, standard) DO UPDATE SET body = excluded.body",
            params![project, id, change(old)?.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Insert a draft. Returns `None` if the same test (project, requirement, title) already exists.
    pub fn add_draft(&self, project: &str, t: &SuggestedTest) -> Result<Option<i64>> {
        let db = self.db.locked();
        let n = db.execute(
            "INSERT OR IGNORE INTO drafts(project, covers, title, body, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![project, t.covers, t.title, serde_json::to_string(t)?, now()],
        )?;
        Ok((n > 0).then(|| db.last_insert_rowid()))
    }

    fn row(r: &Row) -> rusqlite::Result<Draft> {
        let body: String = r.get("body")?;
        Ok(Draft {
            id: r.get("id")?,
            project: r.get("project")?,
            covers: r.get("covers")?,
            status: r.get("status")?,
            jira_key: r.get("jira_key")?,
            reviewer: r.get("reviewer")?,
            note: r.get("note")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
            test: serde_json::from_str(&body).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?,
        })
    }

    pub fn list_drafts(&self, project: &str, status: Option<&str>) -> Result<Vec<Draft>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT * FROM drafts WHERE project = ?1 AND (?2 IS NULL OR status = ?2) ORDER BY covers, id")?;
        let rows = st.query_map(params![project, status], Self::row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drafts that were designed from a standard and are not in Jira, of one project or of all.
    pub fn drafts_from_standards(&self, project: Option<&str>) -> Result<Vec<Draft>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT * FROM drafts WHERE (?1 IS NULL OR project = ?1) AND jira_key IS NULL \
             AND status <> 'published' AND json_extract(body, '$.source.standard') IS NOT NULL ORDER BY id",
        )?;
        let rows = st.query_map([project], Self::row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_draft(&self, id: i64) -> Result<Option<Draft>> {
        Ok(self
            .db
            .locked()
            .query_row("SELECT * FROM drafts WHERE id = ?1", [id], Self::row)
            .optional()?)
    }

    /// Remove drafts for good, with the feedback on them.
    pub fn delete_drafts(&self, project: &str, ids: &[i64]) -> Result<()> {
        for id in ids {
            self.delete_feedback(project, &format!("test:{id}"))?;
            let db = self.db.locked();
            db.execute(
                "DELETE FROM drafts WHERE project = ?1 AND id = ?2",
                params![project, id],
            )?;
        }
        Ok(())
    }

    pub fn update_test(&self, id: i64, t: &SuggestedTest) -> Result<()> {
        self.db.locked().execute(
            "UPDATE drafts SET title = ?1, body = ?2, updated_at = ?3 WHERE id = ?4",
            params![t.title, serde_json::to_string(t)?, now(), id],
        )?;
        Ok(())
    }

    pub fn set_status(
        &self,
        id: i64,
        status: &str,
        reviewer: Option<&str>,
        note: Option<&str>,
    ) -> Result<()> {
        self.db.locked().execute(
            "UPDATE drafts SET status = ?1, reviewer = COALESCE(?2, reviewer), note = COALESCE(?3, note), \
             updated_at = ?4 WHERE id = ?5",
            params![status, reviewer, note, now(), id])?;
        Ok(())
    }

    /// Feedback on a draft, oldest first: (id, message).
    pub fn feedback(&self, project: &str, draft: &str) -> Result<Vec<(i64, Value)>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT id, body FROM draft_feedback WHERE project = ?1 AND draft = ?2 ORDER BY id",
        )?;
        let rows = st.query_map([project, draft], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = vec![];
        for r in rows {
            let (id, body): (i64, String) = r?;
            out.push((id, serde_json::from_str(&body)?));
        }
        Ok(out)
    }

    /// How many messages each draft of a project has.
    pub fn feedback_counts(
        &self,
        project: &str,
    ) -> Result<std::collections::BTreeMap<String, u64>> {
        let db = self.db.locked();
        let mut st = db.prepare(
            "SELECT draft, COUNT(*) FROM draft_feedback WHERE project = ?1 GROUP BY draft",
        )?;
        let rows = st.query_map([project], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_feedback(&self, project: &str, draft: &str, body: &Value) -> Result<i64> {
        let db = self.db.locked();
        db.execute(
            "INSERT INTO draft_feedback(project, draft, body, at) VALUES (?1, ?2, ?3, ?4)",
            params![project, draft, body.to_string(), now()],
        )?;
        Ok(db.last_insert_rowid())
    }

    pub fn update_feedback(&self, id: i64, body: &Value) -> Result<()> {
        self.db.locked().execute(
            "UPDATE draft_feedback SET body = ?1 WHERE id = ?2",
            params![body.to_string(), id],
        )?;
        Ok(())
    }

    /// Forget the feedback on a draft, or on every draft of a specification (`plan:<document>:`).
    pub fn delete_feedback(&self, project: &str, draft: &str) -> Result<()> {
        self.db.locked().execute(
            "DELETE FROM draft_feedback WHERE project = ?1 AND (draft = ?2 \
             OR (substr(?2, -1) = ':' AND substr(draft, 1, length(?2)) = ?2))",
            [project, draft],
        )?;
        Ok(())
    }

    pub fn mark_published(&self, id: i64, jira_key: &str) -> Result<()> {
        self.db.locked().execute(
            "UPDATE drafts SET status = 'published', jira_key = ?1, updated_at = ?2 WHERE id = ?3",
            params![jira_key, now(), id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod write_guard_tests {
    use super::*;

    #[test]
    fn one_jira_write_per_project() {
        let s = Store::open(":memory:").unwrap();
        let g = s.begin_write("SHOP", "creating test cases").unwrap();
        let e = s.begin_write("SHOP", "creating a story").err().unwrap();
        assert!(e.downcast_ref::<Busy>().is_some());
        assert!(e.to_string().contains("creating test cases"));
        // other projects are not held up
        assert!(s.begin_write("PORTAL", "creating a story").is_ok());
        drop(g);
        assert!(s.begin_write("SHOP", "creating a story").is_ok());
    }
}
