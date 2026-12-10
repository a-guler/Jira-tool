//! SQLite store for reports and test-case drafts.
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::Value;

use crate::models::SuggestedTest;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    created_at TEXT NOT NULL,
    body TEXT NOT NULL
);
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
"#;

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

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub struct Store {
    db: Mutex<Connection>,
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
        Ok(Self {
            db: Mutex::new(conn),
        })
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<Value>> {
        let v: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(v.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    pub fn put_setting(&self, key: &str, value: &Value) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value.to_string(), now()],
        )?;
        Ok(())
    }

    pub fn get_embeddings(
        &self,
        model: &str,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, Vec<f32>>> {
        let db = self.db.lock().unwrap();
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
        let mut db = self.db.lock().unwrap();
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
            .lock()
            .unwrap()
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
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO analysis_cache(project, item, fingerprint, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, item, fingerprint, body.to_string(), now()],
        )?;
        Ok(())
    }

    /// Forget earlier AI results for a project, so the next run analyses everything again.
    pub fn clear_cached_results(&self, project: &str) -> Result<()> {
        self.db.lock().unwrap().execute(
            "DELETE FROM analysis_cache WHERE project = ?1",
            params![project],
        )?;
        Ok(())
    }

    pub fn save_report(&self, project: &str, report: &Value) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO reports(project, created_at, body) VALUES (?1, ?2, ?3)",
            params![project, now(), report.to_string()],
        )?;
        Ok(())
    }

    pub fn latest_report(&self, project: &str) -> Result<Option<Value>> {
        let body: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT body FROM reports WHERE project = ?1 ORDER BY id DESC LIMIT 1",
                [project],
                |r| r.get(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Insert a draft. Returns `None` if the same test (project, requirement, title) already exists.
    pub fn add_draft(&self, project: &str, t: &SuggestedTest) -> Result<Option<i64>> {
        let db = self.db.lock().unwrap();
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
        let db = self.db.lock().unwrap();
        let mut st = db.prepare(
            "SELECT * FROM drafts WHERE project = ?1 AND (?2 IS NULL OR status = ?2) ORDER BY covers, id")?;
        let rows = st.query_map(params![project, status], Self::row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_draft(&self, id: i64) -> Result<Option<Draft>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT * FROM drafts WHERE id = ?1", [id], Self::row)
            .optional()?)
    }

    pub fn update_test(&self, id: i64, t: &SuggestedTest) -> Result<()> {
        self.db.lock().unwrap().execute(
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
        self.db.lock().unwrap().execute(
            "UPDATE drafts SET status = ?1, reviewer = COALESCE(?2, reviewer), note = COALESCE(?3, note), \
             updated_at = ?4 WHERE id = ?5",
            params![status, reviewer, note, now(), id])?;
        Ok(())
    }

    pub fn mark_published(&self, id: i64, jira_key: &str) -> Result<()> {
        self.db.lock().unwrap().execute(
            "UPDATE drafts SET status = 'published', jira_key = ?1, updated_at = ?2 WHERE id = ?3",
            params![jira_key, now(), id],
        )?;
        Ok(())
    }
}
