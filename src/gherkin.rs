//! Test cases as Gherkin (Given / When / Then), for teams that run Cucumber tests.
//!
//! The steps stay the source: preconditions become Given, actions When, expected results Then,
//! so a test reads the same in either form.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::models::{Cases, SuggestedTest, TestStep};

/// One line of text without a Gherkin keyword, bullet or trailing full stop.
fn clean(text: &str) -> String {
    static KEYWORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(given|when|then|and|but|\*|-|•|\d{1,2}[.)])\s+").unwrap()
    });
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = one.as_str();
    while let Some(m) = KEYWORD.find(s) {
        s = &s[m.end()..];
    }
    let s = s.trim_end_matches(['.', ';']).trim();
    // "Open the page" -> "open the page", but keep "URL is shown", "I click" and "İstek"
    let first = s.split_whitespace().next().unwrap_or_default();
    let mut chars = first.chars();
    match chars.next() {
        Some(a)
            if a.is_uppercase() && !matches!(a, 'I' | 'İ') && chars.all(|c| !c.is_uppercase()) =>
        {
            a.to_lowercase().collect::<String>() + &s[a.len_utf8()..]
        }
        _ => s.to_string(),
    }
}

/// The items of a preconditions text (one per line or bullet).
fn items(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|l| l.split(" - "))
        .map(clean)
        .filter(|l| !l.is_empty())
        .collect()
}

/// The most characters of a table of cases in a scenario: Jira takes 32,767 per field.
const ROOM: usize = 22_000;

/// The cases as a data table: names of the columns first. What has no room is counted below it.
fn data_table(c: &Cases) -> Vec<String> {
    let cell = |x: &String| {
        x.replace('\\', "\\\\")
            .replace('|', "\\|")
            .replace('\n', "\\n")
    };
    let row = |r: &[String]| {
        format!(
            "  | {} |",
            r.iter().map(cell).collect::<Vec<_>>().join(" | ")
        )
    };
    let mut out = vec![row(&c.columns)];
    let mut used = 0;
    for r in &c.rows {
        let l = row(r);
        used += l.len();
        if used > ROOM {
            out.push(format!("  # {} more cases", c.rows.len() + 1 - out.len()));
            break;
        }
        out.push(l);
    }
    out
}

/// The scenario's steps, one per line, without indentation. The cases of the test follow the
/// first action as its data table.
pub fn body(t: &SuggestedTest) -> String {
    let text = steps_body(&t.preconditions, &t.steps);
    let Some(c) = t.cases.as_ref().filter(|c| !c.rows.is_empty()) else {
        return text;
    };
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("When "))
        .unwrap_or(0);
    let after = (at + 1).min(lines.len());
    lines.splice(after..after, data_table(c));
    lines.join("\n")
}

fn steps_body(preconditions: &str, steps: &[TestStep]) -> String {
    let mut lines: Vec<String> = vec![];
    let mut last = "";
    for (n, p) in items(preconditions).into_iter().enumerate() {
        lines.push(format!("{} {p}", if n == 0 { "Given" } else { "And" }));
        last = "Given";
    }
    for s in steps {
        let mut action = clean(&s.action);
        let data = clean(&s.data);
        if !action.is_empty() {
            if !data.is_empty() {
                action = format!("{action} using \"{}\"", data.replace('"', "'"));
            }
            lines.push(format!(
                "{} {action}",
                if last == "When" { "And" } else { "When" }
            ));
            last = "When";
        }
        let expected = clean(&s.expected);
        if !expected.is_empty() {
            lines.push(format!(
                "{} {expected}",
                if last == "Then" { "And" } else { "Then" }
            ));
            last = "Then";
        }
    }
    lines.join("\n")
}

/// A Scenario block, indented by `indent` spaces; `tags` go on the line above.
pub fn scenario(t: &SuggestedTest, tags: &[String], indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = String::new();
    if !tags.is_empty() {
        let tags: Vec<String> = tags
            .iter()
            .map(|t| format!("@{}", t.split_whitespace().collect::<Vec<_>>().join("_")))
            .collect();
        out.push_str(&format!("{pad}{}\n", tags.join(" ")));
    }
    out.push_str(&format!(
        "{pad}Scenario: {}\n",
        t.title.split_whitespace().collect::<Vec<_>>().join(" ")
    ));
    for l in body(t).lines() {
        out.push_str(&format!("{pad}  {l}\n"));
    }
    out
}

/// What the scenarios of a feature are grouped and tagged by: the story, or the clause of a
/// standard.
pub fn about(t: &SuggestedTest) -> String {
    match &t.source {
        Some(s) if t.covers.is_empty() => format!("{} {}", s.name, s.clause).trim().to_string(),
        _ => t.covers.clone(),
    }
}

/// One feature file: the tests of one story under its name, or of several stories with the story
/// key as each scenario's tag (one feature per file is all Cucumber reads).
pub fn feature(name: &str, tests: &[&SuggestedTest]) -> String {
    let mut by_story: BTreeMap<String, Vec<&SuggestedTest>> = BTreeMap::new();
    for t in tests {
        by_story.entry(about(t)).or_default().push(t);
    }
    let mut out = format!("Feature: {name}\n");
    for (story, ts) in by_story {
        out.push('\n');
        out.push_str(&format!("  # {story}\n"));
        for t in ts {
            out.push_str(&scenario(t, std::slice::from_ref(&story), 2));
            out.push('\n');
        }
    }
    out.trim_end().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(a: &str, d: &str, e: &str) -> TestStep {
        TestStep {
            action: a.into(),
            data: d.into(),
            expected: e.into(),
        }
    }

    #[test]
    fn steps_read_as_given_when_then() {
        let body = steps_body(
            "- A registered user\n- The cart is empty.",
            &[
                step("Open the login page", "", ""),
                step(
                    "Enter the e-mail and password",
                    "ayse@example.com",
                    "The dashboard is shown.",
                ),
                step("When I click Log out", "", "Then the login page is shown"),
                step("", "", "Back button does not restore the session"),
            ],
        );
        assert_eq!(
            body,
            "Given a registered user\n\
             And the cart is empty\n\
             When open the login page\n\
             And enter the e-mail and password using \"ayse@example.com\"\n\
             Then the dashboard is shown\n\
             When I click Log out\n\
             Then the login page is shown\n\
             And back button does not restore the session"
        );
        assert_eq!(clean("URL is shown."), "URL is shown");
        assert_eq!(clean("İndirim kodu girilir"), "İndirim kodu girilir");
        assert_eq!(clean("1. Çıkış yapılır."), "çıkış yapılır");
    }

    #[test]
    fn a_feature_tags_each_scenario_with_its_story() {
        let t = |title: &str, covers: &str| SuggestedTest {
            title: title.into(),
            covers: covers.into(),
            scenario: String::new(),
            criteria: vec![],
            test_type: "functional".into(),
            priority: "High".into(),
            preconditions: String::new(),
            steps: vec![step("Search 'shoe'", "", "Shoes are listed")],
            labels: vec![],
            components: vec![],
            assignee: None,
            test_set: None,
            also_covers: vec![],
            cases: None,
            source: None,
        };
        let (a, b) = (
            t("Search finds shoes", "SHOP-6"),
            t("Login  works", "SHOP-2"),
        );
        let f = feature("SHOP test cases", &[&a, &b]);
        assert!(f.starts_with("Feature: SHOP test cases\n\n  # SHOP-2\n  @SHOP-2\n  Scenario: Login works\n    When search 'shoe'\n    Then shoes are listed\n"));
        assert!(f.contains("  @SHOP-6\n  Scenario: Search finds shoes\n"));
        assert!(f.ends_with("Then shoes are listed\n"));
    }

    #[test]
    fn cases_are_the_data_table_of_the_first_action() {
        let row = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        let mut t: SuggestedTest = serde_json::from_value(serde_json::json!({
            "title": "Codes", "covers": "", "scenario": "", "test_type": "functional", "priority": "High",
            "preconditions": "Orders exist", "steps": [{"action": "Open each order", "expected": "The code is shown"}]
        }))
        .unwrap();
        t.cases = Some(Cases {
            columns: row("Code", "Meaning"),
            rows: vec![
                row("NEW", "New | not checked"),
                row("CHK", "Checked\nby hand"),
            ],
        });
        assert_eq!(
            body(&t),
            "Given orders exist\nWhen open each order\n  | Code | Meaning |\n  | NEW | New \\| not checked |\n  \
             | CHK | Checked\\nby hand |\nThen the code is shown"
        );
        t.cases.as_mut().unwrap().rows = vec![row("NEW", &"x".repeat(990)); 30];
        let b = body(&t);
        assert!(
            b.len() < 25_000 && b.contains("  # 9 more cases\nThen"),
            "{}",
            b.len()
        );
    }
}
