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
    /// Created / last updated / resolved, as Jira gives them (ISO 8601); empty if unknown.
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub resolved: String,
    #[serde(default)]
    pub fix_versions: Vec<String>,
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
}

/// One test's run in a test execution: the test's key and its status (PASS, FAIL, TODO, ...).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TestRun {
    pub test: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TestStep {
    pub action: String,
    pub expected: String,
    /// Test data for the step (Xray's "Data" column), filled in by the reviewer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[schemars(skip)]
    pub data: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct SuggestedTest {
    /// Short, specific title (max 120 chars)
    pub title: String,
    /// Jira key of the requirement this test covers
    pub covers: String,
    /// Which missing scenario this test addresses
    #[serde(default)]
    pub scenario: String,
    /// functional | negative | edge | security | performance | regression
    #[serde(default = "default_type", rename = "type")]
    pub test_type: String,
    /// Highest | High | Medium | Low
    #[serde(default = "default_priority")]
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

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct StoryGap {
    pub key: String,
    /// 0-100: how well existing tests cover the requirement (0 = no tests)
    pub coverage_score: u8,
    #[serde(default)]
    pub missing_scenarios: Vec<String>,
    #[serde(default)]
    pub suggested_tests: Vec<SuggestedTest>,
    /// Set by the analyzer when the AI call for this requirement failed (not part of the AI schema).
    #[serde(skip)]
    pub failed: bool,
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
            Category::NoTests => "Stories without tests",
            Category::Unlinked => "Possibly covered (tests not linked)",
            Category::Weak => "Stories not covered well",
            Category::Improvable => "Test cases could be added",
            Category::Good => "Well covered",
            Category::NotAnalysed => "Not analysed (error)",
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
