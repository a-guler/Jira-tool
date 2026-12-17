//! Test case drafts as CSV and Excel, for review outside the tool or for importing into a test
//! management tool. The CSV has one row per step, grouped by a test ID (TCID), which is the
//! layout the Xray and Zephyr test case importers read; the test's fields are on its first row.
use anyhow::Result;
use rust_xlsxwriter::Workbook;

use crate::store::Draft;
use crate::traceability::{sheet, text, Cell};

const CSV_HEADER: [&str; 13] = [
    "TCID",
    "Summary",
    "Covers",
    "Priority",
    "Type",
    "Scenario",
    "Preconditions",
    "Status",
    "Jira key",
    "Step",
    "Action",
    "Data",
    "Expected result",
];

/// Only drafts with `status` ("all": every one).
pub fn select<'a>(drafts: &'a [Draft], status: &str) -> Vec<&'a Draft> {
    drafts
        .iter()
        .filter(|d| match status {
            "" | "all" => true,
            "open" => d.status == "draft" || d.status == "approved",
            s => d.status == s,
        })
        .collect()
}

/// One row per step; the test's own fields only on its first row.
fn step_rows(drafts: &[&Draft]) -> Vec<Vec<String>> {
    let mut rows = vec![];
    for (n, d) in drafts.iter().enumerate() {
        let t = &d.test;
        let id = (n + 1).to_string();
        // a test without steps still gets one row
        let steps: Vec<(String, String, String)> = if t.steps.is_empty() {
            vec![Default::default()]
        } else {
            t.steps
                .iter()
                .map(|s| (s.action.clone(), s.data.clone(), s.expected.clone()))
                .collect()
        };
        for (i, (action, data, expected)) in steps.into_iter().enumerate() {
            let first = i == 0;
            let f = |s: &str| if first { s.to_string() } else { String::new() };
            rows.push(vec![
                id.clone(),
                f(&t.title),
                f(&t.covers),
                f(&t.priority),
                f(&t.test_type),
                f(&t.scenario),
                f(&t.preconditions),
                f(&d.status),
                f(d.jira_key.as_deref().unwrap_or_default()),
                (i + 1).to_string(),
                action,
                data,
                expected,
            ]);
        }
    }
    rows
}

pub fn to_csv(drafts: &[&Draft]) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = vec![CSV_HEADER.join(",")];
    for r in step_rows(drafts) {
        out.push(r.iter().map(|c| q(c)).collect::<Vec<_>>().join(","));
    }
    out.join("\r\n") + "\r\n"
}

/// Sheet "Test cases" (one row per test, steps numbered in one cell) and sheet "Steps"
/// (the importer layout of the CSV).
pub fn to_xlsx(drafts: &[&Draft], browse: Option<&str>) -> Result<Vec<u8>> {
    let mut wb = Workbook::new();
    let tests: Vec<Vec<Cell>> = drafts
        .iter()
        .map(|d| {
            let t = &d.test;
            let steps = t
                .steps
                .iter()
                .enumerate()
                .map(|(i, s)| format!("{}. {} → {}", i + 1, s.action, s.expected))
                .collect::<Vec<_>>()
                .join("\n");
            vec![
                text(&t.title),
                Cell::Key(t.covers.clone()),
                text(&t.priority),
                text(&t.test_type),
                text(&t.scenario),
                text(&t.preconditions),
                text(steps),
                text(&d.status),
                d.jira_key.clone().map_or_else(|| text(""), Cell::Key),
                text(d.note.clone().unwrap_or_default()),
            ]
        })
        .collect();
    sheet(
        &mut wb,
        "Test cases",
        &[
            ("Title", 44.0),
            ("Covers", 11.0),
            ("Priority", 9.0),
            ("Type", 11.0),
            ("Scenario", 34.0),
            ("Preconditions", 30.0),
            ("Steps (action → expected)", 70.0),
            ("Status", 10.0),
            ("Jira key", 11.0),
            ("Note", 30.0),
        ],
        &tests,
        browse,
    )?;
    let widths = [
        6.0, 40.0, 11.0, 9.0, 11.0, 30.0, 28.0, 10.0, 11.0, 6.0, 44.0, 10.0, 44.0,
    ];
    let headers: Vec<(&str, f64)> = CSV_HEADER.iter().copied().zip(widths).collect();
    let steps: Vec<Vec<Cell>> = step_rows(drafts)
        .into_iter()
        .map(|r| r.into_iter().map(Cell::Text).collect())
        .collect();
    sheet(&mut wb, "Steps", &headers, &steps, browse)?;
    Ok(wb.save_to_buffer()?)
}
