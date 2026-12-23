//! What the result of a test run means: passed, failed, still to do, running or something else.
//!
//! Xray has PASS, FAIL, TODO, EXECUTING and ABORTED. A team adds its own ("PASSED WITH REMARKS",
//! "BLOCKED") and states for each what it means for the requirement: that it is met, that it is
//! not, or that nothing was shown yet. Without this, such a result would count neither as passed
//! nor as failed. It is read from Xray once ([`learn`]); until then only the well-known names are.
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use serde_json::Value;

type Kind = &'static str;

/// The meaning of the team's own results, by their names in capitals.
static OWN: LazyLock<RwLock<HashMap<String, Kind>>> = LazyLock::new(Default::default);

/// The results every Xray has; their meaning is fixed.
fn known(status: &str) -> Option<Kind> {
    Some(match status {
        "PASS" | "PASSED" => "pass",
        "FAIL" | "FAILED" => "fail",
        "TODO" | "TO DO" | "NOT_EXECUTED" | "UNEXECUTED" => "todo",
        "EXECUTING" | "IN_PROGRESS" => "executing",
        _ => return None,
    })
}

/// The kind of a run status: pass, fail, todo, executing or other.
pub fn kind(status: &str) -> Kind {
    if let Some(k) = known(status) {
        return k;
    }
    let own = OWN.read().unwrap_or_else(|e| e.into_inner());
    own.get(status).copied().unwrap_or("other")
}

/// The status to keep: what the team's own results mean may not be known when it is read again.
pub fn plain(status: &str) -> String {
    match kind(status) {
        "pass" => "PASS",
        "fail" => "FAIL",
        _ => status,
    }
    .to_string()
}

/// A status that is a result (not "to do" or "executing").
pub fn is_result(status: &str) -> bool {
    !status.is_empty() && !matches!(kind(status), "todo" | "executing")
}

/// What Xray's list of results says about the team's own ones.
fn meanings(list: &Value) -> Vec<(String, Kind)> {
    let word = |s: &Value| -> String {
        let field = ["requirementStatusName", "requirementStatus"].iter();
        let text = field
            .filter_map(|f| s[f].as_str().or(s[f]["name"].as_str()))
            .next()
            .unwrap_or_default();
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_uppercase)
            .collect()
    };
    let of = |s: &Value| {
        let name = s["name"].as_str()?.trim().to_uppercase();
        let kind = match word(s).as_str() {
            "OK" => "pass",
            "NOK" => "fail",
            // running, or waiting for something: nothing was shown yet
            "NOTRUN" => "todo",
            "UNKNOWN" => "other",
            _ => return None,
        };
        (!name.is_empty() && known(&name).is_none()).then_some((name, kind))
    };
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(of)
        .collect()
}

/// Remember what the team's own results mean, from Xray's list of results.
pub fn learn(list: &Value) {
    let new = meanings(list);
    if !new.is_empty() {
        OWN.write().unwrap_or_else(|e| e.into_inner()).extend(new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn own_results_mean_what_xray_says() {
        assert_eq!(kind("PASS"), "pass");
        assert_eq!(kind("KNOWN ISSUE X"), "other");
        learn(&json!([
            {"name": "PASS", "final": true, "requirementStatusName": "NOK"},
            {"name": "Passed with remarks X", "requirementStatusName": "OK"},
            {"name": "KNOWN ISSUE X", "requirementStatusName": "NOK"},
            {"name": "WAITING X", "final": false, "requirementStatusName": "NOTRUN"},
            {"name": "SKIPPED X", "requirementStatus": {"name": "UNKNOWN"}},
            {"name": "ODD X"},
        ]));
        // what every Xray has keeps its meaning
        assert_eq!(kind("PASS"), "pass");
        assert_eq!(kind("PASSED WITH REMARKS X"), "pass");
        assert_eq!(kind("KNOWN ISSUE X"), "fail");
        assert_eq!(kind("WAITING X"), "todo");
        assert_eq!(kind("SKIPPED X"), "other");
        assert_eq!(kind("ODD X"), "other");
        assert!(!is_result("WAITING X") && !is_result("") && is_result("SKIPPED X"));
        learn(&json!({"errorMessages": ["no"]}));
    }
}
