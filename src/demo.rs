//! Demo mode: an in-memory Jira project and a rule-based fake AI, so the app runs without credentials.
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;
use serde_json::json;

use crate::ai::Ai;
use crate::analyzer::BRIEF_SYSTEM;
use crate::jira::JiraApi;
use crate::models::{Issue, Link, Project};

#[allow(clippy::too_many_arguments)]
fn issue(
    key: &str,
    ty: &str,
    summary: &str,
    desc: &str,
    ac: &str,
    comps: &[&str],
    prio: &str,
    tests: &[&str],
) -> Issue {
    Issue {
        key: key.into(),
        issue_type: ty.into(),
        summary: summary.into(),
        description: desc.into(),
        acceptance_criteria: ac.into(),
        status: "To Do".into(),
        priority: prio.into(),
        components: comps.iter().map(|c| c.to_string()).collect(),
        links: tests
            .iter()
            .map(|t| Link {
                link_type: "Tests".into(),
                direction: "inward".into(),
                key: t.to_string(),
                issue_type: "Test".into(),
            })
            .collect(),
        ..Default::default()
    }
}

pub struct DemoJira {
    pub issues: Mutex<Vec<Issue>>,
    next: Mutex<u32>,
}

impl Default for DemoJira {
    fn default() -> Self {
        let issues = vec![
            issue("SHOP-1", "Story", "User can register with email and password", "New visitors can create an account.",
                  "- Password min 8 chars, 1 digit\n- Duplicate email shows error\n- Confirmation email is sent",
                  &["Accounts"], "High", &["SHOP-101"]),
            issue("SHOP-2", "Story", "User can log in and log out",
                  "Registered users sign in with email/password. Lock account after 5 failed attempts.",
                  "- Successful login redirects to dashboard\n- 5 failed attempts lock the account for 15 min",
                  &["Accounts"], "High", &["SHOP-102", "SHOP-103"]),
            issue("SHOP-3", "Story", "Add product to cart", "Shoppers add products to the cart from the product page.",
                  "- Quantity 1-99\n- Out-of-stock products cannot be added\n- Cart badge updates", &["Cart"], "High", &[]),
            issue("SHOP-4", "Story", "Apply discount code at checkout",
                  "A valid code reduces the order total. Codes can expire and have usage limits.",
                  "- Expired code shows error\n- Only one code per order\n- Total never below 0", &["Checkout"], "Highest", &[]),
            issue("SHOP-5", "Bug", "Cart total wrong when quantity changed twice quickly",
                  "Double-clicking + updates the quantity but the total only increments once.", "", &["Cart"], "High", &[]),
            issue("SHOP-6", "Story", "Search products by name",
                  "Shoppers search the catalogue from the header search box.",
                  "- Matching products are listed\n- No results shows a friendly message\n- Search is case-insensitive",
                  &["Catalogue"], "Medium", &["SHOP-104", "SHOP-105"]),
            issue("SHOP-104", "Test", "Search returns matching products",
                  "1. Search 'shoe' -> shoes listed", "", &[], "", &[]),
            issue("SHOP-105", "Test", "Search with no results shows message",
                  "1. Search 'zzz' -> 'No products found'", "", &[], "", &[]),
            // Exists in Jira but nobody linked it to SHOP-4
            issue("SHOP-106", "Test", "Expired discount code shows error at checkout",
                  "1. Add a product to the cart 2. Apply an expired discount code at checkout -> error shown, total unchanged",
                  "", &[], "", &[]),
            issue("SHOP-101", "Test", "Register with valid email and password",
                  "1. Open /register 2. Fill valid data 3. Submit -> account created", "", &[], "", &[]),
            issue("SHOP-102", "Test", "Login with valid credentials",
                  "1. Open /login 2. Enter valid credentials -> dashboard shown", "", &[], "", &[]),
            issue("SHOP-103", "Test", "Logout clears session",
                  "1. Login 2. Click logout -> login page; back button does not restore session", "", &[], "", &[]),
        ];
        Self {
            issues: Mutex::new(issues),
            next: Mutex::new(200),
        }
    }
}

#[async_trait]
impl JiraApi for DemoJira {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(vec![Project {
            key: "SHOP".into(),
            name: "Demo Web Shop".into(),
        }])
    }
    async fn search(&self, jql: &str, _limit: usize) -> Result<Vec<Issue>> {
        let want_tests = jql.contains("issuetype = \"Test\"");
        Ok(self
            .issues
            .lock()
            .unwrap()
            .iter()
            .filter(|i| {
                if want_tests {
                    i.issue_type == "Test"
                } else {
                    i.issue_type != "Test"
                }
            })
            .cloned()
            .collect())
    }
    async fn create_issue(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        description: &str,
        labels: &[String],
        _priority: Option<&str>,
    ) -> Result<String> {
        let mut n = self.next.lock().unwrap();
        *n += 1;
        let key = format!("{project}-{n}");
        self.issues.lock().unwrap().push(Issue {
            key: key.clone(),
            issue_type: issue_type.into(),
            summary: summary.into(),
            description: description.into(),
            labels: labels.to_vec(),
            ..Default::default()
        });
        Ok(key)
    }
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        if let Some(r) = self
            .issues
            .lock()
            .unwrap()
            .iter_mut()
            .find(|i| i.key == requirement_key)
        {
            r.links.push(Link {
                link_type: link_type.into(),
                direction: "inward".into(),
                key: test_key.into(),
                issue_type: "Test".into(),
            });
        }
        Ok(())
    }
}

/// Deterministic stand-in for the AI gateway: turns untested acceptance criteria into test drafts.
pub struct DemoAi;

#[async_trait]
impl Ai for DemoAi {
    async fn complete(
        &self,
        system: &str,
        user: &str,
        _schema: Option<&serde_json::Value>,
    ) -> Result<String> {
        if system.starts_with(BRIEF_SYSTEM) {
            return Ok(json!({
                "summary": "Demo Web Shop: an e-commerce site where visitors register, log in, add products to a cart and check out with optional discount codes.",
                "modules": ["Accounts", "Cart", "Checkout"],
                "user_roles": ["Visitor", "Registered shopper"],
                "key_risks": ["Checkout totals and discounts", "Account security (lockout, passwords)", "Cart state consistency"]
            }).to_string());
        }
        let n_re = Regex::new(r"Existing tests \((\d+)\)").unwrap();
        let ac_re = Regex::new(r"(?s)Acceptance criteria:\n(.*?)\nExisting tests").unwrap();
        let mut stories = vec![];
        for block in user.split("\n=== ").skip(1) {
            let key = block.split_whitespace().next().unwrap_or_default();
            let n: usize = n_re
                .captures(block)
                .map(|c| c[1].parse().unwrap_or(0))
                .unwrap_or(0);
            let mut criteria: Vec<String> = ac_re
                .captures(block)
                .map(|c| {
                    c[1].lines()
                        .map(|l| l.trim_start_matches(['-', ' ']).trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if criteria.is_empty() {
                criteria.push("Reproduce the reported defect and verify the fix".into());
            }
            let mut missing: Vec<String> = criteria.iter().skip(n).cloned().collect();
            if missing.is_empty() {
                missing.push("Negative path / invalid input handling".into());
            }
            let tests: Vec<_> = missing.iter().take(3).map(|m| {
                let lower = m.to_lowercase();
                let ty = if lower.contains("defect") { "regression" }
                    else if ["error", "expired", "cannot", "lock", "never", "invalid"].iter().any(|w| lower.contains(w)) { "negative" }
                    else { "functional" };
                json!({
                    "title": format!("{key}: verify {}", lower), "covers": key, "scenario": m,
                    "type": ty, "priority": "High", "preconditions": "Test environment with seeded demo data",
                    "steps": [
                        {"action": format!("Set up the preconditions for: {m}"), "expected": "System is ready"},
                        {"action": "Perform the action described by the criterion", "expected": m},
                        {"action": "Check the UI and stored data", "expected": "State is consistent"}
                    ]
                })
            }).collect();
            let covered = n.min(criteria.len());
            let score = if n == 0 {
                0
            } else if covered == criteria.len() {
                90
            } else {
                100 * covered / criteria.len()
            };
            stories.push(json!({
                "key": key, "coverage_score": score,
                "missing_scenarios": missing.iter().map(|m| format!("Not tested: {m}")).collect::<Vec<_>>(),
                "suggested_tests": tests
            }));
        }
        Ok(json!({ "stories": stories }).to_string())
    }
}
