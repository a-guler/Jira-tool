//! A product or project as an Excel workbook, and its part of the status report.
use std::collections::BTreeSet;

use anyhow::{anyhow, Result};
use serde_json::Value;

use super::views::World;
use super::{CHECK, COVERED, LATER, MISSING, OWN, PARTIAL, UNFINISHED};
use crate::traceability::{sheet, text, Cell};

pub fn state_words(status: &str) -> &'static str {
    match status {
        COVERED => "In the product",
        LATER => "Only in a later version",
        UNFINISHED => "Not finished in the product",
        PARTIAL => "Partly in the product",
        MISSING => "Not in the product",
        OWN => "Project-specific",
        CHECK => "To be checked",
        _ => "Not compared",
    }
}

pub fn kind_words(kind: &str) -> &'static str {
    match kind {
        "function" => "Function",
        "limit" => "Limit",
        "interface" => "Interface",
        "data" => "Data",
        "environment" => "Environment",
        _ => "",
    }
}

fn delta_words(state: &Value) -> &'static str {
    match state.as_str().unwrap_or("") {
        "open" => "Not implemented",
        "implemented" => "Implemented",
        "tested" => "Tested",
        _ => "",
    }
}

fn verified_words(v: &Value) -> &'static str {
    match v.as_str().unwrap_or("") {
        "passed" => "Passed",
        "failed" => "Failed",
        "not_run" => "Not fully run",
        "repeat" => "To be repeated",
        _ => "No test",
    }
}

fn rows_of(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn words(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}
fn list(v: &Value, f: impl Fn(&Value) -> String) -> Cell {
    let all: Vec<String> = rows_of(v).map(f).filter(|t| !t.is_empty()).collect();
    text(all.join("\n"))
}
fn number(v: &Value) -> Cell {
    v.as_f64().map_or(text(""), Cell::Num)
}
/// A Jira key as a link, a requirement's ID as text.
fn key(row: &Value) -> Cell {
    match row["jira"] == true {
        true => Cell::Key(words(&row["key"])),
        false => text(words(&row["key"])),
    }
}
fn key_and_text(v: &Value) -> String {
    format!("{} {}", words(&v["key"]), words(&v["text"]))
}

pub fn workbook(w: &World, id: &str, browse: Option<&str>) -> Result<Vec<u8>> {
    let item = w.map.item(id).ok_or_else(|| anyhow!("no item {id}"))?;
    let uses = w.map.relations.iter().any(|r| r.from == item.id);
    let mut wb = rust_xlsxwriter::Workbook::new();
    if uses {
        needs(&mut wb, &w.needs_view(id, None)?, browse)?;
    }
    let offered = w.map.relations.iter().any(|r| r.to == item.id);
    if offered || !uses {
        capabilities(&mut wb, &w.capabilities_view(id)?, browse)?;
    }
    Ok(wb.save_to_buffer()?)
}

fn needs(wb: &mut rust_xlsxwriter::Workbook, v: &Value, browse: Option<&str>) -> Result<()> {
    let mut summary: Vec<Vec<Cell>> = Vec::new();
    let mut count = |name: String, version: String, c: &Value| {
        let mut row = vec![text(name), text(version), number(&c["pct"])];
        row.extend(super::STATES.iter().map(|s| number(&c[*s])));
        summary.push(row);
    };
    count("All products".into(), String::new(), &v["counts"]);
    for p in rows_of(&v["products"]) {
        count(words(&p["name"]), words(&p["version"]), &p["counts"]);
    }
    let mut heads: Vec<(&str, f64)> =
        vec![("Product", 32.0), ("Version", 12.0), ("Provided %", 11.0)];
    heads.extend(super::STATES.iter().map(|s| (state_words(s), 15.0)));
    sheet(wb, "Summary", &heads, &summary, None)?;

    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for n in rows_of(&v["needs"]) {
        let best = &n["by"][0];
        rows.push(vec![
            text(words(&n["area"])),
            key(n),
            text(words(&n["text"])),
            text(state_words(n["status"].as_str().unwrap_or(""))),
            list(&n["by"], |b| match b["caps"].as_array() {
                Some(c) if !c.is_empty() => words(&b["name"]),
                _ => String::new(),
            }),
            text(
                rows_of(&n["by"])
                    .flat_map(|b| rows_of(&b["caps"]))
                    .map(key_and_text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            list(&n["by"], |b| words(&b["quote"])),
            match n["joint"].is_null() {
                false => text(words(&n["delta"])),
                true => list(&n["by"], |b| {
                    let from = match b["from_version"].as_str() {
                        Some(v) => format!("From version {v}. "),
                        None => String::new(),
                    };
                    format!("{from}{}", words(&b["delta"])).trim().to_string()
                }),
            },
            text(kind_words(n["kind"].as_str().unwrap_or(""))),
            text(delta_words(&n["state"])),
            text(
                match n["joint"].as_str().or(best["how"].as_str()).unwrap_or("") {
                    "ai" | "shared" => "AI",
                    "same" => "Same text",
                    "similarity" => "Not checked by the AI",
                    "unproven" => "AI, not shown by the product's text",
                    "manual" => "Decided manually",
                    _ => "",
                },
            ),
            number(&n["tests"]),
            number(&n["product_tests"]),
            text(verified_words(&n["verified"])),
            list(&n["failures"], |f| {
                format!("{} ({})", words(&f["key"]), words(&f["execution"]))
            }),
        ]);
    }
    sheet(
        wb,
        "Requirements and deltas",
        &[
            ("Part", 24.0),
            ("ID", 13.0),
            ("Requirement", 55.0),
            ("Status", 17.0),
            ("Product", 24.0),
            ("Capabilities", 48.0),
            ("Text that shows it", 40.0),
            ("Delta", 48.0),
            ("Delta type", 13.0),
            ("Delta status", 13.0),
            ("Decided by", 20.0),
            ("Own tests", 10.0),
            ("Product tests", 12.0),
            ("Result in the project", 18.0),
            ("Failed tests", 24.0),
        ],
        &rows,
        browse,
    )?;

    let s = &v["scope"];
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (what, list_of) in [
        ("Run the product's tests", "reuse"),
        ("Test the differences", "delta"),
        ("Test completely", "full"),
    ] {
        for n in rows_of(&s[list_of]) {
            rows.push(vec![
                text(what),
                key(n),
                text(words(&n["text"])),
                match rows_of(&n["together"]).count() {
                    0 => list(&n["delta"], words),
                    _ => text(format!(
                        "Provided by several products together ({}): test their interaction",
                        rows_of(&n["together"])
                            .map(words)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                },
                list(&n["product_tests"], words),
                list(&n["tests"], |t| {
                    format!("{} {}", words(&t["key"]), words(&t["summary"]))
                }),
            ]);
        }
    }
    sheet(
        wb,
        "Test scope",
        &[
            ("What to do", 25.0),
            ("ID", 13.0),
            ("Requirement", 55.0),
            ("Delta", 45.0),
            ("Product tests", 16.0),
            ("Own tests", 45.0),
        ],
        &rows,
        browse,
    )?;
    let ran = |v: &Value| match v["status"].as_str() {
        Some(s) => format!("{s} ({})", words(&v["execution"])),
        None => "Not run".to_string(),
    };
    let rows: Vec<Vec<Cell>> = rows_of(&s["tests"])
        .map(|t| {
            vec![
                Cell::Key(words(&t["key"])),
                text(words(&t["summary"])),
                list(&t["needs"], words),
                text(ran(&t["result"])),
                text(ran(&t["here"])),
            ]
        })
        .collect();
    sheet(
        wb,
        "Product tests to run",
        &[
            ("Test", 13.0),
            ("Summary", 55.0),
            ("Requirements", 18.0),
            ("Last result in the product", 26.0),
            ("Last result in the project", 26.0),
        ],
        &rows,
        browse,
    )
}

fn capabilities(wb: &mut rust_xlsxwriter::Workbook, v: &Value, browse: Option<&str>) -> Result<()> {
    let users: Vec<(String, String)> = rows_of(&v["users"])
        .map(|u| (words(&u["id"]), words(&u["name"])))
        .collect();
    let rows: Vec<Vec<Cell>> = rows_of(&v["capabilities"])
        .map(|c| {
            let mut row = vec![
                text(words(&c["area"])),
                key(c),
                text(words(&c["text"])),
                text(words(&c["status_jira"])),
                number(&c["tests"]),
                text(verified_words(&c["verified"])),
                list(&c["issues"], |t| words(&t["key"])),
                number(&c["used"]),
                number(&c["needs"]),
            ];
            row.extend(users.iter().map(|(id, _)| {
                text(match c["by"][id]["status"].as_str() {
                    Some(s) => state_words(s),
                    None => "",
                })
            }));
            row
        })
        .collect();
    let mut heads: Vec<(&str, f64)> = vec![
        ("Part", 24.0),
        ("ID", 13.0),
        ("Capability", 55.0),
        ("Status in Jira", 14.0),
        ("Tests", 8.0),
        ("Last result", 12.0),
        ("Open NCRs and bugs", 18.0),
        ("Used by", 9.0),
        ("Requirements", 13.0),
    ];
    heads.extend(users.iter().map(|(_, name)| (name.as_str(), 20.0)));
    sheet(wb, "Capabilities", &heads, &rows, browse)?;
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (n, g) in rows_of(&v["asks"]).enumerate() {
        for a in rows_of(&g["needs"]) {
            let mut row = vec![Cell::Num(n as f64 + 1.0), number(&g["projects"])];
            row.extend(asked(a));
            rows.push(row);
        }
    }
    sheet(wb, "Requested by projects", &ASKED, &rows, browse)?;
    conflicts(wb, &v["conflicts"], browse)
}

const ASKED: [(&str, f64); 9] = [
    ("No.", 6.0),
    ("Projects", 9.0),
    ("Project", 26.0),
    ("ID", 13.0),
    ("Requirement", 55.0),
    ("Status", 16.0),
    ("Delta", 48.0),
    ("Delta type", 13.0),
    ("Status in the project", 18.0),
];

/// A need of a project among those of others (`World::asked_row`).
fn asked(a: &Value) -> [Cell; 7] {
    [
        text(words(&a["name"])),
        key(a),
        text(words(&a["text"])),
        text(state_words(a["status"].as_str().unwrap_or(""))),
        text(words(&a["delta"])),
        text(a["kind"].as_str().map_or("", kind_words)),
        text(delta_words(&a["state"])),
    ]
}

/// The requests to a product that contradict each other, or that the strictest one meets.
fn conflicts(wb: &mut rust_xlsxwriter::Workbook, all: &Value, browse: Option<&str>) -> Result<()> {
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (n, c) in rows_of(all).enumerate() {
        let verdict = match c["verdict"].as_str() {
            Some("conflict") => "Conflict",
            _ => "Different values",
        };
        for a in rows_of(&c["needs"]) {
            let mut row = vec![
                Cell::Num(n as f64 + 1.0),
                text(words(&c["name"])),
                text(verdict),
                text(c["kind"].as_str().map_or("", kind_words)),
                text(words(&c["note"])),
            ];
            row.extend(asked(a).into_iter().take(5));
            rows.push(row);
        }
    }
    sheet(
        wb,
        "Conflicting requests",
        &[
            ("No.", 6.0),
            ("Product", 26.0),
            ("Result", 16.0),
            ("Type", 13.0),
            ("Difference", 55.0),
            ("Project", 26.0),
            ("ID", 13.0),
            ("Requirement", 55.0),
            ("Status", 16.0),
            ("Delta", 48.0),
        ],
        &rows,
        browse,
    )
}

/// What projects ask for, over all products (`World::requests_view`).
pub fn requests(v: &Value, browse: Option<&str>) -> Result<Vec<u8>> {
    let mut wb = rust_xlsxwriter::Workbook::new();
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for (n, g) in rows_of(&v["repeated"]).enumerate() {
        for a in rows_of(&g["needs"]) {
            let mut row = vec![Cell::Num(n as f64 + 1.0), number(&g["projects"])];
            row.extend(asked(a));
            row.push(list(&g["products"], |p| words(&p["name"])));
            rows.push(row);
        }
    }
    let mut heads = ASKED.to_vec();
    heads.push(("Products in use", 30.0));
    sheet(&mut wb, "Developed several times", &heads, &rows, browse)?;
    conflicts(&mut wb, &v["conflicts"], browse)?;
    Ok(wb.save_to_buffer()?)
}

/// What a family's variants have of a capability, in words.
pub fn family_words(state: &str) -> &'static str {
    match state {
        "common" => "In all variants",
        "differs" => "Differs between variants",
        "some" => "In some variants",
        "only" => "In one variant only",
        OWN => "Platform-specific",
        _ => "Not compared",
    }
}

/// The variants of a family side by side, and the tests of others each one could run.
pub fn family(w: &World, name: &str, browse: Option<&str>) -> Result<Vec<u8>> {
    let v = w.family_view(name)?;
    let variants: Vec<String> = rows_of(&v["variants"]).map(|i| words(&i["name"])).collect();
    let mut heads: Vec<(String, f64)> = vec![
        ("Part".into(), 22.0),
        ("Capability".into(), 50.0),
        ("Result".into(), 22.0),
    ];
    for n in &variants {
        heads.push((n.clone(), 40.0));
        heads.push((format!("{n}: last result"), 14.0));
    }
    heads.push(("Open NCRs, bugs and failed tests".into(), 26.0));
    let rows: Vec<Vec<Cell>> = rows_of(&v["rows"])
        .map(|r| {
            let mut row = vec![
                text(words(&r["area"])),
                text(words(&r["text"])),
                text(family_words(r["state"].as_str().unwrap_or(""))),
            ];
            for c in rows_of(&r["cells"]) {
                if c.is_null() {
                    row.extend([text("–"), text("")]);
                    continue;
                }
                row.push(list(&c["items"], |i| match words(&i["delta"]) {
                    d if d.is_empty() => key_and_text(i),
                    d => format!("{} ({d})", key_and_text(i)),
                }));
                row.push(text(verified_words(&c["verified"])));
            }
            row.push(list(&r["issues"], |t| words(&t["key"])));
            row
        })
        .collect();
    let mut wb = rust_xlsxwriter::Workbook::new();
    let heads: Vec<(&str, f64)> = heads.iter().map(|(h, w)| (h.as_str(), *w)).collect();
    sheet(&mut wb, "Variants", &heads, &rows, browse)?;
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for i in rows_of(&v["variants"]) {
        for t in rows_of(&i["take"]).filter_map(Value::as_str) {
            let summary = text(words(&v["tests"][t]));
            rows.push(vec![text(words(&i["name"])), Cell::Key(t.into()), summary]);
        }
    }
    let heads = [("Variant", 32.0), ("Test", 13.0), ("Summary", 60.0)];
    sheet(&mut wb, "Tests of other variants", &heads, &rows, browse)?;
    Ok(wb.save_to_buffer()?)
}

/// Which project uses how much of each group, of one product or (`id` empty) of all.
pub fn groups(w: &World, id: &str) -> Result<Vec<u8>> {
    let v = w.groups_view(id)?;
    let users: Vec<(String, String)> = rows_of(&v["users"])
        .map(|u| (words(&u["id"]), words(&u["name"])))
        .collect();
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for p in rows_of(&v["products"]) {
        for m in rows_of(&p["groups"]) {
            let name = match m["name"].as_str() {
                None | Some("") => "Not assigned".to_string(),
                Some(name) => name.to_string(),
            };
            let mut row = vec![text(words(&p["name"])), text(name), text(words(&m["what"]))];
            let figures = ["total", "used", "needs", "tested", "failed", "open"];
            row.extend(figures.map(|f| number(&m[f])));
            row.push(Cell::Num(m["by"].as_object().map_or(0, |b| b.len()) as f64));
            row.extend(users.iter().map(|(id, _)| number(&m["by"][id]["used"])));
            rows.push(row);
        }
    }
    let mut heads: Vec<(&str, f64)> = vec![
        ("Product", 28.0),
        ("Capability group", 28.0),
        ("Description", 50.0),
        ("Capabilities", 12.0),
        ("In use", 9.0),
        ("Requirements", 13.0),
        ("With a test", 11.0),
        ("Failed tests", 11.0),
        ("Open NCRs and bugs", 18.0),
        ("Projects", 9.0),
    ];
    heads.extend(users.iter().map(|(_, name)| (name.as_str(), 14.0)));
    let mut wb = rust_xlsxwriter::Workbook::new();
    sheet(&mut wb, "Capability groups", &heads, &rows, None)?;
    Ok(wb.save_to_buffer()?)
}

/// What changed in a project since a baseline (`Analyzer::since_baseline`).
pub fn changes(v: &Value, browse: Option<&str>) -> Result<Vec<u8>> {
    let mut wb = rust_xlsxwriter::Workbook::new();
    let (then, now) = (&v["then"], &v["now"]);
    let line = |name: &str, f: &str| vec![text(name), number(&then[f]), number(&now[f])];
    let summary = vec![
        line("Requirements", "total"),
        line("Provided by products (%)", "pct"),
        line("In the product", COVERED),
        line("Partly in the product", PARTIAL),
        line("Not in the product", MISSING),
        line("Open deltas", "open_deltas"),
        line("Tested successfully", "passed"),
        line("With a failed test", "failed"),
    ];
    let name = words(&v["baseline"]["name"]);
    let name: String = name.chars().take(40).collect();
    let heads = [("", 30.0), (name.as_str(), 20.0), ("Now", 12.0)];
    sheet(&mut wb, "Summary", &heads, &summary, None)?;
    let was = |r: &Value, f: &str, say: &dyn Fn(&Value) -> String| match r["was"][f].is_null() {
        true => text(""),
        false => text(say(&r["was"][f])),
    };
    let status = |s: &Value| state_words(s.as_str().unwrap_or("")).to_string();
    let rows: Vec<Vec<Cell>> = rows_of(&v["rows"])
        .map(|r| {
            let change = match r["change"].as_str().unwrap_or("") {
                "new" => "New",
                "removed" => "Removed",
                _ if r["reworded"] == true => "Text changed",
                _ => "Status changed",
            };
            vec![
                text(change),
                text(words(&r["area"])),
                key(r),
                text(words(&r["text"])),
                was(r, "text", &words),
                was(r, "status", &status),
                text(status(&r["status"])),
                was(r, "delta", &words),
                text(words(&r["delta"])),
                was(r, "state", &|s| delta_words(s).to_string()),
                text(delta_words(&r["state"])),
                was(r, "verified", &|s| verified_words(s).to_string()),
                text(verified_words(&r["verified"])),
            ]
        })
        .collect();
    let heads = [
        ("Change", 15.0),
        ("Area", 22.0),
        ("ID", 14.0),
        ("Requirement", 50.0),
        ("Earlier text", 50.0),
        ("Earlier result", 20.0),
        ("Result", 20.0),
        ("Earlier delta", 40.0),
        ("Delta", 40.0),
        ("Earlier delta status", 18.0),
        ("Delta status", 14.0),
        ("Earlier test result", 18.0),
        ("Test result", 14.0),
    ];
    sheet(&mut wb, "Changes", &heads, &rows, browse)?;
    Ok(wb.save_to_buffer()?)
}

/// The families in the status report.
fn families(w: &World, only: Option<&BTreeSet<String>>, out: &mut Vec<String>) {
    let about = |f: &super::family::Family| {
        only.is_none_or(|o| f.items.iter().filter(|i| o.contains(&i.id)).count() > 1)
    };
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let all: Vec<Value> = w
        .map
        .families()
        .iter()
        .filter(|f| about(f))
        .filter_map(|f| w.family_view(&f.name).ok())
        .collect();
    if all.is_empty() {
        return;
    }
    out.extend([
        String::new(),
        "| Family | Variants | In all variants | Differs | Only in some | Tested in some variants only |".into(),
        "| --- | --- | --- | --- | --- | --- |".into(),
    ]);
    for v in all {
        let n = |f: &str| v["counts"][f].as_u64().unwrap_or(0);
        let names: Vec<String> = rows_of(&v["variants"])
            .map(|i| cell(&words(&i["name"])))
            .collect();
        out.push(format!(
            "| {} | {} | {} | {} | {} | {} |",
            cell(&words(&v["name"])),
            names.join(", "),
            n("common"),
            n("differs"),
            n("some") + n("only"),
            n("take"),
        ));
    }
}

/// The section of the status report: how far products cover the projects, and what to look at.
/// Nothing when no relation is set. `only`: about these items.
pub fn markdown(w: &World, only: Option<&BTreeSet<String>>) -> Vec<String> {
    let about = |id: &str| only.is_none_or(|o| o.contains(id));
    let cell = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    let mut rows = Vec::new();
    for i in w.map.items.iter().filter(|i| about(&i.id)) {
        let used: Vec<String> = w
            .map
            .relations
            .iter()
            .filter(|r| r.from == i.id)
            .filter_map(|r| w.map.item(&r.to))
            .map(|p| cell(&p.name))
            .collect();
        if used.is_empty() {
            continue;
        }
        let Ok(v) = w.needs_view(&i.id, None) else {
            continue;
        };
        let n = |f: &str| v["counts"][f].as_u64().unwrap_or(0);
        let closed = rows_of(&v["needs"]).filter(|n| n["state"] == "tested");
        let open = (n(PARTIAL) + n(MISSING)).saturating_sub(closed.count() as u64);
        rows.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            cell(&i.name),
            used.join(", "),
            v["counts"]["pct"]
                .as_f64()
                .map_or("–".into(), |p| format!("{p:.0}%")),
            n(COVERED),
            n(PARTIAL) + n(LATER) + n(UNFINISHED),
            n(MISSING),
            open,
            n(CHECK),
            n(OWN),
            super::effort::hours(v["effort"]["minutes"].as_u64().unwrap_or(0)),
        ));
    }
    let title = || vec![String::new(), "## Products and projects".to_string()];
    if rows.is_empty() {
        let mut out = title();
        families(w, only, &mut out);
        return if out.len() > 2 { out } else { vec![] };
    }
    let mut out = title();
    out.extend([
        String::new(),
        "| Item | Built on | Provided by products | In the product | Partly | Not in the product | Open deltas | To be checked | Project-specific | Test effort left (estimate) |"
            .into(),
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into(),
    ]);
    out.extend(rows);
    families(w, only, &mut out);
    let hit = w.impact("");
    let list: Vec<String> = rows_of(&hit["products"])
        .filter_map(|p| {
            let n = |f: &str| p[f].as_u64().unwrap_or(0);
            let who: Vec<String> = p["projects"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(id, _)| about(id))
                .map(|(id, _)| w.map.item(id).map_or(id.clone(), |i| cell(&i.name)))
                .collect();
            if who.is_empty() {
                return None;
            }
            Some(format!(
                "| {} | {} | {} | {} | {} | {} |",
                cell(&words(&p["name"])),
                n("capabilities"),
                n("ncrs"),
                n("bugs"),
                n("failed"),
                who.join(", "),
            ))
        })
        .collect();
    if !list.is_empty() {
        out.extend([
            String::new(),
            "Open problems in products that affect projects:".into(),
            String::new(),
            "| Product | Affected capabilities | Open NCRs | Open bugs | Failed tests | Affected projects |".into(),
            "| --- | --- | --- | --- | --- | --- |".into(),
        ]);
        out.extend(list);
    }
    let conflicts = w.conflicts(&w.index());
    let named = |c: &&Value| {
        let mut all = rows_of(&c["needs"]);
        c["verdict"] == "conflict" && all.any(|n| about(n["item"].as_str().unwrap_or("")))
    };
    let list: Vec<String> = conflicts
        .iter()
        .filter(named)
        .map(|c| {
            let who: BTreeSet<String> = rows_of(&c["needs"])
                .filter(|n| n["named"] == true)
                .map(|n| cell(&words(&n["name"])))
                .collect();
            let who: Vec<String> = who.into_iter().collect();
            let note = cell(&words(&c["note"]));
            format!(
                "| {} | {} | {note} |",
                cell(&words(&c["name"])),
                who.join(", ")
            )
        })
        .collect();
    if !list.is_empty() {
        out.extend([
            String::new(),
            "Conflicting requests to products:".into(),
            String::new(),
            "| Product | Projects | Difference |".into(),
            "| --- | --- | --- |".into(),
        ]);
        out.extend(list);
    }
    out
}
