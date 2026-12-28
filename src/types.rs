//! Issue-type names as the project really has them. A JQL search with an issue type the Jira
//! instance doesn't know fails as a whole ("The value 'NCR' does not exist for the field
//! 'issuetype'"), so configured names are checked against the project's types first; names that
//! don't exist are left out, and the NCR type is found by name when the configured one is wrong.
use crate::analyzer::Analyzer;

/// Normalise for comparing: lower case, letters and digits only ("Non-conformity Report" ->
/// "nonconformityreport").
fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The `wanted` names that exist in `known`, spelled as Jira spells them. Spacing, dashes and case
/// are ignored, so "Non-conformity Report" finds "NonconformityReport".
pub fn match_types(wanted: &[String], known: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in wanted.iter().map(|w| norm(w)).filter(|w| !w.is_empty()) {
        if let Some(k) = known.iter().find(|k| norm(k) == w) {
            if !out.contains(k) {
                out.push(k.clone());
            }
        }
    }
    out
}

/// Issue types that look like non-conformance reports (English and Turkish names).
pub fn detect_ncr_types(known: &[String]) -> Vec<String> {
    known
        .iter()
        .filter(|k| {
            let n = norm(k);
            n == "ncr" || n.starts_with("ncr") || n.contains("nonconform") || n.contains("uygunsuz")
        })
        .cloned()
        .collect()
}

/// `"A", "B"` for `issuetype in (…)`.
pub fn jql_list(types: &[String]) -> String {
    types
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Analyzer {
    /// The project's issue type names; empty when Jira can't tell (then names are used as set).
    pub async fn issue_type_names(&self, project: &str) -> Vec<String> {
        match self.jira.issue_types(project).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("issue types of {project} not read: {e:#}");
                vec![]
            }
        }
    }

    /// The story issue types to search for: the configured ones the project has. When none of
    /// them exists, the configured names are kept so Jira's error explains the problem.
    pub async fn requirement_types_for(&self, project: &str) -> Vec<String> {
        let known = self.issue_type_names(project).await;
        let found = match_types(&self.s.requirement_types, &known);
        if known.is_empty() || found.is_empty() {
            return self.s.requirement_types.clone();
        }
        let missing: Vec<&String> = self
            .s
            .requirement_types
            .iter()
            .filter(|w| match_types(std::slice::from_ref(w), &known).is_empty())
            .collect();
        if !missing.is_empty() {
            tracing::warn!(
                "{project}: story issue types not in the project, left out: {missing:?}"
            );
        }
        found
    }

    /// The NCR issue types of the project, and a note when they differ from the setting
    /// (a name that doesn't exist, or a type found by its name instead).
    pub async fn ncr_types_for(&self, project: &str) -> (Vec<String>, Option<String>) {
        let wanted: Vec<String> = self
            .s
            .ncr_types
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let known = self.issue_type_names(project).await;
        if known.is_empty() {
            return (wanted, None);
        }
        let found = match_types(&wanted, &known);
        if !found.is_empty() {
            let missing: Vec<&String> = wanted
                .iter()
                .filter(|w| match_types(std::slice::from_ref(w), &known).is_empty())
                .collect();
            let note = (!missing.is_empty()).then(|| {
                format!(
                    "NCR issue type{} {} not found in {project}, left out.",
                    if missing.len() == 1 { "" } else { "s" },
                    missing
                        .iter()
                        .map(|m| format!("\"{m}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            });
            return (found, note);
        }
        let detected = detect_ncr_types(&known);
        let set = if wanted.is_empty() {
            "No NCR issue type is set".to_string()
        } else {
            format!(
                "NCR issue type {} does not exist in {project}",
                wanted
                    .iter()
                    .map(|w| format!("\"{w}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let note = if detected.is_empty() {
            format!(
                "{set}, so NCRs are not used. Set the right name in Settings → NCRs and severity → NCR issue types (this project has: {}).",
                known.join(", ")
            )
        } else {
            format!(
                "{set}; using {} instead. Put it in Settings → NCRs and severity → NCR issue types to make this permanent.",
                detected.iter().map(|d| format!("\"{d}\"")).collect::<Vec<_>>().join(", ")
            )
        };
        tracing::warn!("{note}");
        (detected, Some(note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_are_matched_loosely() {
        let known = v(&["Story", "Bug", "NonconformityReport", "Test"]);
        assert_eq!(match_types(&v(&["NCR"]), &known), Vec::<String>::new());
        assert_eq!(
            match_types(&v(&["Non-conformity report", "story", "Epic"]), &known),
            ["NonconformityReport", "Story"]
        );
        assert_eq!(detect_ncr_types(&known), ["NonconformityReport"]);
        assert_eq!(
            detect_ncr_types(&v(&["Uygunsuzluk Raporu", "Görev"])),
            ["Uygunsuzluk Raporu"]
        );
        assert_eq!(detect_ncr_types(&v(&["NCR", "Story"])), ["NCR"]);
        assert!(detect_ncr_types(&v(&["Story", "Incident"])).is_empty());
        assert_eq!(jql_list(&v(&["A b", "C"])), "\"A b\", \"C\"");
    }
}
