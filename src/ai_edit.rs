//! Changing tests that are in Jira already with the AI: the user says what should be different,
//! and gets the changed test to look at. Nothing is kept or written here: the page has the
//! conversation and the changes, and saves them like changes made by hand.
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::complete_json_with;
use crate::analyzer::{clip, language_rule, Analyzer};
use crate::feedback::{
    differences, list, message, origins, other_drafts, quiet, revised_steps, said_so_far, Merge,
    Past, Remember, Said, ANSWER_RULES,
};
use crate::fit;
use crate::models::TestStep;
use crate::specplan::DesignedStep;
use crate::stale::line_diff;

pub const EDIT_SYSTEM: &str = "You help a test engineer who maintains test cases that are in use \
in Jira. They tell you what should be different in ONE test, and you change it.
- Do what their last message asks, completely, and nothing else. What it does not concern stays \
exactly as it is, word for word, also when you would write it differently.
- Return the WHOLE test, with the parts you did not change.
- They know the application and the project better than you: what they say about it is right, also \
where the test or the story says something else.
- Do not make up what neither they nor the texts below say (names of buttons, limits, messages). \
When you need something you do not know, change what you can and ask for it in `reply`.
- When asked to compare the test with its story: correct what contradicts the story and add the \
checks the story asks for that belong to this test and are missing. When the test fits the story, \
leave it as it is and say so in `reply`.
- When the message is only a question, leave the test as it is and answer it in `reply`.
- When the test has no steps yet, write them from its title, its description and its story.

THE TEST
- steps: action (one thing the tester does), data (the exact values to use; empty when the step \
needs none), expected (the one result the tester can see; it may be empty where the step only \
leads to the next one).
- More steps: split steps that do several things, and add the missing checks. Fewer steps: join \
steps that belong together and leave out trivial ones, but keep every check that matters.
- Where something is in the application, or what it is called: correct every place it concerns.
- title and preconditions change only when the message asks for it or when they no longer fit the \
steps.
";

/// Steps a test can have to be changed here: as many as can be written.
const MAX_STEPS: usize = 100;

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EditedTest {
    pub reply: String,
    pub title: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
    #[serde(default)]
    pub cleared: Vec<String>,
    #[serde(default)]
    pub remember: Vec<Remember>,
}

/// A test as it is on the page, with the changes that are not in Jira yet.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub title: String,
    /// None: the test has no field for them that can be changed
    pub preconditions: Option<String>,
    pub steps: Vec<TestStep>,
}

impl Shown {
    fn draft(&self) -> Value {
        let step = |s: &TestStep| json!({"action": s.action.trim(), "data": s.data.trim(), "expected": s.expected.trim()});
        let steps: Vec<Value> = self.steps.iter().map(step).collect();
        let mut d = json!({"title": self.title.trim(), "steps": steps});
        if let Some(p) = &self.preconditions {
            d["preconditions"] = json!(p.trim());
        }
        d
    }
}

/// What the user wants to be different in a test.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub text: String,
    #[serde(flatten)]
    pub now: Shown,
    /// The stories it verifies
    pub stories: Vec<String>,
    /// The one of them that changed after the test was written
    pub changed: String,
    /// The titles of the other tests of these stories
    pub others: Vec<String>,
    pub said: Vec<Said>,
}

/// The answer on top of the test as it was.
fn edited(old: &Value, r: EditedTest) -> Value {
    let m = Merge::new(old, &r.cleared);
    let mut new = json!({
        "title": m.needed("title", &r.title, 250),
        "steps": revised_steps(old, r.steps, MAX_STEPS, ""),
    });
    if old["preconditions"].is_string() {
        new["preconditions"] = m.text("preconditions", &r.preconditions);
    }
    quiet(old, new)
}

impl Analyzer {
    /// Whether the test came from a standard whose text may not be sent to the AI.
    fn may_not_tell(&self, project: &str, test: &str) -> Result<bool> {
        let all = self.store.list_drafts(project, Some("published"))?;
        let mut its = all.iter().filter(|d| d.jira_key.as_deref() == Some(test));
        Ok(its.any(|d| !self.store.may_tell(&d.test)))
    }

    /// What the AI should know about a test besides the test itself.
    async fn about_test(&self, project: &str, test: &str, ask: &Ask) -> Result<String> {
        let (issue, before) = tokio::join!(self.issue(test), self.jira.test_preconditions(test));
        let issue = issue?;
        let mut about = String::new();
        if !ask.stories.is_empty() {
            about.push_str("THE STORY IT TESTS\n");
        }
        for k in ask.stories.iter().take(4) {
            about.push_str(&format!("{}\n", self.told_story(k).await));
        }
        if !ask.changed.is_empty() {
            if let Some(c) = self.store.story_change(project, &ask.changed)? {
                let (added, removed) = line_diff(&c.before, &c.after);
                let list = |l: &[String]| l.iter().map(|x| format!("  {x}\n")).collect::<String>();
                about.push_str(&format!(
                    "\nWHAT CHANGED IN {} AFTER THE TEST WAS WRITTEN\nRemoved:\n{}Added:\n{}",
                    ask.changed,
                    list(&removed),
                    list(&added)
                ));
            }
        }
        let others = ask.others.iter().map(String::as_str).collect();
        about.push_str(&other_drafts(
            "OTHER TESTS OF THE STORY (do not repeat what they check)",
            others,
        ));
        let before = before.unwrap_or_default();
        if ask.now.preconditions.is_none() && !before.is_empty() {
            about.push_str(&format!(
                "\n\nITS PRECONDITIONS (kept in Jira on their own: they cannot be changed here)\n- {}",
                before.join("\n- ")
            ));
        }
        // the description often holds the steps: it is only of use when there are none yet
        if ask.now.steps.is_empty() && !issue.description.trim().is_empty() {
            about.push_str(&format!(
                "\n\nITS DESCRIPTION\n{}",
                fit::text(test, &issue.description, fit::STORY)
            ));
        }
        Ok(about)
    }

    /// The AI changes a test as the user says, or answers. Nothing is saved: `{reply, draft,
    /// changes, from, remember}`, where `from` tells for each step which one it was before.
    pub async fn ai_edit(&self, project: &str, test: &str, ask: &Ask) -> Result<Value> {
        let text = message(&ask.text)?;
        if ask.now.steps.len() > MAX_STEPS {
            bail!("the test has more than {MAX_STEPS} steps: change it by hand");
        }
        if self.may_not_tell(project, test)? {
            bail!("the text of this standard may not be sent to the AI server: release its chapter under Standards → Data sent to the AI, or change the test by hand");
        }
        let old = ask.now.draft();
        let about = self.about_test(project, test, ask).await?;
        let said: Past = {
            let of = ask.said.iter();
            of.map(|s| (s.text.clone(), s.reply.clone(), s.undone))
                .collect()
        };
        let user = format!(
            "Project {project}.\n\n{about}\n\nTHE TEST AS IT IS NOW\n{}\n{}\nTHE USER'S MESSAGE\n{text}\n",
            serde_json::to_string(&old)?,
            said_so_far(&said)
        );
        let k = self.knowledge(project);
        let story = ask.stories.first().map_or("", String::as_str);
        let system = format!(
            "{EDIT_SYSTEM}\n{ANSWER_RULES}{}\n{}\n\n{}\nWrite `reply` in the language of the \
             user's message.",
            k.system_text(),
            k.story_text(story, &user),
            self.language_of(&ask.now)
        );
        let mut r: EditedTest = complete_json_with(self.ai.as_ref(), &system, &user, true).await?;
        let reply = clip(std::mem::take(&mut r.reply).trim(), 1000);
        let remember = std::mem::take(&mut r.remember);
        let new = edited(&old, r);
        if reply.is_empty() && new == old {
            bail!("the AI gave no usable answer: send the message again or rephrase it");
        }
        Ok(json!({
            "reply": reply, "changes": differences(&old, &new),
            "from": origins(list(&old, "steps"), list(&new, "steps")),
            "remember": self.new_facts(project, remember), "draft": new,
        }))
    }

    /// A test stays in the language it has; a new one gets the language of the settings.
    fn language_of(&self, t: &Shown) -> String {
        match t.steps.is_empty() {
            true => language_rule(&self.s.output_language),
            false => "Write the test in the language its steps have now, also when the message or \
                      the story is in another one, unless the message asks for another language."
                .into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::field;

    fn step(a: &str, e: &str) -> Value {
        json!({"action": a, "data": "", "expected": e})
    }
    fn answer(title: &str, steps: Vec<Value>) -> EditedTest {
        serde_json::from_value(json!({"reply": "Done", "title": title, "steps": steps})).unwrap()
    }

    #[test]
    fn what_the_answer_leaves_out_stays() {
        let old = json!({"title": "Login works", "preconditions": "A user", "steps": [
            step("Open /login", ""), step("Enter valid credentials", "The dashboard is shown")]});
        // no title, no preconditions, and a known step without its expected result
        let new = edited(
            &old,
            answer(
                "",
                vec![
                    step("Open /login", ""),
                    step("Enter valid credentials", ""),
                    step("Look at the header", "The name of the user is shown"),
                ],
            ),
        );
        assert_eq!(field(&new, "title"), "Login works");
        assert_eq!(field(&new, "preconditions"), "A user");
        assert_eq!(new["steps"][0]["expected"], "");
        assert_eq!(new["steps"][1]["expected"], "The dashboard is shown");
        let from = origins(list(&old, "steps"), list(&new, "steps"));
        assert_eq!(from, [Some(0), Some(1), None]);
        // an answer without steps leaves them
        assert_eq!(edited(&old, answer("", vec![])), old);
        // preconditions that cannot be changed are not made up
        let mut bare = old.clone();
        bare.as_object_mut().unwrap().remove("preconditions");
        let mut r = answer("", vec![]);
        r.preconditions = "Something".into();
        assert_eq!(edited(&bare, r), bare);
    }

    #[test]
    fn a_moved_step_is_the_same_step() {
        let l = [
            step("Open the cart page", "The cart is shown"),
            step("Enter the discount code", "The code is accepted"),
            step("Look at the total", "It is lower"),
        ];
        let new = [l[1].clone(), l[2].clone(), l[0].clone()];
        assert_eq!(origins(&l, &new), [Some(1), Some(2), Some(0)]);
    }
}
