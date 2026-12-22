//! What kind of work a question to the AI belongs to. The settings can give each kind its own
//! thinking level.
use std::future::Future;

/// Kinds of work, as people see them in the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Work {
    /// Coverage, missing stories, checks of NCRs and specifications
    #[default]
    Analysis,
    /// Tests, stories, bugs and NCRs, changes after feedback
    Drafts,
    /// Field review, sprint readiness, grouping, questions
    Checks,
}

tokio::task_local! {
    static NOW: Work;
}

impl Work {
    pub const ALL: [Work; 3] = [Work::Analysis, Work::Drafts, Work::Checks];

    pub fn name(self) -> &'static str {
        match self {
            Work::Analysis => "analysis",
            Work::Drafts => "drafts",
            Work::Checks => "checks",
        }
    }

    /// The kind of a question, by the name of the type its answer has.
    pub fn of(answer: &str) -> Work {
        match answer {
            "BugAnswer" | "BugDraft" | "StoryDraft" | "StoryPlan" | "StoryTexts" | "TestDesign"
            | "Journeys" | "RuleDesign" | "RevisedTest" | "RevisedStory" | "RevisedReport"
            | "Proposal" | "Split" | "Script" | "FigureChecks" => Work::Drafts,
            "FieldReview" | "Readiness" | "Grouping" | "EpicAnswer" | "Naming" | "Questions"
            | "Lessons" | "SeenPicture" | "Pong" | "TryOut" => Work::Checks,
            _ => Work::Analysis,
        }
    }

    /// `work`, whose questions are of this kind.
    pub async fn during<F: Future>(self, work: F) -> F::Output {
        NOW.scope(self, work).await
    }

    /// The kind of the question that is being asked.
    pub fn now() -> Work {
        NOW.try_with(|w| *w).unwrap_or_default()
    }
}

/// Thinking levels that can be chosen; anything else is the usual one.
pub fn level(t: &str) -> Option<&'static str> {
    ["low", "medium", "high"]
        .into_iter()
        .find(|l| t.trim().eq_ignore_ascii_case(l))
}
