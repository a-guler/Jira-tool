//! Traceability matrix as an Excel workbook: requirements ↔ tests ↔ NCRs, with coverage,
//! tests that need updating and NCR verification state. Auditors usually ask for exactly this.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use rust_xlsxwriter::{Color, Format, FormatBorder, Url, Workbook};
use serde_json::Value;

use crate::analyzer::{coverage_map, Analyzer};
use crate::models::{CriterionCheck, Issue};

/// A cell: plain text, a number, or a Jira key (a link when the Jira address is known).
pub(crate) enum Cell {
    Text(String),
    Num(f64),
    Key(String),
}

pub(crate) fn text(s: impl Into<String>) -> Cell {
    Cell::Text(s.into())
}

fn joined<'a>(v: impl IntoIterator<Item = &'a String>) -> Cell {
    Cell::Text(v.into_iter().cloned().collect::<Vec<_>>().join(", "))
}

pub(crate) fn sheet(
    wb: &mut Workbook,
    name: &str,
    headers: &[(&str, f64)],
    rows: &[Vec<Cell>],
    browse: Option<&str>,
) -> Result<()> {
    let head = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE9F2FF))
        .set_border_bottom(FormatBorder::Thin);
    let wrap = Format::new().set_text_wrap();
    let ws = wb.add_worksheet();
    ws.set_name(name)?;
    for (c, (h, w)) in headers.iter().enumerate() {
        ws.write_string_with_format(0, c as u16, *h, &head)?;
        ws.set_column_width(c as u16, *w)?;
    }
    for (r, row) in rows.iter().enumerate() {
        let r = r as u32 + 1;
        for (c, cell) in row.iter().enumerate() {
            let c = c as u16;
            match cell {
                Cell::Text(s) if !s.is_empty() => {
                    ws.write_string_with_format(r, c, s, &wrap)?;
                }
                Cell::Text(_) => {}
                Cell::Num(n) => {
                    ws.write_number(r, c, *n)?;
                }
                Cell::Key(k) => match browse {
                    Some(b) => {
                        ws.write_url_with_text(r, c, Url::new(format!("{b}/browse/{k}")), k)?;
                    }
                    None => {
                        ws.write_string(r, c, k)?;
                    }
                },
            }
        }
    }
    ws.set_freeze_panes(1, 1)?;
    ws.autofilter(0, 0, rows.len() as u32, headers.len() as u16 - 1)?;
    Ok(())
}

/// Tests linked to an issue, the link stored on either side.
fn linked_tests(i: &Issue, tests: &[Issue], test_keys: &BTreeSet<&str>) -> Vec<String> {
    let mut v: Vec<String> = i
        .links
        .iter()
        .filter(|l| test_keys.contains(l.key.as_str()))
        .map(|l| l.key.clone())
        .collect();
    for t in tests {
        if t.links.iter().any(|l| l.key == i.key) && !v.contains(&t.key) {
            v.push(t.key.clone());
        }
    }
    v.sort();
    v
}

impl Analyzer {
    /// The traceability matrix of `project` as an .xlsx file.
    pub async fn traceability_xlsx(&self, project: &str) -> Result<Vec<u8>> {
        let types = crate::types::jql_list(&self.requirement_types_for(project).await);
        // every status: an audit wants the closed requirements too
        let q_reqs = format!("project = \"{project}\" AND issuetype in ({types}) ORDER BY key");
        let q_tests = format!(
            "project = \"{project}\" AND issuetype = \"{}\" ORDER BY key",
            self.s.test_issue_type
        );
        let (reqs, mut tests, ncrs) = tokio::try_join!(
            self.jira.search(&q_reqs, 5000),
            self.jira.search(&q_tests, 5000),
            self.fetch_ncrs_all(project),
        )?;
        self.add_linked_tests(&reqs, &mut tests).await;
        let ncr_keys: BTreeSet<String> = ncrs.iter().map(|n| n.key.clone()).collect();
        let reqs: Vec<Issue> = reqs
            .into_iter()
            .filter(|r| !ncr_keys.contains(&r.key))
            .collect();
        let report = self.store.latest_report(project)?.unwrap_or(Value::Null);
        let verification = self.last_verification(project)?.unwrap_or(Value::Null);
        let cov = coverage_map(&reqs, &tests);
        let test_keys: BTreeSet<&str> = tests.iter().map(|t| t.key.as_str()).collect();
        let row_of = |k: &str| {
            report["requirements"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["key"] == k)
                .cloned()
                .unwrap_or(Value::Null)
        };
        let keys_in = |v: &Value, field: &str| -> Vec<String> {
            v[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().or(x["key"].as_str()).map(String::from))
                .collect()
        };
        let stale: Vec<Value> = report["stale_tests"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let stale_tests: BTreeSet<String> = stale
            .iter()
            .filter_map(|s| s["test"].as_str().map(String::from))
            .collect();

        // requirement <-> NCR: direct links plus the related NCRs of the last analysis
        let mut req_ncrs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for r in &reqs {
            let e = req_ncrs.entry(r.key.clone()).or_default();
            e.extend(
                r.links
                    .iter()
                    .filter(|l| ncr_keys.contains(&l.key))
                    .map(|l| l.key.clone()),
            );
            e.extend(keys_in(&row_of(&r.key), "related_ncrs"));
        }
        for n in &ncrs {
            for l in &n.links {
                if let Some(e) = req_ncrs.get_mut(&l.key) {
                    e.insert(n.key.clone());
                }
            }
        }
        let category_label = |c: &str| {
            crate::models::Category::parse(c)
                .map(|x| x.label().to_string())
                .unwrap_or_default()
        };

        let req_rows: Vec<Vec<Cell>> = reqs
            .iter()
            .map(|r| {
                let tests_of: Vec<String> = cov
                    .get(&r.key)
                    .map(|v| v.iter().map(|t| t.key.clone()).collect())
                    .unwrap_or_default();
                let row = row_of(&r.key);
                let to_update: Vec<String> = stale
                    .iter()
                    .filter(|s| s["story"] == r.key.as_str())
                    .filter_map(|s| s["test"].as_str().map(String::from))
                    .collect();
                vec![
                    Cell::Key(r.key.clone()),
                    text(&r.issue_type),
                    text(&r.summary),
                    text(&r.status),
                    text(&r.priority),
                    joined(&r.components),
                    joined(&r.fix_versions),
                    joined(&tests_of),
                    Cell::Num(tests_of.len() as f64),
                    text(category_label(row["category"].as_str().unwrap_or_default())),
                    match row["coverage_score"].as_f64() {
                        Some(s) => Cell::Num(s),
                        None => text(""),
                    },
                    joined(req_ncrs.get(&r.key).into_iter().flatten()),
                    joined(&to_update),
                ]
            })
            .collect();

        // which test checks which acceptance criterion, as the last analysis found
        let criteria_rows: Vec<Vec<Cell>> = reqs
            .iter()
            .flat_map(|r| {
                let of = row_of(&r.key)["criteria"].clone();
                let list: Vec<CriterionCheck> = serde_json::from_value(of).unwrap_or_default();
                list.into_iter().map(|c| {
                    vec![
                        Cell::Key(r.key.clone()),
                        text(&r.summary),
                        text(&c.text),
                        text(c.label()),
                        joined(&c.tests),
                    ]
                })
            })
            .collect();

        let test_rows: Vec<Vec<Cell>> = tests
            .iter()
            .map(|t| {
                let req_keys: Vec<String> = cov
                    .iter()
                    .filter(|(_, v)| v.iter().any(|x| x.key == t.key))
                    .map(|(k, _)| k.clone())
                    .collect();
                let ncr_of: Vec<String> = ncrs
                    .iter()
                    .filter(|n| {
                        linked_tests(n, std::slice::from_ref(t), &test_keys).contains(&t.key)
                    })
                    .map(|n| n.key.clone())
                    .collect();
                vec![
                    Cell::Key(t.key.clone()),
                    text(&t.summary),
                    text(&t.status),
                    joined(&req_keys),
                    joined(&ncr_of),
                    text(if stale_tests.contains(&t.key) {
                        "yes"
                    } else {
                        ""
                    }),
                    text(if req_keys.is_empty() && ncr_of.is_empty() {
                        "yes"
                    } else {
                        ""
                    }),
                ]
            })
            .collect();

        let verdict_of = |k: &str| {
            verification["ncrs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["key"] == k)
                .cloned()
                .unwrap_or(Value::Null)
        };
        let status_label = |s: &str| match s {
            "recurred" => "Problem recurred",
            "verified" => "Verified",
            "weak_action" => "Weak corrective action",
            "no_test" => "No verification test",
            "unconfirmed" => "Test exists, not confirmed",
            _ => "",
        };
        let ncr_rows: Vec<Vec<Cell>> = ncrs
            .iter()
            .map(|n| {
                let v = verdict_of(&n.key);
                let stories: Vec<String> = req_ncrs
                    .iter()
                    .filter(|(_, s)| s.contains(&n.key))
                    .map(|(k, _)| k.clone())
                    .collect();
                let detail = |name: &str| {
                    n.details
                        .iter()
                        .find(|(l, _)| l.eq_ignore_ascii_case(name))
                        .map(|(_, x)| x.clone())
                        .unwrap_or_default()
                };
                vec![
                    Cell::Key(n.key.clone()),
                    text(&n.summary),
                    text(&n.status),
                    text(&n.severity),
                    joined(&n.components),
                    text(n.resolved.get(..10).unwrap_or_default()),
                    joined(&linked_tests(n, &tests, &test_keys)),
                    joined(&stories),
                    text(if n.done {
                        status_label(v["status"].as_str().unwrap_or_default())
                    } else {
                        "Open"
                    }),
                    text(detail("Root cause")),
                    text(detail("Corrective action")),
                ]
            })
            .collect();

        let mut wb = Workbook::new();
        let browse = (!self.s.demo_mode && !self.s.jira_base_url.is_empty())
            .then_some(self.s.jira_base_url.as_str());
        let n = |x: usize| text(x.to_string());
        let covered = req_rows
            .iter()
            .filter(|r| matches!(r[8], Cell::Num(x) if x > 0.0))
            .count();
        let summary = vec![
            vec![text("Project"), text(project)],
            vec![
                text("Generated"),
                text(
                    jiff::ZonedDateTime::now()
                        .strftime("%Y-%m-%d %H:%M")
                        .to_string(),
                ),
            ],
            vec![
                text("Last analysis"),
                text(report["generated_at"].as_str().unwrap_or("never")),
            ],
            vec![text("Requirements"), n(reqs.len())],
            vec![text("Requirements with a test"), n(covered)],
            vec![text("Tests"), n(tests.len())],
            vec![text("Tests that may need updating"), n(stale_tests.len())],
            vec![text("NCRs"), n(ncrs.len())],
            vec![
                text("NCRs open"),
                n(ncrs.iter().filter(|x| !x.done).count()),
            ],
            vec![
                text("NCR verification checked"),
                text(verification["checked_at"].as_str().unwrap_or("never")),
            ],
        ];
        sheet(
            &mut wb,
            "Summary",
            &[("Item", 32.0), ("Value", 40.0)],
            &summary,
            None,
        )?;
        sheet(
            &mut wb,
            "Requirements",
            &[
                ("Key", 12.0),
                ("Type", 10.0),
                ("Summary", 50.0),
                ("Status", 14.0),
                ("Priority", 10.0),
                ("Components", 18.0),
                ("Fix versions", 14.0),
                ("Tests", 24.0),
                ("Test count", 10.0),
                ("Coverage group", 22.0),
                ("Coverage score", 12.0),
                ("NCRs", 18.0),
                ("Tests to update", 18.0),
            ],
            &req_rows,
            browse,
        )?;
        if !criteria_rows.is_empty() {
            sheet(
                &mut wb,
                "Acceptance criteria",
                &[
                    ("Requirement", 12.0),
                    ("Summary", 40.0),
                    ("Criterion", 70.0),
                    ("Coverage", 16.0),
                    ("Tests", 24.0),
                ],
                &criteria_rows,
                browse,
            )?;
        }
        sheet(
            &mut wb,
            "Tests",
            &[
                ("Key", 12.0),
                ("Summary", 55.0),
                ("Status", 14.0),
                ("Requirements", 24.0),
                ("NCRs", 18.0),
                ("Needs update", 12.0),
                ("Not linked", 11.0),
            ],
            &test_rows,
            browse,
        )?;
        sheet(
            &mut wb,
            "NCRs",
            &[
                ("Key", 12.0),
                ("Summary", 50.0),
                ("Status", 14.0),
                ("Severity", 10.0),
                ("Components", 18.0),
                ("Resolved", 11.0),
                ("Verification tests", 20.0),
                ("Related requirements", 20.0),
                ("Verification", 24.0),
                ("Root cause", 40.0),
                ("Corrective action", 40.0),
            ],
            &ncr_rows,
            browse,
        )?;
        Ok(wb.save_to_buffer()?)
    }
}
