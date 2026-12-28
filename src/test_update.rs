//! Bringing an existing test in line with its changed story: the AI proposes the new steps, the
//! user corrects them, and they are written where the test keeps its steps.
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ai::complete_json_with;
use crate::analyzer::{language_rule, Analyzer};
use crate::config::JiraDeployment;
use crate::fit;
use crate::models::{Issue, TestStep};
use crate::specplan::DesignedStep;
use crate::stale::line_diff;
use crate::store::StoryChange;

pub const UPDATE_SYSTEM: &str = "You maintain test cases. A user story changed after its test was \
written. Bring the test in line with the story as it is now.
- Change only what the change of the story makes wrong or leaves unchecked. Every other step stays \
exactly as it is, word for word, in its place.
- Add a step where the story now asks for a check the test lacks; leave a step out only when what it \
checks is gone from the story.
- Do not make up names, limits or messages that neither the story nor the test has.
- steps: the WHOLE list of steps of the test after the change, each with action (one thing the \
tester does), data (the exact values to use; empty when the step needs none) and expected (the one \
result the tester can see).
- needed: false when the test still fits the story as it is; steps is then the list as it was.
- reason: one or two short sentences: what changed in the test and why, or why nothing has to change.";

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct Proposal {
    pub needed: bool,
    pub reason: String,
    pub steps: Vec<DesignedStep>,
}

/// Longest list of steps and text of a step that is written.
const MAX_STEPS: usize = 100;
const MAX_TEXT: usize = 5000;

/// The description with `steps` in place of the steps written in it. None: it has no list or
/// table of steps.
pub fn with_steps(d: &str, steps: &[TestStep]) -> Option<String> {
    let lines: Vec<&str> = d.lines().collect();
    let row = |l: &str| {
        let l = l.trim();
        let first = l.trim_start_matches('|').split('|').next().unwrap_or("");
        l.starts_with('|') && !l.starts_with("||") && first.trim().parse::<u32>().is_ok()
    };
    // a link or picture in a row has a | of its own: its cells cannot be told apart
    let own_bar = regex::Regex::new(r"\[[^\]]*\|[^\]]*\]|![^!]*\|[^!]*!|\\\|").unwrap();
    if lines.iter().any(|l| row(l) && own_bar.is_match(l)) {
        return None;
    }
    let cell = |s: &str| match s.trim() {
        "" => " ".to_string(),
        s => s.replace('|', "/").replace('\n', " "),
    };
    if let Some(first) = lines.iter().position(|l| row(l)) {
        let last = first + lines[first..].iter().take_while(|l| row(l)).count();
        let head = first > 0 && lines[first - 1].trim().starts_with("||");
        let with_data = steps.iter().any(|s| !s.data.trim().is_empty());
        let had_data = lines[first].trim().trim_matches('|').split('|').count() >= 4;
        let data = with_data || had_data;
        let mut new: Vec<String> = vec![];
        if head && had_data == data {
            new.push(lines[first - 1].to_string());
        } else if head {
            new.push("||#||Action||Test data||Expected result||".into());
        }
        new.extend(steps.iter().enumerate().map(|(i, s)| {
            let (a, e) = (cell(&s.action), cell(&s.expected));
            match data {
                true => format!("|{}|{a}|{}|{e}|", i + 1, cell(&s.data)),
                false => format!("|{}|{a}|{e}|", i + 1),
            }
        }));
        let from = first - usize::from(head);
        let mut out: Vec<String> = lines[..from].iter().map(|l| l.to_string()).collect();
        out.extend(new);
        out.extend(lines[last..].iter().map(|l| l.to_string()));
        return Some(out.join("\n"));
    }
    if crate::bugs::steps_from_description(d).is_empty() {
        return None;
    }
    // a numbered list: up to the empty line after its last item
    let item = regex::Regex::new(r"(?m)(?:^[ \t]*#\s+|(?:^|\s)\d{1,2}[.)]\s+)").unwrap();
    let all: Vec<_> = item.find_iter(d).collect();
    let (first, last) = (all.first()?, all.last()?);
    let white = first.as_str().len() - first.as_str().trim_start().len();
    let from = first.start() + white;
    let end = d[last.end()..]
        .find("\n\n")
        .or(d[last.end()..].find("\r\n\r\n"))
        .map_or(d.len(), |n| last.end() + n);
    let hash = first.as_str().trim().starts_with('#');
    let one = |(i, s): (usize, &TestStep)| {
        let mut t = match hash {
            true => format!("# {}", cell(&s.action)),
            false => format!("{}. {}", i + 1, cell(&s.action)),
        };
        if !s.data.trim().is_empty() {
            t.push_str(&format!(" ({})", cell(&s.data)));
        }
        if !s.expected.trim().is_empty() {
            t.push_str(&format!(" -> {}", cell(&s.expected)));
        }
        t
    };
    let list: Vec<String> = steps.iter().enumerate().map(one).collect();
    Some(format!("{}{}{}", &d[..from], list.join("\n"), &d[end..]))
}

/// Steps as entered or proposed, ready to be written.
fn clean(steps: Vec<TestStep>) -> Vec<TestStep> {
    let steps = steps.into_iter().map(|s| TestStep {
        action: s.action.trim().to_string(),
        data: s.data.trim().to_string(),
        expected: s.expected.trim().to_string(),
    });
    steps
        .filter(|s| !(s.action.is_empty() && s.expected.is_empty()))
        .collect()
}

/// Steps as entered, ready to be written, or what is wrong with them.
pub(crate) fn checked(steps: Vec<TestStep>) -> Result<Vec<TestStep>> {
    let steps = clean(steps);
    if steps.is_empty() {
        bail!("the test needs at least one step");
    }
    let long = |t: &String| t.chars().count() > MAX_TEXT;
    let too_long = |s: &TestStep| long(&s.action) || long(&s.data) || long(&s.expected);
    if steps.len() > MAX_STEPS || steps.iter().any(too_long) {
        bail!("the steps are too long");
    }
    Ok(steps)
}

/// What the AI gets about the test and its story.
fn question(
    story: &Issue,
    change: Option<&StoryChange>,
    test: &Issue,
    steps: &[TestStep],
) -> String {
    let mut p = vec![format!(
        "STORY {}: {}\n{}",
        story.key,
        story.summary,
        fit::text(&story.key, &story.description, fit::STORY)
    )];
    if !story.acceptance_criteria.trim().is_empty() {
        p.push(format!(
            "Acceptance criteria:\n{}",
            fit::text(&story.key, &story.acceptance_criteria, fit::CRITERIA)
        ));
    }
    if let Some(c) = change {
        let (added, removed) = line_diff(&c.before, &c.after);
        let list = |l: &[String]| l.iter().map(|x| format!("  {x}\n")).collect::<String>();
        p.push(format!(
            "WHAT CHANGED IN THE STORY\nRemoved:\n{}Added:\n{}",
            list(&removed),
            list(&added)
        ));
    }
    p.push(format!("TEST {}: {}\nSTEPS", test.key, test.summary));
    for (n, s) in steps.iter().enumerate() {
        p.push(format!(
            "{}. action: {}\n   data: {}\n   expected: {}",
            n + 1,
            s.action,
            s.data,
            s.expected
        ));
    }
    p.join("\n")
}

impl Analyzer {
    /// How the test could follow the change of its story: its steps now and proposed. Without an
    /// AI (`ai`: false) the steps as they are, to be changed by hand.
    pub async fn propose_test_update(
        &self,
        project: &str,
        test: &str,
        story: &str,
        ai: bool,
    ) -> Result<Value> {
        let (found, story) = tokio::join!(self.steps_of(test), self.issue(story));
        let ((test, steps), story) = (found?, story?);
        let tool = !self.jira.test_steps(&test.key).await?.is_empty();
        if steps.is_empty() {
            bail!(
                "{} has no steps the app can read. Change it in Jira",
                test.key
            );
        }
        let cloud = !self.s.demo_mode && self.s.jira_deployment == JiraDeployment::Cloud;
        if (tool && cloud) || (!tool && with_steps(&test.description, &steps).is_none()) {
            bail!(
                "the steps of {} cannot be written by the app. Change them in Jira",
                test.key
            );
        }
        let mut out = json!({"test": test.key, "summary": test.summary, "story": story.key,
                             "steps": steps, "in_description": !tool});
        if !ai {
            out["proposed"] = json!(steps);
            return Ok(out);
        }
        let change = self.store.story_change(project, &story.key)?;
        let kn = self.knowledge(project);
        let system = format!(
            "{UPDATE_SYSTEM}{}{}",
            kn.system_text(),
            language_rule(&self.s.output_language)
        );
        let user = question(&story, change.as_ref(), &test, &steps);
        let p: Proposal = complete_json_with(self.ai.as_ref(), &system, &user, true).await?;
        let new = clean(
            p.steps
                .into_iter()
                .map(|s| TestStep {
                    action: s.action,
                    data: s.data,
                    expected: s.expected,
                })
                .collect(),
        );
        // an answer without steps leaves the test as it is
        let needed = p.needed && !new.is_empty() && new != steps;
        out["needed"] = json!(needed);
        out["reason"] = json!(p.reason.trim());
        out["proposed"] = json!(if needed { &new } else { &steps });
        Ok(out)
    }

    /// Write the approved steps. `was`: the steps the user saw; nothing is written when somebody
    /// changed them in Jira meanwhile.
    pub async fn update_test(
        &self,
        project: &str,
        test: &str,
        was: &[TestStep],
        steps: Vec<TestStep>,
    ) -> Result<Value> {
        let steps = checked(steps)?;
        let _writing = self.store.begin_write(project, "updating a test")?;
        let (issue, now) = self.steps_of(test).await?;
        if clean(now.clone()) != clean(was.to_vec()) {
            bail!("the steps of {test} were changed in Jira meanwhile. Open the dialog again");
        }
        if self.s.dry_run {
            tracing::info!("[dry-run] would write {} steps to {test}", steps.len());
            return Ok(json!({"dry_run": true, "steps": steps.len()}));
        }
        let place = match self.jira.replace_steps(&issue.key, &steps).await? {
            Some(tool) => tool,
            None => {
                let Some(text) = with_steps(&issue.description, &steps) else {
                    bail!("the steps of {test} cannot be written by the app. Change them in Jira");
                };
                self.jira.change_description(&issue.key, &text).await?;
                "description"
            }
        };
        Ok(json!({"dry_run": false, "steps": steps.len(), "in": place}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bugs::steps_from_description;

    fn step(a: &str, d: &str, e: &str) -> TestStep {
        TestStep {
            action: a.into(),
            data: d.into(),
            expected: e.into(),
        }
    }

    #[test]
    fn steps_are_replaced_in_the_description_only() {
        let new = [
            step("Open the cart", "", "Cart shown"),
            step("Pay", "", "Paid"),
        ];
        let table = "*Covers:* S-1\n\nh3. Steps\n||#||Action||Expected result||\n|1|Open|Shown|\n|2|Buy|Bought|\n|3|Leave|Left|\n\nh3. Note\nKeep me";
        let d = with_steps(table, &new).unwrap();
        assert_eq!(steps_from_description(&d), new);
        assert!(d.starts_with(
            "*Covers:* S-1\n\nh3. Steps\n||#||Action||Expected result||\n|1|Open the cart|"
        ));
        assert!(d.ends_with("|2|Pay|Paid|\n\nh3. Note\nKeep me"), "{d}");
        // test data that was not there before gets its column
        let data = [step("Pay", "card 4111", "Paid")];
        let d = with_steps(table, &data).unwrap();
        assert!(d.contains("||Test data||"), "{d}");
        assert_eq!(steps_from_description(&d), data);

        let list = "Intro.\n1. Open -> Shown\n2. Buy -> Bought\n\nKeep me";
        let d = with_steps(list, &new).unwrap();
        assert_eq!(
            d,
            "Intro.\n1. Open the cart -> Cart shown\n2. Pay -> Paid\n\nKeep me"
        );
        let hash = "h3. Steps\n# Open -> Shown\n# Buy -> Bought";
        assert_eq!(
            with_steps(hash, &new).unwrap(),
            "h3. Steps\n# Open the cart -> Cart shown\n# Pay -> Paid"
        );
        assert_eq!(with_steps("No steps here", &new), None);
        for own in [
            "Open [the page|http://x/]",
            "See !cart.png|thumbnail!",
            "a \\| b",
        ] {
            let d = format!("||#||Action||Expected result||\n|1|{own}|Shown|");
            assert_eq!(with_steps(&d, &new), None, "{own}");
        }
    }
}
