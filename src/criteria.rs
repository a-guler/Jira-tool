//! The acceptance criteria of a story one by one, and which of them the tests check.
//!
//! The app numbers the criteria itself (`C1`, `C2` …) and the AI only says for each number whether
//! a test checks it. The score is worked out from that, so it can be explained.
use std::sync::LazyLock;

use regex::Regex;

use crate::models::{CriterionCheck, Issue, StoryGap};

/// More than this are not told apart; the last one holds the rest.
const MOST: usize = 40;

/// The start of an entry of a list: "* ", "- ", "1.", "a)", "AC-2:", "[ ]", "(/)".
static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^([ \t]*)((?:[*#\-]{1,4}|[•–▪◦+]|\d{1,2}(?:\.\d{1,2})*[.)]|[a-z][.)]|(?:AC|KK|KÖ)[ _\-]?\d{1,3}\s*[:.)\-–]?|\[[ x]?\]|\([x/]\))\s+)(\S.*)$",
    )
    .unwrap()
});
/// A line that says what follows are the criteria.
static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^\s*(?:h[1-6]\.\s*|#{1,6}\s*|[*_+]+\s*)*(?:acceptance\s+(?:criteria|criterion|tests?)|kabul\s+(?:kriter(?:i|leri)|ölçüt(?:ü|leri)|koşul(?:u|ları)))\s*(?:\([^)]*\))?\s*[*_+:]*\s*$",
    )
    .unwrap()
});
/// Another heading: the criteria end there.
static OTHER_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:h[1-6]\.\s*\S|#{2,6}\s+\S|\*[^*]{2,60}\*:?\s*$|_[^_]{2,60}_:?\s*$|----)")
        .unwrap()
});
/// The words a step of a Given / When / Then text starts with.
static STEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^[*_]*(?:(?P<start>scenario(?: outline)?\s*:|senaryo(?: taslağı)?\s*:|(?:given|diyelim ki|farz (?:edelim|et) ki|varsayalım)\b)|(?P<more>examples:|örnekler:|(?:when|then|and|but|eğer ki|o zaman|ve|fakat|ama)\b))",
    )
    .unwrap()
});
static MACRO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(?:color|panel|noformat|quote|code)(?::[^}]*)?\}").unwrap());

/// The criteria of a story, and its description without them.
pub struct Found {
    pub list: Vec<String>,
    pub rest: String,
}

pub fn of(i: &Issue) -> Found {
    if !i.acceptance_criteria.trim().is_empty() {
        return Found {
            list: split(&i.acceptance_criteria),
            rest: i.description.clone(),
        };
    }
    match section(&i.description) {
        Some((text, rest)) if !split(&text).is_empty() => Found {
            list: split(&text),
            rest,
        },
        _ => Found {
            list: vec![],
            rest: i.description.clone(),
        },
    }
}

/// The part of a description under a heading "Acceptance criteria", and the description without it.
fn section(text: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let head = lines.iter().position(|l| HEADING.is_match(l))?;
    let mut end = head + 1;
    let (mut listed, mut gap) = (false, false);
    for l in &lines[head + 1..] {
        let entry = ENTRY.is_match(l);
        let step = STEP.is_match(l.trim());
        let other = OTHER_HEADING.is_match(l) && !entry;
        // a paragraph after the list speaks about something else
        if other
            || (listed && gap && !entry && !step && !l.trim().is_empty() && !l.starts_with(' '))
        {
            break;
        }
        listed |= entry || step;
        gap = l.trim().is_empty();
        end += 1;
    }
    let rest = [&lines[..head], &lines[end..]].concat().join("\n");
    Some((lines[head + 1..end].join("\n"), rest))
}

/// The criteria in a text, in their order.
pub fn split(text: &str) -> Vec<String> {
    let text = MACRO.replace_all(text, "");
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    // how deep an entry is: by its marks ("**") or by the space before them
    let depth = |c: &regex::Captures| {
        let marks = c[2].trim_end();
        let same = marks.len() > 1 && marks.chars().all(|x| "*#-".contains(x));
        let space = c[1]
            .chars()
            .map(|x| if x == '\t' { 4 } else { 1 })
            .sum::<usize>();
        space + if same { marks.len() - 1 } else { 0 }
    };
    let top = lines
        .iter()
        .filter_map(|l| ENTRY.captures(l))
        .map(|c| depth(&c))
        .min();
    let mut out: Vec<String> = vec![];
    let mut steps = false;
    for l in lines {
        let l = l.trim_end();
        if l.trim_start().starts_with("||") || HEADING.is_match(l) {
            continue; // the head of a table
        }
        let entry = ENTRY.captures(l);
        let first = match (&entry, top) {
            (Some(c), Some(top)) => depth(c) == top,
            // a line of its own between entries goes with the one before it
            (None, Some(_)) => out.is_empty(),
            _ => true,
        };
        let mut t = entry
            .as_ref()
            .map_or(l.trim(), |c| c.get(3).unwrap().as_str())
            .trim();
        // a box in front of an entry
        if let Some(c) = ENTRY.captures(t).filter(|c| c[2].starts_with(['[', '('])) {
            t = c.get(3).unwrap().as_str();
        }
        if t.starts_with('|') {
            t = t.trim_matches(|c: char| c == '|' || c.is_whitespace());
        }
        let step = STEP.captures(t);
        let starts = step.as_ref().is_some_and(|c| c.name("start").is_some());
        // "Scenario: …" and the "Given" below it are one
        let titled = out.last().is_some_and(|o| {
            let o = o.to_lowercase();
            (o.starts_with("scenario") || o.starts_with("senaryo")) && !o.contains('\n')
        });
        // in a Given / When / Then text, a line without a mark belongs to the one above
        let same = if starts {
            titled
        } else {
            step.is_some() || entry.is_none()
        };
        let goes_on = !first || steps && same;
        match out.last_mut() {
            Some(last) if goes_on => {
                last.push('\n');
                last.push_str(t);
            }
            _ => {
                steps = step.is_some();
                out.push(t.to_string());
            }
        }
    }
    // "The following applies:" is no criterion
    if out.len() > 1 && out[0].ends_with(':') && !out[0].contains('\n') {
        out.remove(0);
    }
    for t in &mut out {
        let words = t.trim_matches(|c: char| c == '*' || c == '_' || c.is_whitespace());
        *t = words.to_string();
    }
    out.retain(|t| t.chars().filter(|c| c.is_alphanumeric()).count() > 2);
    if out.len() > MOST {
        let more = out.split_off(MOST - 1);
        out.push(more.join("\n"));
    }
    out
}

/// The criteria as they stand in the question.
pub fn numbered(list: &[String]) -> String {
    let one = |(i, t): (usize, &String)| format!("C{}. {}", i + 1, t.replace('\n', "\n    "));
    list.iter()
        .enumerate()
        .map(one)
        .collect::<Vec<_>>()
        .join("\n")
}

/// "C2", "2", "AC 2." → 1
fn index(id: &str) -> Option<usize> {
    let n: String = id.chars().filter(char::is_ascii_digit).collect();
    n.parse::<usize>().ok()?.checked_sub(1)
}

/// Fit the AI's words to the criteria of the story and work out the score. `tests`: the tests
/// the AI was shown.
pub fn judge(g: &mut StoryGap, list: &[String], tests: &[&str]) {
    let said = std::mem::take(&mut g.criteria);
    let by_order = said.len() == list.len() && said.iter().all(|c| index(&c.id).is_none());
    let mut all: Vec<CriterionCheck> = match list {
        [] => said
            .into_iter()
            .filter(|c| !c.text.trim().is_empty())
            .take(MOST)
            .collect(),
        _ => {
            let mut all: Vec<CriterionCheck> = list
                .iter()
                .map(|t| CriterionCheck {
                    text: t.clone(),
                    ..Default::default()
                })
                .collect();
            for (i, c) in said.into_iter().enumerate() {
                let at = if by_order { Some(i) } else { index(&c.id) };
                if let Some(of) = at.and_then(|i| all.get_mut(i)) {
                    (of.verdict, of.tests) = (c.verdict, c.tests);
                }
            }
            all
        }
    };
    for (i, c) in all.iter_mut().enumerate() {
        c.id = format!("C{}", i + 1);
        c.tests.retain(|t| tests.contains(&t.as_str()));
        c.tests.sort();
        c.tests.dedup();
        if tests.is_empty() {
            c.verdict = "missing".into();
        }
        if c.verdict == "missing" {
            c.tests.clear();
        }
    }
    // the tests that are suggested name their criteria by number
    for t in &mut g.suggested_tests {
        let named = std::mem::take(&mut t.criteria);
        let of = named.iter().filter_map(|n| all.get(index(n)?));
        t.criteria = of.map(|c| c.text.clone()).collect();
        t.criteria.dedup();
    }
    if let Some(score) = score(&all) {
        g.coverage_score = score;
    }
    g.criteria = all;
}

/// The share of the criteria that tests check; one that is partly checked counts half. None when
/// the AI judged fewer than half of them.
pub fn score(all: &[CriterionCheck]) -> Option<u8> {
    let judged: Vec<f64> = all
        .iter()
        .filter_map(|c| match c.verdict.as_str() {
            "covered" => Some(1.0),
            "partial" => Some(0.5),
            "missing" => Some(0.0),
            _ => None,
        })
        .collect();
    if judged.is_empty() || judged.len() * 2 < all.len() {
        return None;
    }
    Some((100.0 * judged.iter().sum::<f64>() / judged.len() as f64).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(text: &str, want: &[&str]) {
        assert_eq!(split(text), want, "{text}");
    }

    #[test]
    fn lists_of_any_kind() {
        is(
            "* One is shown\n* Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "- One is shown\n- Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "# One is shown\n# Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "1. One is shown\n2) Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "AC1: One is shown\nAC-2 Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "* [x] One is shown\n* [ ] Two is hidden",
            &["One is shown", "Two is hidden"],
        );
        is(
            "One is shown\n\nTwo is hidden",
            &["One is shown", "Two is hidden"],
        );
        is("One is shown", &["One is shown"]);
        is(
            "||Case||Result||\n|empty|error|\n|10 €|saved|",
            &["empty|error", "10 €|saved"],
        );
        is("", &[]);
    }

    #[test]
    fn what_belongs_together() {
        is(
            "The following applies:\n* The list shows\n** the name\n** the date\nin this order\n* It is sorted",
            &["The list shows\nthe name\nthe date\nin this order", "It is sorted"],
        );
        is(
            "Given a cart\nWhen I pay\nThen it is empty\n\nGiven no cart\nWhen I pay\nThen an error is shown",
            &["Given a cart\nWhen I pay\nThen it is empty", "Given no cart\nWhen I pay\nThen an error is shown"],
        );
        is(
            "* Given a cart\n* When I pay\n* Then it is empty\n* Given no cart\n* Then an error is shown",
            &["Given a cart\nWhen I pay\nThen it is empty", "Given no cart\nThen an error is shown"],
        );
        is(
            "Scenario: Pay\nGiven a cart\nWhen I pay\nThen it is empty\nScenario: No cart\nGiven no cart\nThen an error",
            &["Scenario: Pay\nGiven a cart\nWhen I pay\nThen it is empty", "Scenario: No cart\nGiven no cart\nThen an error"],
        );
        let turkish = "Diyelim ki sepet dolu\nÖdeme yapıldığında\nO zaman sepet boşalır";
        is(turkish, &[turkish]);
    }

    #[test]
    fn found_in_the_description() {
        let issue = |d: &str, ac: &str| Issue {
            description: d.into(),
            acceptance_criteria: ac.into(),
            ..Default::default()
        };
        let f = of(&issue(
            "As a user I pay.\n\nh3. Acceptance Criteria\n* It is saved\n* It is sent\n\nh3. Notes\n* none",
            "",
        ));
        assert_eq!(f.list, ["It is saved", "It is sent"]);
        assert_eq!(f.rest, "As a user I pay.\n\nh3. Notes\n* none");
        let f = of(&issue(
            "Ödeme.\n*Kabul Kriterleri:*\n1. Kaydedilir\n2. Gönderilir\n\nEk bilgi yok.",
            "",
        ));
        assert_eq!(f.list, ["Kaydedilir", "Gönderilir"]);
        assert!(f.rest.ends_with("Ek bilgi yok."));
        let f = of(&issue("As a user I pay.", "- It is saved"));
        assert_eq!((f.list.len(), f.rest.as_str()), (1, "As a user I pay."));
        assert!(of(&issue(
            "Only a text about acceptance criteria in general.",
            ""
        ))
        .list
        .is_empty());
    }

    #[test]
    fn the_score_comes_from_the_criteria() {
        let c = |id: &str, verdict: &str, tests: &[&str]| CriterionCheck {
            id: id.into(),
            verdict: verdict.into(),
            tests: tests.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        };
        let list: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let gap = |criteria| StoryGap {
            coverage_score: 80,
            criteria,
            ..StoryGap::empty("S-1")
        };
        let mut g = gap(vec![
            c("C2", "partial", &["T-1", "T-9"]),
            c("1", "covered", &["T-1"]),
            c("C3", "missing", &["T-1"]),
        ]);
        judge(&mut g, &list, &["T-1"]);
        let short: Vec<_> = g
            .criteria
            .iter()
            .map(|c| (c.id.as_str(), c.verdict.as_str(), c.tests.len()))
            .collect();
        assert_eq!(
            short,
            [
                ("C1", "covered", 1),
                ("C2", "partial", 1),
                ("C3", "missing", 0),
                ("C4", "", 0)
            ]
        );
        assert_eq!((g.coverage_score, g.criteria[1].text.as_str()), (50, "b"));
        // too little was judged: the AI's own score stays
        let mut g = gap(vec![c("C1", "covered", &["T-1"])]);
        judge(&mut g, &list, &["T-1"]);
        assert_eq!(g.coverage_score, 80);
        // without tests nothing is covered
        let mut g = gap(vec![
            c("C1", "covered", &["T-1"]),
            c("C2", "covered", &[]),
            c("C3", "covered", &[]),
            c("C4", "covered", &[]),
        ]);
        judge(&mut g, &list, &[]);
        assert_eq!(g.coverage_score, 0);
        assert!(g
            .criteria
            .iter()
            .all(|c| c.verdict == "missing" && c.tests.is_empty()));
    }
}
