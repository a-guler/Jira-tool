//! Changing tests that are in Jira already with the AI: the user says what should be different,
//! and gets the changed test to look at. Nothing is kept or written here: the page has the
//! conversation and the changes, and saves them like changes made by hand.
use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::complete_json_with;
use crate::analyzer::{clip, language_rule, Analyzer};
use crate::answer::plain;
use crate::feedback::{
    differences, list, message, origins, other_drafts, quiet, revised_steps, said_so_far, Merge,
    Past, Remember, Said, ANSWER_RULES,
};
use crate::fit;
use crate::models::TestStep;
use crate::repository::Fields;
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

pub const EDIT_MANY_SYSTEM: &str = "You help a test engineer who maintains test cases that are in \
use in Jira. They tell you once what should be different in SEVERAL tests, and you look at each test \
on its own and change those the message concerns.
- Do what the message asks, completely, in every test it concerns, and nothing else. What it does not \
concern stays exactly as it is, word for word, also when you would write it differently.
- A test the message does not concern is not changed.
- They know the application and the project better than you: what they say about it is right, also \
where a test or a story says something else.
- Do not make up what neither they nor the texts below say (names of buttons, limits, messages).
- When asked to compare the tests with their stories: correct what contradicts the story and add the \
checks the story asks for that belong to this test and are missing.

A TEST
- steps: action (one thing the tester does), data (the exact values to use; empty when the step \
needs none), expected (the one result the tester can see; it may be empty where the step only leads \
to the next one).
- Where something is in the application, or what it is called: correct every place it concerns.
- title and preconditions change only when the message asks for it or when they no longer fit the \
steps.
- A test without steps gets steps only when the message asks for them.

THE ANSWER
- checked: write this FIRST, one entry for every test in the order they are given: test (its key) \
and change: the words in this test that the message concerns and what becomes of them, or empty when \
there are none. Read the title, the preconditions and every action, data and expected result of each \
test for this. A name may be written without quotation marks, in other letters or with an ending.
- tests: every test whose change is not empty, each as a WHOLE with the parts you did not change: \
test (its key), title, preconditions, steps, and note (empty, or one short sentence when something \
about this test is not known or has to be checked by the user).
- remember: what the user said that also holds for the other tests of this project, at most 3. Each \
with text (one full sentence that is clear without this conversation) and kind (application: where \
something is in the application or what it is called; test_rules: how test cases are to be written; \
rules: a rule of the business; environment: the test environment or test data). Empty when the team \
knowledge says it already.
";

/// Tests changed with one message, and characters of tests and stories in one question.
pub const MANY: usize = 5;
const ROOM: usize = 60_000;

const KEEP_LANGUAGE: &str = "Write a test in the language its steps have now, also when the \
message or the story is in another one, unless the message asks for another language.";

/// Turkish, when the steps are: small models translate them to the language of the message
/// unless they are told.
fn turkish(steps: &[TestStep]) -> Option<&'static str> {
    const OWN: [char; 6] = ['ı', 'ğ', 'ş', 'İ', 'Ğ', 'Ş'];
    let text = |s: &TestStep| s.action.contains(OWN) || s.expected.contains(OWN);
    steps.iter().any(text).then_some("Turkish")
}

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

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EditedOne {
    pub test: String,
    pub title: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<DesignedStep>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Checked {
    pub test: String,
    #[serde(default)]
    pub change: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct EditedTests {
    /// What the message changes in each test: thought through before the tests are written
    pub checked: Vec<Checked>,
    pub tests: Vec<EditedOne>,
    #[serde(default)]
    pub remember: Vec<Remember>,
}

/// One of several tests, with what the page knows about it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Among {
    pub test: String,
    pub stories: Vec<String>,
    /// The story that changed after the test was written
    pub changed: String,
}

/// A test read from Jira to be changed.
struct Read {
    fields: Fields,
    steps: Vec<TestStep>,
    draft: Value,
    of: Among,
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
        about.push_str(&self.what_changed(project, &ask.changed)?);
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

    /// How a story changed after its test was written, for a prompt.
    fn what_changed(&self, project: &str, story: &str) -> Result<String> {
        if story.is_empty() {
            return Ok(String::new());
        }
        let Some(c) = self.store.story_change(project, story)? else {
            return Ok(String::new());
        };
        let (added, removed) = line_diff(&c.before, &c.after);
        let list = |l: &[String]| l.iter().map(|x| format!("  {x}\n")).collect::<String>();
        Ok(format!(
            "\nWHAT CHANGED IN {story} AFTER THE TEST WAS WRITTEN\nRemoved:\n{}Added:\n{}",
            list(&removed),
            list(&added)
        ))
    }

    /// Read a test to be changed, or say why it cannot be.
    async fn readable(&self, project: &str, of: &Among) -> std::result::Result<Read, String> {
        let told = |e: anyhow::Error| format!("{e:#}");
        if self.may_not_tell(project, &of.test).map_err(told)? {
            return Err("the text of its standard may not be sent to the AI server".into());
        }
        let (fields, steps) = self.editable(&of.test).await.map_err(told)?;
        if steps.len() > MAX_STEPS {
            return Err(format!("it has more than {MAX_STEPS} steps"));
        }
        let shown = Shown {
            title: fields.title.clone(),
            preconditions: fields.preconditions.clone(),
            steps: steps.clone(),
        };
        Ok(Read {
            draft: shown.draft(),
            of: of.clone(),
            fields,
            steps,
        })
    }

    /// One message for several tests: `{changed: [{test, was, steps_were, draft, changes, note}],
    /// same, failed: [{test, why}], remember}`. Nothing is saved. Tests the answer does not name
    /// are in `failed`: they were not looked at.
    pub async fn ai_edit_many(&self, project: &str, text: &str, l: &[Among]) -> Result<Value> {
        let text = message(text)?;
        let read = l.iter().map(|t| self.readable(project, t));
        let read = futures::future::join_all(read).await;
        let (mut tests, mut failed) = (vec![], vec![]);
        for (t, r) in l.iter().zip(read) {
            match r {
                Ok(r) => tests.push(r),
                Err(why) => failed.push(json!({"test": t.test, "why": why})),
            }
        }
        let (mut changed, mut same, mut remember) = (vec![], vec![], vec![]);
        // long tests are asked about in more than one question
        while !tests.is_empty() {
            let mut size = 0;
            let fits = tests.iter().take_while(|t| {
                size += t.draft.to_string().len();
                size <= ROOM
            });
            let n = fits.count().max(1);
            let part: Vec<Read> = tests.drain(..n).collect();
            let mut r = self.ask_part(project, text, &part).await?;
            remember.append(&mut r.remember);
            for t in part {
                let key = &t.of.test;
                let its = |k: &str| plain(k) == plain(key);
                let Some(i) = r.tests.iter().position(|x| its(&x.test)) else {
                    let mut of = r.checked.iter().filter(|c| its(&c.test));
                    match of.next().is_some_and(|c| c.change.trim().is_empty()) {
                        true => same.push(key.clone()),
                        false => {
                            let why = "the AI did not answer about this test: try it again";
                            failed.push(json!({"test": key, "why": why}));
                        }
                    }
                    continue;
                };
                let x = r.tests.remove(i);
                let new = edited(
                    &t.draft,
                    EditedTest {
                        title: x.title,
                        preconditions: x.preconditions,
                        steps: x.steps,
                        ..EditedTest::default()
                    },
                );
                if new == t.draft {
                    same.push(key.clone());
                    continue;
                }
                changed.push(json!({
                    "test": key, "was": t.fields, "steps_were": t.steps, "draft": new,
                    "changes": differences(&t.draft, &new), "note": clip(x.note.trim(), 500),
                }));
            }
        }
        Ok(json!({
            "changed": changed, "same": same, "failed": failed,
            "remember": self.new_facts(project, remember),
        }))
    }

    async fn ask_part(&self, project: &str, text: &str, part: &[Read]) -> Result<EditedTests> {
        let mut stories: Vec<&str> = vec![];
        for s in part.iter().flat_map(|t| t.of.stories.iter().take(2)) {
            if !stories.contains(&s.as_str()) {
                stories.push(s);
            }
        }
        let told = stories.iter().map(|s| self.told_story(s));
        let told = futures::future::join_all(told).await;
        let mut user = format!("Project {project}.\n");
        if !told.is_empty() {
            let each = (ROOM / told.len()).min(fit::STORY);
            let of = stories.iter().zip(&told);
            let of: Vec<String> = of.map(|(k, t)| fit::text(k, t, each)).collect();
            user.push_str(&format!("\nTHE STORIES\n{}\n", of.join("\n\n")));
        }
        let mut seen = vec![];
        for story in part.iter().map(|t| &t.of.changed) {
            if !seen.contains(&story) {
                user.push_str(&self.what_changed(project, story)?);
                seen.push(story);
            }
        }
        user.push_str("\nTHE TESTS AS THEY ARE NOW\n");
        for t in part {
            let mut d = t.draft.clone();
            d["test"] = json!(t.of.test);
            d["stories"] = json!(t.of.stories);
            if let Some(l) = turkish(&t.steps) {
                d["language"] = json!(l);
            }
            user.push_str(&format!("{}\n", serde_json::to_string(&d)?));
        }
        user.push_str(&format!("\nTHE USER'S MESSAGE\n{text}\n"));
        let k = self.knowledge(project);
        let system = format!(
            "{EDIT_MANY_SYSTEM}{}\n{}\n\n{KEEP_LANGUAGE} It is named in \
             `language` where it is known: write every step of that test in it.\nWrite `note` in the language of the \
             user's message.",
            k.system_text(),
            k.story_text(stories.first().copied().unwrap_or_default(), &user),
        );
        complete_json_with(self.ai.as_ref(), &system, &user, true).await
    }

    /// The AI changes a test as the user says, or answers. Nothing is saved: `{reply, draft,
    /// changes, from, remember}`, where `from` tells for each step which one it was before.
    pub async fn ai_edit(&self, project: &str, test: &str, ask: &Ask) -> Result<Value> {
        let text = message(&ask.text)?;
        if ask.now.steps.len() > MAX_STEPS {
            bail!("the test has more than {MAX_STEPS} steps: change it by hand");
        }
        if self.may_not_tell(project, test)? {
            bail!("the text of this standard may not be sent to the AI server: release its chapter on the page of the standard → Data sent to the AI, or change the test by hand");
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
            false => match turkish(&t.steps) {
                Some(l) => format!("{KEEP_LANGUAGE} The steps are in {l}."),
                None => KEEP_LANGUAGE.into(),
            },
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

    #[test]
    fn a_turkish_test_is_recognized() {
        let of = |a: &str| {
            let s: TestStep = serde_json::from_value(step(a, "")).unwrap();
            turkish(&[s])
        };
        assert_eq!(of("Alanı seç"), Some("Turkish"));
        assert_eq!(of("Click New zone"), None);
        assert_eq!(of("Öffne die Übersicht"), None);
    }
}
