//! Shared data types.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Link {
    pub link_type: String,
    pub direction: String, // inward | outward
    pub key: String,
    pub issue_type: String,
}

/// A link type of Jira and how it reads from both sides ("tests" / "is tested by").
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LinkKind {
    pub name: String,
    pub inward: String,
    pub outward: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Issue {
    pub key: String,
    pub issue_type: String,
    pub summary: String,
    pub description: String,
    pub acceptance_criteria: String,
    pub status: String,
    /// The status is in Jira's "done" category (closed, resolved, ...).
    #[serde(default)]
    pub done: bool,
    /// What Jira says, where the rules of the team say otherwise ([`crate::reading`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_in_jira: Option<bool>,
    pub priority: String,
    /// Value of the severity field (if one is configured).
    #[serde(default)]
    pub severity: String,
    pub components: Vec<String>,
    pub labels: Vec<String>,
    /// Extra fields read for NCRs, e.g. ("Root cause", "…").
    #[serde(default)]
    pub details: Vec<(String, String)>,
    pub parent: String,
    pub links: Vec<Link>,
    /// Links that do not count by the rules of the team ([`crate::linkrules`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_links: Vec<Link>,
    /// Created / last updated / resolved, as Jira gives them (ISO 8601); empty if unknown.
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub resolved: String,
    /// How it was closed: "Done", "Won't Do", "Duplicate"; empty while it is open.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resolution: String,
    #[serde(default)]
    pub fix_versions: Vec<String>,
    /// Affects Version/s: the releases a bug was found in; many teams also set the release
    /// a test execution or test plan tests here instead of in Fix Version/s.
    #[serde(default)]
    pub affects_versions: Vec<String>,
    /// Display name of the assignee; empty = unassigned.
    #[serde(default)]
    pub assignee: String,
    /// The assignee's Jira id: account id on Cloud, user name on Data Center / Server.
    #[serde(default)]
    pub assignee_id: String,
    /// Due date (YYYY-MM-DD); empty = none.
    #[serde(default)]
    pub due_date: String,
    /// Planned end (YYYY-MM-DD) from a field such as Xray's "End Date" or "Target end"; empty = none.
    #[serde(default)]
    pub end_date: String,
    /// The steps of a test, where they were read ([`crate::jira::JiraApi::steps_of`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<TestStep>,
    /// The sprints it is or was in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sprints: Vec<Sprint>,
}

impl Issue {
    /// All links, also those the link rules put aside: an NCR or bug is there, however it was
    /// linked and whichever way round.
    pub fn all_links(&self) -> impl Iterator<Item = &Link> {
        self.links.iter().chain(&self.other_links)
    }

    /// What a test does: its description, and its steps where the description does not have them.
    pub fn test_text(&self) -> String {
        let mut t = self.description.trim().to_string();
        let there = |s: &TestStep| !s.action.is_empty() && t.contains(s.action.trim());
        if self.steps.is_empty() || self.steps.iter().all(there) {
            return t;
        }
        if !t.is_empty() {
            t.push('\n');
        }
        t.push_str("Steps:");
        for (i, s) in self.steps.iter().enumerate() {
            t.push_str(&format!("\n{}. {}", i + 1, s.action.trim()));
            if !s.data.trim().is_empty() {
                t.push_str(&format!(" | data: {}", s.data.trim()));
            }
            if !s.expected.trim().is_empty() {
                t.push_str(&format!(" | expected: {}", s.expected.trim()));
            }
        }
        t
    }

    /// The releases a test execution or test plan belongs to: its Fix Version/s, then its
    /// Affects Version/s, as teams record the release under test in either.
    pub fn release_versions(&self) -> Vec<String> {
        let mut out = self.fix_versions.clone();
        for v in &self.affects_versions {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        out
    }

    /// Whether it is in release `version` by its Affects Version/s alone, not its Fix Version/s:
    /// a bug found in the release, an execution or plan that records the release there.
    pub fn affects_only(&self, version: &str) -> bool {
        !self.fix_versions.iter().any(|v| v == version)
            && self.affects_versions.iter().any(|v| v == version)
    }
}

/// A change somebody made to a field of an issue.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FieldEdit {
    pub at: String,
    /// Who made it: the name, and the Jira id
    pub by: String,
    pub by_id: String,
    /// The field in lower case as Jira's history names it ("status", "fix version", …);
    /// "severity" and "acceptance criteria" whatever those fields are called.
    pub field: String,
    pub from: String,
    pub to: String,
    /// The Jira id of the new value (the user of an assignee)
    pub to_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct IssueComment {
    pub at: String,
    pub by: String,
    pub by_id: String,
    pub text: String,
}

/// An issue with what was done to it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct IssueNews {
    pub issue: Issue,
    pub creator: String,
    pub creator_id: String,
    pub edits: Vec<FieldEdit>,
    pub comments: Vec<IssueComment>,
}

/// JQL for the issues of a release: those whose Fix Version/s or Affects Version/s is it.
/// Stories count as the release's work only by Fix Version/s ([`Issue::affects_only`]); bugs,
/// test executions and test plans by either.
pub fn release_jql(project: &str, version: &str) -> String {
    let v = version.replace('"', "\\\"");
    format!(
        "project = \"{project}\" AND (fixVersion = \"{v}\" OR affectedVersion = \"{v}\") ORDER BY key"
    )
}

/// One test's run in a test execution: the test's key and its status (PASS, FAIL, TODO, ...).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TestRun {
    pub test: String,
    pub status: String,
}

/// A test's run in a test execution, with its steps: what results are recorded in.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct RunDetail {
    /// The test tool's id of the run
    pub id: String,
    pub status: String,
    pub comment: String,
    /// Empty: a test without steps (a scenario, a generic test), or one with several iterations
    pub steps: Vec<RunStep>,
    /// Rounds of a data-driven test (0 or 1: run once)
    pub iterations: usize,
    /// The scenario of a Cucumber test
    pub scenario: String,
}

/// A step of a test run.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct RunStep {
    pub id: String,
    pub action: String,
    pub data: String,
    pub expected: String,
    pub status: String,
    pub comment: String,
}

/// The results the test tool offers, by their names there (PASS, FAIL, BLOCKED …).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RunStatuses {
    pub run: Vec<String>,
    pub step: Vec<String>,
    /// The name of "to do" for a step that was not run
    pub todo: String,
}

/// A result to write to a test run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunUpdate {
    pub status: String,
    /// The run's new comment (None: it stays as it is)
    pub comment: Option<String>,
    pub steps: Vec<StepUpdate>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepUpdate {
    pub id: String,
    pub status: String,
    /// The step's new comment (None: it stays as it is)
    pub comment: Option<String>,
}

/// A file to attach to an issue or a test run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewFile {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TestStep {
    pub action: String,
    /// The values to use in this step, e.g. "Quantity: 0"; empty when it needs none
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    pub expected: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SuggestedTest {
    /// Short, specific title (max 120 chars)
    pub title: String,
    /// Jira key of the requirement this test covers
    pub covers: String,
    /// Which missing scenario this test addresses
    #[serde(default)]
    pub scenario: String,
    /// The acceptance criteria this test checks, by their number (C1, C2 …)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
    /// functional | negative | edge | security | performance | regression
    #[serde(default = "default_type", rename = "type")]
    #[schemars(extend("enum" = ["functional", "negative", "edge", "security", "performance", "regression"]))]
    pub test_type: String,
    /// Highest | High | Medium | Low
    #[serde(default = "default_priority")]
    #[schemars(extend("enum" = ["Highest", "High", "Medium", "Low"]))]
    pub priority: String,
    #[serde(default)]
    pub preconditions: String,
    pub steps: Vec<TestStep>,
    /// Labels added by the reviewer (on top of the labels every new test gets).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub labels: Vec<String>,
    /// Components set by the reviewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub components: Vec<String>,
    /// Who the test is assigned to in Jira, set by the reviewer. None: the project's default;
    /// an empty id: nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub assignee: Option<JiraUser>,
    /// The test set the test joins when it is created, set by the reviewer. None: the project's
    /// default; an empty key: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub test_set: Option<TestSetRef>,
    /// Further stories the test is linked to: an end-to-end test covers several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub also_covers: Vec<String>,
    /// The cases the steps are carried out with: a table, one case in each row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub cases: Option<Cases>,
    /// The clause of a standard the test comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub source: Option<StandardSource>,
}

/// A table of cases for one test.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Cases {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Where in a standard a test comes from.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StandardSource {
    /// The id of the standard in this app
    pub standard: String,
    /// "MIL-STD-2525C"
    pub name: String,
    /// The chapter it is in: whether its text may be sent is decided for each chapter
    #[serde(default)]
    pub chapter: String,
    /// Further chapters of a test that goes across several
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
    /// "5.3.4.10", "TABLE A-III"
    pub clause: String,
    #[serde(default)]
    pub page: u32,
    /// Parts of its pages that are attached to the test
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<crate::standards::Crop>,
}

/// A test set, by key and name.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TestSetRef {
    pub key: String,
    #[serde(default)]
    pub name: String,
}
fn default_type() -> String {
    "functional".into()
}
fn default_priority() -> String {
    "Medium".into()
}

/// Whether the tests check one acceptance criterion.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct CriterionCheck {
    /// C1, C2 … as numbered in the requirement
    #[serde(default)]
    pub id: String,
    /// Empty for a numbered criterion. Otherwise the behaviour the requirement states, in one sentence
    #[serde(default)]
    pub text: String,
    /// covered | partial | missing
    #[serde(default)]
    #[schemars(extend("enum" = ["covered", "partial", "missing"]))]
    pub verdict: String,
    /// Keys of the existing tests that check it
    #[serde(default)]
    pub tests: Vec<String>,
}

impl CriterionCheck {
    pub fn label(&self) -> &'static str {
        match self.verdict.as_str() {
            "covered" => "Covered",
            "partial" => "Partly covered",
            "missing" => "Not covered",
            _ => "Not checked",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct StoryGap {
    pub key: String,
    /// One entry for each acceptance criterion, in their order
    #[serde(default)]
    pub criteria: Vec<CriterionCheck>,
    /// 0-100: how well existing tests cover the requirement (0 = no tests)
    #[schemars(range(min = 0, max = 100))]
    pub coverage_score: u8,
    #[serde(default)]
    pub missing_scenarios: Vec<String>,
    #[serde(default)]
    pub suggested_tests: Vec<SuggestedTest>,
    /// Set by the analyzer when the AI call for this requirement failed (not part of the AI schema).
    #[serde(skip)]
    pub failed: bool,
    /// Set by the analyzer: the AI call failed now, and this is the earlier analysis' result.
    #[serde(skip)]
    pub earlier: bool,
    /// Set by the analyzer: the model saw only a part of the story or its tests.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(skip)]
    pub cut: bool,
}

impl StoryGap {
    pub fn empty(key: &str) -> Self {
        Self {
            key: key.into(),
            ..Default::default()
        }
    }

    /// The answer for the story `key`, without tests that say nothing.
    pub fn of(mut self, key: &str) -> Self {
        self.key = key.into();
        self.coverage_score = self.coverage_score.min(100);
        self.missing_scenarios.retain(|m| !m.trim().is_empty());
        self.suggested_tests.retain(|t| !t.title.trim().is_empty());
        for t in &mut self.suggested_tests {
            t.covers = key.into();
        }
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct GapAnalysis {
    pub stories: Vec<StoryGap>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ProjectBrief {
    pub summary: String,
    #[serde(default)]
    pub modules: Vec<String>,
    #[serde(default)]
    pub user_roles: Vec<String>,
    #[serde(default)]
    pub key_risks: Vec<String>,
    /// Recurring problems learnt from non-conformance reports, e.g. "Checkout: VAT after discounts".
    #[serde(default)]
    pub known_problems: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub key: String,
    pub name: String,
}

/// A sprint of a Jira Software board.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Sprint {
    pub id: u64,
    pub name: String,
    /// active, future or closed
    pub state: String,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub board: String,
}

/// A project version (fix version / release).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Version {
    pub name: String,
    #[serde(default)]
    pub released: bool,
    #[serde(default)]
    pub release_date: String,
    /// The mark in Jira, where the rules of the team say otherwise ([`crate::reading`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked: Option<bool>,
    /// Its place in the order that was chosen for the versions, the oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<usize>,
}

/// Where a requirement stands, used to group the report and filter the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// No test case is linked at all.
    NoTests,
    /// No test is linked, but the embedding model found tests that look like they cover it.
    Unlinked,
    /// Tests exist but miss important behaviour (score below the "weak" threshold).
    Weak,
    /// Reasonably covered, but useful tests could still be added.
    Improvable,
    /// Well covered.
    Good,
    /// The AI analysis failed for this requirement; see the reason in missing scenarios.
    NotAnalysed,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::NoTests,
        Category::Unlinked,
        Category::Weak,
        Category::Improvable,
        Category::Good,
        Category::NotAnalysed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::NoTests => "no_tests",
            Category::Unlinked => "unlinked",
            Category::Weak => "weak",
            Category::Improvable => "improvable",
            Category::Good => "good",
            Category::NotAnalysed => "not_analysed",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::NoTests => "No test",
            Category::Unlinked => "Tests not linked",
            Category::Weak => "Weakly covered",
            Category::Improvable => "Partly covered",
            Category::Good => "Well covered",
            Category::NotAnalysed => "Not analyzed",
        }
    }

    /// `possible_tests`: unlinked tests the embedding model matched to the story.
    /// `weak_below`: scores under this are weak; `good_from`: scores at or above this are good.
    pub fn classify(
        linked_tests: usize,
        possible_tests: usize,
        score: u8,
        failed: bool,
        weak_below: u8,
        good_from: u8,
    ) -> Self {
        if linked_tests == 0 && possible_tests > 0 {
            Category::Unlinked
        } else if linked_tests == 0 {
            Category::NoTests
        } else if failed {
            Category::NotAnalysed
        } else if score < weak_below {
            Category::Weak
        } else if score < good_from {
            Category::Improvable
        } else {
            Category::Good
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        Category::ALL.into_iter().find(|c| c.as_str() == v)
    }
}

/// A Jira user, as found by a user search.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct JiraUser {
    /// Account id on Cloud, user name on Data Center / Server.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub email: String,
}
