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
    pub priority: String,
    pub components: Vec<String>,
    pub labels: Vec<String>,
    pub parent: String,
    pub links: Vec<Link>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TestStep {
    pub action: String,
    pub expected: String,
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub key: String,
    pub name: String,
}
