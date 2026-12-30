//! "Check Jira" in Settings: what the app needs from this Jira for one project, and what of it is
//! there. Reads only.
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::config::JiraDeployment;
use crate::jira::own_priority;
use crate::new_issue::Kind;
use crate::types::match_types;

/// The version of a Jira server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerInfo {
    pub version: String,
    /// Whether the Jira itself says that it is Jira Cloud. None: it does not say.
    pub cloud: Option<bool>,
}

/// The user is told this many days before the access token ends.
pub const TOKEN_SOON: i64 = 14;

/// What the app does with a permission: the names Jira has for it (now, and before version 7),
/// what it is needed for, and whether the app is of little use without it.
const PERMISSIONS: &[(&[&str], &str, bool)] = &[
    (
        &["BROWSE_PROJECTS", "BROWSE"],
        "See the issues of the project",
        true,
    ),
    (&["CREATE_ISSUES", "CREATE_ISSUE"], "Create issues", true),
    (&["EDIT_ISSUES", "EDIT_ISSUE"], "Edit issues", true),
    (&["LINK_ISSUES", "LINK_ISSUE"], "Link issues", true),
    (&["ADD_COMMENTS", "COMMENT_ISSUE"], "Add comments", false),
    (
        &["CREATE_ATTACHMENTS", "CREATE_ATTACHMENT"],
        "Attach files",
        false,
    ),
    (&["ASSIGN_ISSUES", "ASSIGN_ISSUE"], "Assign issues", false),
    (
        &["TRANSITION_ISSUES", "TRANSITION_ISSUE"],
        "Change the status of issues",
        false,
    ),
];

/// One line of the check. `state`: "ok", "warn" (works, with less), "bad" or "info".
fn row(state: &str, name: &str, text: impl Into<String>) -> Value {
    json!({"state": state, "name": name, "text": text.into()})
}

/// A name of Jira's own, which is not translated.
fn found(name: &str, value: impl Into<String>) -> Value {
    json!({"state": "ok", "name": name, "value": value.into()})
}

fn unread(name: &str, e: &anyhow::Error) -> Value {
    row("warn", name, crate::trouble::text(e))
}

impl Analyzer {
    /// Check the connection, and with a `project` what the app needs there.
    pub async fn check_jira(&self, project: &str) -> anyhow::Result<Value> {
        let server = self.jira.server_info();
        let (server, me) = futures::join!(server, self.jira.myself());
        // the connection itself: without it there is nothing more to check
        let server = server?;
        let mut connection = vec![];
        let kind = match self.s.jira_deployment {
            JiraDeployment::Cloud => "Jira Cloud",
            JiraDeployment::Server => "Jira Data Center / Server",
        };
        connection.push(found("Version", format!("{kind} {}", server.version)));
        let cloud = self.s.jira_deployment == JiraDeployment::Cloud;
        if server.cloud.is_some_and(|c| c != cloud) {
            connection.push(row(
                "bad",
                "Jira type",
                "This Jira is of the other type. Change it in the field Jira type.",
            ));
        }
        match me {
            Ok(Some(u)) => connection.push(found("Account", u.name)),
            Ok(None) => {}
            Err(e) => connection.push(unread("Account", &e)),
        }
        connection.push(self.check_token().await);
        if project.is_empty() {
            return Ok(
                json!({"groups": [{"title": "Connection", "rows": connection}], "project": ""}),
            );
        }
        let (rights, types, fields, choices, required) = futures::join!(
            self.check_rights(project),
            self.check_types(project),
            self.check_fields(project),
            self.check_choices(project),
            self.check_required(project),
        );
        let (kinds, reports) = self.kinds_checked();
        let kinds: Vec<&str> = kinds.iter().map(Kind::name).collect();
        Ok(
            json!({"project": project, "required": {"kinds": kinds, "type": reports}, "groups": [
                {"title": "Connection", "rows": connection},
                {"title": "Permissions", "rows": rights},
                {"title": "Issue types", "rows": types},
                {"title": "Fields", "rows": fields},
                {"title": "Priorities and links", "rows": choices},
                {"title": "Required fields", "rows": required, "edit": true},
            ]}),
        )
    }

    /// When the access token ends: `{ends, days, from}`. None: neither Jira nor the settings say.
    pub async fn token_left(&self) -> Option<Value> {
        let jira = match self.jira.token_ends().await {
            Ok(end) => end,
            Err(e) => {
                tracing::debug!("the end of the access token is not known: {e:#}");
                None
            }
        };
        let (end, from) = match jira {
            Some(e) => (e, "jira"),
            None => (self.s.jira_token_expires.clone(), "settings"),
        };
        let here = |t: jiff::Timestamp| t.to_zoned_datetime(jiff::tz::TimeZone::system()).date();
        let day = crate::dates::time(&end)
            .map(here)
            .or(crate::dates::day(&end))?;
        let days = crate::dates::days_between(crate::dates::today(), day);
        Some(json!({"ends": day.to_string(), "days": days, "from": from}))
    }

    /// The row on the access token.
    async fn check_token(&self) -> Value {
        match self.token_left().await {
            Some(t) => {
                let state = match t["days"].as_i64().unwrap_or_default() {
                    ..=0 => "bad",
                    1..=TOKEN_SOON => "warn",
                    _ => "ok",
                };
                let end = t["ends"].as_str().unwrap_or_default();
                row(state, "Access token", format!("Valid until {end}."))
            }
            None => row(
                "info",
                "Access token",
                "Jira does not say when it expires. Enter the date under Settings → Jira to be reminded.",
            ),
        }
    }

    async fn check_rights(&self, project: &str) -> Vec<Value> {
        let have = match self.jira.permissions(project).await {
            Ok(h) => h,
            Err(e) => return vec![unread("Permissions", &e)],
        };
        let of = |names: &[&str]| {
            let mine = have.iter().find(|(n, _)| names.contains(&n.as_str()));
            mine.map(|(_, yes)| *yes)
        };
        let known = PERMISSIONS.iter().filter_map(|p| Some((p, of(p.0)?)));
        let (yes, no): (Vec<_>, Vec<_>) = known.partition(|(_, yes)| *yes);
        let missing = |(_, name, needed): &(&[&str], &str, bool)| {
            let state = if *needed { "bad" } else { "warn" };
            row(state, name, "The account does not have this permission.")
        };
        let mut rows: Vec<Value> = no.iter().map(|(p, _)| missing(p)).collect();
        if !yes.is_empty() {
            let all: Vec<&str> = yes.iter().map(|(p, _)| p.1).collect();
            rows.push(json!({"state": "ok", "name": "Granted", "items": all}));
        }
        rows
    }

    async fn check_types(&self, project: &str) -> Vec<Value> {
        let known = match self.jira.issue_types(project).await {
            Ok(k) => k,
            Err(e) => return vec![unread("Issue types", &e)],
        };
        let has = |wanted: &[String]| match_types(wanted, &known);
        let mut rows = vec![];
        let mut one = |name: &str, found_here: Vec<String>, state: &str, without: &str| {
            rows.push(match found_here.is_empty() {
                false => found(name, found_here.join(", ")),
                true => row(state, name, without),
            });
        };
        one(
            "Stories",
            has(&self.s.requirement_types),
            "bad",
            "None of the types in the settings exists in this project.",
        );
        one(
            "Tests",
            has(std::slice::from_ref(&self.s.test_issue_type)),
            "bad",
            "The type in the settings does not exist in this project.",
        );
        let (plans, executions) = self.plan_types_for(project).await;
        let not_here = "This project has none.";
        one("Test plans", has(&plans), "info", not_here);
        one("Test executions", has(&executions), "warn", not_here);
        let sets = self.test_set_type_for(project).await.0;
        let sets: Vec<String> = sets.into_iter().collect();
        one("Test sets", has(&sets), "info", not_here);
        if self.s.use_ncrs {
            let missing = "None of the types in the settings exists in this project.";
            one("NCRs", has(&self.s.ncr_types), "warn", missing);
        }
        rows
    }

    async fn check_fields(&self, project: &str) -> Vec<Value> {
        let all = match self.jira.fields().await {
            Ok(a) => a,
            Err(e) => return vec![unread("Fields", &e)],
        };
        let find = |want: &str| {
            let same = |f: &&(String, String)| f.0 == want || f.1.eq_ignore_ascii_case(want);
            all.iter().filter(same).collect::<Vec<_>>()
        };
        let mut rows = vec![];
        for (name, set, without) in [
            (
                "Acceptance criteria",
                self.s.acceptance_criteria_field.trim(),
                "No field is set: they are read from the description.",
            ),
            (
                "Severity",
                self.s.severity_field.trim(),
                "No field is set: the priority is used.",
            ),
        ] {
            rows.push(match (set.is_empty(), find(set).as_slice()) {
                (true, _) => row("info", name, without),
                (_, []) => row("bad", name, format!("Jira has no field \"{set}\".")),
                (_, [f]) => found(name, format!("{} ({})", f.1, f.0)),
                (_, many) => found(name, format!("{} (×{})", many[0].1, many.len())),
            });
        }
        // where the steps and the preconditions of new tests go
        let steps = self.jira.steps_go_to(project, &self.s.test_issue_type);
        let (steps, pre) = futures::join!(steps, self.jira.precondition_field());
        rows.push(match steps {
            Ok(Some((tool, true))) => row(
                "ok",
                "Test steps",
                format!("{tool} takes them when a test is created."),
            ),
            Ok(Some((tool, false))) => row(
                "ok",
                "Test steps",
                format!("Written to {tool} after a test is created."),
            ),
            Ok(None) => row("info", "Test steps", "Kept in the description."),
            Err(e) => unread("Test steps", &e),
        });
        let xray = self.type_of_new(project, Kind::Precondition, "").await;
        rows.push(match (pre, xray) {
            (Ok(Some((_, name))), _) if self.s.test_preconditions != "xray" => {
                found("Preconditions", name)
            }
            (_, Some(ty)) => found("Preconditions", ty),
            _ => row("info", "Preconditions", "Kept in the description."),
        });
        rows
    }

    async fn check_choices(&self, project: &str) -> Vec<Value> {
        let mut rows = vec![];
        let ty = &self.s.test_issue_type;
        let screen = self.jira.create_screen(project, ty);
        let (own, screen, links) =
            futures::join!(self.jira.priorities(), screen, self.jira.link_kinds());
        // those of the project, as the app uses them
        let here = screen.ok().and_then(|s| {
            let f = s.into_iter().find(|f| f.id == "priority")?;
            (!f.values.is_empty()).then_some(f.values)
        });
        match here.map_or(own, Ok) {
            Ok(own) if own.is_empty() => {}
            Ok(own) => {
                let pairs =
                    ["Highest", "High", "Medium", "Low"].map(|p| (p, own_priority(p, &own)));
                let to = |(p, o): &(&str, Option<String>)| match o {
                    Some(o) if o == p => o.clone(),
                    Some(o) => format!("{p} → {o}"),
                    None => format!("{p} → –"),
                };
                let text = pairs.iter().map(to).collect::<Vec<_>>().join(", ");
                rows.push(match pairs.iter().all(|(_, o)| o.is_some()) {
                    true => found("Priorities of tests", text),
                    false => json!({"state": "warn", "name": "Priorities of tests", "value": text}),
                });
            }
            Err(e) => rows.push(unread("Priorities of tests", &e)),
        }
        let want = self.s.test_link_type.trim();
        rows.push(match links {
            Ok(l) if l.is_empty() => row("info", "Links from tests to stories", "Not readable."),
            Ok(l) => match l.iter().find(|k| k.name.eq_ignore_ascii_case(want)) {
                Some(k) => found("Links from tests to stories", k.name.clone()),
                None => row(
                    "bad",
                    "Links from tests to stories",
                    format!("Jira has no link type \"{want}\"."),
                ),
            },
            Err(e) => unread("Links from tests to stories", &e),
        });
        rows
    }

    /// The issue types whose required fields matter here.
    fn kinds_checked(&self) -> (Vec<Kind>, String) {
        let mut reports = vec!["Bug".to_string()];
        if self.s.use_ncrs {
            reports.extend(self.s.ncr_types.iter().cloned());
        }
        reports.sort();
        reports.dedup();
        (Kind::ALL.to_vec(), reports.join(","))
    }

    async fn check_required(&self, project: &str) -> Vec<Value> {
        let (kinds, reports) = self.kinds_checked();
        let known = self.issue_type_names(project).await;
        let mut rows = vec![];
        for t in self.new_issue_fields(project, &kinds, &reports).await {
            let ty = t["type"].as_str().unwrap_or_default();
            // a type this project does not have needs nothing
            if !known.is_empty() && !known.iter().any(|k| k.eq_ignore_ascii_case(ty)) {
                continue;
            }
            if let Some(why) = t["unread"].as_str() {
                rows.push(json!({"state": "info", "type": ty, "text": why}));
            }
            for f in t["fields"].as_array().into_iter().flatten() {
                rows.push(json!({
                    // nothing is wrong: the app asks when it is needed
                    "state": if f["input"].is_null() { "info" } else { "ok" },
                    "type": ty, "field": f["name"].as_str().filter(|n| !n.trim().is_empty()).or(f["id"].as_str()),
                    "text": if f["input"].is_null() { "Required by Jira. The app asks for a value before it creates the first one." }
                        else { "The value entered last is used." },
                }));
            }
        }
        if rows.is_empty() {
            let none = "None beyond those the app fills in.";
            rows.push(row("ok", "", none));
        }
        rows
    }
}
