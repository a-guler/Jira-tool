use std::io::Read as _;

use serde_json::json;

use super::content::{of_portfolio, of_release, Portfolio};
use super::*;
use crate::lead::ReportParts;

fn today() -> Day {
    crate::dates::day("2026-12-28").unwrap()
}

/// A file of a Word document.
fn part(docx: &[u8], name: &str) -> String {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).unwrap();
    let mut text = String::new();
    z.by_name(name).unwrap().read_to_string(&mut text).unwrap();
    text
}

/// The texts of a Word document; every part of it has to be well-formed XML.
fn words(docx: &[u8]) -> String {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(docx)).unwrap();
    let names: Vec<String> = z.file_names().map(|n| n.unwrap().to_string()).collect();
    assert!(names.len() == 8, "{names:?}");
    let mut out = String::new();
    for n in names {
        let mut xml = String::new();
        z.by_name(&n).unwrap().read_to_string(&mut xml).unwrap();
        let mut r = quick_xml::Reader::from_str(&xml);
        r.config_mut().check_end_names = true;
        loop {
            match r.read_event().unwrap_or_else(|e| panic!("{n}: {e}\n{xml}")) {
                quick_xml::events::Event::Eof => break,
                quick_xml::events::Event::Text(t) if n == "word/document.xml" => {
                    out.push_str(t.as_ref());
                    out.push('\n');
                }
                quick_xml::events::Event::GeneralRef(e) => {
                    let name: &str = e.as_ref();
                    out.push_str(&format!("&{name};"));
                }
                _ => {}
            }
        }
    }
    out
}

fn release() -> serde_json::Value {
    json!({
        "project": "SHOP", "version": "2.4", "release_date": "2026-12-31", "released": false, "days_left": 3,
        "stories": {"total": 3, "done": 1, "without_tests": [{"key": "SHOP-3", "summary": "Sepete ürün ekleme", "assignee": "Ayşe Demir"}]},
        "tests": {"total": 5, "passed": 3, "failed": 1, "other": 0, "not_run": 1, "pass_rate": 75.0},
        "executions": [{"key": "SHOP-401", "summary": "Regression", "todo": 1, "assignee": "Mehmet Kaya"}],
        "failing": [{"test": "SHOP-103", "summary": "Logout <clears> session & cart", "execution": "SHOP-401",
                     "bugs": [], "need": {"act": "report", "problems": [{"key": "SHOP-12"}]}}],
        "bugs": [{"key": "SHOP-12", "summary": "Ödeme iki kez alınıyor", "critical": true, "ncr": true, "assignee": "Işıl Öz"},
                 {"key": "SHOP-13", "summary": "Typo", "critical": false, "ncr": false, "assignee": ""}],
        "documents": {"requirements": {"total": 4, "passed": 2, "failed": 0, "open": 2, "without_story": 1, "whole": 0}, "clauses": null},
        "burndown": {"points": [{"day": "2026-12-21", "remaining": 4}, {"day": "2026-12-28", "remaining": 1}]},
        "next": [{"version": "2.5", "release_date": "2027-02-01", "days_left": 35}, {"version": "3.0", "release_date": "", "days_left": null}],
        "suggested": "no_go",
    })
}

#[test]
fn a_release_on_one_page() {
    let p = of_release(Lang::En, &release(), "Demo Web Shop", &[], today());
    assert_eq!((p.verdict.as_str(), p.tone), ("Not ready yet", Tone::Bad));
    assert_eq!(
        p.why,
        "1 critical NCR or bug is open, 1 test failed and 1 story has no test."
    );
    assert_eq!(
        p.line,
        "Release date: 31 December 2026 (in 3 days) · Status of 28 December 2026"
    );
    let of = |l: &str| p.figures.iter().find(|f| f.label == l).unwrap();
    assert_eq!(of("Tests run").value, "4 of 5");
    assert_eq!(
        (of("Tests passed").value.as_str(), of("Tests passed").tone),
        ("75%", Tone::Bad)
    );
    assert_eq!(of("Requirements verified").value, "2 of 4");
    assert!(!p.figures.iter().any(|f| f.label.starts_with("Standard")));
    // the worst first, with who has it: a failed test is with who has its problem
    let rows: Vec<Vec<&str>> = p.sections[0]
        .rows
        .iter()
        .map(|r| r.iter().map(|c| c.text.as_str()).collect())
        .collect();
    assert_eq!(
        rows[0],
        ["Critical NCR", "SHOP-12 Ödeme iki kez alınıyor", "Işıl Öz"]
    );
    assert_eq!((rows[1][0], rows[1][2]), ("Failed test", "Işıl Öz"));
    assert_eq!(rows[2][2], "Ayşe Demir");
    assert_eq!((rows[3][0], rows[3][2]), ("1 test to run", "Mehmet Kaya"));
    assert_eq!(p.sections[1].rows[1][1].text, "no release date");
    let t: Vec<&str> = p.sections[2].rows[0]
        .iter()
        .map(|c| c.text.as_str())
        .collect();
    assert_eq!(t, ["Tests still to run", "4", "1", "−3"]);
    assert_eq!(
        p.sections[2].rows[0][3].tone,
        Tone::Good,
        "fewer to run is better"
    );

    // since the last sign-off, where there is one
    let mut before = release();
    before["tests"]["pass_rate"] = json!(90.0);
    let so = json!({"decision": "no_go", "signed_by": "Ayşe", "signed_at": "2026-12-20T10:00:00Z", "report": before});
    let p = of_release(Lang::Tr, &release(), "Demo Web Shop", &[so], today());
    assert_eq!(p.verdict, "Henüz hazır değil");
    assert_eq!(p.why, "1 kritik NCR veya hata açık, 1 test başarısız ve 1 hikâyenin testi yok. Onaylayan: Ayşe, 20 Aralık 2026: Yayına çıkamaz.");
    let t = &p.sections[2];
    assert_eq!(
        (t.title.as_str(), t.heads[1].as_str()),
        ("Son onaydan bu yana", "20 Aralık 2026")
    );
    assert_eq!(
        (t.rows[2][1].text.as_str(), t.rows[2][3].text.as_str()),
        ("%90", "−15")
    );
    assert_eq!(t.rows[2][3].tone, Tone::Bad);

    // ready, with something the documents leave open
    let mut r = release();
    r["suggested"] = json!("go");
    let p = of_release(Lang::En, &r, "Shop", &[], today());
    assert_eq!((p.verdict.as_str(), p.tone), ("Ready", Tone::Good));
    assert_eq!(
        p.why,
        "Every required check is met. 2 requirements are not verified yet."
    );
}

#[test]
fn the_portfolio_on_one_page() {
    let projects = json!({"projects": [
        {"id": "SHOP", "key": "SHOP", "name": "Web Shop", "kind": "product", "health": {"level": "risk"}, "facts": {"stories": 5, "with_test": 3, "open_ncrs": 2}},
        {"id": "KIOSK", "key": "KIOSK", "name": "Store Kiosk", "kind": "project", "health": {"level": "good"}, "facts": {"stories": 5, "with_test": 5, "open_ncrs": 0}},
    ]});
    let releases = json!({"releases": [
        {"project": "SHOP", "version": "2.4", "release_date": "2026-12-31", "days_left": 3, "level": "risk", "stories": 3, "done": 0, "without_tests": [1, 2],
         "runs": {"total": 5, "fail": 1, "todo": 1, "executing": 0}, "executions": [1]},
        {"project": "KIOSK", "version": "1.0", "release_date": "", "days_left": null, "level": "good", "stories": 0, "done": 0, "executions": [1]},
        {"project": "KIOSK", "version": "0.1", "release_date": "2026-01-01", "days_left": -361, "level": "risk", "executions": []},
    ]});
    let plans = json!({"items": [
        {"kind": "execution", "key": "SHOP-401", "summary": "Regression", "assignee": "Mehmet Kaya", "runs": {"total": 4, "pass": 2, "fail": 1, "todo": 1, "executing": 0}},
        {"kind": "execution", "key": "SHOP-402", "summary": "Smoke", "assignee": "", "overdue": true, "days_to_due": -2, "runs": {"total": 2, "pass": 0, "fail": 0, "todo": 2, "executing": 0}},
        {"kind": "execution", "key": "SHOP-300", "summary": "Old", "done": true, "runs": {"total": 9, "fail": 9}},
    ]});
    let trend = json!({"since": "2026-11-28", "then": {"with_test_pct": 60.0, "passed_pct": 50.0, "ncrs": 1}, "now": {"with_test_pct": 80.0, "passed_pct": 50.0, "ncrs": 2}});
    let more = ReportParts {
        scope: Some("Customer: North: Stores".into()),
        changes: trend,
        ..Default::default()
    };
    let d = Portfolio {
        projects: &projects,
        releases: &releases,
        plans: &plans,
        more: &more,
        scope: "customer:north: stores",
    };
    let p = of_portfolio(Lang::En, &d, today());
    assert_eq!(
        (p.title.as_str(), p.line.as_str()),
        ("North: Stores", "Customer · Status of 28 December 2026")
    );
    assert_eq!((p.verdict.as_str(), p.tone), ("At risk", Tone::Bad));
    // one long overdue was probably released without Jira being told
    assert_eq!(p.why, "The release of the next 30 days is at risk. Web Shop 2.4: 1 test failed, 2 stories have no test, 1 test has not run.");
    let of = |l: &str| {
        p.figures
            .iter()
            .find(|f| f.label == l)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(
        (of("Projects on track"), of("Products on track")),
        ("1 of 1".into(), "0 of 1".into())
    );
    assert_eq!(
        (of("Stories with a test"), of("Tests passed")),
        ("80%".into(), "67%".into())
    );
    let who: Vec<&str> = p.sections[0]
        .rows
        .iter()
        .map(|r| r[2].text.as_str())
        .collect();
    assert_eq!(who, ["–", "Mehmet Kaya", "Unassigned"]);
    assert_eq!(p.sections[0].rows[2][0].text, "2 days overdue");
    assert_eq!(p.sections[1].rows.len(), 2);
    let t = &p.sections[2].rows;
    assert_eq!((t[0][3].text.as_str(), t[0][3].tone), ("+20", Tone::Good));
    assert_eq!(
        (t[1][3].text.as_str(), t[2][3].tone),
        ("unchanged", Tone::Bad)
    );
    // without a release soon the projects are the answer
    let none = json!({});
    let d = Portfolio {
        releases: &none,
        ..d
    };
    let p = of_portfolio(Lang::En, &d, today());
    assert_eq!((p.verdict.as_str(), p.tone), ("At risk", Tone::Bad));
    assert_eq!(
        p.why,
        "No release is due in the next 30 days. 1 of 2 products and projects is at risk."
    );
    // everything, in Turkish; nothing known yet is no error
    let none = json!({});
    let more = ReportParts::default();
    let d = Portfolio {
        projects: &none,
        releases: &none,
        plans: &none,
        more: &more,
        scope: "",
    };
    let p = of_portfolio(Lang::Tr, &d, today());
    assert_eq!(
        (p.title.as_str(), p.verdict.as_str()),
        ("Tüm ürünler ve projeler", "Yakında sürüm yok")
    );
    assert_eq!(p.sections[0].note, "Engel yok.");
    file(&p, Format::Pdf).unwrap();
}

#[test]
fn turkish_letters_are_in_both_files() {
    let p = of_release(Lang::Tr, &release(), "Çığ Şöförü İğdır", &[], today());
    let docx = file(&p, Format::Word).unwrap();
    let text = words(&docx);
    for t in [
        "Çığ Şöförü İğdır 2.4",
        "SHOP-12 Ödeme iki kez alınıyor",
        "Işıl Öz",
        "Henüz hazır değil",
    ] {
        assert!(text.contains(t), "{t}\n{text}");
    }
    assert!(
        text.replace('\n', "")
            .contains("Logout &lt;clears&gt; session &amp; cart"),
        "{text}"
    );
    assert!(part(&docx, "word/styles.xml").contains("tr-TR"));
    let pdf = file(&p, Format::Pdf).unwrap();
    assert!(pdf.starts_with(b"%PDF-1.7") && pdf.ends_with(b"%%EOF\n"));
    // read again by another library: the letters, and one page
    let pages = pdf_extract::extract_text_from_mem_by_pages(&pdf).unwrap();
    assert_eq!(pages.len(), 1);
    for t in [
        "Çığ Şöförü İğdır 2.4",
        "SHOP-12 Ödeme iki kez alınıyor",
        "Işıl Öz",
        "Henüz hazır değil",
    ] {
        assert!(pages[0].contains(t), "{t}\n{}", pages[0]);
    }
}

/// As much as there can be, with the longest texts.
fn full() -> Page {
    let long = "Ğ".repeat(400);
    let mut r = release();
    let mut b = vec![];
    for n in 0..40 {
        b.push(json!({"key": format!("LONGPROJECT-{n}"), "summary": long, "critical": n < 20, "ncr": true, "assignee": long}));
    }
    r["bugs"] = json!(b);
    r["documents"]["clauses"] = json!({"total": 1234, "passed": 1000, "failed": 200});
    r["next"] = json!((0..20).map(|n| json!({"version": format!("{n} {long}"), "release_date": "2027-02-01", "days_left": 35})).collect::<Vec<_>>());
    let so = json!({"decision": "go_with_risks", "signed_by": "Ayşe ".repeat(60), "signed_at": "2026-12-20T10:00:00Z", "report": r});
    of_release(Lang::Tr, &r, &long, &[so], today())
}

#[test]
fn whatever_it_says_it_is_one_page() {
    let mut p = full();
    let some = p.figures[0].clone();
    p.figures.resize(MOST_FIGURES, some);
    assert_eq!(
        (
            p.sections[0].rows.len(),
            p.sections[1].rows.len(),
            p.sections[2].rows.len()
        ),
        (10, 5, 4)
    );
    let (pdf, down) = pdf::made(&p).unwrap();
    assert!(down <= pdf::DOWN, "{down}");
    assert_eq!(
        pdf_extract::extract_text_from_mem_by_pages(&pdf)
            .unwrap()
            .len(),
        1
    );
    // for a look at the files
    if let Ok(at) = std::env::var("ONE_PAGE_OUT") {
        std::fs::write(format!("{at}/full.pdf"), &pdf).unwrap();
        std::fs::write(format!("{at}/full.docx"), file(&p, Format::Word).unwrap()).unwrap();
        let p = of_release(Lang::Tr, &release(), "Demo Web Shop", &[], today());
        std::fs::write(format!("{at}/release.pdf"), file(&p, Format::Pdf).unwrap()).unwrap();
        std::fs::write(
            format!("{at}/release.docx"),
            file(&p, Format::Word).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn a_text_is_cut_at_the_end_of_its_column() {
    let f = pdf::Font::regular().unwrap();
    let t = "Başarısız testler ve açık NCR'ler".repeat(4);
    let short = f.fit(&t, 8.5, 120.0);
    assert!(
        short.ends_with('…') && f.width(&short, 8.5) <= 120.0,
        "{short}"
    );
    assert_eq!(f.fit("kısa", 8.5, 120.0), "kısa");
    let l = f.wrap(&t, 9.0, 150.0, 3);
    assert!(l.len() == 3 && l[2].ends_with('…'), "{l:?}");
    assert_eq!(f.wrap("bir iki", 9.0, 150.0, 3), ["bir iki"]);
}
