//! Release sign-off: is a release ready to ship from the testers' side? Exit criteria, what is
//! still open, a decision a tester signs, and the burndown of the release's test executions.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dates::{days_between, plus_days, Day};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::analyzer::Analyzer;
use crate::lead::{days_until, run_kind};
use crate::models::{Issue, TestRun};
use crate::release::{is_result, LastRun};
use crate::release_docs::{checks, Verified};
use crate::steps::Results;
use crate::story_state::Failed;
use crate::types::match_types;

/// The pass rate the release should reach (of the tests that ran), in percent.
pub const PASS_RATE_GOAL: f64 = 95.0;
/// Below this pass rate the suggestion is not to ship.
pub const PASS_RATE_FLOOR: f64 = 80.0;
/// The burndown shows at most this many days.
const MAX_DAYS: i64 = 180;
/// Decisions a tester can sign.
pub const DECISIONS: &[&str] = &["go", "go_with_risks", "no_go"];

/// One test execution's progress, for the burndown.
#[derive(Debug, Clone)]
pub struct ExecProgress {
    pub key: String,
    /// When it was created: it counts from then.
    pub start: Day,
    pub total: usize,
    /// Not run now.
    pub todo_now: usize,
    /// The test tool gives run dates (`done_on`); else `days` were recorded by this app.
    pub dated: bool,
    /// The day each run with a result got it.
    pub done_on: Vec<Day>,
    /// Recorded days: (day, to do).
    pub days: Vec<(Day, usize)>,
}

fn day(s: &str) -> Option<Day> {
    crate::dates::day(s)
}

/// Tests not run yet per day, from the first execution's start to the later of today and `end`,
/// and the plan: all of today's tests at the start, none at `end`.
pub fn burndown(execs: &[ExecProgress], end: Option<Day>, today: Day) -> Value {
    let Some(first) = execs.iter().map(|e| e.start).min() else {
        return json!({"points": [], "total": 0, "source": "none"});
    };
    let last = end.map_or(today, |e| e.max(today));
    let start = first.max(plus_days(last, -MAX_DAYS)).min(today);
    let total: usize = execs.iter().map(|e| e.total).sum();
    let left = |e: &ExecProgress, d: Day| -> Option<usize> {
        if d < e.start {
            return Some(0);
        }
        if d == today {
            return Some(e.todo_now);
        }
        if e.dated {
            let done = e.done_on.iter().filter(|x| **x <= d).count();
            Some(e.total.saturating_sub(done).max(e.todo_now))
        } else {
            e.days.iter().rev().find(|(x, _)| *x <= d).map(|(_, n)| *n)
        }
    };
    let span = end.map(|e| days_between(start, e));
    let mut points = vec![];
    let mut d = start;
    while d <= last {
        let remaining = (d <= today)
            .then(|| execs.iter().map(|e| left(e, d)).sum::<Option<usize>>())
            .flatten();
        let ideal = span.filter(|s| *s > 0).map(|s| {
            let gone = days_between(start, d).min(s) as f64 / s as f64;
            ((total as f64) * (1.0 - gone) * 10.0).round() / 10.0
        });
        points.push(json!({"day": d.to_string(), "remaining": remaining, "ideal": ideal}));
        d = plus_days(d, 1);
    }
    let dated = execs.iter().filter(|e| e.dated).count();
    json!({
        "points": points,
        "total": total,
        "start": start.to_string(),
        "end": end.map(|e| e.to_string()),
        "source": if dated == execs.len() { "dates" } else if dated == 0 { "readings" } else { "mixed" },
    })
}

/// The language of the sign-off document: Turkish when the output language is, else English.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Tr,
}

impl Lang {
    /// The document's language for the output language setting.
    pub fn of(output_language: &str) -> Self {
        if crate::analyzer::is_turkish(output_language) {
            Lang::Tr
        } else {
            Lang::En
        }
    }

    fn pick(self, en: &'static str, tr: &'static str) -> &'static str {
        match self {
            Lang::En => en,
            Lang::Tr => tr,
        }
    }
}

/// What the exit criteria are worked out from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub stories: usize,
    pub without_tests: usize,
    pub not_done: usize,
    pub executions: usize,
    pub tests: usize,
    pub not_run: usize,
    pub passed: usize,
    /// Tests with a result.
    pub ran: usize,
    pub critical: usize,
    pub ncrs: usize,
    pub stale: usize,
    /// Test executions whose results could not be read.
    pub unread: usize,
    /// The requirements of the specifications that count for the release, and the clauses of the
    /// standards. None: the project uses none, or the report is older than these checks.
    pub requirements: Option<Verified>,
    pub clauses: Option<Verified>,
}

impl Counts {
    /// The counts of a report, also of one kept with a sign-off.
    pub fn of(r: &Value) -> Self {
        let n = |v: &Value| v.as_u64().unwrap_or(0) as usize;
        let len = |v: &Value| v.as_array().map_or(0, |a| a.len());
        let bugs = |key: &str| {
            r["bugs"]
                .as_array()
                .map_or(0, |a| a.iter().filter(|b| b[key] == true).count())
        };
        let (st, t) = (&r["stories"], &r["tests"]);
        Counts {
            stories: n(&st["total"]),
            without_tests: len(&st["without_tests"]),
            not_done: n(&st["total"]).saturating_sub(n(&st["done"])),
            executions: len(&r["executions"]),
            tests: n(&t["total"]),
            not_run: n(&t["not_run"]),
            passed: n(&t["passed"]),
            ran: n(&t["passed"]) + n(&t["failed"]) + n(&t["other"]),
            critical: bugs("critical"),
            ncrs: bugs("ncr"),
            stale: len(&r["stale"]),
            unread: r["executions"]
                .as_array()
                .map_or(0, |a| a.iter().filter(|e| e["unread"] == true).count()),
            requirements: Verified::of(&r["documents"]["requirements"]),
            clauses: Verified::of(&r["documents"]["clauses"]),
        }
    }
}

/// The exit criteria: (id, met, advisory, text), in English.
#[allow(clippy::too_many_arguments)]
pub fn criteria(
    stories: usize,
    without_tests: usize,
    not_done: usize,
    executions: usize,
    tests: usize,
    not_run: usize,
    passed: usize,
    ran: usize,
    critical: usize,
    ncrs: usize,
    stale: usize,
) -> Vec<Value> {
    criteria_in(
        Lang::En,
        &Counts {
            stories,
            without_tests,
            not_done,
            executions,
            tests,
            not_run,
            passed,
            ran,
            critical,
            ncrs,
            stale,
            ..Default::default()
        },
    )
}

/// The exit criteria in a language.
pub fn criteria_in(lang: Lang, k: &Counts) -> Vec<Value> {
    let tr = lang == Lang::Tr;
    let c = |id: &str, ok: bool, advisory: bool, text: String| json!({"id": id, "ok": ok, "advisory": advisory, "text": text});
    let s = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let has = |n: usize| if n == 1 { "has" } else { "have" };
    let rate = (k.ran > 0).then(|| 100.0 * k.passed as f64 / k.ran as f64);
    // only when it happened: a test may have failed in an execution that could not be read
    let unread = (k.unread > 0).then(|| {
        c(
            "results",
            false,
            false,
            if tr {
                format!("{} test koşumunun sonuçları okunamadı", k.unread)
            } else {
                format!(
                    "The results of {} could not be read",
                    s(k.unread, "test execution", "test executions")
                )
            },
        )
    });
    let mut out = vec![
        c(
            "coverage",
            k.without_tests == 0,
            false,
            if k.stories == 0 {
                lang.pick("No stories in the release", "Sürümde hikâye yok")
                    .into()
            } else if k.without_tests == 0 {
                lang.pick("Every story has tests", "Her hikâyenin testi var")
                    .into()
            } else if tr {
                format!(
                    "{} hikâyeden {} tanesinin testi yok",
                    k.stories, k.without_tests
                )
            } else {
                format!(
                    "{} of {} {} no tests",
                    k.without_tests,
                    s(k.stories, "story", "stories"),
                    has(k.without_tests)
                )
            },
        ),
        c(
            "executed",
            k.executions > 0 && k.not_run == 0,
            false,
            if k.executions == 0 {
                lang.pick(
                    "No test execution for this release",
                    "Bu sürüm için test koşumu yok",
                )
                .into()
            } else if k.not_run == 0 && k.tests == 1 {
                lang.pick("The only test has run", "Tek test koşuldu")
                    .into()
            } else if k.not_run == 0 && tr {
                format!("{} testin hepsi koşuldu", k.tests)
            } else if k.not_run == 0 {
                format!("All {} tests have run", k.tests)
            } else if tr {
                format!("{} testten {} tanesi henüz koşulmadı", k.tests, k.not_run)
            } else {
                format!(
                    "{} of {} {} not run yet",
                    k.not_run,
                    s(k.tests, "test", "tests"),
                    has(k.not_run)
                )
            },
        ),
        c(
            "pass_rate",
            rate.is_some_and(|r| r >= PASS_RATE_GOAL),
            false,
            match rate {
                Some(r) if tr => format!("Başarı oranı %{} (hedef %{})", r.round(), PASS_RATE_GOAL),
                Some(r) => format!("Pass rate {}% (goal {}%)", r.round(), PASS_RATE_GOAL),
                None => lang
                    .pick("No test results yet", "Henüz test sonucu yok")
                    .into(),
            },
        ),
        c(
            "critical_bugs",
            k.critical == 0,
            false,
            if k.critical == 0 {
                lang.pick(
                    "No critical NCR or bug is open",
                    "Açık kritik hata veya NCR yok",
                )
                .into()
            } else if tr {
                format!("{} açık kritik hata veya NCR", k.critical)
            } else {
                format!(
                    "{} open {}",
                    k.critical,
                    if k.critical == 1 {
                        "critical NCR or bug"
                    } else {
                        "critical NCRs or bugs"
                    }
                )
            },
        ),
        c(
            "ncrs",
            k.ncrs == 0,
            false,
            if k.ncrs == 0 {
                lang.pick("No open NCRs in the release", "Sürümde açık NCR yok")
                    .into()
            } else if tr {
                format!("Sürümde {} açık NCR", k.ncrs)
            } else {
                format!(
                    "{} open {} in the release",
                    k.ncrs,
                    if k.ncrs == 1 { "NCR" } else { "NCRs" }
                )
            },
        ),
        c(
            "done",
            k.not_done == 0,
            true,
            if k.not_done == 0 {
                lang.pick("All stories are done", "Tüm hikâyeler bitti")
                    .into()
            } else if tr {
                format!("{} hikâye henüz bitmedi", k.not_done)
            } else {
                format!("{} not done yet", s(k.not_done, "story is", "stories are"))
            },
        ),
        c(
            "stale",
            k.stale == 0,
            true,
            if k.stale == 0 {
                lang.pick(
                    "No test is awaiting review after a story change",
                    "Hikâyesi değiştiği için kontrol bekleyen test yok",
                )
                .into()
            } else if tr {
                format!("Kontrol edilecek {} test: hikâyesi değişti", k.stale)
            } else {
                format!(
                    "{} to check: {} story changed",
                    s(k.stale, "test", "tests"),
                    if k.stale == 1 { "its" } else { "their" }
                )
            },
        ),
    ];
    out.extend(unread);
    out.extend(checks(lang, k.requirements, k.clauses));
    out
}

/// The suggested decision: no go with open critical NCRs or bugs, without results (or when an execution's
/// results could not be read) or below the floor;
/// go when every (not advisory) criterion is met; else go with known risks.
pub fn decide(criteria: &[Value], passed: usize, ran: usize, executions: usize) -> &'static str {
    let met = |id: &str| criteria.iter().any(|c| c["id"] == id && c["ok"] == true);
    let rate = (ran > 0).then(|| 100.0 * passed as f64 / ran as f64);
    let unread = criteria.iter().any(|c| c["id"] == "results");
    if unread
        || !met("critical_bugs")
        || executions == 0
        || rate.is_none_or(|r| r < PASS_RATE_FLOOR)
    {
        "no_go"
    } else if criteria
        .iter()
        .all(|c| c["advisory"] == true || c["ok"] == true)
    {
        "go"
    } else {
        "go_with_risks"
    }
}

/// How a decision reads in the report.
pub fn decision_text(d: &str, lang: Lang) -> &'static str {
    match d {
        "go" => lang.pick("Go", "Yayına çıkabilir"),
        "go_with_risks" => lang.pick("Go with known risks", "Bilinen risklerle yayına çıkabilir"),
        "no_go" => lang.pick("No go", "Yayına çıkamaz"),
        _ => lang.pick("Not decided", "Karar verilmedi"),
    }
}

/// Why a release is not ready, the worst first: at most three reasons, each a part of a sentence.
pub fn why(lang: Lang, r: &Value) -> Vec<String> {
    let k = Counts::of(r);
    let tr = lang == Lang::Tr;
    let s = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let failed = r["tests"]["failed"].as_u64().unwrap_or(0) as usize;
    let ncrs = r["bugs"].as_array().into_iter().flatten();
    let ncrs = ncrs.filter(|b| b["ncr"] == true && b["critical"] != true);
    let ncrs = ncrs.count();
    let rate_met = k.ran > 0 && 100.0 * k.passed as f64 / k.ran as f64 >= PASS_RATE_GOAL;
    let failed = if rate_met { 0 } else { failed };
    // the same failure is not told twice
    let bad = |v: Option<Verified>| v.filter(|_| failed == 0).map_or(0, |v| v.failed);
    let (reqs, clauses) = (bad(k.requirements), bad(k.clauses));
    let mut out = vec![];
    let mut say = |n: usize, en: String, now: String| {
        if n > 0 {
            out.push(if tr { now } else { en });
        }
    };
    say(
        usize::from(k.executions == 0),
        "no test run exists for it".into(),
        "bu sürüm için test koşumu yok".into(),
    );
    say(
        k.critical,
        s(
            k.critical,
            "critical NCR or bug is open",
            "critical NCRs or bugs are open",
        ),
        format!("{} kritik NCR veya hata açık", k.critical),
    );
    say(
        k.unread,
        format!(
            "the results of {} could not be read",
            s(k.unread, "test run", "test runs")
        ),
        format!("{} test koşumunun sonuçları okunamadı", k.unread),
    );
    say(
        failed,
        s(failed, "test failed", "tests failed"),
        format!("{failed} test başarısız"),
    );
    say(
        reqs,
        format!(
            "the tests of {} failed",
            s(reqs, "requirement", "requirements")
        ),
        format!("{reqs} gereksinimin testi başarısız"),
    );
    say(
        clauses,
        format!(
            "the tests of {} failed",
            s(clauses, "clause of a standard", "clauses of standards")
        ),
        format!("{clauses} standart maddesinin testi başarısız"),
    );
    say(
        k.without_tests,
        s(k.without_tests, "story has no test", "stories have no test"),
        format!("{} hikâyenin testi yok", k.without_tests),
    );
    say(
        if k.executions > 0 { k.not_run } else { 0 },
        s(k.not_run, "test has not run yet", "tests have not run yet"),
        format!("{} test henüz koşulmadı", k.not_run),
    );
    say(
        if k.critical > 0 { 0 } else { ncrs },
        s(ncrs, "NCR is open", "NCRs are open"),
        format!("{ncrs} NCR açık"),
    );
    if out.is_empty() {
        out.push(
            lang.pick("no test has a result yet", "henüz hiçbir testin sonucu yok")
                .into(),
        );
    }
    out.truncate(3);
    out
}

/// What a release that is ready leaves open: requirements and clauses that are not verified yet.
pub fn still_open(lang: Lang, r: &Value) -> Vec<String> {
    let k = Counts::of(r);
    let s = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let open = |v: Option<Verified>| v.map_or(0, |v| v.open());
    let (reqs, clauses) = (open(k.requirements), open(k.clauses));
    let mut out = vec![];
    if reqs > 0 {
        out.push(match lang {
            Lang::En => s(
                reqs,
                "requirement is not verified yet",
                "requirements are not verified yet",
            ),
            Lang::Tr => format!("{reqs} gereksinim henüz doğrulanmadı"),
        });
    }
    if clauses > 0 {
        out.push(match lang {
            Lang::En => s(
                clauses,
                "clause of a standard is not verified yet",
                "clauses of standards are not verified yet",
            ),
            Lang::Tr => format!("{clauses} standart maddesi henüz doğrulanmadı"),
        });
    }
    out
}

/// These parts as one sentence.
pub fn sentence(lang: Lang, parts: &[String]) -> String {
    let and = lang.pick(" and ", " ve ");
    let text = match parts {
        [] => return String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{}{and}{last}", first.join(", ")),
    };
    let mut c = text.chars();
    let first = match c.next() {
        Some('i') if lang == Lang::Tr => "İ".to_string(),
        Some(f) => f.to_uppercase().collect(),
        None => String::new(),
    };
    format!("{first}{}.", c.as_str())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Fmt {
    Markdown,
    /// Jira wiki markup, for a comment on Jira Data Center / Server.
    Wiki,
}

fn cell(s: &str) -> String {
    s.replace('|', "/").replace(['\n', '\r'], " ")
}

fn table(f: Fmt, head: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    match f {
        Fmt::Markdown => {
            out.push_str(&format!("| {} |\n", head.join(" | ")));
            out.push_str(&format!("|{}\n", "---|".repeat(head.len())));
            for r in rows {
                let r: Vec<String> = r.iter().map(|c| cell(c)).collect();
                out.push_str(&format!("| {} |\n", r.join(" | ")));
            }
        }
        Fmt::Wiki => {
            let head: Vec<&str> = head
                .iter()
                .map(|h| if h.is_empty() { " " } else { *h })
                .collect();
            out.push_str(&format!("||{}||\n", head.join("||")));
            for r in rows {
                let r: Vec<String> = r
                    .iter()
                    .map(|c| if c.is_empty() { " ".into() } else { cell(c) })
                    .collect();
                out.push_str(&format!("|{}|\n", r.join("|")));
            }
        }
    }
    out
}

/// The part of the report about the specifications and standards: figures per document, and what
/// failed by its number. Their texts stay in the app.
fn documents(f: Fmt, lang: Lang, docs: &Value) -> String {
    let t = |en: &'static str, tr: &'static str| lang.pick(en, tr);
    let list: Vec<&Value> = docs["list"].as_array().into_iter().flatten().collect();
    if list.is_empty() {
        return String::new();
    }
    let n = |v: &Value| v.as_u64().unwrap_or(0).to_string();
    let title = t("Requirements and standards", "Gereksinimler ve standartlar");
    let mut out = match f {
        Fmt::Markdown => format!("## {title}\n\n"),
        Fmt::Wiki => format!("h2. {title}\n"),
    };
    let row = |d: &&Value| {
        let bad = d["bad"].as_array().into_iter().flatten().map(|b| {
            let keys = b["tests"].as_array().into_iter().flatten();
            let keys: Vec<&str> = keys.filter_map(|t| t["key"].as_str()).collect();
            let id = b["id"].as_str().unwrap_or("–");
            match keys.is_empty() {
                true => id.to_string(),
                false => format!("{id} ({})", keys.join(", ")),
            }
        });
        let bad: Vec<String> = bad.collect();
        let out = d["out"] == true;
        let count = |k: &str| if out { "–".into() } else { n(&d[k]) };
        let note = match (out, d["without_story"].as_u64().unwrap_or(0)) {
            (true, _) => t(
                "does not count for this release",
                "bu sürüm için sayılmıyor",
            )
            .into(),
            (_, 0) => bad.join("; "),
            (_, w) => {
                let w = match lang {
                    Lang::Tr => format!("hikâyesi olmayan: {w}"),
                    Lang::En => format!("without a story: {w}"),
                };
                bad.iter()
                    .cloned()
                    .chain([w])
                    .collect::<Vec<_>>()
                    .join("; ")
            }
        };
        vec![
            d["name"].as_str().unwrap_or_default().to_string(),
            count("total"),
            count("passed"),
            count("failed"),
            count("open"),
            note,
        ]
    };
    let rows: Vec<Vec<String>> = list.iter().map(row).collect();
    out.push_str(&table(
        f,
        &[
            t("Document", "Belge"),
            t("Counted", "Sayılan"),
            t("Passed", "Başarılı"),
            t("Failed", "Başarısız"),
            t("Not verified yet", "Henüz doğrulanmadı"),
            t("Note", "Not"),
        ],
        &rows,
    ));
    out.push('\n');
    out.push_str(t(
        "A requirement counts when one of its stories is in the release; the clauses of a standard count for every release.\n\n",
        "Bir gereksinim, hikâyelerinden biri sürümdeyse sayılır; bir standardın maddeleri her sürüm için sayılır.\n\n",
    ));
    out
}

/// The report as a document: Markdown, or Jira wiki markup for a comment; in English or Turkish.
pub fn render(r: &Value, signed: Option<&Value>, f: Fmt, lang: Lang) -> String {
    let t = |en: &'static str, tr: &'static str| lang.pick(en, tr);
    let tr = lang == Lang::Tr;
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let h = |level: usize, t: &str| match f {
        Fmt::Markdown => format!("{} {t}\n\n", "#".repeat(level)),
        Fmt::Wiki => format!("h{level}. {t}\n"),
    };
    let b = |t: &str| match f {
        Fmt::Markdown => format!("**{t}**"),
        Fmt::Wiki => format!("*{t}*"),
    };
    let icon = |ok: bool| match (f, ok) {
        (Fmt::Markdown, true) => "✅",
        (Fmt::Markdown, false) => "❌",
        (Fmt::Wiki, true) => "(/)",
        (Fmt::Wiki, false) => "(x)",
    };
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let decision = |v: &Value| decision_text(&s(v), lang);
    let mut out = h(
        1,
        &format!(
            "{}: {} {}",
            t("Test sign-off", "Test onayı"),
            s(&r["project"]),
            s(&r["version"])
        ),
    );
    let date = s(&r["release_date"]);
    out.push_str(&format!(
        "{}: {} · {} {}\n\n",
        t("Release date", "Yayın tarihi"),
        if date.is_empty() {
            t("not set", "belirtilmemiş").into()
        } else {
            date
        },
        t("Report of", "Rapor tarihi:"),
        s(&r["read_at"]).get(..10).unwrap_or_default()
    ));
    match signed {
        Some(so) => {
            let (by, on) = (
                s(&so["signed_by"]),
                s(&so["signed_at"])
                    .get(..10)
                    .unwrap_or_default()
                    .to_string(),
            );
            let line = if tr {
                format!("onaylayan: {by}, tarih: {on}")
            } else {
                format!("signed off by {by} on {on}")
            };
            out.push_str(&format!(
                "{} — {line}\n\n",
                b(&format!(
                    "{}: {}",
                    t("Decision", "Karar"),
                    decision(&so["decision"])
                ))
            ))
        }
        None => out.push_str(&format!(
            "{} ({})\n\n",
            b(&format!(
                "{}: {}",
                t("Suggested decision", "Önerilen karar"),
                decision(&r["suggested"])
            )),
            t("not signed off yet", "henüz onaylanmadı")
        )),
    }
    // the criteria's texts are kept in English: worked out again in the document's language
    let texts: HashMap<String, String> = if tr {
        criteria_in(lang, &Counts::of(r))
            .iter()
            .map(|c| (s(&c["id"]), s(&c["text"])))
            .collect()
    } else {
        HashMap::new()
    };
    out.push_str(&h(2, t("Exit criteria", "Çıkış kriterleri")));
    let rows: Vec<Vec<String>> = list(&r["criteria"])
        .iter()
        .map(|c| {
            vec![
                icon(c["ok"] == true).to_string(),
                format!(
                    "{}{}",
                    texts
                        .get(&s(&c["id"]))
                        .cloned()
                        .unwrap_or_else(|| s(&c["text"])),
                    if c["advisory"] == true {
                        t(" (advisory)", " (tavsiye niteliğinde)")
                    } else {
                        ""
                    }
                ),
            ]
        })
        .collect();
    out.push_str(&table(f, &["", t("Criterion", "Kriter")], &rows));
    out.push('\n');
    let ts = &r["tests"];
    out.push_str(&h(2, t("Summary", "Özet")));
    let st = &r["stories"];
    let without = list(&st["without_tests"]);
    out.push_str(&if tr {
        format!(
            "- Hikâyeler: {} ({} tanesi bitti), {} tanesinin testi yok\n",
            n(&st["total"]),
            n(&st["done"]),
            without.len()
        )
    } else {
        format!(
            "- Stories: {} ({} done), {} without a test\n",
            n(&st["total"]),
            n(&st["done"]),
            without.len()
        )
    });
    let execs = list(&r["executions"]);
    let rate = ts["pass_rate"].as_f64().map(|p| p.round());
    out.push_str(&if tr {
        format!(
            "- Testler: {} ({} test koşumu): {} başarılı, {} başarısız, {} koşulmadı{}\n",
            n(&ts["total"]),
            execs.len(),
            n(&ts["passed"]),
            n(&ts["failed"]),
            n(&ts["not_run"]),
            rate.map(|p| format!(" (başarı oranı %{p})"))
                .unwrap_or_default()
        )
    } else {
        format!(
            "- Tests: {} ({} {}): {} passed, {} failed, {} not run{}\n",
            n(&ts["total"]),
            execs.len(),
            if execs.len() == 1 {
                "test execution"
            } else {
                "test executions"
            },
            n(&ts["passed"]),
            n(&ts["failed"]),
            n(&ts["not_run"]),
            rate.map(|p| format!(" (pass rate {p}%)"))
                .unwrap_or_default()
        )
    });
    let bugs = list(&r["bugs"]);
    out.push_str(&format!(
        "- {}: {} ({} {})\n\n",
        t("Open NCRs and bugs", "Açık hatalar ve NCR'ler"),
        bugs.len(),
        bugs.iter().filter(|x| x["critical"] == true).count(),
        t("critical", "kritik")
    ));
    out.push_str(&documents(f, lang, &r["documents"]));
    if let Some(so) = signed {
        let notes = s(&so["notes"]);
        if !notes.trim().is_empty() {
            out.push_str(&h(
                2,
                t(
                    "Known issues and accepted risks",
                    "Bilinen sorunlar ve kabul edilen riskler",
                ),
            ));
            out.push_str(notes.trim());
            out.push_str("\n\n");
        }
    }
    let (summary, execution) = (t("Summary", "Özet"), t("Execution", "Koşum"));
    let failing = list(&r["failing"]);
    if !failing.is_empty() {
        out.push_str(&h(
            2,
            &format!(
                "{} ({})",
                t("Failing tests", "Başarısız testler"),
                failing.len()
            ),
        ));
        let rows: Vec<Vec<String>> = failing
            .iter()
            .map(|x| {
                vec![
                    s(&x["test"]),
                    s(&x["summary"]),
                    s(&x["execution"]),
                    list(&x["bugs"])
                        .iter()
                        .map(|b| s(&b["key"]))
                        .collect::<Vec<_>>()
                        .join(", "),
                ]
            })
            .collect();
        out.push_str(&table(
            f,
            &["Test", summary, execution, t("Bugs", "Hatalar")],
            &rows,
        ));
        out.push('\n');
    }
    let not_run = list(&r["not_run"]);
    if !not_run.is_empty() {
        out.push_str(&h(
            2,
            &format!(
                "{} ({})",
                t("Not run yet", "Henüz koşulmayanlar"),
                not_run.len()
            ),
        ));
        let rows: Vec<Vec<String>> = not_run
            .iter()
            .map(|x| vec![s(&x["test"]), s(&x["summary"]), s(&x["execution"])])
            .collect();
        out.push_str(&table(f, &["Test", summary, execution], &rows));
        out.push('\n');
    }
    if !bugs.is_empty() {
        out.push_str(&h(
            2,
            &format!(
                "{} ({})",
                t("Open NCRs and bugs", "Açık hatalar ve NCR'ler"),
                bugs.len()
            ),
        ));
        let rows: Vec<Vec<String>> = bugs
            .iter()
            .map(|x| {
                vec![
                    s(&x["key"]),
                    s(&x["summary"]),
                    s(&x["type"]),
                    s(&x["severity"]),
                    s(&x["priority"]),
                    s(&x["status"]),
                ]
            })
            .collect();
        out.push_str(&table(
            f,
            &[
                t("Key", "Anahtar"),
                summary,
                t("Type", "Tür"),
                t("Severity", "Önem derecesi"),
                t("Priority", "Öncelik"),
                t("Status", "Durum"),
            ],
            &rows,
        ));
        out.push('\n');
    }
    if !without.is_empty() {
        out.push_str(&h(
            2,
            &format!(
                "{} ({})",
                t("Stories without a test", "Testi olmayan hikâyeler"),
                without.len()
            ),
        ));
        let rows: Vec<Vec<String>> = without
            .iter()
            .map(|x| vec![s(&x["key"]), s(&x["summary"]), s(&x["status"])])
            .collect();
        out.push_str(&table(
            f,
            &[t("Story", "Hikâye"), summary, t("Status", "Durum")],
            &rows,
        ));
        out.push('\n');
    }
    if !execs.is_empty() {
        out.push_str(&h(2, t("Test executions", "Test koşumları")));
        let rows: Vec<Vec<String>> = execs
            .iter()
            .map(|x| {
                let unread = x["unread"] == true;
                let count = |k: &str| match unread {
                    true => t("not read", "okunamadı").to_string(),
                    false => n(&x[k]).to_string(),
                };
                vec![
                    s(&x["key"]),
                    s(&x["summary"]),
                    count("pass"),
                    count("fail"),
                    count("todo"),
                ]
            })
            .collect();
        out.push_str(&table(
            f,
            &[
                execution,
                summary,
                t("Passed", "Başarılı"),
                t("Failed", "Başarısız"),
                t("Not run", "Koşulmadı"),
            ],
            &rows,
        ));
        out.push('\n');
    }
    match signed {
        Some(so) => {
            let (by, at, d) = (
                s(&so["signed_by"]),
                s(&so["signed_at"])
                    .get(..16)
                    .unwrap_or_default()
                    .replace('T', " "),
                decision(&so["decision"]),
            );
            out.push_str(&if tr {
                format!("Onaylayan: {by}, tarih: {at}, karar: {d}\n")
            } else {
                format!("Signed off by {by} on {at}: {d}\n")
            })
        }
        None => out.push_str(t(
            "Signed off by: ____________   Date: ____________\n",
            "Onaylayan: ____________   Tarih: ____________\n",
        )),
    }
    let footer = t(
        "_Prepared with Jira Test Assistant._",
        "_Jira Test Assistant ile hazırlandı._",
    );
    out.push_str(&match f {
        Fmt::Markdown => format!("\n{footer}\n"),
        Fmt::Wiki => format!("\n{footer}"),
    });
    out
}

/// A sign-off report in numbers, for comparing releases. A number that is not known is null.
pub fn in_numbers(r: &Value) -> Value {
    let len = |v: &Value| v.as_array().map_or(0, Vec::len) as u64;
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let pct =
        |part: u64, all: u64| (all > 0).then(|| (1000.0 * part as f64 / all as f64).round() / 10.0);
    let (st, t) = (&r["stories"], &r["tests"]);
    let stories = n(&st["total"]);
    let with_tests = stories - len(&st["without_tests"]).min(stories);
    let ran = n(&t["total"]) - n(&t["not_run"]).min(n(&t["total"]));
    let unread = r["executions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["unread"] == true)
        .count();
    json!({
        "version": r["version"], "release_date": r["release_date"], "released": r["released"],
        "days_left": r["days_left"],
        "stories": stories, "stories_done": st["done"], "stories_with_tests": with_tests,
        "stories_done_pct": pct(n(&st["done"]), stories),
        "coverage_pct": pct(with_tests, stories),
        "coverage_score": st["coverage_score"],
        "executions": len(&r["executions"]), "executions_unread": unread,
        "tests": t["total"], "tests_run": ran, "tests_run_pct": pct(ran, n(&t["total"])),
        "failed": t["failed"], "pass_rate": t["pass_rate"],
        "found": r["found"],
        "suggested": r["suggested"],
        "signed": r["signoffs"][0]["decision"], "signed_by": r["signoffs"][0]["signed_by"],
    })
}

/// The open releases of the project after this one, by date; those without a date come last.
fn later(
    versions: &[crate::models::Version],
    v: &crate::models::Version,
    today: Day,
) -> Vec<Value> {
    let from = day(&v.release_date).unwrap_or(today);
    let open = versions.iter().filter(|x| !x.released && x.name != v.name);
    let mut out: Vec<(Option<Day>, &crate::models::Version)> =
        open.map(|x| (day(&x.release_date), x)).collect();
    out.retain(|(d, _)| d.is_none_or(|d| d >= from));
    out.sort_by_key(|(d, _)| (d.is_none(), *d));
    out.iter()
        .take(20)
        .map(|(_, x)| {
            json!({"version": x.name, "release_date": x.release_date,
                   "days_left": days_until(&x.release_date, today)})
        })
        .collect()
}

/// The report of a release without its checks, its stories, and the last result of each test
/// (status, execution).
type ReleaseFacts = (Value, BTreeSet<String>, BTreeMap<String, (String, String)>);

impl Analyzer {
    /// An execution's progress: run dates from the test tool, else the days this app recorded.
    /// The tests of these test plans. The executions of the plans that carry no version are added
    /// to `execs`: they are of the release as its plan is.
    pub async fn planned(
        &self,
        plans: &[&Issue],
        version: &str,
        execs: &mut Vec<Issue>,
    ) -> Vec<String> {
        let (mut tests, mut more) = (vec![], BTreeSet::new());
        for p in plans {
            let (of, runs) = tokio::join!(
                self.jira.plan_tests(&p.key),
                self.jira.plan_executions(&p.key)
            );
            match of {
                Ok(l) => tests.extend(l.into_iter().flatten()),
                Err(e) => tracing::warn!("tests of plan {} not read: {e:#}", p.key),
            }
            match runs {
                Ok(l) => more.extend(l.into_iter().flatten()),
                Err(e) => tracing::warn!("executions of plan {} not read: {e:#}", p.key),
            }
        }
        more.retain(|k| !execs.iter().any(|e| &e.key == k));
        let more: Vec<String> = more.into_iter().take(200).collect();
        for some in more.chunks(100) {
            let jql = format!("key in ({})", some.join(", "));
            match self.jira.search(&jql, some.len()).await {
                Ok(l) => execs.extend(l.into_iter().filter(|e| {
                    let of = e.release_versions();
                    of.is_empty() || of.iter().any(|v| v == version)
                })),
                Err(e) => tracing::warn!("executions of the plans not read: {e:#}"),
            }
        }
        tests
    }

    async fn exec_progress(&self, project: &str, exec: &Issue, runs: &[TestRun]) -> ExecProgress {
        let today = crate::dates::today();
        let todo_now = runs.iter().filter(|r| !is_result(&r.status)).count();
        let start = day(&exec.created).unwrap_or(today);
        let dates = match self.jira.run_dates(&exec.key).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("run dates of {} not read: {e:#}", exec.key);
                None
            }
        };
        let with_result: BTreeSet<&str> = runs
            .iter()
            .filter(|r| is_result(&r.status))
            .map(|r| r.test.as_str())
            .collect();
        // dates are only of use when most results have one
        if let Some(d) = dates.filter(|d| d.len() * 2 >= with_result.len()) {
            let done_on: Vec<Day> = d
                .iter()
                .filter(|(t, _)| with_result.contains(t.as_str()))
                .filter_map(|(_, x)| day(x))
                .collect();
            return ExecProgress {
                key: exec.key.clone(),
                start,
                total: runs.len(),
                todo_now,
                dated: true,
                done_on,
                days: vec![],
            };
        }
        let days = self
            .store
            .run_days(project, &exec.key)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(d, _, todo, _, _)| Some((day(&d)?, todo)))
            .collect();
        ExecProgress {
            key: exec.key.clone(),
            start,
            total: runs.len(),
            todo_now,
            dated: false,
            done_on: vec![],
            days,
        }
    }

    /// The burndown of one test execution, to its due date (else its release's date).
    pub async fn execution_burndown(&self, project: &str, key: &str, today: Day) -> Result<Value> {
        let exec = self
            .jira
            .search(&format!("key in ({key})"), 1)
            .await?
            .into_iter()
            .find(|i| i.key.eq_ignore_ascii_case(key))
            .ok_or_else(|| anyhow!("{key} was not found in Jira"))?;
        let Some(runs) = self.jira.execution_runs(&exec.key).await? else {
            return Ok(json!({"points": [], "total": 0, "source": "none",
                "note": "Results are read from Xray: without them there is no burndown."}));
        };
        let p = self.exec_progress(project, &exec, &runs).await;
        let versions = self.jira.versions(project).await.unwrap_or_default();
        let release = crate::lead::release_of(&exec, &versions, false);
        let mine = crate::lead::plan_dates(&self.store);
        let target = crate::lead::target_date(
            &exec.due_date,
            &exec.end_date,
            mine.get(&exec.key).map(String::as_str).unwrap_or(""),
            release,
        );
        let mut b = burndown(&[p], target.as_ref().and_then(|t| day(&t.0)), today);
        b["key"] = json!(exec.key);
        Ok(b)
    }

    /// The sign-off report of a release: exit criteria, the suggested decision, what is open,
    /// the burndown of its executions, and its earlier sign-offs. None: no such version.
    pub async fn signoff_report(
        &self,
        project: &str,
        version: &str,
        today: Day,
    ) -> Result<Option<Value>> {
        let tests = self.document_tests(project, today)?;
        let docs = self.results_of(project, &tests);
        self.signoff_with(project, version, today, docs).await
    }

    /// [`Self::signoff_report`] with the last results of the tests of the project's documents,
    /// which are read beside it or were kept.
    pub async fn signoff_with(
        &self,
        project: &str,
        version: &str,
        today: Day,
        docs: impl std::future::Future<Output = Results>,
    ) -> Result<Option<Value>> {
        let (facts, mut docs) = tokio::join!(self.release_facts(project, version, today), docs);
        let Some((mut r, stories, latest)) = facts? else {
            return Ok(None);
        };
        // a result of the release that is not among the last ones of the project
        for (test, (status, execution)) in latest {
            if is_result(&status) && docs.asked.contains(&test) {
                docs.last.entry(test).or_insert(LastRun {
                    status,
                    execution,
                    ..Default::default()
                });
            }
        }
        r["documents"] = self.release_documents(project, version, &stories, &docs, today)?;
        let k = Counts::of(&r);
        let met = criteria_in(Lang::En, &k);
        r["suggested"] = json!(decide(&met, k.passed, k.ran, k.executions));
        r["criteria"] = json!(met);
        // the first line of the page, which has the Turkish words for it
        let ready = r["suggested"] == "go";
        r["why"] = json!(if ready { vec![] } else { why(Lang::En, &r) });
        r["still_open"] = json!(still_open(Lang::En, &r));
        Ok(Some(r))
    }

    /// What is known of a release, with its stories and the last result of each of its tests
    /// (status, execution).
    async fn release_facts(
        &self,
        project: &str,
        version: &str,
        today: Day,
    ) -> Result<Option<ReleaseFacts>> {
        let versions = self.jira.versions(project).await?;
        let Some(v) = versions.iter().find(|x| x.name == version) else {
            return Ok(None);
        };
        // executions and plans often carry the release in Affects Version/s, bugs too
        let mut issues = self
            .jira
            .search(
                &crate::models::release_jql(project, version),
                crate::lead::MAX_RELEASE_ISSUES,
            )
            .await?;
        let req_types = self.requirement_types_for(project).await;
        let (plan_types, exec_types) = self.plan_types_for(project).await;
        let (ncr_types, _) = self.ncr_types_for(project).await;
        let is = |t: &str, types: &[String]| {
            !match_types(std::slice::from_ref(&t.to_string()), types).is_empty()
        };
        let is_ncr = |t: &str| ncr_types.iter().any(|n| n.eq_ignore_ascii_case(t));
        let is_bug = |t: &str| crate::bugs::is_bug_name(t) || is_ncr(t);
        self.unlink_obsolete(project, &mut issues).await;
        let test_type = self.s.test_issue_type.to_lowercase();
        let (mut stories, mut bugs, mut plans) = (vec![], vec![], vec![]);
        let mut execs: Vec<Issue> = vec![];
        for i in &issues {
            if is_bug(&i.issue_type) {
                bugs.push(i.clone());
            } else if is(&i.issue_type, &exec_types) {
                execs.push(i.clone());
            } else if is(&i.issue_type, &plan_types) {
                plans.push(i);
            } else if i.issue_type.to_lowercase() != test_type
                && is(&i.issue_type, &req_types)
                && !i.affects_only(version)
            {
                // a story is the release's work by Fix Version/s only
                stories.push(i);
            }
        }
        // the tests of the release's test plans, and the executions of the plans that carry no
        // version of their own
        let planned = self.planned(&plans, version, &mut execs).await;
        // newest execution first: a test's result is its newest one
        execs.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.key.cmp(&a.key)));

        // the latest analysis: which stories have tests, which tests wait for a check
        let report = self.store.latest_report(project)?;
        let rows: BTreeMap<String, Value> = report
            .as_ref()
            .and_then(|r| r["requirements"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|x| Some((x["key"].as_str()?.to_string(), x)))
            .collect();
        let story_keys: BTreeSet<&str> = stories.iter().map(|s| s.key.as_str()).collect();
        let mut without = vec![];
        for s in &stories {
            let cat = rows
                .get(&s.key)
                .and_then(|r| r["category"].as_str())
                .unwrap_or("");
            let linked = s
                .links
                .iter()
                .any(|l| l.issue_type.to_lowercase() == test_type);
            if !crate::lead::has_test(linked, cat) {
                let tests = if cat == "unlinked" { cat } else { "no_tests" };
                without.push(
                    json!({"key": s.key, "summary": s.summary, "status": s.status, "tests": tests, "assignee": s.assignee}),
                );
            }
        }
        let stale: Vec<Value> = report
            .as_ref()
            .and_then(|r| r["stale_tests"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|x| x["story"].as_str().is_some_and(|k| story_keys.contains(k)))
            .collect();

        // the executions' runs: each test's newest result
        let mut exec_rows = vec![];
        let mut recent = crate::release::RecentRuns::default();
        let mut progress = vec![];
        let mut results = true;
        let mut unread: Vec<String> = vec![];
        // read side by side (Jira answers each in its own time), used in the executions' order
        let read: Vec<Result<Option<Vec<TestRun>>>> = {
            use futures::StreamExt;
            let jira = &self.jira;
            let keys: Vec<String> = execs.iter().map(|e| e.key.clone()).collect();
            futures::stream::iter(keys)
                .map(|k| async move { jira.execution_runs(&k).await })
                .buffered(6)
                .collect()
                .await
        };
        for (e, runs) in execs.iter().zip(read) {
            let runs = match runs {
                Ok(Some(r)) => r,
                Ok(None) => {
                    results = false;
                    e.links
                        .iter()
                        .filter(|l| l.issue_type.to_lowercase() == test_type)
                        .map(|l| TestRun {
                            test: l.key.clone(),
                            status: "TODO".into(),
                        })
                        .collect()
                }
                Err(err) => {
                    // an older execution's result must not stand in for these unnoticed
                    tracing::warn!("runs of {} not read: {err:#}", e.key);
                    unread.push(e.key.clone());
                    exec_rows.push(json!({
                        "key": e.key, "summary": e.summary, "status": e.status, "done": e.done, "assignee": e.assignee,
                        "total": 0, "pass": 0, "fail": 0, "todo": 0, "other": 0, "unread": true,
                    }));
                    continue;
                }
            };
            let k = |kind: &str| runs.iter().filter(|r| run_kind(&r.status) == kind).count();
            exec_rows.push(json!({
                "key": e.key, "summary": e.summary, "status": e.status, "done": e.done, "assignee": e.assignee,
                "total": runs.len(), "pass": k("pass"), "fail": k("fail"),
                "todo": k("todo") + k("executing"), "other": k("other"),
            }));
            recent.runs.push((e.key.clone(), runs));
        }
        // each test counts once, with the result of its last run: its retest, not the first try
        let (recent, days) = tokio::join!(self.with_days(recent.clone()), async {
            let of = |(key, runs): &(String, Vec<TestRun>)| {
                let exec = execs.iter().find(|e| &e.key == key).cloned();
                let runs = runs.clone();
                async move { Some(self.exec_progress(project, &exec?, &runs).await) }
            };
            let of: Vec<_> = recent.runs.iter().map(of).collect();
            use futures::StreamExt;
            let read = futures::stream::iter(of).buffered(6);
            read.collect::<Vec<_>>().await
        });
        progress.extend(days.into_iter().flatten());
        let latest: BTreeMap<String, (String, String)> = recent
            .tests(&planned)
            .into_iter()
            .map(|(t, l)| (t, (l.status, l.execution)))
            .collect();
        let (mut passed, mut failed, mut other, mut not_run) = (0, 0, 0, 0);
        for (status, _) in latest.values() {
            match run_kind(status) {
                "pass" => passed += 1,
                "fail" => failed += 1,
                "todo" | "executing" => not_run += 1,
                _ => other += 1,
            }
        }
        let ran = passed + failed + other;

        // the tests' summaries and the bugs linked to them
        let test_keys: Vec<String> = latest.keys().take(1000).cloned().collect();
        let mut tests: HashMap<String, Issue> = HashMap::new();
        for chunk in test_keys.chunks(100) {
            let found = self
                .jira
                .search(&format!("key in ({})", chunk.join(", ")), chunk.len())
                .await?;
            tests.extend(found.into_iter().map(|i| (i.key.clone(), i)));
        }
        // what was found in the release, open or not (for comparing releases)
        let found = bugs.clone();
        // open bugs and NCRs: in the release, linked to its stories, or to its failing tests
        // or its test executions
        let mut linked: BTreeSet<String> = BTreeSet::new();
        for s in &stories {
            for l in s.links.iter().filter(|l| is_bug(&l.issue_type)) {
                linked.insert(l.key.clone());
            }
        }
        for l in execs.iter().flat_map(|e| &e.links) {
            if is_bug(&l.issue_type) {
                linked.insert(l.key.clone());
            }
        }
        for (t, (status, _)) in &latest {
            if run_kind(status) == "fail" {
                for l in tests
                    .get(t)
                    .into_iter()
                    .flat_map(|i| &i.links)
                    .filter(|l| is_bug(&l.issue_type))
                {
                    linked.insert(l.key.clone());
                }
            }
        }
        for b in &bugs {
            linked.remove(&b.key);
        }
        let keys: Vec<String> = linked.into_iter().take(500).collect();
        for chunk in keys.chunks(100) {
            bugs.extend(
                self.jira
                    .search(&format!("key in ({})", chunk.join(", ")), chunk.len())
                    .await?,
            );
        }
        let scale = self.severity_scale(project).await;
        let critical = |b: &Issue| {
            if !b.severity.is_empty() && !scale.is_empty() {
                scale
                    .iter()
                    .take(2)
                    .any(|x| x.eq_ignore_ascii_case(&b.severity))
            } else {
                let p = b.priority.to_lowercase();
                ["highest", "blocker", "critical", "urgent", "1"].contains(&p.as_str())
            }
        };
        let rank = |b: &Issue| {
            scale
                .iter()
                .position(|x| x.eq_ignore_ascii_case(&b.severity))
                .unwrap_or(scale.len())
        };
        let mut open: Vec<&Issue> = bugs.iter().filter(|b| !b.done).collect();
        open.sort_by(|a, b| {
            critical(b)
                .cmp(&critical(a))
                .then_with(|| rank(a).cmp(&rank(b)))
                .then_with(|| a.key.cmp(&b.key))
        });
        open.dedup_by(|a, b| a.key == b.key);
        let bug_rows: Vec<Value> = open
            .iter()
            .map(|b| {
                json!({"key": b.key, "summary": b.summary, "type": b.issue_type, "status": b.status,
                       "severity": b.severity, "priority": b.priority, "critical": critical(b), "assignee": b.assignee,
                       "ncr": is_ncr(&b.issue_type)})
            })
            .collect();

        // what each failed test waits for: the tests and most of their bugs are read already
        let bad = latest.iter().filter(|(_, (s, _))| run_kind(s) == "fail");
        let bad: Vec<Failed> = bad
            .map(|(t, (_, e))| Failed {
                test: t.clone(),
                execution: e.clone(),
                created: execs
                    .iter()
                    .find(|x| &x.key == e)
                    .map(|x| x.created.clone())
                    .unwrap_or_default(),
            })
            .collect();
        let known = bad.iter().filter_map(|f| tests.get(&f.test)).chain(&bugs);
        let mut known: BTreeMap<String, Issue> =
            known.map(|i| (i.key.clone(), i.clone())).collect();
        let needs = self.after_failures(&bad, &mut known).await;
        let closed = execs.iter().filter(|e| e.done).map(|e| e.key.clone());
        let recent = crate::release::RecentRuns {
            done: closed.collect(),
            ..recent
        };

        let summary = |t: &str| tests.get(t).map(|i| i.summary.clone()).unwrap_or_default();
        let failing: Vec<Value> = latest
            .iter()
            .filter(|(_, (s, _))| run_kind(s) == "fail")
            .map(|(t, (s, e))| {
                let bugs: Vec<Value> = tests
                    .get(t)
                    .into_iter()
                    .flat_map(|i| &i.links)
                    .filter(|l| is_bug(&l.issue_type))
                    .map(|l| {
                        let b = bugs.iter().find(|b| b.key == l.key);
                        json!({"key": l.key, "status": b.map(|b| b.status.as_str()).unwrap_or_default(),
                               "done": b.is_some_and(|b| b.done)})
                    })
                    .collect();
                json!({"test": t, "summary": summary(t), "status": s, "execution": e, "bugs": bugs,
                       "need": needs.get(t), "again_in": recent.waiting_in(t)})
            })
            .collect();
        let not_run_rows: Vec<Value> = latest
            .iter()
            .filter(|(_, (s, _))| !is_result(s))
            .map(|(t, (_, e))| json!({"test": t, "summary": summary(t), "execution": e}))
            .collect();

        let done = stories.iter().filter(|s| s.done).count();
        let after_release = |b: &&Issue| {
            let (made, out) = (day(&b.created), day(&v.release_date));
            v.released && made.zip(out).is_some_and(|(made, out)| made > out)
        };
        let count = |f: &dyn Fn(&&Issue) -> bool| found.iter().filter(f).count();
        let found_counts = json!({
            "total": found.len(),
            "ncrs": count(&|b| is_ncr(&b.issue_type)),
            "critical": count(&|b| critical(b)),
            "open": count(&|b| !b.done),
            "after_release": count(&after_release),
        });
        let scores: Vec<f64> = stories
            .iter()
            .filter_map(|s| rows.get(&s.key)?["coverage_score"].as_f64())
            .collect();
        let mut notes = vec![];
        if let Some(n) = crate::release::unread_note(&unread) {
            notes.push(format!(
                "{n} A test may have failed there: read Jira again before you decide."
            ));
        }
        if !results && !execs.is_empty() {
            notes.push("Results are read from Xray (Data Center / Server, or Cloud with an Xray API key in Settings → Jira): without them every test counts as not run.".to_string());
        }
        if issues.len() >= crate::lead::MAX_RELEASE_ISSUES {
            notes.push(format!(
                "Only the first {} issues of the release were read.",
                crate::lead::MAX_RELEASE_ISSUES
            ));
        }
        if report.is_none() {
            notes.push(
                "The project is not analyzed: whether a story has tests comes from links only."
                    .to_string(),
            );
        }
        let report = json!({
            "project": project,
            "version": v.name,
            "release_date": v.release_date,
            "released": v.released,
            "days_left": days_until(&v.release_date, today),
            "stories": {
                "total": stories.len(), "done": done, "without_tests": without,
                "coverage_score": (!scores.is_empty())
                    .then(|| (scores.iter().sum::<f64>() / scores.len() as f64).round()),
                "not_done": stories.iter().filter(|s| !s.done)
                    .map(|s| json!({"key": s.key, "summary": s.summary, "status": s.status, "assignee": s.assignee})).collect::<Vec<_>>(),
            },
            "tests": {
                "total": latest.len(), "passed": passed, "failed": failed, "other": other,
                "not_run": not_run,
                "pass_rate": (ran > 0).then(|| (1000.0 * passed as f64 / ran as f64).round() / 10.0),
            },
            "executions": exec_rows,
            "plans": plans.iter().map(|p| json!({"key": p.key, "summary": p.summary, "status": p.status})).collect::<Vec<_>>(),
            "failing": failing,
            "not_run": not_run_rows,
            "bugs": bug_rows,
            "found": found_counts,
            "stale": stale,
            "burndown": burndown(&progress, day(&v.release_date), today),
            "next": later(&versions, v, today),
            "notes": notes,
            "signoffs": self.store.signoffs(project, version, false)?,
            "read_at": crate::store::now(),
        });
        let stories = stories.iter().map(|s| s.key.clone()).collect();
        Ok(Some((report, stories, latest)))
    }

    /// Sign the release off: the report as it is now, the decision and the tester's notes.
    pub async fn sign_off(
        &self,
        project: &str,
        version: &str,
        decision: &str,
        notes: &str,
        signed_by: &str,
        docs: impl std::future::Future<Output = Results>,
    ) -> Result<Value> {
        if !DECISIONS.contains(&decision) {
            bail!("decision must be go, go_with_risks or no_go");
        }
        let today = crate::dates::today();
        let mut report = self
            .signoff_with(project, version, today, docs)
            .await?
            .ok_or_else(|| anyhow!("{project} has no version {version}"))?;
        if let Some(o) = report.as_object_mut() {
            o.remove("signoffs");
        }
        let id = self.store.add_signoff(
            project,
            version,
            decision,
            notes.trim(),
            signed_by.trim(),
            &report,
        )?;
        self.store
            .signoff(project, id)?
            .ok_or_else(|| anyhow!("sign-off {id} not saved"))
    }

    /// Post a sign-off as a comment on an issue of the project (e.g. the release's test plan).
    pub async fn post_signoff(&self, project: &str, id: i64, issue: &str) -> Result<Value> {
        let so = self
            .store
            .signoff(project, id)?
            .ok_or_else(|| anyhow!("no sign-off {id}"))?;
        let text = render(
            &so["report"],
            Some(&so),
            Fmt::Wiki,
            Lang::of(&self.s.output_language),
        );
        let _writing = self.store.begin_write(project, "adding a comment")?;
        if self.s.dry_run {
            return Ok(json!({"dry_run": true}));
        }
        self.jira.add_comment(issue, &text).await?;
        Ok(json!({"ok": true, "dry_run": false, "issue": issue}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Day {
        day(s).unwrap()
    }

    #[test]
    fn burndown_from_run_dates_and_from_readings() {
        let e = ExecProgress {
            key: "E-1".into(),
            start: d("2026-12-01"),
            total: 4,
            todo_now: 1,
            dated: true,
            done_on: vec![d("2026-12-02"), d("2026-12-02"), d("2026-12-04")],
            days: vec![],
        };
        let b = burndown(&[e], Some(d("2026-12-06")), d("2026-12-04"));
        let p = b["points"].as_array().unwrap();
        assert_eq!(p.len(), 6, "to the end date");
        let rem: Vec<Value> = p.iter().map(|x| x["remaining"].clone()).collect();
        assert_eq!(
            rem,
            [
                json!(4),
                json!(2),
                json!(2),
                json!(1),
                Value::Null,
                Value::Null
            ]
        );
        assert_eq!(p[0]["ideal"], 4.0);
        assert_eq!(p[5]["ideal"], 0.0);
        assert_eq!(b["source"], "dates");

        // without run dates: the counts read on some days, carried forward
        let e = ExecProgress {
            key: "E-2".into(),
            start: d("2026-12-01"),
            total: 3,
            todo_now: 0,
            dated: false,
            done_on: vec![],
            days: vec![(d("2026-12-02"), 3), (d("2026-12-04"), 1)],
        };
        let b = burndown(&[e], None, d("2026-12-06"));
        let rem: Vec<Value> = b["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["remaining"].clone())
            .collect();
        assert_eq!(
            rem,
            [
                Value::Null,
                json!(3),
                json!(3),
                json!(1),
                json!(1),
                json!(0)
            ]
        );
        assert_eq!(b["points"][0]["ideal"], Value::Null, "no end date, no plan");
        assert_eq!(b["source"], "readings");
    }

    #[test]
    fn the_decision_follows_the_criteria() {
        let all_met = criteria(3, 0, 0, 1, 10, 0, 10, 10, 0, 0, 0);
        assert_eq!(decide(&all_met, 10, 10, 1), "go");
        // advisory criteria do not block
        let advisory = criteria(3, 0, 2, 1, 10, 0, 10, 10, 0, 0, 1);
        assert_eq!(decide(&advisory, 10, 10, 1), "go");
        // a story without tests and 90% passed: a risk to accept
        let risky = criteria(3, 1, 0, 1, 10, 0, 9, 10, 0, 0, 0);
        assert_eq!(decide(&risky, 9, 10, 1), "go_with_risks");
        assert_eq!(risky[0]["text"], "1 of 3 stories has no tests");
        assert_eq!(risky[2]["text"], "Pass rate 90% (goal 95%)");
        // open critical bugs, no executions or a low pass rate: no go
        let crit = criteria(3, 0, 0, 1, 10, 0, 10, 10, 1, 0, 0);
        assert_eq!(decide(&crit, 10, 10, 1), "no_go");
        assert_eq!(crit[3]["text"], "1 open critical NCR or bug");
        assert_eq!(
            decide(&criteria(3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0), 0, 0, 0),
            "no_go"
        );
        assert_eq!(
            decide(&criteria(3, 0, 0, 1, 10, 0, 7, 10, 0, 0, 0), 7, 10, 1),
            "no_go"
        );
    }

    #[test]
    fn the_report_renders_as_markdown_and_jira_wiki() {
        let r = json!({
            "project": "SHOP", "version": "2.4", "release_date": "2026-12-20", "read_at": "2026-12-18T10:00:00Z",
            "suggested": "go_with_risks",
            "criteria": criteria(2, 1, 1, 1, 3, 0, 2, 3, 0, 0, 0),
            "stories": {"total": 2, "done": 1, "without_tests": [{"key": "SHOP-4", "summary": "Discount | codes", "status": "Open"}]},
            "tests": {"total": 3, "passed": 2, "failed": 1, "not_run": 0, "pass_rate": 66.7},
            "executions": [{"key": "SHOP-401", "summary": "Run", "pass": 2, "fail": 1, "todo": 0}],
            "failing": [{"test": "SHOP-103", "summary": "Logout", "execution": "SHOP-401", "bugs": [{"key": "SHOP-201"}]}],
            "not_run": [], "bugs": [],
        });
        let md = render(&r, None, Fmt::Markdown, Lang::En);
        assert!(md.starts_with("# Test sign-off: SHOP 2.4\n"));
        assert!(md.contains("**Suggested decision: Go with known risks** (not signed off yet)"));
        assert!(md.contains("| ❌ | 1 of 2 stories has no tests |"));
        assert!(md.contains("| SHOP-103 | Logout | SHOP-401 | SHOP-201 |"));
        assert!(
            md.contains("| SHOP-4 | Discount / codes | Open |"),
            "pipes in cells"
        );
        assert!(md.contains("Signed off by: ____"));
        let so = json!({"decision": "go_with_risks", "signed_by": "Ayşe", "signed_at": "2026-12-18T11:30:00Z", "notes": "SHOP-4 is tested by hand."});
        let wiki = render(&r, Some(&so), Fmt::Wiki, Lang::En);
        assert!(wiki.starts_with("h1. Test sign-off: SHOP 2.4\n"));
        assert!(wiki.contains("*Decision: Go with known risks* — signed off by Ayşe on 2026-12-18"));
        assert!(wiki.contains("|| ||Criterion||\n|(x)|1 of 2 stories has no tests|"));
        assert!(wiki.contains("h2. Known issues and accepted risks\nSHOP-4 is tested by hand."));
        assert!(wiki.contains("Signed off by Ayşe on 2026-12-18 11:30: Go with known risks"));
        assert!(
            md.contains("- Tests: 3 (1 test execution): 2 passed"),
            "one execution"
        );
        assert_eq!(json!(criteria_in(Lang::En, &Counts::of(&r))), r["criteria"]);

        // in Turkish, the criteria too
        let md = render(&r, None, Fmt::Markdown, Lang::Tr);
        assert!(md.starts_with("# Test onayı: SHOP 2.4\n"), "{md}");
        assert!(
            md.contains("Yayın tarihi: 2026-12-20 · Rapor tarihi: 2026-12-18"),
            "{md}"
        );
        assert!(md.contains(
            "**Önerilen karar: Bilinen risklerle yayına çıkabilir** (henüz onaylanmadı)"
        ));
        assert!(
            md.contains("| ❌ | 2 hikâyeden 1 tanesinin testi yok |"),
            "{md}"
        );
        assert!(md.contains("| ✅ | 3 testin hepsi koşuldu |"), "{md}");
        assert!(md.contains("| ❌ | Başarı oranı %67 (hedef %95) |"), "{md}");
        assert!(
            md.contains("| ❌ | 1 hikâye henüz bitmedi (tavsiye niteliğinde) |"),
            "{md}"
        );
        assert!(
            md.contains("- Hikâyeler: 2 (1 tanesi bitti), 1 tanesinin testi yok"),
            "{md}"
        );
        assert!(md.contains("| Hikâye | Özet | Durum |"), "{md}");
        assert!(
            md.contains("| Koşum | Özet | Başarılı | Başarısız | Koşulmadı |"),
            "{md}"
        );
        let wiki = render(&r, Some(&so), Fmt::Wiki, Lang::Tr);
        assert!(wiki.contains(
            "*Karar: Bilinen risklerle yayına çıkabilir* — onaylayan: Ayşe, tarih: 2026-12-18"
        ));
        assert!(wiki.contains(
            "Onaylayan: Ayşe, tarih: 2026-12-18 11:30, karar: Bilinen risklerle yayına çıkabilir"
        ));
        assert!(wiki.ends_with("_Jira Test Assistant ile hazırlandı._"));
        // with no release date
        let mut undated = r.clone();
        undated["release_date"] = json!("");
        assert!(render(&undated, None, Fmt::Wiki, Lang::Tr).contains("Yayın tarihi: belirtilmemiş"));
    }

    #[test]
    fn the_document_language_follows_the_output_language() {
        for l in ["Türkçe", "turkish", " TR ", "tr-TR", "Turkce"] {
            assert_eq!(Lang::of(l), Lang::Tr, "{l}");
        }
        for l in ["", "English", "en", "German", "Deutsch"] {
            assert_eq!(Lang::of(l), Lang::En, "{l}");
        }
        assert_eq!(decision_text("no_go", Lang::Tr), "Yayına çıkamaz");
        assert_eq!(decision_text("go", Lang::En), "Go");
        let k = Counts {
            stories: 1,
            without_tests: 1,
            tests: 1,
            executions: 1,
            not_run: 1,
            stale: 1,
            ncrs: 1,
            critical: 1,
            ..Default::default()
        };
        let tr: Vec<String> = criteria_in(Lang::Tr, &k)
            .iter()
            .map(|c| c["text"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tr,
            [
                "1 hikâyeden 1 tanesinin testi yok",
                "1 testten 1 tanesi henüz koşulmadı",
                "Henüz test sonucu yok",
                "1 açık kritik hata veya NCR",
                "Sürümde 1 açık NCR",
                "Tüm hikâyeler bitti",
                "Kontrol edilecek 1 test: hikâyesi değişti",
            ]
        );
    }
}
