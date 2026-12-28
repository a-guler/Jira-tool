//! Demo mode: an in-memory Jira project and a rule-based fake AI, so the app runs without credentials.
use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;
use serde_json::json;

use crate::ai::Ai;
use crate::analyzer::BRIEF_SYSTEM;
use crate::jira::{
    CreateField, FieldChange, FieldOption, FieldValue, JiraApi, Made, NewIssue, NotSet, Transition,
};
use crate::models::{
    FieldEdit, Issue, IssueComment, IssueNews, Link, NewFile, Project, RunDetail, RunStatuses,
    RunStep, RunUpdate, Sprint, TestRun, TestStep, Version,
};
use crate::review::REVIEW_SYSTEM;
use crate::stories::{EPIC_SYSTEM, NAME_SYSTEM, STORY_SYSTEM};
use crate::sync::Locked;

/// People in the demo Jira: (id, name).
const DEMO_PEOPLE: &[(&str, &str)] = &[
    ("ayse.demir", "Ayşe Demir"),
    ("mehmet.kaya", "Mehmet Kaya"),
    ("zeynep.arslan", "Zeynep Arslan"),
    ("can.yilmaz", "Can Yılmaz"),
    ("elif.sahin", "Elif Şahin"),
];
use crate::testsets::GROUP_SYSTEM;
use crate::verify::VERIFY_SYSTEM;

#[allow(clippy::too_many_arguments)]
pub(crate) fn issue(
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
    /// Comments added: (issue key, text).
    pub comments: Mutex<Vec<(String, String)>>,
    /// Test steps added through the (pretend) Xray API: (test key, steps).
    pub steps: Mutex<Vec<(String, Vec<TestStep>)>>,
    /// Xray Pre-Conditions associated with tests: (pre-condition, test).
    pub preconditions: Mutex<Vec<(String, String)>>,
    /// A text field for preconditions, as (id, name) (none in the demo unless set).
    pub precondition_field: Mutex<Option<(String, String)>>,
    /// Text fields written: (issue, field, text).
    pub texts: Mutex<Vec<(String, String, String)>>,
    /// Results written to test runs: (execution, test, result), the last one counts.
    pub results: Mutex<Vec<(String, String, RunUpdate)>>,
    /// Files attached: (issue key or "execution/test", file).
    pub files: Mutex<Vec<(String, NewFile)>>,
    /// Issues with one of these texts in their summary are not created (none in the demo).
    pub refused: Mutex<Vec<String>>,
    /// Fields this Jira requires for new issues: (issue type, field) (none in the demo).
    pub required: Mutex<Vec<(String, CreateField)>>,
    /// Those that got a value: (issue type, field id).
    values: Mutex<Vec<(String, String)>>,
    next: Mutex<u32>,
}

/// The demo board's sprints: id, name, state, (start, end) in days from today, issues, goal.
type DemoSprint = (
    u64,
    &'static str,
    &'static str,
    (i64, i64),
    &'static [&'static str],
    &'static str,
);
const DEMO_SPRINTS: &[DemoSprint] = &[
    (
        14,
        "SHOP Sprint 14",
        "closed",
        (-20, -7),
        &["SHOP-1", "SHOP-2"],
        "Accounts",
    ),
    (
        15,
        "SHOP Sprint 15",
        "active",
        (-6, 8),
        &["SHOP-2", "SHOP-3", "SHOP-4", "SHOP-5", "SHOP-6", "SHOP-402"],
        "Cart and checkout ready for release 2.4",
    ),
    (
        16,
        "SHOP Sprint 16",
        "future",
        (8, 22),
        &["SHOP-1", "SHOP-6"],
        "",
    ),
];

impl Default for DemoJira {
    fn default() -> Self {
        let issues = vec![
            Issue {
                parent: "SHOP-20".into(),
                ..issue("SHOP-1", "Story", "User can register with email and password", "New visitors can create an account.",
                  "- Password min 8 chars, 1 digit\n- Duplicate email shows error\n- Confirmation email is sent",
                  &["Accounts"], "High", &["SHOP-101"])
            },
            Issue {
                parent: "SHOP-20".into(),
                ..issue("SHOP-2", "Story", "User can log in and log out",
                  "Registered users sign in with email/password. Lock account after 5 failed attempts.",
                  "- Successful login redirects to dashboard\n- 5 failed attempts lock the account for 15 min",
                  &["Accounts"], "High", &["SHOP-102", "SHOP-103"])
            },
            // an epic only partly broken down into stories (password reset, account deletion)
            issue("SHOP-20", "Epic", "Customer accounts",
                  "Everything a customer does with their own account: register, log in and log out, reset their password by email, and delete their account and personal data on request (GDPR).",
                  "", &["Accounts"], "High", &[]),
            issue("SHOP-3", "Story", "Add product to cart", "Shoppers add products to the cart from the product page.",
                  "- Quantity 1-99\n- Out-of-stock products cannot be added\n- Cart badge updates", &["Cart"], "High", &[]),
            issue("SHOP-4", "Story", "Apply discount code at checkout",
                  "A valid code reduces the order total. Codes can expire and have usage limits.",
                  "- Expired code shows error\n- Only one code per order\n- Total never below 0", &["Checkout"], "Highest", &[]),
            Issue {
                labels: vec!["cart".into(), "race-condition".into()],
                ..issue("SHOP-5", "Bug", "Cart total wrong when quantity changed twice quickly",
                      "Double-clicking + updates the quantity but the total only increments once.", "", &["Cart"], "High", &[])
            },
            issue("SHOP-6", "Story", "Search products by name",
                  "Shoppers search the catalogue from the header search box.",
                  "- Matching products are listed\n- No results shows a friendly message\n- Search is case-insensitive",
                  &["Catalogue"], "Medium", &["SHOP-104", "SHOP-105"]),
            // A non-conformance report with no component, and too low a priority
            Issue {
                labels: vec!["invoice".into()],
                status: "In Progress".into(),
                details: vec![
                    ("Root cause".into(), "VAT was calculated on the line prices before the discount, using the old rate table.".into()),
                    ("Corrective action".into(), "Recalculate VAT after discounts; check invoice totals before release.".into()),
                ],
                ..issue("SHOP-7", "NCR", "Invoice PDF shows wrong VAT rate for discounted orders",
                    "Customers received invoices with 18% VAT instead of 20% after applying a discount code at checkout. Accounting must correct the invoices.",
                    "", &[], "Low", &[])
            },
            // Older NCRs: one closed and linked to its bug, one open about the account lockout
            Issue {
                labels: vec!["cart".into(), "customer-impact".into()],
                status: "Closed".into(),
                done: true,
                severity: "Major".into(),
                details: vec![
                    ("Root cause".into(), "Two quantity updates raced; the second response overwrote the first total.".into()),
                    ("Corrective action".into(), "Quantity updates are serialised and the total is recomputed on the server.".into()),
                ],
                links: vec![Link { link_type: "Relates".into(), direction: "outward".into(), key: "SHOP-5".into(), issue_type: "Bug".into() }],
                ..issue("SHOP-8", "NCR", "Customers charged for a wrong quantity after changing the cart quickly",
                    "Several orders were charged for one item less than the cart showed after customers clicked + repeatedly.",
                    "", &["Cart"], "High", &[])
            },
            Issue {
                labels: vec!["security".into(), "mobile".into()],
                status: "Open".into(),
                severity: "Critical".into(),
                assignee: "Demo Tester".into(),
                assignee_id: "demo.tester".into(),
                details: vec![
                    ("Root cause".into(), "The mobile login endpoint does not count failed attempts, so the lockout never triggers.".into()),
                    ("Containment action".into(), "Rate limit on the mobile login endpoint at the gateway.".into()),
                ],
                ..issue("SHOP-9", "NCR", "Account not locked after 5 failed login attempts from the mobile app",
                    "Penetration test: unlimited password guesses possible via the mobile app login.",
                    "", &["Accounts"], "Highest", &[])
            },
            // Closed NCRs for the verification check: a vague corrective action and no linked fix,
            // and one whose problem came back (SHOP-9) although a test was linked
            Issue {
                status: "Closed".into(),
                done: true,
                severity: "Minor".into(),
                details: vec![
                    ("Root cause".into(), "The expiry date was compared without the time zone.".into()),
                    ("Corrective action".into(), "Team informed to be more careful with dates.".into()),
                ],
                ..issue("SHOP-10", "NCR", "Discount code accepted one day after its expiry date",
                    "A customer used an expired discount code at checkout late in the evening.",
                    "", &["Checkout"], "Medium", &[])
            },
            Issue {
                labels: vec!["security".into()],
                status: "Closed".into(),
                done: true,
                severity: "Major".into(),
                details: vec![
                    ("Root cause".into(), "A password reset cleared the failed-attempt counter.".into()),
                    ("Corrective action".into(), "Password reset keeps the counter; the lockout check moved to the auth service.".into()),
                ],
                links: vec![Link { link_type: "Tests".into(), direction: "inward".into(), key: "SHOP-103".into(), issue_type: "Test".into() }],
                ..issue("SHOP-11", "NCR", "Account not locked after failed login attempts following a password reset",
                    "After a password reset, failed login attempts were no longer counted.",
                    "", &["Accounts"], "High", &[])
            },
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
            Issue {
                labels: vec!["regresion".into()],
                ..issue("SHOP-102", "Test", "Login with valid credentials",
                    "1. Open /login 2. Enter valid credentials -> dashboard shown", "", &[], "", &[])
            },
            // A test set with a test that does not belong (product search)
            Issue {
                links: ["SHOP-101", "SHOP-102", "SHOP-104"]
                    .iter()
                    .map(|k| Link { link_type: "Relates".into(), direction: "inward".into(), key: k.to_string(), issue_type: "Test".into() })
                    .collect(),
                ..issue("SHOP-300", "Test Set", "Login and account tests",
                    "Tests for registration, login and logout.", "", &[], "", &[])
            },
            // a Pre-Condition the team wrote by hand (Xray)
            issue("SHOP-310", "Pre-Condition", "User is logged in",
                  "A registered customer is signed in to the shop.", "", &[], "", &[]),
            issue("SHOP-103", "Test", "Logout clears session",
                  "1. Login 2. Click logout -> login page; back button does not restore session", "", &[], "", &[]),
            // behaviour that is tested but written down in no story: a wishlist, the order email
            issue("SHOP-107", "Test", "Wishlist keeps saved products for the next visit",
                  "1. Add a product to the wishlist 2. Close the browser and come back the next day -> the product is still in the wishlist",
                  "", &["Wishlist"], "", &[]),
            issue("SHOP-108", "Test", "Remove a product from the wishlist",
                  "1. Open the wishlist 2. Click remove next to a product -> the product disappears and the wishlist counter goes down by one",
                  "", &["Wishlist"], "", &[]),
            issue("SHOP-109", "Test", "Order confirmation email lists items and total",
                  "1. Place an order -> a confirmation email arrives with every item, its quantity, and the order total",
                  "", &["Checkout"], "", &[]),
        ];
        // test plans and executions of release 2.4 (dates are set below, relative to today)
        let mut issues = issues;
        // who looks after the tests
        for i in issues.iter_mut() {
            let who = match i.key.as_str() {
                "SHOP-101" | "SHOP-102" | "SHOP-103" => ("ayse.demir", "Ayşe Demir"),
                "SHOP-104" | "SHOP-105" => ("mehmet.kaya", "Mehmet Kaya"),
                _ => continue,
            };
            i.assignee_id = who.0.into();
            i.assignee = who.1.into();
        }
        // NCRs found by a test execution; the others have no such link
        for (ncr, run) in [("SHOP-9", "SHOP-402"), ("SHOP-11", "SHOP-401")] {
            if let Some(i) = issues.iter_mut().find(|i| i.key == ncr) {
                i.links.push(Link {
                    link_type: "Created".into(),
                    direction: "inward".into(),
                    key: run.into(),
                    issue_type: "Test Execution".into(),
                });
            }
        }
        let exec_links = |keys: &[&str]| -> Vec<Link> {
            keys.iter()
                .map(|k| Link {
                    link_type: "Tests".into(),
                    direction: "outward".into(),
                    key: k.to_string(),
                    issue_type: "Test".into(),
                })
                .collect()
        };
        issues.extend([
            Issue {
                status: "In Progress".into(),
                assignee: "Ayşe Demir".into(),
                assignee_id: "ayse.demir".into(),
                links: exec_links(&["SHOP-101", "SHOP-102", "SHOP-103", "SHOP-104", "SHOP-105"]),
                ..issue(
                    "SHOP-400",
                    "Test Plan",
                    "Release 2.4 test plan",
                    "Everything to test before 2.4 goes live.",
                    "",
                    &[],
                    "High",
                    &[],
                )
            },
            Issue {
                status: "In Progress".into(),
                assignee: "Mehmet Kaya".into(),
                assignee_id: "mehmet.kaya".into(),
                links: exec_links(&["SHOP-101", "SHOP-102", "SHOP-103", "SHOP-104"]),
                ..issue(
                    "SHOP-401",
                    "Test Execution",
                    "2.4 regression run",
                    "Regression tests of accounts and search.",
                    "",
                    &[],
                    "High",
                    &[],
                )
            },
            Issue {
                status: "To Do".into(),
                assignee: "Demo Tester".into(),
                assignee_id: "demo.tester".into(),
                links: exec_links(&["SHOP-102", "SHOP-104"]),
                ..issue(
                    "SHOP-402",
                    "Test Execution",
                    "2.4 smoke test on staging",
                    "",
                    "",
                    &[],
                    "Medium",
                    &[],
                )
            },
        ]);
        // a second, smaller project: the customer portal, release 1.0
        issues.extend([
            issue("PORTAL-1", "Story", "Customer can see their invoices", "Logged-in customers list and download their invoices.",
                  "- Invoices listed newest first\n- PDF download works\n- Other customers' invoices are never shown",
                  &["Billing"], "High", &["PORTAL-101"]),
            issue("PORTAL-2", "Story", "Customer can update their address", "Customers change the delivery and billing address.",
                  "- Postcode is validated\n- Change is confirmed by email", &["Profile"], "Medium", &[]),
            issue("PORTAL-3", "Story", "Two-factor login", "Customers can turn on two-factor authentication with an authenticator app.",
                  "- QR code shown at setup\n- Wrong code is rejected\n- Recovery codes can be downloaded", &["Security"], "Highest", &[]),
            Issue {
                status: "In Progress".into(),
                ..issue("PORTAL-4", "Bug", "Invoice list empty for customers with more than 100 invoices",
                    "Paging stops after 100 invoices and the list shows nothing.", "", &["Billing"], "High", &[])
            },
            issue("PORTAL-101", "Test", "Invoices are listed newest first", "1. Log in 2. Open invoices -> newest first", "", &[], "", &[]),
            Issue {
                status: "To Do".into(),
                assignee: "Ayşe Demir".into(),
                assignee_id: "ayse.demir".into(),
                links: exec_links(&["PORTAL-101"]),
                ..issue("PORTAL-200", "Test Execution", "1.0 acceptance tests", "", "", &[], "High", &[])
            },
        ]);
        issues.extend(crate::demo_products::issues());
        // releases, and dates for the history checks
        for i in &mut issues {
            let (version, created, resolved) = match i.key.as_str() {
                "SHOP-2" | "SHOP-3" | "SHOP-4" | "SHOP-400" => {
                    ("2.4", "2026-11-02T09:00:00.000+0000", "")
                }
                "SHOP-401" => ("2.4", "2026-11-24T09:00:00.000+0000", ""),
                "SHOP-402" => ("2.4", "2026-12-07T09:00:00.000+0000", ""),
                "PORTAL-200" => ("1.0", "2026-12-01T09:00:00.000+0000", ""),
                "PORTAL-1" | "PORTAL-2" | "PORTAL-3" | "PORTAL-4" => {
                    ("1.0", "2026-11-20T09:00:00.000+0000", "")
                }
                "SHOP-1" | "SHOP-5" | "SHOP-6" => ("2.3", "2026-08-03T09:00:00.000+0000", ""),
                "SHOP-7" => ("", "2026-11-28T10:00:00.000+0000", ""),
                "SHOP-8" => (
                    "",
                    "2026-09-10T10:00:00.000+0000",
                    "2026-10-01T10:00:00.000+0000",
                ),
                "SHOP-9" => ("", "2026-11-15T10:00:00.000+0000", ""),
                "SHOP-10" => (
                    "",
                    "2026-08-20T10:00:00.000+0000",
                    "2026-08-25T10:00:00.000+0000",
                ),
                "SHOP-11" => (
                    "",
                    "2026-07-01T10:00:00.000+0000",
                    "2026-07-20T10:00:00.000+0000",
                ),
                k => match crate::demo_products::dated(k) {
                    Some((version, created)) => (version, created, ""),
                    None => ("", "2026-06-01T09:00:00.000+0000", ""),
                },
            };
            // SHOP-402 records its release in Affects Version/s, as many teams do
            if i.key == "SHOP-402" {
                i.affects_versions = vec![version.into()];
            } else if !version.is_empty() {
                i.fix_versions = vec![version.into()];
            }
            i.created = created.into();
            i.updated = created.into();
            i.resolved = resolved.into();
            // due dates around today, so the lead view always has something coming up
            // (most teams leave due dates empty: SHOP-400 and PORTAL-200 go by their release,
            // SHOP-402 has Xray's "End Date")
            if i.key == "SHOP-401" {
                i.due_date = demo_day(-1);
            }
            if i.key == "SHOP-402" {
                i.end_date = demo_day(4);
            }
            // NCRs opened and closed around today, for the execution tracking tab (days ago)
            let ncr_days = match i.key.as_str() {
                "SHOP-7" => Some((19, None)),
                "SHOP-8" => Some((98, Some(77))),
                "SHOP-9" => Some((32, None)),
                "SHOP-10" => Some((40, Some(12))),
                "SHOP-11" => Some((169, Some(150))),
                _ => None,
            };
            if let Some((created, resolved)) = ncr_days {
                i.created = demo_stamp(-created);
                i.updated = i.created.clone();
                i.resolved = resolved.map(|d| demo_stamp(-d)).unwrap_or_default();
            }
        }
        both_sides(&mut issues);
        // like Jira: an issue lists the sprints it is or was in
        for s in DEMO_SPRINTS {
            let sprint = demo_sprint(s);
            for i in issues.iter_mut().filter(|i| s.4.contains(&i.key.as_str())) {
                i.sprints.push(sprint.clone());
            }
        }
        Self {
            issues: Mutex::new(issues),
            comments: Mutex::new(vec![]),
            steps: Mutex::new(vec![]),
            preconditions: Mutex::new(vec![]),
            precondition_field: Mutex::new(None),
            texts: Mutex::new(vec![]),
            results: Mutex::new(vec![]),
            files: Mutex::new(vec![]),
            refused: Mutex::default(),
            required: Mutex::default(),
            values: Mutex::default(),
            next: Mutex::new(200),
        }
    }
}

fn demo_sprint((id, name, state, (from, to), _, goal): &DemoSprint) -> Sprint {
    Sprint {
        id: *id,
        name: name.to_string(),
        state: state.to_string(),
        start: demo_day(*from),
        end: demo_day(*to),
        goal: goal.to_string(),
        board: "SHOP board".into(),
    }
}

/// Now, as Jira gives times.
fn demo_now() -> String {
    let now = jiff::Timestamp::now();
    now.strftime("%Y-%m-%dT%H:%M:%S%.3f+0000").to_string()
}

/// Like Jira: a link is listed on both of its issues.
fn both_sides(issues: &mut [Issue]) {
    let mut back = vec![];
    for i in issues.iter() {
        for l in &i.links {
            let direction = match l.direction.as_str() {
                "inward" => "outward",
                _ => "inward",
            };
            let link = Link {
                link_type: l.link_type.clone(),
                direction: direction.into(),
                key: i.key.clone(),
                issue_type: i.issue_type.clone(),
            };
            back.push((l.key.clone(), link));
        }
    }
    for (key, link) in back {
        let Some(i) = issues.iter_mut().find(|i| i.key == key) else {
            continue;
        };
        let same = |l: &Link| {
            l.key == link.key && l.link_type == link.link_type && l.direction == link.direction
        };
        if !i.links.iter().any(same) {
            i.links.push(link);
        }
    }
}

/// What the team did with the demo's issues in the last days.
fn demo_news(issue: Issue) -> IssueNews {
    let mut n = IssueNews {
        creator: "Demo Tester".into(),
        creator_id: "demo.tester".into(),
        issue,
        ..Default::default()
    };
    let (ayse, mehmet) = (("Ayşe Demir", "ayse.demir"), ("Mehmet Kaya", "mehmet.kaya"));
    let edit = |days: i64, who: (&str, &str), field: &str, from: &str, to: &str| FieldEdit {
        at: demo_stamp(-days),
        by: who.0.into(),
        by_id: who.1.into(),
        field: field.into(),
        from: from.into(),
        to: to.into(),
        to_id: String::new(),
    };
    let comment = |days: i64, who: (&str, &str), text: &str| IssueComment {
        at: demo_stamp(-days),
        by: who.0.into(),
        by_id: who.1.into(),
        text: text.into(),
    };
    let now = (n.issue.status.clone(), n.issue.acceptance_criteria.clone());
    match n.issue.key.as_str() {
        "SHOP-3" => {
            let before = now.1.replace("- Quantity 1-99\n", "- Quantity 1-10\n");
            n.edits = vec![edit(1, mehmet, "acceptance criteria", &before, &now.1)];
        }
        "SHOP-4" => n.edits = vec![edit(2, ayse, "fix version", "2.3", "2.4")],
        "SHOP-7" => n.edits = vec![edit(3, mehmet, "status", "Open", &now.0)],
        "SHOP-9" => {
            n.edits = vec![edit(1, ayse, "severity", "Major", "Critical")];
            let ask = "[~demo.tester] the gateway limit is live on staging, can you try it again?";
            n.comments = vec![comment(1, ayse, ask)];
        }
        "SHOP-10" => n.edits = vec![edit(2, mehmet, "status", "In Progress", &now.0)],
        "SHOP-20" => {
            let before = n.issue.description.replace(
                ", and delete their account and personal data on request (GDPR)",
                "",
            );
            n.edits = vec![edit(4, ayse, "description", &before, &n.issue.description)];
        }
        "SHOP-401" => n.comments = vec![comment(2, mehmet, "SHOP-103 fails on Safari only.")],
        "SHOP-104" => {
            n.edits = vec![edit(3, mehmet, "assignee", "", "Mehmet Kaya")];
        }
        "PORTAL-3" => {
            n.issue.created = demo_stamp(-2);
            (n.creator, n.creator_id) = (ayse.0.into(), ayse.1.into());
        }
        "PORTAL-4" => n.edits = vec![edit(1, mehmet, "status", "To Do", &now.0)],
        _ => {}
    }
    n
}

/// Today plus `days` at 10:00, as Jira gives times.
fn demo_stamp(days: i64) -> String {
    format!("{}T10:00:00.000+0000", demo_day(days))
}

/// Today plus `days`, as YYYY-MM-DD.
fn demo_day(days: i64) -> String {
    crate::dates::plus_days(crate::dates::today(), days).to_string()
}

/// The project key of an issue key ("SHOP-12" -> "SHOP").
fn project_of(key: &str) -> &str {
    key.rsplit_once('-').map_or(key, |(p, _)| p)
}

impl DemoJira {
    /// The search, without the project filter.
    async fn search_all(&self, jql: &str, _limit: usize) -> Result<Vec<Issue>> {
        // `sprint = N`
        if let Some(c) = Regex::new(r"^sprint = (\d+)").unwrap().captures(jql) {
            let keys = DEMO_SPRINTS
                .iter()
                .find(|s| s.0.to_string() == c[1])
                .map_or(&[][..], |s| s.4);
            let issues = self.issues.locked();
            return Ok(keys
                .iter()
                .filter_map(|k| issues.iter().find(|i| i.key == *k).cloned())
                .collect());
        }
        // `fixVersion = "X"`, with `OR affectedVersion = "X"` for a release's executions
        if let Some(c) = Regex::new(r#"fixVersion = "([^"]*)""#)
            .unwrap()
            .captures(jql)
        {
            let affects = jql.contains("affectedVersion");
            return Ok(self
                .issues
                .locked()
                .iter()
                .filter(|i| {
                    i.fix_versions.iter().any(|v| v == &c[1])
                        || (affects && i.affects_versions.iter().any(|v| v == &c[1]))
                })
                .cloned()
                .collect());
        }
        // `key in (A, B)`
        if let Some(c) = Regex::new(r"^key in \(([^)]*)\)").unwrap().captures(jql) {
            let keys: Vec<String> = c[1].split(',').map(|k| k.trim().to_uppercase()).collect();
            return Ok(self
                .issues
                .locked()
                .iter()
                .filter(|i| keys.contains(&i.key))
                .cloned()
                .collect());
        }
        if jql.contains("assignee = currentUser()") && jql.starts_with("project in") {
            let mut mine = self.issues.locked().clone();
            mine.retain(|i| i.assignee_id == "demo.tester" && !i.done);
            return Ok(mine);
        }
        // understands `issuetype = "X"` and `issuetype in ("X", "Y")`
        let types: Vec<String> =
            Regex::new(r#"issuetype (?:=|in) \(?([^)]*?)\)?(?: AND| ORDER|$)"#)
                .unwrap()
                .captures(jql)
                .map(|c| {
                    c[1].split(',')
                        .map(|t| t.trim().trim_matches('"').to_string())
                        .collect()
                })
                .unwrap_or_default();
        Ok(self
            .issues
            .locked()
            .iter()
            .filter(|i| types.is_empty() || types.contains(&i.issue_type))
            .cloned()
            .collect())
    }
}

#[async_trait]
impl JiraApi for DemoJira {
    async fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(vec![
            Project {
                key: "SHOP".into(),
                name: "Demo Web Shop".into(),
            },
            Project {
                key: "PORTAL".into(),
                name: "Demo Customer Portal".into(),
            },
        ]
        .into_iter()
        .chain(crate::demo_products::projects())
        .collect())
    }
    async fn search(&self, jql: &str, limit: usize) -> Result<Vec<Issue>> {
        // `project = "X"`: only that project's issues
        if let Some(c) = Regex::new(r#"^project = "([^"]*)""#).unwrap().captures(jql) {
            let p = c[1].to_string();
            let mut all = self.search_all(jql, limit).await?;
            all.retain(|i| project_of(&i.key) == p);
            return Ok(all);
        }
        self.search_all(jql, limit).await
    }
    async fn news(&self, jql: &str, limit: usize) -> Result<Vec<IssueNews>> {
        let found = self.search(jql, limit).await?;
        Ok(found.into_iter().map(demo_news).collect())
    }
    async fn run_dates(&self, execution_key: &str) -> Result<Option<Vec<(String, String)>>> {
        // the 2.4 regression run: SHOP-101 and SHOP-102 passed last week, SHOP-103 failed since
        let mut dates = match execution_key {
            "SHOP-401" => vec![
                ("SHOP-101".to_string(), demo_day(-6)),
                ("SHOP-102".to_string(), demo_day(-4)),
                ("SHOP-103".to_string(), demo_day(-2)),
            ],
            "SHOP-402" => vec![],
            _ => return Ok(None),
        };
        // results written in the demo are of today
        for (e, t, _) in self.results.locked().iter() {
            if e == execution_key {
                dates.retain(|(k, _)| k != t);
                dates.push((t.clone(), demo_day(0)));
            }
        }
        Ok(Some(dates))
    }
    async fn execution_runs(&self, execution_key: &str) -> Result<Option<Vec<TestRun>>> {
        // the tests linked to the execution, with demo results for the 2.4 regression run
        let Some((tests, is_exec)) = self
            .issues
            .locked()
            .iter()
            .find(|i| i.key == execution_key)
            .map(|i| {
                (
                    i.links
                        .iter()
                        .filter(|l| l.issue_type == "Test")
                        .map(|l| l.key.clone())
                        .collect::<Vec<_>>(),
                    i.issue_type == "Test Execution",
                )
            })
        else {
            return Ok(None);
        };
        let results: &[&str] = match execution_key {
            "SHOP-401" => &["PASS", "PASS", "FAIL", "TODO"],
            // executions created in the demo: nothing run yet
            _ if is_exec => crate::demo_products::runs(execution_key).unwrap_or_default(),
            _ => return Ok(None),
        };
        let written = self.results.locked();
        let last = |test: &str| {
            let r = written.iter().rev();
            r.into_iter()
                .find(|(e, t, _)| e == execution_key && t == test)
                .map(|(_, _, r)| r.status.clone())
        };
        Ok(Some(
            tests
                .into_iter()
                .enumerate()
                .map(|(n, test)| TestRun {
                    status: last(&test)
                        .unwrap_or_else(|| results.get(n).unwrap_or(&"TODO").to_string()),
                    test,
                })
                .collect(),
        ))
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
        if self.refused.locked().iter().any(|r| summary.contains(r)) {
            anyhow::bail!("Jira returned 400: {summary} was refused");
        }
        let mut n = self.next.locked();
        *n += 1;
        let key = format!("{project}-{n}");
        self.issues.locked().push(Issue {
            key: key.clone(),
            issue_type: issue_type.into(),
            summary: summary.into(),
            description: description.into(),
            labels: labels.to_vec(),
            status: "To Do".into(),
            created: demo_now(),
            updated: demo_now(),
            ..Default::default()
        });
        Ok(key)
    }
    async fn create(&self, new: &NewIssue) -> Result<Made> {
        let (labels, priority) = (&new.labels, new.priority.as_deref());
        let (project, ty) = (&new.project, &new.issue_type);
        // like Jira: a field it requires must have a value
        let values = self.values.locked().clone();
        for f in self.required.locked().iter().filter(|f| f.0 == *ty) {
            if !values.iter().any(|(t, id)| t == ty && *id == f.1.id) {
                anyhow::bail!("Jira did not create the {ty}: {} is required.", f.1.name);
            }
        }
        let key = self
            .create_issue(
                project,
                ty,
                &new.summary,
                &new.description,
                labels,
                priority,
            )
            .await?;
        let mut made = Made::new(&key);
        // like Jira: a version that does not exist is refused
        let known = ["2.3", "2.4"];
        if !new.fix_versions.iter().all(|v| known.contains(&v.as_str())) {
            made.not_set.push(NotSet {
                field: "fixVersions".into(),
                name: format!("fix version {}", new.fix_versions.join(", ")),
                why: "Jira does not have it".into(),
            });
        } else if let Some(i) = self.issues.locked().iter_mut().find(|i| i.key == key) {
            i.fix_versions = new.fix_versions.clone();
        }
        for f in &new.fields {
            self.set_field(&key, f).await?;
        }
        for (field, text) in &new.texts {
            self.set_text(&key, field, text).await?;
        }
        if let Some(u) = new.assignee.as_ref().filter(|u| !u.id.is_empty()) {
            self.assign(&key, &u.id, &u.name).await?;
            made.assigned = true;
        }
        // like Xray: the steps come with the new test
        if !new.steps.is_empty() {
            self.steps.locked().push((key.clone(), new.steps.clone()));
            self.set_description(&key, &new.without_steps).await?;
            made.steps = Some("xray");
        }
        Ok(made)
    }
    async fn create_screen(&self, _project: &str, issue_type: &str) -> Result<Vec<CreateField>> {
        let all = self.required.locked();
        let here = all.iter().filter(|(t, _)| t == issue_type);
        Ok(here.map(|(_, f)| f.clone()).collect())
    }
    async fn server_info(&self) -> Result<crate::jira_check::ServerInfo> {
        Ok(crate::jira_check::ServerInfo {
            version: "10.3.6".into(),
            cloud: None,
        })
    }
    async fn permissions(&self, _project: &str) -> Result<Vec<(String, bool)>> {
        let all = [
            "BROWSE_PROJECTS",
            "CREATE_ISSUES",
            "EDIT_ISSUES",
            "LINK_ISSUES",
            "ADD_COMMENTS",
            "CREATE_ATTACHMENTS",
            "ASSIGN_ISSUES",
            "TRANSITION_ISSUES",
        ];
        Ok(all.map(|p| (p.to_string(), true)).into())
    }
    async fn steps_go_to(
        &self,
        _project: &str,
        _test_type: &str,
    ) -> Result<Option<(&'static str, bool)>> {
        Ok(Some(("Xray", true)))
    }
    fn use_values(&self, _project: &str, issue_type: &str, values: Vec<FieldValue>) {
        let mut all = self.values.locked();
        all.retain(|(t, _)| t != issue_type);
        all.extend(values.into_iter().map(|v| (issue_type.to_string(), v.id)));
    }
    async fn add_test_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        self.steps.locked().push((key.to_string(), steps.to_vec()));
        Ok(Some("xray"))
    }
    async fn add_tests_to_execution(
        &self,
        execution_key: &str,
        tests: &[String],
        link_type: &str,
    ) -> Result<&'static str> {
        for t in tests {
            self.link(t, execution_key, link_type).await?;
        }
        // like Xray: the tests belong to the execution
        Ok("xray")
    }
    async fn set_description(&self, key: &str, description: &str) -> Result<()> {
        if let Some(i) = self.issues.locked().iter_mut().find(|i| i.key == key) {
            i.description = description.to_string();
        }
        Ok(())
    }
    async fn set_cucumber(&self, key: &str, steps: &str) -> Result<bool> {
        // like Xray Server: a Cucumber test keeps its scenario in a field of its own
        if let Some(i) = self.issues.locked().iter_mut().find(|i| i.key == key) {
            i.details.retain(|(f, _)| f != "Cucumber Scenario");
            i.details
                .push(("Cucumber Scenario".into(), steps.to_string()));
        }
        Ok(true)
    }
    async fn link(&self, test_key: &str, requirement_key: &str, link_type: &str) -> Result<()> {
        let pair = format!("{test_key} > {requirement_key}");
        if self.refused.locked().contains(&pair) {
            anyhow::bail!("Jira returned 400: the link {pair} was refused");
        }
        let mut issues = self.issues.locked();
        let of = |key: &str| {
            let i = issues.iter().find(|i| i.key == key);
            i.map_or("Test", |i| i.issue_type.as_str()).to_string()
        };
        // like Jira: both issues list the link
        let (from, to) = (of(test_key), of(requirement_key));
        for (me, direction, other, issue_type) in [
            (requirement_key, "inward", test_key, from),
            (test_key, "outward", requirement_key, to),
        ] {
            if let Some(i) = issues.iter_mut().find(|i| i.key == me) {
                i.links.push(Link {
                    link_type: link_type.into(),
                    direction: direction.into(),
                    key: other.into(),
                    issue_type,
                });
            }
        }
        Ok(())
    }
    async fn unlink(&self, a: &str, b: &str, link_type: &str) -> Result<()> {
        let mut issues = self.issues.locked();
        let mut found = false;
        for (me, other) in [(a, b), (b, a)] {
            if let Some(i) = issues.iter_mut().find(|i| i.key == me) {
                let n = i.links.len();
                i.links
                    .retain(|l| !(l.key == other && l.link_type.eq_ignore_ascii_case(link_type)));
                found |= i.links.len() < n;
            }
        }
        if !found {
            anyhow::bail!("{a} has no \"{link_type}\" link to {b} any more");
        }
        Ok(())
    }
    async fn sprints(&self, project: &str) -> Result<Vec<Sprint>> {
        if project != "SHOP" {
            return Ok(vec![]);
        }
        Ok(DEMO_SPRINTS.iter().map(demo_sprint).collect())
    }
    async fn test_steps(&self, key: &str) -> Result<Vec<TestStep>> {
        Ok(self
            .steps
            .locked()
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, s)| s.clone())
            .unwrap_or_default())
    }
    async fn run_detail(&self, execution: &str, test: &str) -> Result<Option<RunDetail>> {
        let runs = self.execution_runs(execution).await?.unwrap_or_default();
        let Some(run) = runs.into_iter().find(|r| r.test == test) else {
            anyhow::bail!("Xray returned no test run for {test} in {execution}");
        };
        // like Xray: the run has the test's own steps
        let mut steps = self.test_steps(test).await?;
        if steps.is_empty() {
            let issues = self.issues.locked();
            let d = issues.iter().find(|i| i.key == test);
            steps = crate::bugs::steps_from_description(d.map_or("", |i| i.description.as_str()));
        }
        // every write changes only what it holds
        let results = self.results.locked();
        let written: Vec<&RunUpdate> = results
            .iter()
            .rev()
            .filter(|(e, t, _)| e == execution && t == test)
            .map(|(_, _, r)| r)
            .collect();
        let untouched = if run.status == "PASS" { "PASS" } else { "TODO" };
        Ok(Some(RunDetail {
            id: format!("{execution}/{test}"),
            comment: written
                .iter()
                .find_map(|r| r.comment.clone())
                .unwrap_or_default(),
            steps: steps
                .into_iter()
                .enumerate()
                .map(|(n, s)| {
                    let id = (n + 1).to_string();
                    let of = || {
                        let all = written.iter().flat_map(|r| &r.steps);
                        all.filter(|w| w.id == id)
                    };
                    RunStep {
                        action: s.action,
                        data: s.data,
                        expected: s.expected,
                        status: of()
                            .next()
                            .map_or(untouched.to_string(), |w| w.status.clone()),
                        comment: of().find_map(|w| w.comment.clone()).unwrap_or_default(),
                        id,
                    }
                })
                .collect(),
            status: run.status,
            ..Default::default()
        }))
    }
    async fn run_statuses(&self) -> Result<RunStatuses> {
        let v: Vec<String> = ["PASS", "FAIL", "BLOCKED"].map(String::from).into();
        Ok(RunStatuses {
            run: v.clone(),
            step: v,
            todo: "TODO".into(),
        })
    }
    async fn save_run(
        &self,
        execution: &str,
        test: &str,
        _run: &RunDetail,
        result: &RunUpdate,
    ) -> Result<()> {
        let row = (execution.to_string(), test.to_string(), result.clone());
        self.results.locked().push(row);
        Ok(())
    }
    async fn add_evidence(
        &self,
        _execution: &str,
        _test: &str,
        run: &RunDetail,
        file: &NewFile,
    ) -> Result<()> {
        self.files.locked().push((run.id.clone(), file.clone()));
        Ok(())
    }
    async fn test_preconditions(&self, test: &str) -> Result<Vec<String>> {
        let mine: Vec<String> = self
            .preconditions
            .locked()
            .iter()
            .filter(|(_, t)| t == test)
            .map(|(p, _)| p.clone())
            .collect();
        let issues = self.issues.locked();
        Ok(mine
            .iter()
            .filter_map(|k| issues.iter().find(|i| &i.key == k))
            .map(|i| format!("{}: {}", i.key, i.description))
            .collect())
    }
    async fn attach(&self, key: &str, file: &NewFile) -> Result<()> {
        if !self.issues.locked().iter().any(|i| i.key == key) {
            anyhow::bail!("{key} was not found in Jira");
        }
        self.files.locked().push((key.to_string(), file.clone()));
        Ok(())
    }
    async fn attachment_limit(&self) -> Result<Option<u64>> {
        // Jira's own default
        Ok(Some(10 * 1024 * 1024))
    }
    async fn add_run_defect(&self, execution: &str, _test: &str, _defect: &str) -> Result<bool> {
        // like Xray: only a test execution has runs
        Ok(self
            .issues
            .locked()
            .iter()
            .any(|i| i.key == execution && i.issue_type == "Test Execution"))
    }
    async fn issue_types(&self, project: &str) -> Result<Vec<String>> {
        Ok(if project != "SHOP" {
            vec!["Story", "Bug", "Test", "Test Execution"]
        } else {
            vec![
                "Epic",
                "Story",
                "Bug",
                "NCR",
                "Test",
                "Test Set",
                "Test Plan",
                "Test Execution",
                "Pre-Condition",
            ]
        }
        .into_iter()
        .map(String::from)
        .collect())
    }
    async fn change_test_set(
        &self,
        set_key: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        let mut issues = self.issues.locked();
        let set = issues
            .iter_mut()
            .find(|i| i.key == set_key)
            .ok_or_else(|| anyhow::anyhow!("{set_key} not found"))?;
        set.links.retain(|l| !remove.contains(&l.key));
        for k in add {
            if !set.links.iter().any(|l| &l.key == k) {
                set.links.push(Link {
                    link_type: "Relates".into(),
                    direction: "inward".into(),
                    key: k.clone(),
                    issue_type: "Test".into(),
                });
            }
        }
        Ok(())
    }
    async fn versions(&self, project: &str) -> Result<Vec<Version>> {
        if let Some(v) = crate::demo_products::versions(project) {
            return Ok(v);
        }
        // release dates around today, so the lead view always has releases coming up
        Ok(if project == "PORTAL" {
            vec![Version {
                name: "1.0".into(),
                released: false,
                release_date: demo_day(10),
                ..Default::default()
            }]
        } else {
            vec![
                Version {
                    name: "2.3".into(),
                    released: true,
                    release_date: "2026-09-30".into(),
                    ..Default::default()
                },
                Version {
                    name: "2.4".into(),
                    released: false,
                    release_date: demo_day(3),
                    ..Default::default()
                },
            ]
        })
    }
    async fn me(&self) -> Result<String> {
        Ok("Demo Tester".into())
    }
    async fn create_precondition(
        &self,
        project: &str,
        issue_type: &str,
        summary: &str,
        conditions: &str,
    ) -> Result<Option<String>> {
        Ok(Some(
            self.create_issue(project, issue_type, summary, conditions, &[], None)
                .await?,
        ))
    }
    async fn add_precondition(&self, precondition: &str, test: &str) -> Result<()> {
        let known = |k: &str| self.issues.locked().iter().any(|i| i.key == k);
        if !known(precondition) || !known(test) {
            anyhow::bail!("{precondition} or {test} not found");
        }
        self.preconditions
            .locked()
            .push((precondition.to_string(), test.to_string()));
        Ok(())
    }
    async fn myself(&self) -> Result<Option<crate::models::JiraUser>> {
        Ok(Some(crate::models::JiraUser {
            id: "demo.tester".into(),
            name: "Demo Tester".into(),
            email: "demo.tester@example.com".into(),
        }))
    }
    async fn transitions(&self, key: &str) -> Result<Vec<Transition>> {
        let issues = self.issues.locked();
        let now = issues.iter().find(|i| i.key == key);
        let now = now.map(|i| i.status.clone()).unwrap_or_default();
        let resolution = CreateField {
            id: "resolution".into(),
            name: "Resolution".into(),
            required: true,
            kind: "resolution".into(),
            options: ["Fixed", "Duplicate", "Not a defect"]
                .iter()
                .enumerate()
                .map(|(n, name)| FieldOption {
                    id: (n + 1).to_string(),
                    name: name.to_string(),
                    children: vec![],
                })
                .collect(),
            ..Default::default()
        };
        let all = [
            ("11", "Reopen", "Open", false),
            ("21", "Start progress", "In Progress", false),
            ("31", "Close", "Closed", true),
            ("41", "Verify", "Verified", true),
        ];
        Ok(all
            .iter()
            .filter(|t| t.2 != now)
            .map(|(id, name, to, done)| Transition {
                id: id.to_string(),
                name: name.to_string(),
                to: to.to_string(),
                done: *done,
                required: match *id {
                    "31" => vec![resolution.clone()],
                    _ => vec![],
                },
                optional: vec![],
            })
            .collect())
    }
    async fn change_status(
        &self,
        key: &str,
        change: &Transition,
        fields: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        if let Some(f) = change.required.iter().find(|f| !fields.contains_key(&f.id)) {
            anyhow::bail!("Jira returned 400: {} is required.", f.name);
        }
        let mut issues = self.issues.locked();
        let Some(i) = issues.iter_mut().find(|i| i.key == key) else {
            anyhow::bail!("{key} was not found in Jira");
        };
        (i.status, i.done) = (change.to.clone(), change.done);
        i.updated = demo_now();
        i.resolved = match change.done {
            true => demo_now(),
            false => String::new(),
        };
        Ok(())
    }
    async fn replace_steps(&self, key: &str, steps: &[TestStep]) -> Result<Option<&'static str>> {
        if self.test_steps(key).await?.is_empty() {
            return Ok(None);
        }
        self.steps.locked().push((key.to_string(), steps.to_vec()));
        Ok(Some("xray"))
    }
    async fn comments(&self, keys: &[String]) -> Result<HashMap<String, Vec<IssueComment>>> {
        let written = self.comments.locked();
        let of = |key: &String| {
            let mine = written.iter().filter(|(k, _)| k == key);
            let mine = mine.map(|(_, text)| IssueComment {
                at: demo_stamp(0),
                by: "Demo Tester".into(),
                by_id: "demo.tester".into(),
                text: text.clone(),
            });
            (key.clone(), mine.collect())
        };
        Ok(keys.iter().map(of).collect())
    }
    async fn add_to_plan(&self, execution: &str, plan: &str) -> Result<()> {
        self.link(execution, plan, "Test Plan").await
    }
    async fn plan_tests(&self, plan: &str) -> Result<Option<Vec<String>>> {
        let issues = self.issues.locked();
        let Some(p) = issues.iter().find(|i| i.key == plan) else {
            anyhow::bail!("{plan} was not found in Jira");
        };
        let tests = p.links.iter().filter(|l| l.issue_type == "Test");
        Ok(Some(tests.map(|l| l.key.clone()).collect()))
    }
    async fn add_tests_to_plan(&self, plan: &str, tests: &[String]) -> Result<()> {
        for t in tests {
            self.link(t, plan, "Test Plan").await?;
        }
        Ok(())
    }
    async fn add_comment(&self, key: &str, body: &str) -> Result<()> {
        self.comments
            .locked()
            .push((key.to_string(), body.to_string()));
        Ok(())
    }
    async fn components(&self, _project: &str) -> Result<Vec<String>> {
        Ok(["Accounts", "Cart", "Catalogue", "Checkout"]
            .map(String::from)
            .to_vec())
    }
    async fn priorities(&self) -> Result<Vec<String>> {
        Ok(["Highest", "High", "Medium", "Low", "Lowest"]
            .map(String::from)
            .to_vec())
    }
    async fn all_issue_types(&self) -> Result<Vec<String>> {
        let mut all = self.issue_types("").await?;
        all.extend(["Task", "Sub-task", "Improvement"].map(String::from));
        Ok(all)
    }
    async fn severities(&self) -> Result<Vec<String>> {
        Ok(["Critical", "Major", "Minor", "Trivial"]
            .map(String::from)
            .to_vec())
    }
    async fn link_kinds(&self) -> Result<Vec<crate::models::LinkKind>> {
        Ok([
            ("Blocks", "is blocked by", "blocks"),
            ("Cloners", "is cloned by", "clones"),
            ("Created", "is created by", "created"),
            ("Relates", "relates to", "relates to"),
            ("Tests", "is tested by", "tests"),
        ]
        .map(|(name, inward, outward)| crate::models::LinkKind {
            name: name.into(),
            inward: inward.into(),
            outward: outward.into(),
        })
        .to_vec())
    }
    async fn fields(&self) -> Result<Vec<(String, String)>> {
        Ok([
            ("summary", "Summary"),
            ("priority", "Priority"),
            ("customfield_10050", "Acceptance Criteria"),
            ("customfield_10070", "Severity"),
            ("customfield_10080", "Root cause"),
        ]
        .map(|(i, n)| (i.to_string(), n.to_string()))
        .to_vec())
    }
    async fn set_field(&self, key: &str, change: &FieldChange) -> Result<()> {
        let mut issues = self.issues.locked();
        let i = issues
            .iter_mut()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow::anyhow!("{key} not found"))?;
        match change {
            FieldChange::Title(t) => i.summary = t.clone(),
            FieldChange::Components(c) => i.components = c.clone(),
            FieldChange::Priority(p) => i.priority = p.clone(),
            FieldChange::Severity(s) => i.severity = s.clone(),
            FieldChange::Labels(l) => i.labels = l.clone(),
            FieldChange::AffectsVersions(v) => i.affects_versions = v.clone(),
        }
        Ok(())
    }
    async fn find_users(&self, query: &str) -> Result<Vec<crate::models::JiraUser>> {
        let q = query.to_lowercase();
        Ok(DEMO_PEOPLE
            .iter()
            .filter(|(id, name)| name.to_lowercase().contains(&q) || id.contains(&q))
            .map(|(id, name)| crate::models::JiraUser {
                id: id.to_string(),
                name: name.to_string(),
                email: format!("{id}@example.com"),
            })
            .collect())
    }
    async fn set_epic(&self, key: &str, epic: &str) -> Result<()> {
        let mut issues = self.issues.locked();
        let i = issues
            .iter_mut()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow::anyhow!("{key} not found"))?;
        i.parent = epic.to_string();
        Ok(())
    }
    async fn set_text(&self, key: &str, field: &str, text: &str) -> Result<()> {
        let mut issues = self.issues.locked();
        let i = issues
            .iter_mut()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow::anyhow!("{key} not found"))?;
        self.texts
            .locked()
            .push((key.to_string(), field.to_string(), text.to_string()));
        if self.precondition_field.locked().as_ref().map(|f| &f.0) != Some(&field.to_string()) {
            i.acceptance_criteria = text.to_string();
        }
        Ok(())
    }
    async fn precondition_text(&self, test: &str) -> Result<Option<String>> {
        let Some((id, _)) = self.precondition_field.locked().clone() else {
            return Ok(None);
        };
        let texts = self.texts.locked();
        let mut of = texts.iter().rev().filter(|t| t.0 == test && t.1 == id);
        Ok(Some(of.next().map(|t| t.2.clone()).unwrap_or_default()))
    }
    async fn precondition_field(&self) -> Result<Option<(String, String)>> {
        Ok(self.precondition_field.locked().clone())
    }
    async fn assign(&self, key: &str, user_id: &str, name: &str) -> Result<()> {
        let mut issues = self.issues.locked();
        let i = issues
            .iter_mut()
            .find(|i| i.key == key)
            .ok_or_else(|| anyhow::anyhow!("{key} not found"))?;
        i.assignee_id = user_id.to_string();
        i.assignee = if user_id.is_empty() {
            String::new()
        } else {
            name.to_string()
        };
        Ok(())
    }
}

/// Demo field review: rule-based suggestions for each issue block.
fn demo_review(user: &str) -> String {
    let field = |block: &str, name: &str| -> String {
        Regex::new(&format!(r"{name}: ([^|\n]*)"))
            .unwrap()
            .captures(block)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default()
    };
    let candidate = Regex::new(r"Candidate stories: (\S+)").unwrap();
    let mut issues = vec![];
    for block in user.split("\n=== ").skip(1) {
        let key = block.split_whitespace().next().unwrap_or_default();
        let head = block.lines().next().unwrap_or_default().to_lowercase();
        let is_test = head.contains("[test]");
        let is_defect = head.contains("[bug]") || head.contains("[ncr]");
        let mut s = vec![];
        if field(block, "Components") == "(none)" && !is_test {
            let comp = [
                ("invoice", "Checkout"),
                ("discount", "Checkout"),
                ("cart", "Cart"),
                ("search", "Catalogue"),
                ("login", "Accounts"),
            ]
            .iter()
            .find(|(w, _)| head.contains(w))
            .map(|x| x.1);
            if let Some(c) = comp {
                s.push(json!({"field": "component", "suggested": c, "reason": format!("The issue is about {}, which belongs to {c}.", c.to_lowercase()), "confidence": 85}));
            }
        }
        if is_test && field(block, "Components") == "(none)" && head.contains("search") {
            s.push(json!({"field": "component", "suggested": "Catalogue", "reason": "The test checks product search, part of the Catalogue component.", "confidence": 80}));
        }
        if is_defect && field(block, "Severity") == "(none)" {
            let money = head.contains("vat") || head.contains("total");
            s.push(json!({"field": "severity", "suggested": if money { "Major" } else { "Minor" },
                "reason": if money { "Wrong amounts reach customers and accounting." } else { "Limited impact described." }, "confidence": 75}));
        }
        if head.contains("vat") && field(block, "Priority") == "Low" {
            s.push(json!({"field": "priority", "suggested": "High", "reason": "Customers get invoices with a wrong tax amount; this has legal and financial impact.", "confidence": 90}));
        }
        if field(block, "Labels").contains("regresion") {
            s.push(json!({"field": "labels", "suggested": "regression", "reason": "Typo: the project uses the label 'regression'.", "confidence": 95}));
        }
        if is_test && block.contains("Linked stories: (none)") {
            if let Some(c) = candidate.captures(block) {
                s.push(json!({"field": "link", "suggested": &c[1], "reason": format!("The test verifies behaviour described in {}, but is not linked to it.", &c[1]), "confidence": 80}));
            }
        }
        issues.push(json!({"key": key, "suggestions": s}));
    }
    json!({ "issues": issues }).to_string()
}

/// Demo NCR verification: vague words make a vague corrective action; NCRs without a linked test
/// get a verification test.
fn demo_verify(user: &str) -> String {
    let line = |block: &str, name: &str| -> String {
        block
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}: ")))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let mut out = vec![];
    for block in user.split("\n=== ").skip(1) {
        let key = block.split_whitespace().next().unwrap_or_default();
        let summary = block
            .lines()
            .next()
            .and_then(|l| l.split_once("] "))
            .map(|x| x.1)
            .unwrap_or_default()
            .to_lowercase();
        let (cause, action) = (line(block, "Root cause"), line(block, "Corrective action"));
        let vague = ["informed", "careful", "monitor"]
            .iter()
            .any(|w| action.to_lowercase().contains(w));
        let no_test = block.contains("Linked verification tests: (none)");
        out.push(json!({
            "key": key,
            "root_cause": if cause.is_empty() { "missing" } else { "clear" },
            "corrective_action": if action.is_empty() { "missing" } else if vague { "vague" } else { "concrete" },
            "addresses_root_cause": !action.is_empty() && !vague,
            "reason": if vague { "Informing the team does not stop the error from happening again; the date check itself must change." }
                      else { "The corrective action changes the cause named in the root cause." },
            "verification_test": no_test.then(|| json!({
                "title": format!("Verify fix of {key}: {summary}"), "covers": key,
                "scenario": format!("{key} must not happen again: {summary}"),
                "type": "regression", "priority": "High",
                "preconditions": if cause.is_empty() { "Test environment".to_string() } else { format!("Conditions from the root cause: {cause}") },
                "steps": [
                    {"action": format!("Recreate the situation of {key}"), "expected": "The situation is reproduced"},
                    {"action": "Complete the flow", "expected": "The reported problem does not occur"}
                ]
            })),
        }));
    }
    json!({ "ncrs": out }).to_string()
}

/// Demo test set grouping by keywords; a search test in an account set is misplaced.
fn demo_group(user: &str) -> String {
    // "- SHOP-300 \"Login and account tests\" (3 tests): ..." -> sets whose name has the word
    let set_named = |word: &str| -> String {
        user.lines()
            .take_while(|l| !l.starts_with("TESTS"))
            .filter(|l| l.to_lowercase().contains(word))
            .find_map(|l| {
                l.strip_prefix("- ")
                    .and_then(|r| r.split_whitespace().next())
            })
            .unwrap_or_default()
            .to_string()
    };
    let topics: [(&str, &[&str], &str, &str); 3] = [
        (
            "Account access",
            &[
                "login", "log in", "logout", "register", "password", "account",
            ],
            "Signing up, logging in and out, and protecting accounts.",
            "account",
        ),
        (
            "Product search",
            &["search", "filter", "find"],
            "Finding products by name and filters.",
            "search",
        ),
        (
            "Checkout and discounts",
            &["checkout", "discount", "order", "payment", "cart"],
            "Paying for the cart, with and without discount codes.",
            "checkout",
        ),
    ];
    let tests: Vec<(&str, String, &str)> = user
        .lines()
        .skip_while(|l| !l.starts_with("TESTS"))
        .filter_map(|l| {
            let mut p = l.strip_prefix("- ")?.split(" | ");
            let key = p.next()?;
            let summary = p.next()?.to_lowercase();
            let sets = l.rsplit("sets: ").next().unwrap_or_default();
            Some((key, summary, sets))
        })
        .collect();
    let mut groups = vec![];
    for (name, words, purpose, set_word) in topics {
        let keys: Vec<&str> = tests
            .iter()
            .filter(|(_, s, _)| words.iter().any(|w| s.contains(w)))
            .map(|(k, _, _)| *k)
            .collect();
        if !keys.is_empty() {
            groups.push(json!({"name": name, "purpose": purpose, "tests": keys, "existing_set": set_named(set_word)}));
        }
    }
    let account = set_named("account");
    let misplaced: Vec<serde_json::Value> = tests
        .iter()
        .filter(|(_, s, sets)| !account.is_empty() && sets.contains(account.as_str()) && s.contains("search"))
        .map(|(k, _, _)| json!({"test": k, "set": account, "reason": "It tests product search, not account access."}))
        .collect();
    json!({"groups": groups, "misplaced": misplaced}).to_string()
}

/// Demo naming of evidence groups: by the words in the evidence.
fn demo_name_gaps(user: &str) -> String {
    let mut gaps = vec![];
    for block in user.split("=== Group ").skip(1) {
        let no: u32 = block
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let evidence = block
            .split("Nearest existing stories:")
            .next()
            .unwrap_or("")
            .to_lowercase();
        let items = evidence.lines().filter(|l| l.starts_with("- ")).count();
        let (title, behaviour, epic) = if evidence.contains("wishlist") {
            (
                "Wishlist: save products for later",
                "Shoppers keep products in a wishlist until their next visit, and can remove them.",
                "",
            )
        } else if evidence.contains("confirmation email") {
            ("Order confirmation email", "After an order is placed the customer gets an email listing every item, its quantity and the order total.", "")
        } else if evidence.contains("invoice") {
            ("Invoice PDF for orders", "Customers receive an invoice PDF for their order, with VAT calculated after discounts.", "")
        } else {
            ("", "", "")
        };
        let first = evidence
            .lines()
            .find(|l| l.starts_with("- "))
            .unwrap_or("")
            .to_string();
        // what an existing story already describes: the lockout, discount codes, the cart
        let near = block
            .split("Nearest existing stories:")
            .nth(1)
            .unwrap_or("");
        let covered_by = if !title.is_empty() {
            ""
        } else if evidence.contains("lock") && near.contains("SHOP-2 ") {
            "SHOP-2"
        } else if evidence.contains("discount") && near.contains("SHOP-4 ") {
            "SHOP-4"
        } else if (evidence.contains("cart") || evidence.contains("quantity"))
            && near.contains("SHOP-3 ")
        {
            "SHOP-3"
        } else {
            ""
        };
        gaps.push(json!({
            "group": no, "covered_by": covered_by,
            "title": if title.is_empty() { first.split(']').nth(1).unwrap_or("").split('|').next().unwrap_or("").trim().to_string() } else { title.to_string() },
            "behaviour": behaviour,
            "why": format!("{items} item{} show{} it, but no story describes it.", if items == 1 { "" } else { "s" }, if items == 1 { "s" } else { "" }),
            "confidence": if items >= 2 { "high" } else { "medium" },
            "epic": epic,
            // keeping products and removing them are accepted separately
            "parts": if evidence.contains("wishlist") && evidence.contains("remove") {
                json!(["Wishlist keeps saved products", "Remove a product from the wishlist"])
            } else {
                json!([])
            },
        }));
    }
    json!({ "gaps": gaps }).to_string()
}

/// Demo split: one story per item, named after it.
fn demo_split(user: &str) -> String {
    let title = user
        .lines()
        .find_map(|l| l.strip_prefix("CANDIDATE STORY: "))
        .unwrap_or("")
        .to_string();
    let items: Vec<&str> = user
        .split("ITEMS\n")
        .nth(1)
        .unwrap_or("")
        .lines()
        .filter_map(|l| l.strip_prefix("- "))
        .collect();
    let story =
        |name: &str, key: &str| json!({"title": name, "behaviour": name, "evidence": [key]});
    let stories: Vec<serde_json::Value> = if let [one] = items.as_slice() {
        // one item that names several features: one story per feature, all on that item
        let key = one.split_whitespace().next().unwrap_or("");
        let text = one.split("] ").nth(1).unwrap_or(one);
        text.split([',', ';'])
            .flat_map(|p| p.split(" and "))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .take(12)
            .map(|p| story(p, key))
            .collect()
    } else {
        items
            .iter()
            .take(12)
            .map(|l| {
                let key = l.split_whitespace().next().unwrap_or("");
                story(l.split("] ").nth(1).unwrap_or(l), key)
            })
            .collect()
    };
    json!({"group": title, "stories": stories}).to_string()
}

/// Demo epic grouping: account things under the accounts epic, split groups into an epic of their
/// own, the rest into a new "Shopping" epic.
fn demo_epic_groups(user: &str) -> String {
    let epics = user.split("ITEMS\n").next().unwrap_or("");
    let accounts = epics
        .lines()
        .find(|l| l.to_lowercase().contains("account"))
        .and_then(|l| l.strip_prefix("- "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("");
    let mut placements = vec![];
    let mut names: Vec<String> = vec![];
    for l in user.split("ITEMS\n").nth(1).unwrap_or("").lines() {
        let Some(l) = l.strip_prefix("- ") else {
            continue;
        };
        let item = l.split_whitespace().next().unwrap_or("");
        let low = l.to_lowercase();
        let area = |tag: &str| {
            low.split(tag)
                .nth(1)
                .and_then(|r| r.split([',', ')']).next())
                .map(|s| s.trim().to_string())
        };
        if !accounts.is_empty()
            && [
                "account", "login", "log in", "password", "register", "profile",
            ]
            .iter()
            .any(|w| low.contains(w))
        {
            placements.push(json!({"item": item, "epic": accounts, "new_epic": "", "reason": "It is about customer accounts."}));
        } else if let Some(a) = area("(group: ") {
            let mut name = a
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default();
            name.push_str(&a.chars().skip(1).collect::<String>());
            if !names.contains(&name) {
                names.push(name.clone());
            }
            placements.push(json!({"item": item, "epic": "", "new_epic": name, "reason": format!("It belongs to the {a} area.")}));
        } else {
            placements.push(json!({"item": item, "epic": "", "new_epic": "Shopping", "reason": "It is part of shopping."}));
            if !names.iter().any(|n| n == "Shopping") {
                names.push("Shopping".into());
            }
        }
    }
    let new_epics: Vec<serde_json::Value> = names
        .iter()
        .map(|n| json!({"name": n, "description": format!("Everything about {}.", n.to_lowercase())}))
        .collect();
    json!({"placements": placements, "new_epics": new_epics}).to_string()
}

/// Demo epic check: functions in the epic's description that no story under it mentions.
fn demo_epic_gaps(user: &str) -> String {
    let mut gaps = vec![];
    for block in user.split("=== EPIC ").skip(1) {
        let key = block.split_whitespace().next().unwrap_or("");
        let (desc, kids) = block.split_once("Stories under it").unwrap_or((block, ""));
        let kids = kids.to_lowercase();
        for (word, quote, title, behaviour) in [
            (
                "reset",
                "reset their password by email",
                "Password reset by email",
                "Customers who forgot their password reset it with a link sent by email.",
            ),
            (
                "delete",
                "delete their account and personal data on request (GDPR)",
                "Delete account and personal data",
                "Customers can have their account and personal data deleted on request.",
            ),
        ] {
            if desc.contains(quote) && !kids.contains(word) {
                gaps.push(
                    json!({"epic": key, "title": title, "behaviour": behaviour, "quote": quote}),
                );
            }
        }
    }
    json!({ "gaps": gaps }).to_string()
}

/// Demo story: one criterion for each piece of evidence.
fn demo_story(user: &str) -> String {
    let title = user
        .lines()
        .find_map(|l| l.strip_prefix("MISSING STORY: "))
        .unwrap_or("Documented behaviour")
        .to_string();
    let re = Regex::new(r"(?m)^=== (\S+) \[([^\]]*)\] ?(.*)\n([^\n]*)").unwrap();
    let mut criteria: Vec<_> = re
        .captures_iter(user)
        .take(6)
        .map(|c| {
            let (key, ty) = (&c[1], &c[2]);
            let what = if c[3].trim().is_empty() { c[4].trim().trim_end_matches('.').to_string() } else { c[3].to_string() };
            let text = if ty.starts_with("Requirement") {
                format!("Given a shopper on the site, when the situation in {key} occurs, then {}", what.to_lowercase())
            } else if ty == "Epic" {
                format!("Given a customer with an account, when they ask for it, then: {}", title.to_lowercase())
            } else if ty == "Test" {
                format!("Given the situation in {key}, when the shopper does it, then {}", what.to_lowercase())
            } else {
                format!("Given the situation reported in {key}, when it happens again, then the problem \"{}\" does not occur", what.to_lowercase())
            };
            json!({"text": text, "evidence": [key]})
        })
        .collect();
    if criteria.is_empty() {
        criteria.push(json!({"text": format!("Given a customer account, when the profile changes, then {}", title.to_lowercase()), "evidence": []}));
    }
    json!({
        "summary": title,
        "user_story": format!("As a shopper, I want {}, so that I can rely on it.", title.to_lowercase()),
        "description": "This behaviour exists and is tested, but no story described it yet.",
        "acceptance_criteria": criteria,
        "open_questions": ["Is there a limit on how many items this applies to?"],
        "split": [],
    })
    .to_string()
}

/// A small specification for the demo: some requirements the stories describe, some partly, some not.
/// Tests for the written rules of the sample standard. For another one: its rules as they are.
fn demo_rules(user: &str) -> String {
    type Known = (
        &'static str,
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
    );
    const KNOWN: &[Known] = &[
        ("4.1", "Order list shows status sign, order number and status text together", "functional", &[
            ("Open the order list with orders in several states.", "Each row shows the status sign and the order number of the same order."),
            ("Look at the text beside the sign.", "The name of the status stands next to its sign."),
            ("Sort the list by order number.", "Sign, number and text of each order stay together."),
        ], &["Is the text of the status also required where there is no room for it, for example in a map or a small list?"]),
        ("4.2", "Translated interface keeps the status codes", "functional", &[
            ("Switch the interface to another language.", "The names of the states are translated."),
            ("Compare the codes with the original language.", "Every code is unchanged, for example SNT."),
            ("Export the order.", "The exported order has the original code."),
        ], &[]),
        ("5.1", "An order without a status is shown as new", "edge", &[
            ("Send an order message whose status is empty.", "The message is accepted."),
            ("Open the order.", "It is shown with the status New (NEW)."),
        ], &["How is an order shown whose status is not one of the codes of TABLE I?"]),
        ("5.2", "Status sign has the specified form and colour", "functional", &[
            ("Open one order of each group: open, active, closed and problem.", "Each order has a sign."),
            ("Compare form, colour and outline of each sign with TABLE II.", "All of them are as in the table."),
        ], &[]),
        ("5.3", "Message with a missing field is refused", "negative", &[
            ("Send an order message without the customer name.", "The message is refused with a reason code of TABLE A-I."),
            ("Open the order list.", "The order is not in the list."),
        ], &[]),
        ("5.5", "Steps of sending an order are carried out in order", "functional", &[
            ("Send an order and record the exchange between the systems.", "The connection is made before the message is sent."),
            ("Look at the answer of the receiving system.", "It comes after the check against TABLE III: a confirmation or a reason code."),
        ], &["How long does the sending system wait for the answer, and does it send the message again?"]),
        ("5.6", "Printed list shows the status signs in colour", "functional", &[
            ("Print the list of orders on a colour printer.", "Each status sign has the colour of TABLE II."),
        ], &[]),
        ("5.7", "Parts of an order are placed as in the figure", "functional", &[
            ("Open an order in the list.", "Status sign, order number and text are visible."),
            ("Compare their places with FIGURE 1.", "Each part is where the figure shows it."),
        ], &[]),
        ("A.1", "Refused message is answered with a reason code", "negative", &[
            ("Send an order message with an invalid order number.", "The message is refused."),
            ("Read the answer.", "It has one of the reason codes of TABLE A-I that fits the error."),
        ], &[]),
    ];
    let mut out = vec![];
    for part in user.split("=== ").skip(1) {
        let (name, rest) = part.split_once(": ").unwrap_or((part, ""));
        let head = rest.lines().next().unwrap_or_default();
        let number = head.split_whitespace().next().unwrap_or_default();
        let rules: Vec<&str> = rest
            .lines()
            .filter(|l| {
                l.contains("(mandatory)") || l.contains("(recommended)") || l.contains("(optional)")
            })
            .collect();
        let step = |(a, e): (&str, &str)| json!({"action": a, "data": "", "expected": e});
        let known = KNOWN
            .iter()
            .find(|k| k.0 == number && user.contains("XS-4100"));
        let tests: Vec<serde_json::Value> = match known {
            Some((_, title, kind, steps, _)) => {
                vec![
                    json!({"title": title, "rules": (1..=rules.len()).map(|n| n.to_string()).collect::<Vec<_>>(), "technique": "use case", "type": kind,
                    "preconditions": "Orders in all states exist.", "steps": steps.iter().copied().map(step).collect::<Vec<_>>()}),
                ]
            }
            None => {
                let one = |(n, r): (usize, &&str)| {
                    let said = r.split_once(") ").map_or(*r, |x| x.1);
                    json!({"title": format!("{}: {}", head.split_once(' ').map_or(head, |h| h.1), crate::analyzer::clip(said, 90)), "rules": [(n + 1).to_string()], "technique": "use case", "type": "functional", "preconditions": "",
                        "steps": [step(("Bring the product into the situation the clause describes.", "The situation is there.")), step(("Compare what the product does with the clause.", said))]})
                };
                rules.iter().enumerate().map(one).collect()
            }
        };
        out.push(json!({"clause": name, "tests": tests, "questions": known.map(|k| k.4).unwrap_or_default()}));
    }
    json!({ "clauses": out }).to_string()
}

/// What the sample standard is about as a whole. For another one: its first general part.
fn demo_overview(user: &str) -> String {
    let marks: Vec<(&str, &str)> = user
        .lines()
        .filter_map(|l| l.trim_start_matches(['=', ' ']).split_once([' ', ':']))
        .filter(|(m, _)| {
            m.len() > 1 && m.starts_with(['H', 'T']) && m[1..].chars().all(|c| c.is_ascii_digit())
        })
        .collect();
    let of = |names: &[&str]| -> Vec<&str> {
        let has = |t: &str| {
            let t = t.to_lowercase();
            names.iter().any(|n| t.contains(&n.to_lowercase()))
        };
        marks.iter().filter(|(_, t)| has(t)).map(|x| x.0).collect()
    };
    if !user.contains("XS-4100") {
        let parts: Vec<&str> = marks.iter().map(|x| x.0).take(3).collect();
        return json!({"purpose": "Says how products of its field work.", "applies_to": "Products that follow it.", "conformance": "", "principles": [],
            "aspects": [{"title": "The general rules hold in all parts of the product", "kind": "general rules", "why": "A single clause is tested in one place only.", "parts": parts}]})
        .to_string();
    }
    json!({
        "purpose": "Systems of different companies show and exchange the status of an order in the same way.",
        "applies_to": "Systems that show orders, and systems that send or receive order messages.",
        "conformance": "",
        "principles": ["Codes are never translated, only their texts.", "Status sign and order number are always shown together.", "An order without a status is new."],
        "aspects": [
            {"title": "The status of an order stays the same from sending to display", "kind": "end-to-end", "why": "Message, code and sign are tested apart: only the whole way shows whether they belong to the same status.",
             "parts": of(&["Status codes", "Status signs", "Order message", "Sending an order"])},
            {"title": "Codes, texts and signs are the same in every view and language", "kind": "consistency", "why": "The general rules on display and language apply to every place that shows an order.",
             "parts": of(&["Display", "Language", "Status signs", "Printing"])},
            {"title": "Refused messages leave both systems in the same state", "kind": "errors", "why": "The check of the message, the reason codes and the list of orders are described in different chapters.",
             "parts": of(&["Order message", "Sending an order", "REASON CODES", "General"])},
        ],
    })
    .to_string()
}

/// Tests across the clauses of the sample standard.
fn demo_aspects(user: &str) -> String {
    type Known = (
        &'static str,
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    );
    const KNOWN: &[Known] = &[
        ("The status of an order stays the same", "Order keeps its status from the sending system to the display", "functional", &[
            ("Send one order message for each code of TABLE I.", "Every message is confirmed."),
            ("Open each order in the receiving system.", "Its status has the code that was sent."),
            ("Compare the sign beside each order with TABLE II.", "The sign belongs to the group of its status."),
        ]),
        ("Codes, texts and signs are the same", "Status looks the same in list, details and printout in two languages", "functional", &[
            ("Open the order list in the first language and note code, text and sign of five orders.", "Every order shows sign and order number together."),
            ("Switch to the second language and open the same orders in the list, the details and the printout.", "The texts are translated. Codes and signs are the same everywhere."),
        ]),
        ("Refused messages leave both systems", "Refused message is not shown and can be sent again", "negative", &[
            ("Send an order message without a customer name.", "The answer is a reason code of TABLE A-I."),
            ("Open the order list of the receiving system.", "The order is not in it."),
            ("Send the message again with a customer name.", "It is confirmed, and the order is shown once."),
        ]),
    ];
    let mut out = vec![];
    for part in user.split("=== ").skip(1) {
        let (name, rest) = part.split_once(": ").unwrap_or((part, ""));
        let title = rest.lines().next().unwrap_or_default();
        let clauses = rest.lines().filter_map(|l| l.split(' ').next());
        let clauses: Vec<&str> = clauses
            .filter(|w| {
                w.len() > 1 && w.starts_with('C') && w[1..].chars().all(|c| c.is_ascii_digit())
            })
            .collect();
        let known = KNOWN.iter().find(|k| title.starts_with(k.0));
        let step = |(a, e): &(&str, &str)| json!({"action": a, "data": "", "expected": e});
        let tests: Vec<serde_json::Value> = match known {
            Some((_, title, kind, steps)) => {
                vec![
                    json!({"title": title, "clauses": clauses, "technique": "use case", "type": kind,
                    "preconditions": "Two systems that follow the standard are connected.", "steps": steps.iter().map(step).collect::<Vec<_>>()}),
                ]
            }
            // what is only described has nothing to test in the demo
            None if rest.contains("without an explicit rule") => vec![],
            None => vec![
                json!({"title": title, "clauses": clauses, "technique": "use case", "type": "functional", "preconditions": "",
                "steps": [step(&("Use the functions of the product that the clauses are about.", "Each of them follows the same rules."))]}),
            ],
        };
        out.push(json!({"aspect": name, "tests": tests, "questions": []}));
    }
    json!({ "aspects": out }).to_string()
}

/// A made-up standard (`scripts/sample-standard.py`), and its next edition.
pub const SAMPLE_STANDARD: (&str, &[u8]) = (
    "XS-4100A.pdf",
    include_bytes!("../static/demo/XS-4100A.pdf"),
);
pub const NEXT_STANDARD: (&str, &[u8]) = (
    "XS-4100B.pdf",
    include_bytes!("../static/demo/XS-4100B.pdf"),
);

pub const SAMPLE_SPEC: &str = "Web Shop - System Requirements Specification v1.2

1 Introduction
This document describes the requirements of the web shop.
The terms in this specification should be read as defined in ISO 9000.

3.1 Customer accounts
3.1.1 Users shall be able to register with an email address and a password.
3.1.2 The system shall let registered users log in and log out.
3.1.3 The account shall be locked for 15 minutes after 5 failed login attempts, on the web and in the mobile app.
3.1.4 Users shall be able to reset their password with a link sent by email. The link shall expire after 24 hours.

3.2 Catalogue and cart
3.2.1 Shoppers shall be able to search products by name.
3.2.2 Shoppers shall be able to add products to the cart from the product page.
3.2.3 A discount code shall be rejected after its expiry date, and the cart total shall show the discount.

3.3 Checkout
3.3.1 The checkout shall accept:
- credit cards
- PayPal
REQ-040: Orders over 500 EUR need a manager's approval before they are shipped.
3.3.2 The shop must send an order confirmation email that lists every item and the order total.
";

/// Demo check of specification requirements against their candidate stories, by keywords.
fn demo_spec(user: &str) -> String {
    let mut items = vec![];
    for block in user.split("=== Requirement ").skip(1) {
        let n: u32 = block
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let (text, cands) = block
            .split_once("Candidate stories:")
            .unwrap_or((block, ""));
        let text = text.lines().nth(1).unwrap_or("").to_lowercase();
        let has = |k: &str| cands.contains(&format!("- {k} "));
        let rules: [(&str, &str, &str, &str); 7] = [
            ("terms", "", "not_requirement", ""),
            (
                "locked",
                "SHOP-2",
                "partial",
                "Locking applies in the mobile app too.",
            ),
            (
                "expiry date",
                "SHOP-4",
                "partial",
                "The cart total showing the discount.",
            ),
            ("register", "SHOP-1", "covered", ""),
            ("log in and log out", "SHOP-2", "covered", ""),
            ("search products", "SHOP-6", "covered", ""),
            ("add products to the cart", "SHOP-3", "covered", ""),
        ];
        let hit = rules
            .iter()
            .find(|(w, k, _, _)| text.contains(w) && (k.is_empty() || has(k)));
        items.push(match hit {
            Some((_, k, v, m)) => json!({"n": n, "verdict": v, "stories": if k.is_empty() { vec![] } else { vec![*k] }, "missing": m}),
            None => json!({"n": n, "verdict": "missing", "stories": [], "missing": "No story describes this requirement."}),
        });
    }
    json!({ "items": items }).to_string()
}

/// The entries of a question: the text after "=== " of each, by name.
fn entries_of(user: &str) -> Vec<(String, String)> {
    let of = |b: &str| {
        let name = b.split([':', ' ', '\n']).next().unwrap_or("").to_string();
        (name, b.to_string())
    };
    let blocks = user.split("\n=== ").skip(1);
    blocks.map(of).collect()
}

/// Demo grouping of requirements into stories, by keywords.
fn demo_plan(user: &str) -> String {
    const AREAS: [(&str, &str, &str); 5] = [
        (
            "password",
            "Reset a forgotten password",
            "Customer accounts",
        ),
        (
            "locked",
            "Lock the account after failed logins",
            "Customer accounts",
        ),
        (
            "discount",
            "Show and expire discount codes in the cart",
            "Checkout and orders",
        ),
        (
            "checkout",
            "Choose a payment method at checkout",
            "Checkout and orders",
        ),
        ("order", "Approve and confirm orders", "Checkout and orders"),
    ];
    let mut stories: Vec<(String, String, Vec<String>)> = vec![];
    for (id, text) in entries_of(user) {
        let low = text.to_lowercase();
        let body = low.split_once('\n').map_or("", |b| b.1);
        let area = AREAS.iter().find(|a| body.contains(a.0));
        let (title, epic) = match area {
            Some(a) => (a.1.to_string(), a.2.to_string()),
            None => {
                let line = text.lines().nth(1).unwrap_or("").trim_end_matches('.');
                (line.chars().take(80).collect(), "General".to_string())
            }
        };
        match stories.iter_mut().find(|s| s.0 == title) {
            Some(s) => s.2.push(id),
            None => stories.push((title, epic, vec![id])),
        }
    }
    let out: Vec<_> = stories
        .iter()
        .map(|(t, e, r)| json!({"title": t, "requirements": r, "epic": e}))
        .collect();
    json!({ "stories": out }).to_string()
}

/// Demo stories written from their requirements.
fn demo_write(user: &str) -> String {
    let re = Regex::new(r"(?m)^- (\S+): (.*)$").unwrap();
    let mut out = vec![];
    for (name, text) in entries_of(user) {
        let title = text.lines().next().unwrap_or("");
        let title = title.split_once(": ").map_or(title, |t| t.1);
        let mut criteria = vec![];
        for r in re.captures_iter(&text) {
            let what = r[2].trim().trim_end_matches('.').to_lowercase();
            criteria.push(json!({"text": format!("Given a customer in the shop, when the situation of {} occurs, then {what}", &r[1]), "requirements": [&r[1]]}));
            if what.contains("expire") || what.contains("over 500") || what.contains("locked") {
                criteria.push(json!({"text": format!("Given the limit in {}, when it is not reached yet, then nothing changes for the customer", &r[1]), "requirements": [&r[1]]}));
            }
        }
        out.push(json!({
            "story": name, "summary": title,
            "user_story": format!("As a customer, I want to {}, so that I can shop without help.", title.to_lowercase()),
            "description": "Written from the requirements of the specification.",
            "acceptance_criteria": criteria,
            "open_questions": ["Which message does the customer see when it fails?"],
        }));
    }
    json!({ "stories": out }).to_string()
}

/// Demo tests: one or two for each criterion asked about.
fn demo_design(user: &str) -> String {
    let re = Regex::new(r"(?m)^(\d+)\. (.*)$").unwrap();
    let mut out = vec![];
    for (name, text) in entries_of(user) {
        let title = text.lines().next().unwrap_or("");
        let title = title.split_once(": ").map_or(title, |t| t.1);
        let only = text.split_once("Write only tests for criteria ");
        let only: Option<Vec<&str>> =
            only.map(|o| o.1.trim_end().trim_end_matches('.').split(", ").collect());
        let mut tests = vec![];
        for c in re.captures_iter(&text) {
            let (n, what) = (&c[1], c[2].trim());
            if only.as_ref().is_some_and(|o| !o.contains(&n)) {
                continue;
            }
            let then = what.rsplit_once("then ").map_or(what, |t| t.1);
            let limit = what.contains("limit") || what.contains("expire") || what.contains("500");
            tests.push(json!({
                "title": format!("{title}: criterion {n} holds"), "criteria": [n],
                "technique": if limit { "boundary value analysis" } else { "use case" },
                "type": if limit { "edge" } else { "functional" },
                "priority": if n == "1" { "High" } else { "Medium" },
                "preconditions": "A registered customer with an active account",
                "steps": [
                    {"action": "Sign in as the customer", "data": "anna@example.com", "expected": "The start page shows the customer's name"},
                    {"action": format!("Do what the story describes: {}", title.to_lowercase()), "data": "", "expected": then},
                ],
                "smoke": n == "1",
            }));
            if n == "1" {
                tests.push(json!({
                    "title": format!("{title}: refused without signing in"), "criteria": [n],
                    "technique": "equivalence partitioning", "type": "negative", "priority": "Medium",
                    "preconditions": "Nobody is signed in",
                    "steps": [{"action": format!("Try to do this without signing in: {}", title.to_lowercase()), "data": "", "expected": "The shop asks to sign in and nothing changes"}],
                    "smoke": false,
                }));
            }
        }
        out.push(json!({"story": name, "tests": tests}));
    }
    json!({ "stories": out }).to_string()
}

/// Demo change of several tests: a new name of a control in the tests that use it.
fn demo_edit_many(user: &str) -> String {
    let after = |mark: &str| user.split_once(mark).map_or("", |t| t.1);
    let said = after("THE USER'S MESSAGE\n").trim();
    let tests = after("THE TESTS AS THEY ARE NOW\n");
    let tests = tests.split("\n\nTHE USER'S MESSAGE").next().unwrap_or("");
    let (mut changed, mut checked) = (vec![], vec![]);
    let words = said.to_lowercase();
    for line in tests.lines() {
        let Ok(d) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let low = d["steps"].to_string().to_lowercase();
        let concerns = !words.contains("called") || low.contains("log") || low.contains("regist");
        if !concerns || low == "[]" {
            checked.push(json!({"test": d["test"], "change": ""}));
            continue;
        }
        checked.push(json!({"test": d["test"], "change": said}));
        let one = format!("THE TEST AS IT IS NOW\n{line}\n\nTHE USER'S MESSAGE\n{said}\n");
        let mut new: serde_json::Value = serde_json::from_str(&demo_edit(&one)).unwrap_or_default();
        new["note"] = json!("");
        changed.push(new);
    }
    let first = changed
        .iter()
        .find_map(|c| c["remember"].as_array().cloned());
    json!({"tests": changed, "checked": checked, "remember": first.unwrap_or_default()}).to_string()
}

/// Demo change of a test in Jira: a new name of a control, a check from the story, or what the
/// feedback on a draft does.
fn demo_edit(user: &str) -> String {
    let after = |mark: &str| user.split_once(mark).map_or("", |t| t.1);
    let now = after("THE TEST AS IT IS NOW\n").lines().next();
    let said = after("THE USER'S MESSAGE\n").trim();
    let mut d: serde_json::Value = serde_json::from_str(now.unwrap_or("{}")).unwrap_or_default();
    let low = said.to_lowercase();
    let step = |a: &str, e: &str| json!({"action": a, "data": "", "expected": e});
    let title = d["title"].as_str().unwrap_or_default().to_string();
    let mut remember = vec![];
    let empty = d["steps"].as_array().is_none_or(Vec::is_empty);
    let reply = if empty {
        d["steps"] = json!([
            step("Open the page the test is about", "The page is shown"),
            step(
                &format!("Do what the title says: {title}"),
                "It works as the story describes"
            ),
        ]);
        "I wrote 2 steps from the title and the story. Which page does the test start on?"
    } else if low.contains("called") {
        let fact = said
            .split(". ")
            .next()
            .unwrap_or(said)
            .trim_end_matches('.');
        let n = d["steps"].as_array().map_or(1, Vec::len) - 1;
        let action = d["steps"][n]["action"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let name = fact.rsplit("called ").next().unwrap_or("");
        if !action.contains(name) {
            d["steps"][n]["action"] = json!(format!("{action} and click \"{name}\""));
        }
        remember.push(json!({"kind": "application", "text": format!("{fact}.")}));
        "I used the new name in the last step."
    } else if low.contains("story") || low.contains("hikâye") || low.contains("check") {
        let new = step("Reload the page", "The result is still there");
        if let Some(l) = d["steps"].as_array_mut() {
            l.push(new);
        }
        "The story also asks that the result stays after reloading: I added that check."
    } else {
        let user = user
            .replace("THE TEST AS IT IS NOW\n", "THE DRAFT AS IT IS NOW\n")
            .replace("THE USER'S MESSAGE\n", "THE REVIEWER'S MESSAGE\n");
        return demo_feedback(&user);
    };
    d["reply"] = json!(reply);
    d["cleared"] = json!([]);
    d["remember"] = json!(remember);
    d.to_string()
}

/// Demo answer to feedback on a draft: more or fewer steps, test data, and where something is.
fn demo_feedback(user: &str) -> String {
    let after = |mark: &str| user.split_once(mark).map_or("", |t| t.1);
    let draft = after("THE DRAFT AS IT IS NOW\n").lines().next();
    let mut d: serde_json::Value = serde_json::from_str(draft.unwrap_or("{}")).unwrap_or_default();
    let said = after("THE REVIEWER'S MESSAGE\n");
    let said = said.split("\n\n").next().unwrap_or("").trim();
    let low = said.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    let mut remember = vec![];
    let list = ["steps", "acceptance_criteria"]
        .into_iter()
        .find(|l| d[*l].is_array())
        .unwrap_or("steps");
    let what = if list == "steps" { "step" } else { "criterion" };
    let entry = |text: &str, then: &str| match list {
        "steps" if d["title"].is_string() => {
            json!({"action": text, "data": "", "expected": then})
        }
        "steps" => json!(text),
        _ => {
            json!({"text": format!("Given the page is open, when the user does this: {}, then {then}", text.to_lowercase()), "evidence": []})
        }
    };
    let more = entry(
        "Reload the page and look at the same place again",
        "the result is still there after reloading",
    );
    let place = has(&[
        "button",
        " is in ",
        " is on ",
        " is at ",
        "toolbar",
        "menu",
        "düğme",
        "araç çubuğu",
    ]);
    let n = d[list].as_array().map_or(0, Vec::len);
    let reply = if said.ends_with('?') {
        "It follows the acceptance criteria of the story; the priority comes from the story's own priority.".to_string()
    } else if has(&[
        "too many",
        "fewer",
        "less",
        "shorter",
        "çok fazla",
        "kısalt",
    ]) {
        let steps = d[list].as_array_mut().filter(|s| s.len() > 1);
        match steps {
            Some(s) => {
                s.remove(0);
                format!("I took out the first {what}: the others need it only as a precondition.")
            }
            None => format!("There is only one {what} left, so I changed nothing."),
        }
    } else if has(&["more", "add a step", "add another", "daha fazla"]) {
        d[list].as_array_mut().unwrap_or(&mut vec![]).push(more);
        format!(
            "I added {what} {}: the result must survive a reload.",
            n + 1
        )
    } else if has(&["data", "test veri"]) && d["steps"][0]["data"].is_string() {
        d["steps"][0]["data"] = json!("anna@example.com");
        "I added the test data to step 1.".to_string()
    } else if place {
        let fact = said.trim_end_matches('.');
        if let Some(a) = d["steps"][0]["action"].as_str() {
            d["steps"][0]["action"] = json!(format!("{a} ({fact})"));
        }
        remember.push(json!({"kind": "application", "text": format!("{fact}.")}));
        "I corrected step 1 with the place you named.".to_string()
    } else if has(&["always", "never", "every test"]) {
        remember.push(json!({"kind": "test_rules", "text": said}));
        d["preconditions"] = json!("A clean browser profile");
        "I set the precondition, and it can hold for all tests.".to_string()
    } else {
        "Please say which part of the draft you mean; I changed nothing.".to_string()
    };
    d["reply"] = json!(reply);
    d["cleared"] = json!([]);
    d["remember"] = json!(remember);
    d.to_string()
}

/// Demo end-to-end tests: through the first stories, and through the last ones.
fn demo_journeys(user: &str) -> String {
    let all: Vec<(String, String)> = entries_of(user)
        .into_iter()
        .map(|(n, t)| {
            let title = t.lines().next().unwrap_or("");
            (n, title.split_once(": ").map_or(title, |t| t.1).to_string())
        })
        .collect();
    let step = |s: &(String, String)| json!({"action": format!("As the same customer: {}", s.1.to_lowercase()), "data": "", "expected": "It works, and the data of the step before is still right"});
    let journey = |title: &str, goal: &str, priority: &str, part: &[(String, String)]| {
        json!({
            "title": title, "goal": goal, "priority": priority,
            "stories": part.iter().map(|s| s.0.clone()).collect::<Vec<_>>(),
            "preconditions": "A new customer and a product in stock",
            "steps": part.iter().map(step).collect::<Vec<_>>(),
        })
    };
    let mut out = vec![];
    if all.len() >= 2 {
        out.push(journey(
            "A customer buys a product from sign-in to confirmation",
            "Get a product delivered",
            "Highest",
            &all[..all.len().min(5)],
        ));
    }
    if all.len() >= 4 {
        out.push(journey(
            "A customer recovers the account and finishes the order",
            "Finish an order after losing the password",
            "High",
            &all[all.len() - 3..],
        ));
    }
    json!({ "journeys": out }).to_string()
}

/// Demo checklist: the account stories say nothing about lock-out on every channel or about logging.
fn demo_categories(user: &str) -> String {
    let mut gaps = vec![];
    for block in user.split("=== COMPONENT ").skip(1) {
        let comp = block.lines().next().unwrap_or("").trim();
        if comp != "Accounts" {
            continue;
        }
        let ev: Vec<&str> = ["SHOP-9", "SHOP-11"]
            .into_iter()
            .filter(|k| block.contains(&format!("- {k} ")))
            .collect();
        gaps.push(json!({"component": comp, "category": "security",
            "title": "Lock-out on every login channel",
            "behaviour": "Failed login attempts are counted on the web, in the mobile app and after a password reset.",
            "evidence": ev, "why": "Two NCRs show the lock-out was bypassed; the login story names only the web."}));
        gaps.push(json!({"component": comp, "category": "audit and logging",
            "title": "Audit trail of profile changes",
            "behaviour": "Changes to a customer's profile are recorded with who made them and when.",
            "evidence": [], "why": "No story says what is recorded when personal data changes."}));
    }
    json!({ "gaps": gaps }).to_string()
}

/// Demo questions after an analysis: what the shop stories leave open. Questions already
/// answered are left out by the app.
fn demo_questions(user: &str) -> String {
    let has = |k: &str| user.contains(&format!("=== {k} "));
    let mut q = vec![];
    if has("SHOP-2") {
        q.push(json!({"question": "Does the lock-out after 5 failed logins also apply to the mobile app and right after a password reset?",
            "why": "SHOP-2 names only the web login, but NCRs SHOP-9 and SHOP-11 show the lock-out was bypassed on those channels.",
            "stories": ["SHOP-2"], "options": ["Yes, on every channel", "Only on the web", "Web and mobile, not after a reset"],
            "kind": "conflict", "importance": "high"}));
    }
    if has("SHOP-4") {
        q.push(json!({"question": "Can a discount code be combined with sale prices or with another code, and is there a minimum order value?",
            "why": "SHOP-4 says how a valid code is applied but sets no limits, so the boundary tests are guesses.",
            "stories": ["SHOP-4"], "options": ["One code per order, not on sale items", "One code per order, sale items too", "Codes can be combined"],
            "kind": "limit", "importance": "medium"}));
    }
    if has("SHOP-3") {
        q.push(json!({"question": "Can guests check out without an account?",
            "why": "The cart and checkout stories do not say whether the shopper has to be logged in.",
            "stories": [], "options": ["Yes", "No, an account is required"],
            "kind": "role", "importance": "low"}));
    }
    json!({ "questions": q }).to_string()
}

/// Demo lessons: one rule for the reason given most often (seen at least twice).
/// A readiness check from the story in the prompt (see `sprints::check_readiness`).
fn demo_readiness(user: &str) -> String {
    let ac = user
        .split("Acceptance criteria:\n")
        .nth(1)
        .unwrap_or("")
        .split("\nEpic:")
        .next()
        .unwrap_or("")
        .trim();
    let low = user.to_lowercase();
    let mut problems = vec![];
    if ac.is_empty() || ac == "(none)" {
        problems.push(
            json!({"kind": "missing_criteria", "text": "The story has no acceptance criteria.",
            "question": "What must be true for this story to be accepted?"}),
        );
    }
    if low.contains("discount") && !low.contains("expired") {
        problems.push(json!({"kind": "missing_error", "text": "It does not say what happens with an expired or unknown discount code.",
            "question": "What should the shopper see when the code is expired or unknown?"}));
    }
    if low.contains("cart") && !ac.chars().any(|c| c.is_ascii_digit()) {
        problems.push(json!({"kind": "missing_limit", "text": "No limit is given for the quantity in the cart.",
            "question": "What is the highest quantity of one product in the cart?"}));
    }
    if low.contains("search") {
        problems.push(json!({"kind": "vague", "text": "\"Search products by name\" does not say if partial names or other letter cases match.",
            "question": "Should \"shoe\" find \"Shoes\" and \"snowshoe\"?"}));
    }
    let verdict = if problems.iter().any(|p| p["kind"] == "missing_criteria") {
        "not_ready"
    } else if problems.is_empty() {
        "ready"
    } else {
        "needs_work"
    };
    json!({
        "verdict": verdict,
        "summary": match verdict {
            "ready" => "Tests can be written from this story.",
            "not_ready" => "Tests cannot be written until the acceptance criteria exist.",
            _ => "Tests can start, but some questions should be answered first.",
        },
        "problems": problems,
    })
    .to_string()
}

/// A bug report from the facts in the prompt (see `bugs::draft_bug`).
/// A first automated test drafted from the manual steps, in the framework asked for.
fn demo_script(user: &str) -> String {
    let fw = user
        .lines()
        .find_map(|l| l.strip_prefix("Framework: "))
        .unwrap_or("Playwright (TypeScript)");
    let (key, title) = user
        .lines()
        .find_map(|l| l.strip_prefix("TEST "))
        .and_then(|l| l.split_once(": "))
        .unwrap_or(("TEST-1", "Test"));
    let steps = crate::hygiene::demo_steps(user);
    let q = |s: &str| s.replace('\'', "\\'").replace('"', "'");
    let mut body = String::new();
    let (code, ext) = if fw.starts_with("Playwright") {
        for (n, st) in steps.iter().enumerate() {
            body.push_str(&format!("  // Step {}: {}\n", n + 1, st.action));
            body.push_str("  // TODO: the action, e.g. await page.getByRole('button', { name: '…' }).click();\n");
            if !st.expected.is_empty() {
                body.push_str(&format!(
                    "  await expect(page.getByText('{}')).toBeVisible(); // TODO: check the selector\n",
                    q(&st.expected)
                ));
            }
            body.push('\n');
        }
        (
            format!(
                "import {{ test, expect }} from '@playwright/test';\n\n// {key}\ntest('{}', async ({{ page }}) => {{\n  await page.goto(process.env.BASE_URL ?? '/');\n\n{}}});\n",
                q(title),
                body
            ),
            "spec.ts",
        )
    } else if fw.starts_with("Cypress") {
        for (n, st) in steps.iter().enumerate() {
            body.push_str(&format!("    // Step {}: {}\n", n + 1, st.action));
            if !st.expected.is_empty() {
                body.push_str(&format!(
                    "    cy.contains('{}').should('be.visible'); // TODO: check the selector\n",
                    q(&st.expected)
                ));
            }
        }
        (
            format!(
                "// {key}\ndescribe('{}', () => {{\n  it('{}', () => {{\n    cy.visit(Cypress.env('BASE_URL') || '/');\n{}  }});\n}});\n",
                q(title), q(title), body
            ),
            "cy.js",
        )
    } else if fw.starts_with("pytest") {
        for (n, st) in steps.iter().enumerate() {
            body.push_str(&format!("    # Step {}: {}\n", n + 1, st.action));
            if !st.expected.is_empty() {
                body.push_str(&format!(
                    "    expect(page.get_by_text(\"{}\")).to_be_visible()  # TODO: check the selector\n",
                    st.expected.replace('"', "'")
                ));
            }
        }
        let name: String = title
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        (
            format!(
                "import os\n\nfrom playwright.sync_api import Page, expect\n\n\n# {key}\ndef test_{}(page: Page):\n    page.goto(os.environ.get(\"BASE_URL\", \"/\"))\n{}",
                name.split('_').filter(|w| !w.is_empty()).collect::<Vec<_>>().join("_"),
                body
            ),
            "py",
        )
    } else if fw.starts_with("Selenium") {
        for (n, st) in steps.iter().enumerate() {
            body.push_str(&format!("        // Step {}: {}\n", n + 1, st.action));
            if !st.expected.is_empty() {
                body.push_str(&format!(
                    "        assertTrue(driver.getPageSource().contains(\"{}\")); // TODO: check\n",
                    st.expected.replace('"', "'")
                ));
            }
        }
        let class: String = title
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
            .collect();
        let class = if class.is_empty() {
            "Manual".to_string()
        } else {
            class
        };
        let method = {
            let mut c = class.chars();
            c.next()
                .map(|f| f.to_lowercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        };
        (
            format!(
                "import static org.junit.jupiter.api.Assertions.assertTrue;\n\nimport org.junit.jupiter.api.*;\nimport org.openqa.selenium.WebDriver;\nimport org.openqa.selenium.chrome.ChromeDriver;\n\n// {key}\nclass {class}Test {{\n    WebDriver driver;\n\n    @BeforeEach\n    void open() {{\n        driver = new ChromeDriver();\n        driver.get(System.getenv(\"BASE_URL\"));\n    }}\n\n    @Test\n    void {}() {{\n{body}    }}\n\n    @AfterEach\n    void close() {{\n        driver.quit();\n    }}\n}}\n",
                method
            ),
            "java",
        )
    } else {
        for (n, st) in steps.iter().enumerate() {
            body.push_str(&format!("    # Step {}: {}\n", n + 1, st.action));
            if !st.expected.is_empty() {
                body.push_str(&format!(
                    "    Page Should Contain    {}    # TODO: check\n",
                    st.expected
                ));
            }
        }
        (
            format!(
                "*** Settings ***\nLibrary    SeleniumLibrary\n\n*** Test Cases ***\n{title}\n    [Documentation]    {key}\n    Open Browser    %{{BASE_URL}}    chrome\n{body}    [Teardown]    Close Browser\n"
            ),
            "robot",
        )
    };
    json!({
        "code": code,
        "file_name": format!("{}.{ext}", key.to_lowercase().replace('-', "_")),
        "notes": [
            "Selectors marked TODO are guesses: replace them with the app's real ones.",
            "Set BASE_URL to the test environment before running.",
        ],
    })
    .to_string()
}

fn demo_bug(user: &str) -> String {
    let line = |p: &str| {
        user.lines()
            .find_map(|l| l.strip_prefix(p))
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let list = |p: &str| -> Vec<String> {
        let l = line(p);
        if l == "(none)" {
            vec![]
        } else {
            l.split(", ")
                .map(String::from)
                .filter(|x| !x.is_empty())
                .collect()
        }
    };
    let what = line("WHAT HAPPENED:");
    let test_line = user.lines().find(|l| l.starts_with("TEST ")).unwrap_or("");
    let test_summary = test_line.split_once(": ").map_or("", |(_, s)| s);
    let step_re =
        Regex::new(r"^(\d+)\. (.*?)(?: \(data: (.*?)\))? => expected: (.*?)(  <- FAILED HERE)?$")
            .unwrap();
    let mut steps: Vec<String> = vec![];
    let (mut expected, mut failed) = (String::new(), String::new());
    for l in user.lines() {
        if let Some(c) = step_re.captures(l) {
            let data = c
                .get(3)
                .map_or(String::new(), |d| format!(" ({})", d.as_str()));
            steps.push(format!("{}{data}", &c[2]));
            expected = c[4].to_string();
            if c.get(5).is_some() {
                failed = c[2].to_string();
                break;
            }
        }
    }
    if steps.is_empty() {
        steps.push(format!("Follow the test \"{test_summary}\""));
    }
    let low = format!("{what} {test_summary}").to_lowercase();
    let sev = list("SEVERITIES (most severe first):");
    let pri = list("PRIORITIES:");
    let at = |v: &[String], n: usize| {
        v.get(n.min(v.len().saturating_sub(1)))
            .cloned()
            .unwrap_or_default()
    };
    let (rank, why) = if [
        "crash",
        "lost",
        "security",
        "password",
        "cannot log",
        "logged in",
        "session",
    ]
    .iter()
    .any(|w| low.contains(w))
    {
        (0, "The main flow is blocked or security is at risk.")
    } else if ["total", "price", "tax", "discount", "payment", "charge"]
        .iter()
        .any(|w| low.contains(w))
    {
        (1, "Customers would pay a wrong amount.")
    } else {
        (2, "The feature misbehaves but a workaround exists.")
    };
    let mut summary = what.trim_end_matches('.').to_string();
    if let Some(f) = summary.get(..1) {
        summary = f.to_uppercase() + &summary[1..];
    }
    if !failed.is_empty() {
        summary = format!("{summary} after \"{}\"", failed.trim_end_matches('.'));
    }
    let comps: Vec<String> = list("COMPONENTS:")
        .into_iter()
        .filter(|c| low.contains(&c.to_lowercase()))
        .collect();
    json!({
        "summary": summary.chars().take(120).collect::<String>(),
        "steps": steps,
        "expected": if expected.is_empty() { format!("The test \"{test_summary}\" passes.") } else { expected },
        "actual": what,
        "environment": line("ENVIRONMENT:"),
        "severity": at(&sev, rank),
        "priority": at(&pri, rank + 1),
        "components": comps,
        "reason": why,
    })
    .to_string()
}

fn demo_lessons(user: &str) -> String {
    let rows: Vec<&str> = user
        .split("REJECTED TEST CASES")
        .nth(1)
        .unwrap_or("")
        .lines()
        .filter(|l| l.starts_with("- ["))
        .collect();
    let rules = [
        ("too small", "Do not suggest a separate test for a message text, label or single field check; check it as a step of the functional test."),
        ("out of scope", "Do not suggest tests for what the team does not test; see Out of scope."),
        ("misunderstands", "Take expected results only from the story and its acceptance criteria; do not invent behaviour."),
        ("cannot be tested", "Only suggest tests a tester can run through the user interface or the API, with an observable result."),
    ];
    let mut lessons = vec![];
    for (reason, rule) in rules {
        let hits: Vec<String> = rows
            .iter()
            .filter(|l| l.contains(reason))
            .filter_map(|l| l.split("] ").nth(1)?.split(" | ").next().map(String::from))
            .collect();
        if hits.len() >= 2 && !user.contains(rule) {
            lessons.push(json!({"rule": rule,
                "why": format!("{} rejected tests were {reason}.", hits.len()),
                "examples": hits.into_iter().take(3).collect::<Vec<_>>()}));
        }
    }
    let corrected = user
        .split("CORRECTED TEST CASES")
        .nth(1)
        .map_or(0, |c| c.matches("\n  team: ").count());
    let rule = "Write one action per step, with an expected result a tester can check.";
    if corrected >= 2 && !user.contains(rule) {
        lessons.push(json!({"rule": rule,
            "why": format!("The team rewrote the steps of {corrected} drafts this way."), "examples": []}));
    }
    json!({ "lessons": lessons }).to_string()
}

/// The steps of a test after a change of its story: what the story says now is checked last.
fn demo_update(user: &str) -> String {
    let field = |l: &str, name: &str| l.trim().split_once(name).map(|(_, v)| v.trim().to_string());
    let steps = user.split("\nSTEPS\n").nth(1).unwrap_or_default();
    let mut out: Vec<serde_json::Value> = vec![];
    for l in steps.lines() {
        if let Some(a) = field(l, ". action:") {
            out.push(json!({"action": a, "data": "", "expected": ""}));
        } else if let (Some(s), Some(d)) = (out.last_mut(), l.trim().strip_prefix("data:")) {
            s["data"] = json!(d.trim());
        } else if let (Some(s), Some(e)) = (out.last_mut(), l.trim().strip_prefix("expected:")) {
            s["expected"] = json!(e.trim());
        }
    }
    let added = user.split("\nAdded:\n").nth(1).unwrap_or_default();
    let added = added.lines().next().unwrap_or_default();
    let new = added.trim().trim_start_matches("- ").to_string();
    let needed = !new.is_empty() && !added.starts_with("TEST ");
    if needed {
        out.push(json!({"action": format!("Check: {new}"), "data": "", "expected": new}));
    }
    let reason = match needed {
        true => "A step was added for what the story now asks for.",
        false => "The test still fits the story.",
    };
    json!({"needed": needed, "reason": reason, "steps": out}).to_string()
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
        if system.starts_with(REVIEW_SYSTEM) {
            return Ok(demo_review(user));
        }
        if system.starts_with(crate::test_update::UPDATE_SYSTEM) {
            return Ok(demo_update(user));
        }
        if system.starts_with(VERIFY_SYSTEM) {
            return Ok(demo_verify(user));
        }
        if system.starts_with(GROUP_SYSTEM) {
            return Ok(demo_group(user));
        }
        if system.starts_with(NAME_SYSTEM) {
            return Ok(demo_name_gaps(user));
        }
        if system.starts_with(EPIC_SYSTEM) {
            return Ok(demo_epic_gaps(user));
        }
        if system.starts_with(STORY_SYSTEM) {
            return Ok(demo_story(user));
        }
        if system.starts_with(crate::specs::SPEC_SYSTEM) {
            return Ok(demo_spec(user));
        }
        if system.starts_with(crate::portfolio::judge::NEED_SYSTEM)
            || system.starts_with(crate::portfolio::judge::DOUBT_SYSTEM)
        {
            return Ok(crate::demo_products::fit(user));
        }
        if system.starts_with(crate::portfolio::glance::GLANCE_SYSTEM) {
            return Ok(crate::demo_products::glance(user));
        }
        if system.starts_with(crate::portfolio::joint::JOINT_SYSTEM) {
            return Ok(crate::demo_products::joint(user));
        }
        if system.starts_with(crate::portfolio::delta_tests::DELTA_TESTS_SYSTEM) {
            return Ok(crate::demo_products::delta_tests(user));
        }
        if system.starts_with(crate::portfolio::requests::CLASH_SYSTEM) {
            return Ok(crate::demo_products::clashes(user));
        }
        if system.starts_with(crate::portfolio::groups::GROUPS_SYSTEM) {
            return Ok(crate::demo_products::groups(user));
        }
        if system.starts_with(crate::portfolio::groups::PLACE_SYSTEM) {
            return Ok(crate::demo_products::place(user));
        }
        if system.starts_with(crate::feedback::FEEDBACK_SYSTEM) {
            return Ok(demo_feedback(user));
        }
        if system.starts_with(crate::ai_edit::EDIT_MANY_SYSTEM) {
            return Ok(demo_edit_many(user));
        }
        if system.starts_with(crate::ai_edit::EDIT_SYSTEM) {
            return Ok(demo_edit(user));
        }
        if system.starts_with(crate::specplan::PLAN_SYSTEM) {
            return Ok(demo_plan(user));
        }
        if system.starts_with(crate::specplan::WRITE_SYSTEM) {
            return Ok(demo_write(user));
        }
        if system.starts_with(crate::standards::work::RULES_SYSTEM) {
            return Ok(demo_rules(user));
        }
        if system.starts_with(crate::standards::whole::OVERVIEW_SYSTEM) {
            return Ok(demo_overview(user));
        }
        if system.starts_with(crate::standards::whole::ASPECTS_SYSTEM) {
            return Ok(demo_aspects(user));
        }
        if system.starts_with(crate::specplan::TESTS_SYSTEM) {
            return Ok(demo_design(user));
        }
        if system.starts_with(crate::specplan::JOURNEY_SYSTEM) {
            return Ok(demo_journeys(user));
        }
        if system.starts_with(crate::stories::CATEGORY_SYSTEM) {
            return Ok(demo_categories(user));
        }
        if system.starts_with(crate::stories::SPLIT_SYSTEM) {
            return Ok(demo_split(user));
        }
        if system.starts_with(crate::epics::EPIC_GROUP_SYSTEM) {
            return Ok(demo_epic_groups(user));
        }
        if system.starts_with(crate::sprints::READINESS_SYSTEM) {
            return Ok(demo_readiness(user));
        }
        if system.starts_with(crate::bugs::BUG_SYSTEM) {
            return Ok(demo_bug(user));
        }
        if system.starts_with(crate::hygiene::AUTOMATION_SYSTEM) {
            return Ok(demo_script(user));
        }
        if system.starts_with(crate::knowledge::LESSON_SYSTEM) {
            return Ok(demo_lessons(user));
        }
        if system.starts_with(crate::knowledge::QUESTION_SYSTEM) {
            return Ok(demo_questions(user));
        }
        if system.starts_with(BRIEF_SYSTEM) {
            let known: Vec<&str> = if user.contains("Non-conformance reports") {
                vec![
                    "Checkout: tax and totals wrong after discounts",
                    "Accounts: login protection bypassed from the mobile app",
                    "Cart: totals out of step after quick quantity changes",
                ]
            } else {
                vec![]
            };
            return Ok(json!({
                "known_problems": known,
                "summary": "Demo Web Shop: an e-commerce site where visitors register, log in, add products to a cart and check out with optional discount codes.",
                "modules": ["Accounts", "Cart", "Checkout"],
                "user_roles": ["Visitor", "Registered shopper"],
                "key_risks": ["Checkout totals and discounts", "Account security (lockout, passwords)", "Cart state consistency"]
            }).to_string());
        }
        let n_re = Regex::new(r"Existing tests \((\d+)\)").unwrap();
        let ac_re = Regex::new(r"(?s)Acceptance criteria:\n(.*?)\nExisting tests").unwrap();
        let ncr_re = Regex::new(r"\n  - (\S+) \[[^\]]*\] (.+)").unwrap();
        let test_re = Regex::new(r"\n  - ([A-Z][A-Z0-9]*-\d+): ").unwrap();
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
                        .map(|l| l.split_once(". ").map_or(l, |(_, t)| t).trim().to_string())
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
                    "criteria": criteria.iter().position(|c| c == m).map(|i| vec![format!("C{}", i + 1)]).unwrap_or_default(),
                    "type": ty, "priority": "High", "preconditions": "Test environment with seeded demo data",
                    "steps": [
                        {"action": format!("Set up the preconditions for: {m}"), "expected": "System is ready"},
                        {"action": "Perform the action described by the criterion", "expected": m},
                        {"action": "Check the UI and stored data", "expected": "State is consistent"}
                    ]
                })
            }).collect();
            // a regression test for each related non-conformance report
            let mut tests = tests;
            if let Some((_, ncr_part)) = block.split_once("Related non-conformance reports") {
                for cap in ncr_re.captures_iter(ncr_part) {
                    let (ncr, what) = (&cap[1], cap[2].to_lowercase());
                    tests.push(json!({
                        "title": format!("{key}: regression for {ncr} – {what}"), "covers": key,
                        "scenario": format!("Regression for {ncr}: {what}"),
                        "type": "regression", "priority": "High", "preconditions": "Test environment with seeded demo data",
                        "steps": [
                            {"action": format!("Recreate the situation reported in {ncr}"), "expected": "Situation reproduced"},
                            {"action": "Complete the flow", "expected": "The problem reported in the NCR does not occur"}
                        ]
                    }));
                }
            }
            let covered = n.min(criteria.len());
            let score = if n == 0 {
                0
            } else if covered == criteria.len() {
                90
            } else {
                100 * covered / criteria.len()
            };
            // the first criteria are checked by one test each
            let keys: Vec<&str> = test_re
                .captures_iter(block)
                .map(|c| c.get(1).unwrap().as_str())
                .collect();
            let checks: Vec<serde_json::Value> = match ac_re.is_match(block) {
                false => vec![],
                true => (0..criteria.len())
                    .map(|i| {
                        let by = keys.get(i).filter(|_| i < n);
                        json!({"id": format!("C{}", i + 1), "text": "", "verdict": if by.is_some() { "covered" } else { "missing" },
                            "tests": by.map(|k| vec![k]).unwrap_or_default()})
                    })
                    .collect(),
            };
            stories.push(json!({
                "key": key, "coverage_score": score, "criteria": checks,
                "missing_scenarios": missing.iter().map(|m| format!("Not tested: {m}")).collect::<Vec<_>>(),
                "suggested_tests": tests
            }));
        }
        Ok(json!({ "stories": stories }).to_string())
    }
}
