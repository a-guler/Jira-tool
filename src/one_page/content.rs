//! What the one page says, from the report of a release and from the status report.
use serde_json::Value;

use super::{cut, day_words, Cell, Figure, Page, Section, Tone, MOST_FIGURES};
use crate::dates::{day, Day};
use crate::lead::ReportParts;
use crate::signoff::{decision_text, sentence, still_open, why, Lang};

/// Rows that a table shows; the others are counted below it.
const MOST_BLOCKS: usize = 10;
const MOST_RELEASES: usize = 5;
/// The headline of the Portfolio is about the releases of the next days, as on its page: those
/// that are long overdue were probably released without Jira being told.
const SOON: i64 = 30;
const LATE: i64 = 14;
/// Characters of the longest text of a row.
const MOST_TEXT: usize = 78;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn num(v: &Value) -> usize {
    v.as_u64().unwrap_or(0) as usize
}
fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// The words of the page in its language.
struct Say(Lang);

impl Say {
    fn t(&self, en: &'static str, tr: &'static str) -> String {
        match self.0 {
            Lang::En => en,
            Lang::Tr => tr,
        }
        .to_string()
    }
    /// "4 of 5", "4 / 5"
    fn of(&self, n: usize, all: usize) -> String {
        match self.0 {
            _ if all == 0 => "–".into(),
            Lang::En => format!("{n} of {all}"),
            Lang::Tr => format!("{n} / {all}"),
        }
    }
    fn pct(&self, n: f64) -> String {
        match self.0 {
            Lang::En => format!("{n:.0}%"),
            Lang::Tr => format!("%{n:.0}"),
        }
    }
    fn share(&self, n: usize, all: usize) -> String {
        match all {
            0 => "–".into(),
            _ => self.pct(100.0 * n as f64 / all as f64),
        }
    }
    fn failed(&self, n: usize) -> String {
        match (n, self.0) {
            (0, _) => String::new(),
            (n, Lang::En) => format!("{n} failed"),
            (n, Lang::Tr) => format!("{n} başarısız"),
        }
    }
    fn due(&self, days: Option<i64>) -> String {
        let tr = self.0 == Lang::Tr;
        match days {
            None => String::new(),
            Some(0) => self.t("today", "bugün"),
            Some(1) if !tr => "in 1 day".into(),
            Some(-1) if !tr => "1 day overdue".into(),
            Some(d) if d > 0 && tr => format!("{d} gün sonra"),
            Some(d) if d > 0 => format!("in {d} days"),
            Some(d) if tr => format!("{} gün gecikti", -d),
            Some(d) => format!("{} days overdue", -d),
        }
    }
    /// "31 December 2026 (in 3 days)"
    fn date(&self, date: &str, days: Option<i64>) -> String {
        match (day(date), self.due(days)) {
            (None, _) => self.t("no release date", "yayın tarihi yok"),
            (Some(d), due) if due.is_empty() => day_words(self.0, d),
            (Some(d), due) => format!("{} ({due})", day_words(self.0, d)),
        }
    }
    fn who(&self, v: &Value) -> Cell {
        match text(v).trim() {
            "" => Cell::toned(self.t("Unassigned", "Atanmamış"), Tone::Muted),
            name => Cell::new(cut(name, 26)),
        }
    }
    fn more(&self, n: usize) -> String {
        match (n, self.0) {
            (0, _) => String::new(),
            (n, Lang::En) => format!("and {n} more"),
            (n, Lang::Tr) => format!("ve {n} tane daha"),
        }
    }
    /// How the releases of the next days stand: `risk` and `watch` of them.
    fn releases(&self, of: usize, risk: usize, watch: usize) -> String {
        let tr = self.0 == Lang::Tr;
        match (of, risk, watch) {
            (_, 0, 0) if tr => format!("Önümüzdeki {SOON} günün {of} sürümü yolunda."),
            (1, 0, 0) => format!("The release of the next {SOON} days is on track."),
            (_, 0, 0) => format!("All {of} releases of the next {SOON} days are on track."),
            (_, 0, n) if tr => {
                format!("Önümüzdeki {SOON} günün {of} sürümünden {n} tanesi izlenmeli.")
            }
            (1, 0, _) => format!("The release of the next {SOON} days needs a closer look."),
            (_, 0, 1) => format!("1 of {of} releases of the next {SOON} days needs a closer look."),
            (_, 0, n) => {
                format!("{n} of {of} releases of the next {SOON} days need a closer look.")
            }
            (_, n, _) if tr => {
                format!("Önümüzdeki {SOON} günün {of} sürümünden {n} tanesi riskte.")
            }
            (1, ..) => format!("The release of the next {SOON} days is at risk."),
            (_, 1, _) => format!("1 of {of} releases of the next {SOON} days is at risk."),
            (_, n, _) => format!("{n} of {of} releases of the next {SOON} days are at risk."),
        }
    }
    /// No release is due: how the products and projects stand, `(risk, watch)` of them.
    fn no_release(&self, all: &[&Value], worst: (usize, usize)) -> String {
        let tr = self.0 == Lang::Tr;
        let none = match self.0 {
            Lang::En => format!("No release is due in the next {SOON} days."),
            Lang::Tr => format!("Önümüzdeki {SOON} gün içinde sürüm yok."),
        };
        let of = all.len();
        let how = match (worst, all) {
            ((0, 0), _) => return none,
            ((0, _), [one]) if tr => format!("{} izlenmeli.", text(&one["name"])),
            ((0, _), [one]) => format!("{} needs a closer look.", text(&one["name"])),
            (_, [one]) if tr => format!("{} riskte.", text(&one["name"])),
            (_, [one]) => format!("{} is at risk.", text(&one["name"])),
            ((0, n), _) if tr => format!("{of} ürün ve projeden {n} tanesi izlenmeli."),
            ((0, 1), _) => format!("1 of {of} products and projects needs a closer look."),
            ((0, n), _) => format!("{n} of {of} products and projects need a closer look."),
            ((n, _), _) if tr => format!("{of} ürün ve projeden {n} tanesi riskte."),
            ((1, _), _) => format!("1 of {of} products and projects is at risk."),
            ((n, _), _) => format!("{n} of {of} products and projects are at risk."),
        };
        format!("{none} {how}")
    }
    fn foot(&self) -> String {
        self.t(
            "Prepared with Jira Test Assistant.",
            "Jira Test Assistant ile hazırlandı.",
        )
    }
    fn as_of(&self, today: Day) -> String {
        let d = day_words(self.0, today);
        match self.0 {
            Lang::En => format!("Status of {d}"),
            Lang::Tr => format!("Durum tarihi: {d}"),
        }
    }
}

fn issue(key: &Value, summary: &Value) -> Cell {
    Cell::new(cut(
        format!("{} {}", text(key), text(summary)).trim(),
        MOST_TEXT,
    ))
}

fn blocks(say: &Say, mut rows: Vec<Vec<Cell>>, none: String) -> Section {
    let more = rows.len().saturating_sub(MOST_BLOCKS);
    rows.truncate(MOST_BLOCKS);
    Section {
        title: say.t("What is in the way", "Engeller"),
        heads: vec![
            say.t("What", "Ne"),
            say.t("Where", "Nerede"),
            say.t("Assigned to", "Atanan"),
        ],
        widths: vec![24, 56, 20],
        note: if rows.is_empty() {
            none
        } else {
            say.more(more)
        },
        rows,
    }
}

/// A figure then and now; `good`: more of it is better.
fn change(
    say: &Say,
    label: String,
    a: Option<f64>,
    b: Option<f64>,
    pct: bool,
    good: bool,
) -> Option<Vec<Cell>> {
    let (a, b) = (a?.round(), b?.round());
    let show = |n: f64| if pct { say.pct(n) } else { format!("{n:.0}") };
    let d = b - a;
    let moved = match d {
        _ if d == 0.0 => Cell::toned(say.t("unchanged", "değişmedi"), Tone::Muted),
        d => {
            let tone = if (d > 0.0) == good {
                Tone::Good
            } else {
                Tone::Bad
            };
            Cell::toned(
                format!("{}{:.0}", if d > 0.0 { "+" } else { "−" }, d.abs()),
                tone,
            )
        }
    };
    Some(vec![
        Cell::new(label),
        Cell::toned(show(a), Tone::Muted),
        Cell::new(show(b)),
        moved,
    ])
}

fn trend(
    say: &Say,
    title: String,
    before: String,
    rows: Vec<Option<Vec<Cell>>>,
) -> Option<Section> {
    let rows: Vec<Vec<Cell>> = rows.into_iter().flatten().collect();
    (!rows.is_empty()).then(|| Section {
        title,
        heads: vec![
            String::new(),
            before,
            say.t("Now", "Şimdi"),
            say.t("Change", "Değişim"),
        ],
        widths: vec![46, 20, 17, 17],
        rows,
        note: String::new(),
    })
}

/// The page of a release, from its report ([`crate::analyzer::Analyzer::signoff_report`]).
/// `name`: what the project is called; `signed`: the sign-offs of the release with their reports,
/// the last one first.
pub fn of_release(lang: Lang, r: &Value, name: &str, signed: &[Value], today: Day) -> Page {
    let say = Say(lang);
    let (st, ts) = (&r["stories"], &r["tests"]);
    let without: Vec<&Value> = list(&st["without_tests"]).collect();
    let (stories, total, failed) = (num(&st["total"]), num(&ts["total"]), num(&ts["failed"]));
    let bugs: Vec<&Value> = list(&r["bugs"]).collect();
    let critical = bugs.iter().filter(|b| b["critical"] == true).count();
    let days = r["days_left"].as_i64();

    let mut figures = vec![
        fig(
            say.of(num(&st["done"]), stories),
            say.t("Stories done", "Biten hikâyeler"),
        ),
        fig(
            say.of(stories.saturating_sub(without.len()), stories),
            say.t("Stories with a test", "Testi olan hikâyeler"),
        ),
        fig(
            say.of(total.saturating_sub(num(&ts["not_run"])), total),
            say.t("Tests run", "Koşulan testler"),
        ),
        Figure {
            value: ts["pass_rate"].as_f64().map_or("–".into(), |p| say.pct(p)),
            label: say.t("Tests passed", "Başarılı testler"),
            note: say.failed(failed),
            tone: if failed > 0 { Tone::Bad } else { Tone::Plain },
        },
        Figure {
            value: bugs.len().to_string(),
            label: say.t("Open NCRs and bugs", "Açık NCR ve hatalar"),
            note: match (critical, lang) {
                (0, _) => String::new(),
                (n, Lang::En) => format!("{n} critical"),
                (n, Lang::Tr) => format!("{n} kritik"),
            },
            tone: if critical > 0 { Tone::Bad } else { Tone::Plain },
        },
    ];
    for (k, label) in [
        (
            "requirements",
            say.t("Requirements verified", "Doğrulanan gereksinimler"),
        ),
        (
            "clauses",
            say.t("Standard clauses met", "Sağlanan maddeler"),
        ),
    ] {
        let d = &r["documents"][k];
        if d.is_object() {
            let failed = num(&d["failed"]);
            figures.push(Figure {
                value: say.of(num(&d["passed"]), num(&d["total"])),
                label,
                note: say.failed(failed),
                tone: if failed > 0 { Tone::Bad } else { Tone::Plain },
            });
        }
    }
    figures.truncate(MOST_FIGURES);

    // ---- the line that counts
    let released = r["released"] == true;
    let ready = r["suggested"] == "go";
    let verdict = match (ready, released) {
        (_, true) => say.t("Released", "Yayımlanmış"),
        (true, _) => say.t("Ready", "Hazır"),
        _ => say.t("Not ready yet", "Henüz hazır değil"),
    };
    let mut because = match ready {
        true => {
            let left = still_open(lang, r);
            let met = say.t(
                "Every required check is met.",
                "Zorunlu kontrollerin hepsi sağlandı.",
            );
            match left.is_empty() {
                true => met,
                false => format!("{met} {}", sentence(lang, &left)),
            }
        }
        false => sentence(lang, &why(lang, r)),
    };
    if let Some(so) = signed.first() {
        let (by, d) = (
            text(&so["signed_by"]),
            decision_text(text(&so["decision"]), lang),
        );
        let on = day(text(&so["signed_at"])).map_or(String::new(), |d| day_words(lang, d));
        because.push_str(&match lang {
            Lang::En => format!(" Signed off by {by} on {on}: {d}."),
            Lang::Tr => format!(" Onaylayan: {by}, {on}: {d}."),
        });
    }

    // ---- what is in the way, the worst first, with who has it
    let who = |key: &str| {
        let b = bugs.iter().find(|b| b["key"] == key);
        b.map(|b| &b["assignee"]).filter(|a| !text(a).is_empty())
    };
    let run = |key: &Value| list(&r["executions"]).find(|e| e["key"] == *key);
    let mut rows = vec![];
    let row = |what: Cell, at: Cell, who: Cell| vec![what, at, who];
    for b in bugs.iter().filter(|b| b["critical"] == true) {
        let what = match b["ncr"] == true {
            true => say.t("Critical NCR", "Kritik NCR"),
            false => say.t("Critical bug", "Kritik hata"),
        };
        rows.push(row(
            Cell::toned(what, Tone::Bad),
            issue(&b["key"], &b["summary"]),
            say.who(&b["assignee"]),
        ));
    }
    for f in list(&r["failing"]) {
        // who has its problem, else who runs its tests
        let problem = list(&f["need"]["problems"])
            .chain(list(&f["bugs"]))
            .find_map(|p| who(text(&p["key"])));
        let has = problem
            .or(run(&f["execution"]).map(|e| &e["assignee"]))
            .unwrap_or(&Value::Null);
        rows.push(row(
            Cell::toned(say.t("Failed test", "Başarısız test"), Tone::Bad),
            issue(&f["test"], &f["summary"]),
            say.who(has),
        ));
    }
    for e in list(&r["executions"]).filter(|e| e["unread"] == true) {
        let what = say.t("Results not read", "Sonuçlar okunamadı");
        rows.push(row(
            Cell::toned(what, Tone::Warn),
            issue(&e["key"], &e["summary"]),
            say.who(&e["assignee"]),
        ));
    }
    for s in &without {
        let what = say.t("Story without a test", "Testi olmayan hikâye");
        rows.push(row(
            Cell::new(what),
            issue(&s["key"], &s["summary"]),
            say.who(&s["assignee"]),
        ));
    }
    for e in list(&r["executions"]).filter(|e| num(&e["todo"]) > 0) {
        let n = num(&e["todo"]);
        let what = match (n, lang) {
            (1, Lang::En) => "1 test to run".to_string(),
            (n, Lang::En) => format!("{n} tests to run"),
            (n, Lang::Tr) => format!("Koşulacak {n} test"),
        };
        rows.push(row(
            Cell::new(what),
            issue(&e["key"], &e["summary"]),
            say.who(&e["assignee"]),
        ));
    }
    for b in bugs
        .iter()
        .filter(|b| b["critical"] != true && b["ncr"] == true)
    {
        let what = say.t("Open NCR", "Açık NCR");
        rows.push(row(
            Cell::new(what),
            issue(&b["key"], &b["summary"]),
            say.who(&b["assignee"]),
        ));
    }
    let none = say.t("Nothing is in the way.", "Engel yok.");
    let mut sections = vec![blocks(&say, rows, none)];

    // ---- the releases after it
    let next: Vec<&Value> = list(&r["next"]).collect();
    if !next.is_empty() {
        let rows = next.iter().take(MOST_RELEASES).map(|v| {
            let date = say.date(text(&v["release_date"]), v["days_left"].as_i64());
            vec![Cell::new(cut(text(&v["version"]), 60)), Cell::new(date)]
        });
        sections.push(Section {
            title: say.t(
                "Next releases of the project",
                "Projenin sıradaki sürümleri",
            ),
            heads: vec![say.t("Release", "Sürüm"), say.t("Date", "Tarih")],
            widths: vec![50, 50],
            rows: rows.collect(),
            note: say.more(next.len().saturating_sub(MOST_RELEASES)),
        });
    }

    // ---- what changed: since the last sign-off, else in the last week of its test runs
    let of = |r: &Value| {
        let (s, t) = (&r["stories"], &r["tests"]);
        [
            s["done"].as_f64(),
            t["not_run"].as_f64(),
            t["pass_rate"].as_f64(),
            Some(list(&r["bugs"]).count() as f64),
        ]
    };
    let labels = [
        say.t("Stories done", "Biten hikâyeler"),
        say.t("Tests still to run", "Koşulacak testler"),
        say.t("Tests passed", "Başarılı testler"),
        say.t("Open NCRs and bugs", "Açık NCR ve hatalar"),
    ];
    // one of today says nothing about what changed
    let before = signed.iter().find(|so| {
        let on = day(text(&so["signed_at"]));
        so["report"]["tests"].is_object() && on.is_some_and(|d| d < today)
    });
    sections.extend(match before {
        Some(so) => {
            let (a, b) = (of(&so["report"]), of(r));
            let rows = labels.into_iter().enumerate();
            let rows = rows.map(|(i, l)| change(&say, l, a[i], b[i], i == 2, i % 2 == 0));
            let on = day(text(&so["signed_at"])).map_or(String::new(), |d| day_words(lang, d));
            let title = say.t("Since the last sign-off", "Son onaydan bu yana");
            trend(&say, title, on, rows.collect())
        }
        None => {
            let left = |back: i64| {
                let at = crate::dates::plus_days(today, -back).to_string();
                let p = list(&r["burndown"]["points"]).find(|p| p["day"] == at.as_str())?;
                p["remaining"].as_f64()
            };
            let row = change(&say, labels[1].clone(), left(7), left(0), false, false);
            let title = say.t("Trend of the last 7 days", "Son 7 günün eğilimi");
            trend(&say, title, say.t("7 days ago", "7 gün önce"), vec![row])
        }
    });

    let date = say.date(text(&r["release_date"]), days.filter(|_| !released));
    Page {
        lang,
        kind: say.t("Release status", "Sürüm durumu"),
        title: cut(&format!("{name} {}", text(&r["version"])), 70),
        line: format!(
            "{}: {date} · {}",
            say.t("Release date", "Yayın tarihi"),
            say.as_of(today)
        ),
        tone: match (text(&r["suggested"]), released) {
            ("go", _) => Tone::Good,
            (_, true) => Tone::Muted,
            ("go_with_risks", _) => Tone::Warn,
            _ => Tone::Bad,
        },
        verdict,
        why: because,
        figures,
        sections,
        foot: say.foot(),
    }
}

fn fig(value: String, label: String) -> Figure {
    Figure {
        value,
        label,
        ..Default::default()
    }
}

/// What the page of the Portfolio is made from: the parts of the status report.
pub struct Portfolio<'a> {
    pub projects: &'a Value,
    pub releases: &'a Value,
    pub plans: &'a Value,
    pub more: &'a ReportParts,
    /// "customer:Alfa"; empty: everything
    pub scope: &'a str,
}

/// Why a release needs a look, in a few words of this language (the reasons kept with it are
/// English).
fn release_why(say: &Say, r: &Value) -> Vec<String> {
    let tr = say.0 == Lang::Tr;
    let n = |v: &Value| list(v).count();
    let (none, open) = (
        n(&r["without_tests"]),
        n(&r["open_ncrs"]) + n(&r["open_bugs"]),
    );
    let runs = &r["runs"];
    let (bad, left) = (
        num(&runs["fail"]),
        num(&runs["todo"]) + num(&runs["executing"]),
    );
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let mut out = vec![];
    if bad > 0 {
        out.push(if tr {
            format!("{bad} test başarısız")
        } else {
            format!("{bad} test{} failed", s(bad))
        });
    }
    if none > 0 {
        out.push(match (tr, none) {
            (true, n) => format!("{n} hikâyenin testi yok"),
            (_, 1) => "1 story has no test".into(),
            (_, n) => format!("{n} stories have no test"),
        });
    }
    if open > 0 {
        out.push(match (tr, open) {
            (true, n) => format!("{n} NCR veya hata açık"),
            (_, 1) => "1 NCR or bug is open".into(),
            (_, n) => format!("{n} NCRs or bugs are open"),
        });
    }
    if left > 0 {
        out.push(match (tr, left) {
            (true, n) => format!("{n} test koşulmadı"),
            (_, 1) => "1 test has not run".into(),
            (_, n) => format!("{n} tests have not run"),
        });
    }
    if r["runs_error"] == true {
        out.push(say.t("some results could not be read", "bazı sonuçlar okunamadı"));
    }
    if r["executions"].as_array().is_some_and(Vec::is_empty) {
        out.push(say.t("no test execution yet", "henüz test koşumu yok"));
    }
    out
}

/// The page of the Portfolio, or of one product, project, family or customer.
pub fn of_portfolio(lang: Lang, d: &Portfolio, today: Day) -> Page {
    let say = Say(lang);
    let tr = lang == Lang::Tr;
    let all: Vec<&Value> = list(&d.projects["projects"]).collect();
    let named = |key: &Value| {
        let item = all.iter().find(|p| p["key"] == *key);
        item.map_or_else(|| text(key), |p| text(&p["name"]))
            .to_string()
    };
    let releases: Vec<&Value> = list(&d.releases["releases"]).collect();
    let days = |r: &Value| r["days_left"].as_i64();
    let mut soon: Vec<&Value> = releases
        .iter()
        .copied()
        .filter(|r| days(r).is_some_and(|n| (-LATE..=SOON).contains(&n)))
        .collect();
    let rank = |r: &Value| match text(&r["level"]) {
        "risk" => 0,
        "watch" => 1,
        _ => 2,
    };
    soon.sort_by_key(|r| (rank(r), days(r)));
    let count = |l: &str| soon.iter().filter(|r| r["level"] == l).count();
    let (risk, watch) = (count("risk"), count("watch"));

    // without a release soon, how the projects stand is the answer
    let level = |l: &str| all.iter().filter(|p| p["health"]["level"] == l).count();
    let (items_risk, items_watch) = (level("risk"), level("watch"));
    let worst = match soon.len() {
        0 => (items_risk, items_watch),
        _ => (risk, watch),
    };
    let (tone, verdict) = match worst {
        (0, 0) if soon.is_empty() && level("good") == 0 => {
            (Tone::Muted, say.t("No release is due", "Yakında sürüm yok"))
        }
        (0, 0) => (Tone::Good, say.t("On track", "Yolunda")),
        (0, _) => (Tone::Warn, say.t("Needs a closer look", "İzlenmeli")),
        _ => (Tone::Bad, say.t("At risk", "Riskte")),
    };
    let mut because = match soon.len() {
        0 => say.no_release(&all, worst),
        of => say.releases(of, risk, watch),
    };
    if let Some(r) = soon.first().filter(|_| risk + watch > 0) {
        let why: Vec<String> = release_why(&say, r).into_iter().take(3).collect();
        if !why.is_empty() {
            because.push_str(&format!(
                " {} {}: {}.",
                named(&r["project"]),
                text(&r["version"]),
                why.join(", ")
            ));
        }
    }

    // ---- key figures
    let sum = |k: &str| all.iter().map(|p| num(&p["facts"][k])).sum::<usize>();
    let on_track = |made: bool| {
        let its: Vec<&&Value> = all
            .iter()
            .filter(|p| (p["kind"] == "product") == made)
            .collect();
        let good = its
            .iter()
            .filter(|p| p["health"]["level"] == "good")
            .count();
        (good, its.len())
    };
    let items: Vec<&Value> = list(&d.plans["items"])
        .filter(|i| i["done"] != true)
        .collect();
    let runs = |k: &str| {
        let of = items.iter().filter(|i| i["kind"] == "execution");
        of.map(|i| num(&i["runs"][k])).sum::<usize>()
    };
    let (total, left, bad) = (
        runs("total"),
        runs("todo") + runs("executing"),
        runs("fail"),
    );
    let ran = total.saturating_sub(left);
    let mut late: Vec<&Value> = items
        .iter()
        .copied()
        .filter(|i| i["overdue"] == true)
        .collect();
    late.sort_by_key(|i| i["days_to_due"].as_i64());
    let mut figures = vec![];
    for (made, label) in [
        (false, say.t("Projects on track", "Yolunda olan projeler")),
        (true, say.t("Products on track", "Yolunda olan ürünler")),
    ] {
        let (good, of) = on_track(made);
        if of > 0 {
            figures.push(fig(say.of(good, of), label));
        }
    }
    let recurred: usize = all.iter().map(|p| num(&p["ncrs_recurred"])).sum();
    figures.extend([
        fig(
            say.share(sum("with_test"), sum("stories")),
            say.t("Stories with a test", "Testi olan hikâyeler"),
        ),
        fig(
            say.of(ran, total),
            say.t("Tests run in open runs", "Açık koşumlarda koşulan"),
        ),
        Figure {
            value: say.share(runs("pass"), ran),
            label: say.t("Tests passed", "Başarılı testler"),
            note: say.failed(bad),
            tone: if bad > 0 { Tone::Bad } else { Tone::Plain },
        },
        Figure {
            value: sum("open_ncrs").to_string(),
            label: say.t("Open NCRs", "Açık NCR'ler"),
            note: match (recurred, tr) {
                (0, _) => String::new(),
                (n, true) => format!("{n} tekrarladı"),
                (n, _) => format!("{n} recurred"),
            },
            tone: if recurred > 0 { Tone::Bad } else { Tone::Plain },
        },
        Figure {
            value: late.len().to_string(),
            label: say.t("Overdue test executions", "Geciken test koşumları"),
            tone: if late.is_empty() {
                Tone::Plain
            } else {
                Tone::Warn
            },
            ..Default::default()
        },
    ]);
    figures.truncate(MOST_FIGURES);

    // ---- what is in the way
    let mut rows = vec![];
    for r in soon.iter().filter(|r| r["level"] == "risk") {
        let mut why = release_why(&say, r);
        why.truncate(2);
        let at = format!(
            "{} {}: {}",
            named(&r["project"]),
            text(&r["version"]),
            why.join(", ")
        );
        rows.push(vec![
            Cell::toned(say.t("Release at risk", "Riskteki sürüm"), Tone::Bad),
            Cell::new(cut(&at, MOST_TEXT)),
            Cell::toned("–", Tone::Muted),
        ]);
    }
    let failed = items.iter().filter(|i| num(&i["runs"]["fail"]) > 0);
    let mut failed: Vec<&&Value> = failed.collect();
    failed.sort_by_key(|i| std::cmp::Reverse(num(&i["runs"]["fail"])));
    for i in failed {
        let n = num(&i["runs"]["fail"]);
        let what = match (n, tr) {
            (n, true) => format!("{n} başarısız test"),
            (1, _) => "1 failed test".into(),
            (n, _) => format!("{n} failed tests"),
        };
        let late = match i["overdue"] == true {
            true => say.t(", overdue", ", gecikti"),
            false => String::new(),
        };
        let what = format!("{what}{late}");
        rows.push(vec![
            Cell::toned(what, Tone::Bad),
            issue(&i["key"], &i["summary"]),
            say.who(&i["assignee"]),
        ]);
    }
    for i in late.iter().filter(|i| num(&i["runs"]["fail"]) == 0) {
        let what = say.due(i["days_to_due"].as_i64());
        rows.push(vec![
            Cell::toned(capital(lang, &what), Tone::Warn),
            issue(&i["key"], &i["summary"]),
            say.who(&i["assignee"]),
        ]);
    }
    let none = say.t("Nothing is in the way.", "Engel yok.");
    let mut sections = vec![blocks(&say, rows, none)];

    // ---- the next releases, by date
    let mut next: Vec<&Value> = releases
        .iter()
        .copied()
        .filter(|r| days(r).is_none_or(|n| n >= -LATE))
        .collect();
    next.sort_by_key(|r| (days(r).is_none(), days(r)));
    let rows = next.iter().take(MOST_RELEASES).map(|r| {
        let (word, tone) = match text(&r["level"]) {
            "risk" => (say.t("At risk", "Riskte"), Tone::Bad),
            "watch" => (say.t("Watch", "İzlenmeli"), Tone::Warn),
            "good" => (say.t("On track", "Yolunda"), Tone::Good),
            _ => ("–".into(), Tone::Muted),
        };
        let t = &r["runs"];
        let ran = num(&t["total"]).saturating_sub(num(&t["todo"]) + num(&t["executing"]));
        vec![
            Cell::new(cut(
                &format!("{} {}", named(&r["project"]), text(&r["version"])),
                40,
            )),
            Cell::new(say.date(text(&r["release_date"]), days(r))),
            Cell::toned(word, tone),
            Cell::new(say.of(num(&r["done"]), num(&r["stories"]))),
            Cell::new(say.of(ran, num(&t["total"]))),
        ]
    });
    let rows: Vec<Vec<Cell>> = rows.collect();
    sections.push(Section {
        title: say.t("Next releases", "Sıradaki sürümler"),
        heads: vec![
            say.t("Release", "Sürüm"),
            say.t("Date", "Tarih"),
            say.t("Status", "Durum"),
            say.t("Stories done", "Biten hikâyeler"),
            say.t("Tests run", "Koşulan testler"),
        ],
        widths: vec![31, 29, 12, 14, 14],
        note: match rows.is_empty() {
            true => say.t("No open release.", "Açık sürüm yok."),
            false => say.more(next.len().saturating_sub(MOST_RELEASES)),
        },
        rows,
    });

    // ---- what changed since last month
    if let Some(since) = d.more.changes["since"].as_str() {
        let (a, b) = (&d.more.changes["then"], &d.more.changes["now"]);
        let row = |k: &str, label: String, pct: bool| {
            change(&say, label, a[k].as_f64(), b[k].as_f64(), pct, pct)
        };
        let rows = vec![
            row(
                "with_test_pct",
                say.t("Stories with a test", "Testi olan hikâyeler"),
                true,
            ),
            row(
                "passed_pct",
                say.t("Tested successfully", "Başarıyla test edilen"),
                true,
            ),
            row("ncrs", say.t("Open NCRs", "Açık NCR'ler"), false),
        ];
        let on = day(since).map_or(since.to_string(), |d| day_words(lang, d));
        sections.extend(trend(&say, say.t("Trend", "Eğilim"), on, rows));
    }

    let title = match (d.scope.split_once(':'), &d.more.scope) {
        (Some((kind, _)), Some(title)) => {
            let name = title.split_once(": ").map_or(title.as_str(), |t| t.1);
            let name = name.split(" (used by ").next().unwrap_or(name);
            let kind = match kind {
                "customer" => say.t("Customer", "Müşteri"),
                "family" => say.t("Family", "Aile"),
                "product" => say.t(
                    "Product and the projects that use it",
                    "Ürün ve onu kullanan projeler",
                ),
                _ => say.t("Project", "Proje"),
            };
            (cut(name, 70), Some(kind))
        }
        _ => (
            say.t("All products and projects", "Tüm ürünler ve projeler"),
            None,
        ),
    };
    Page {
        lang,
        kind: say.t("Test status", "Test durumu"),
        line: [title.1, Some(say.as_of(today))]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · "),
        title: title.0,
        tone,
        verdict,
        why: because,
        figures,
        sections,
        foot: say.foot(),
    }
}

fn capital(lang: Lang, s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some('i') if lang == Lang::Tr => format!("İ{}", c.as_str()),
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}
