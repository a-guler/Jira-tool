//! First-time setup: read what a Jira project has (issue types, link types, fields) and suggest
//! the settings that fit it, so nobody has to type issue type names by hand.
use serde_json::{json, Value};

use crate::jira::JiraApi;

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn find(names: &[String], test: impl Fn(&str) -> bool) -> Vec<&String> {
    names.iter().filter(|n| test(&lower(n))).collect()
}

const STORY_NAMES: &[&str] = &[
    "story",
    "user story",
    "requirement",
    "feature",
    "hikaye",
    "kullanıcı hikayesi",
    "gereksinim",
];

fn is_test_family(n: &str) -> bool {
    [
        "set",
        "plan",
        "execution",
        "run",
        "cycle",
        "koşum",
        "yürütme",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// Settings suggested from a project's issue types, the link types and the fields.
/// Every value is one the user can see and change in the wizard.
pub fn suggest(types: &[String], links: &[String], fields: &[(String, String)]) -> Value {
    let mut notes: Vec<String> = Vec::new();
    let test = find(types, |n| n == "test" || n == "test case")
        .into_iter()
        .chain(find(types, |n| {
            (n.contains("test") || n.contains("senaryo")) && !is_test_family(n)
        }))
        .next()
        .cloned()
        .unwrap_or_default();
    let mut stories: Vec<String> = find(types, |n| STORY_NAMES.contains(&n))
        .into_iter()
        .cloned()
        .collect();
    // bugs get regression tests: the app's default reads them as requirements too
    stories.extend(
        find(types, |n| n == "bug" || n == "hata")
            .into_iter()
            .cloned(),
    );
    if stories.is_empty() {
        stories = find(types, |n| {
            !n.contains("test")
                && !n.contains("epic")
                && !n.contains("sub")
                && !n.contains("ncr")
                && !n.contains("nonconform")
        })
        .into_iter()
        .take(2)
        .cloned()
        .collect();
    }
    let ncr: Vec<String> = find(types, |n| {
        n.contains("ncr")
            || n.contains("nonconform")
            || n.contains("non-conform")
            || n.contains("uygunsuz")
    })
    .into_iter()
    .cloned()
    .collect();
    let set = find(types, |n| n.contains("test set") || n.contains("test seti"))
        .first()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let plans: Vec<String> = find(types, |n| {
        n.contains("test plan") || n.contains("test planı")
    })
    .into_iter()
    .cloned()
    .collect();
    let executions: Vec<String> = find(types, |n| {
        n.contains("test execution") || n.contains("test run") || n.contains("test cycle")
    })
    .into_iter()
    .cloned()
    .collect();
    let xray = !test.is_empty() && (!executions.is_empty() || !set.is_empty() || !plans.is_empty());
    let link = find(links, |n| n == "tests" || n == "test")
        .into_iter()
        .chain(find(links, |n| n == "relates" || n == "relates to"))
        .chain(links.iter())
        .next()
        .cloned()
        .unwrap_or_else(|| "Relates".into());
    let ac = fields
        .iter()
        .find(|(_, n)| {
            let n = lower(n);
            n.contains("acceptance criteria") || n.contains("kabul kriter")
        })
        .map(|(id, _)| id.clone())
        .unwrap_or_default();
    let severity = fields
        .iter()
        .find(|(_, n)| {
            let n = lower(n);
            n == "severity"
                || n.contains("severity")
                || n.contains("önem derecesi")
                || n.contains("ciddiyet")
        })
        .map(|(_, n)| n.clone())
        .unwrap_or_default();
    if test.is_empty() {
        notes.push("No test issue type in this project: ask a Jira admin to add one (e.g. Test), or set it later in Settings → Tests and executions.".into());
    }
    if xray {
        notes.push(
            "Xray found: tests are linked with the link type below and their steps go to Xray."
                .into(),
        );
    }
    json!({
        "test_issue_type": test,
        "requirement_types": stories,
        "test_link_type": link,
        "ncr_types": ncr,
        "use_ncrs": !ncr.is_empty(),
        "test_set_type": set,
        "test_plan_types": plans,
        "test_execution_types": executions,
        "acceptance_criteria_field": ac,
        "severity_field": severity,
        "xray": xray,
        "notes": notes,
    })
}

/// Read a project's types, the link types and the fields from Jira and suggest settings.
/// Errors in the optional lookups only leave their part empty.
pub async fn discover(jira: &dyn JiraApi, project: &str) -> anyhow::Result<Value> {
    let types = jira.issue_types(project).await?;
    let links = jira.link_types().await.unwrap_or_default();
    let fields = jira.fields().await.unwrap_or_default();
    let mut v = suggest(&types, &links, &fields);
    v["issue_types"] = json!(types);
    v["link_types"] = json!(links);
    // custom fields only: the ones a team may have made for criteria or severity
    let custom: Vec<Value> = fields
        .iter()
        .filter(|(id, _)| id.starts_with("customfield_"))
        .take(800)
        .map(|(id, n)| json!({"id": id, "name": n}))
        .collect();
    v["fields"] = json!(custom);
    Ok(v)
}

fn once(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = names.into_iter().collect();
    out.retain(|n| seen.insert(lower(n)));
    out
}

/// What Settings offers to choose from: the issue types of `projects` and of the whole Jira, the
/// link types, the fields, and the values of the severity field. A list that cannot be read
/// stays empty, with the reason in `problems`; an error means that Jira gave nothing at all.
pub async fn lists(
    jira: &dyn JiraApi,
    projects: &[String],
    severity_types: &[String],
) -> anyhow::Result<Value> {
    let of_projects = futures::future::join_all(projects.iter().map(|p| jira.issue_types(p)));
    let (all, links, fields, mine) = futures::join!(
        jira.all_issue_types(),
        jira.link_kinds(),
        jira.fields(),
        of_projects
    );
    if all.is_err() && links.is_err() && fields.is_err() {
        all?;
        anyhow::bail!("Jira gave no lists");
    }
    let mut problems = Vec::new();
    let mut read = |what: &str, r: anyhow::Result<Vec<String>>| {
        r.unwrap_or_else(|e| {
            tracing::warn!("settings: {what} could not be read: {e:#}");
            problems.push(what.to_string());
            vec![]
        })
    };
    let mut other = read("issue types", all);
    let mut kinds = vec![];
    let mut links = read(
        "link types",
        links.map(|k| {
            kinds = k;
            kinds.iter().map(|k| k.name.clone()).collect()
        }),
    );
    kinds.sort_by_key(|k| lower(&k.name));
    let fields = fields.unwrap_or_else(|e| {
        tracing::warn!("settings: fields could not be read: {e:#}");
        problems.push("fields".into());
        vec![]
    });
    // projects the account cannot open are left out
    let (mut from, mut types) = (Vec::new(), Vec::new());
    for (p, r) in projects.iter().zip(mine) {
        if let Ok(t) = r {
            if !t.is_empty() {
                from.push(p.clone());
                types.extend(t);
            }
        }
    }
    let types = once(types);
    other = once(other);
    other.retain(|n| !types.iter().any(|t| lower(t) == lower(n)));
    other.sort_by_key(|n| lower(n));
    links = once(links);
    links.sort_by_key(|n| lower(n));
    let mut fields: Vec<(bool, String, String)> = fields
        .into_iter()
        .map(|(id, name)| (!id.starts_with("customfield_"), id, name))
        .collect();
    fields.sort_by_key(|(own, _, name)| (*own, lower(name)));
    // the severity field's values, from the create form of an NCR or bug
    let mut severities = Vec::new();
    'found: for p in from.iter().take(3) {
        for t in severity_types {
            if !types.iter().any(|x| lower(x) == lower(t)) {
                continue;
            }
            if let Ok(Some(f)) = jira.severity_field(p, t).await {
                if !f.values.is_empty() {
                    severities = f.values;
                    break 'found;
                }
            }
        }
    }
    Ok(json!({
        "projects": from, "types": types, "other_types": other, "link_types": links, "link_kinds": kinds,
        "fields": fields.iter().map(|(own, id, name)| json!({"id": id, "name": name, "own": own})).collect::<Vec<_>>(),
        "severities": severities, "problems": problems,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn xray_project() {
        let s = suggest(
            &v(&[
                "Epic",
                "Story",
                "Bug",
                "Test",
                "Test Set",
                "Test Plan",
                "Test Execution",
                "Sub-task",
            ]),
            &v(&["Blocks", "Relates", "Tests"]),
            &[
                ("customfield_1".into(), "Acceptance Criteria".into()),
                ("customfield_2".into(), "Severity".into()),
            ],
        );
        assert_eq!(s["test_issue_type"], "Test");
        assert_eq!(s["requirement_types"], json!(["Story", "Bug"]));
        assert_eq!(s["test_link_type"], "Tests");
        assert_eq!(s["test_set_type"], "Test Set");
        assert_eq!(s["test_execution_types"], json!(["Test Execution"]));
        assert_eq!(s["acceptance_criteria_field"], "customfield_1");
        assert_eq!(s["severity_field"], "Severity");
        assert_eq!(s["xray"], true);
        assert_eq!(s["use_ncrs"], false);
    }

    #[test]
    fn plain_project_with_ncrs() {
        let s = suggest(
            &v(&["Task", "Improvement", "NonconformityReport", "Test Case"]),
            &v(&["Relates", "Duplicate"]),
            &[],
        );
        assert_eq!(s["test_issue_type"], "Test Case");
        assert_eq!(s["requirement_types"], json!(["Task", "Improvement"]));
        assert_eq!(s["test_link_type"], "Relates");
        assert_eq!(s["ncr_types"], json!(["NonconformityReport"]));
        assert_eq!(s["use_ncrs"], true);
        assert_eq!(s["xray"], false);
    }

    #[test]
    fn no_test_type_is_explained() {
        let s = suggest(&v(&["Story"]), &[], &[]);
        assert_eq!(s["test_issue_type"], "");
        assert!(s["notes"][0]
            .as_str()
            .unwrap()
            .contains("No test issue type"));
        assert_eq!(s["test_link_type"], "Relates");
    }
}
