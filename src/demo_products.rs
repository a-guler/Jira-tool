//! Demo data of the portfolio: a product (a payment service), a project (a store kiosk) that
//! builds on it and on the demo shop, a second variant of the kiosk for desktop computers, and
//! the comparisons an AI would make.
use std::collections::HashMap;

use serde_json::{json, Value};

use crate::demo::issue;
use crate::models::{Issue, Link, Project, Version};

pub const PROJECTS: [(&str, &str); 3] = [
    ("PAY", "Demo Payment Service"),
    ("KIOSK", "Demo Store Kiosk"),
    ("KDESK", "Demo Store Kiosk Desktop"),
];

pub fn projects() -> impl Iterator<Item = Project> {
    PROJECTS.into_iter().map(|(key, name)| Project {
        key: key.into(),
        name: name.into(),
    })
}

fn linked(mut i: Issue, links: &[(&str, &str, &str)]) -> Issue {
    for (link_type, key, issue_type) in links {
        i.links.push(Link {
            link_type: link_type.to_string(),
            direction: "outward".into(),
            key: key.to_string(),
            issue_type: issue_type.to_string(),
        });
    }
    i
}

fn done(i: Issue) -> Issue {
    Issue {
        status: "Done".into(),
        done: true,
        ..i
    }
}

pub fn issues() -> Vec<Issue> {
    let story = |key, summary, text, criteria, part, tests: &[&str]| {
        issue(
            key,
            "Story",
            summary,
            text,
            criteria,
            &[part],
            "High",
            tests,
        )
    };
    let test = |key, summary, steps| issue(key, "Test", summary, steps, "", &[], "", &[]);
    let run = |key, summary, tests: &[&str]| {
        let tests: Vec<(&str, &str, &str)> = tests.iter().map(|t| ("Tests", *t, "Test")).collect();
        linked(
            issue(key, "Test Execution", summary, "", "", &[], "High", &[]),
            &tests,
        )
    };
    vec![
        // the product
        done(story("PAY-1", "Take a card payment", "Customers pay with a credit or debit card on the payment page.",
            "- Visa and Mastercard are accepted\n- A declined card shows the reason\n- Payments up to 5000 EUR",
            "Payments", &["PAY-101", "PAY-102"])),
        done(story("PAY-2", "Refund a payment", "A payment is refunded in full or in part to the card it was made with.",
            "- Partial refunds up to the paid amount\n- The customer is told by email", "Refunds", &["PAY-103"])),
        story("PAY-3", "Pay in instalments", "Customers split a payment into 3, 6 or 12 instalments.",
            "- Offered from 100 EUR\n- The plan is shown before the payment", "Payments", &[]),
        done(story("PAY-4", "Confirm a payment with 3-D Secure", "The customer's bank confirms online payments.",
            "- The payment is refused when the bank does not confirm it", "Security", &["PAY-104"])),
        linked(
            Issue {
                status: "In Progress".into(),
                ..issue("PAY-5", "Bug", "Partial refund is rejected for payments older than 90 days",
                    "Refunding a part of an old payment ends with the error 'amount not available'.", "", &["Refunds"], "High", &[])
            },
            &[("Relates", "PAY-2", "Story")],
        ),
        test("PAY-101", "Pay with a valid card", "1. Enter a valid card 2. Pay -> the payment is accepted"),
        test("PAY-102", "Declined card shows the reason", "1. Enter a card without cover 2. Pay -> 'insufficient funds' is shown"),
        test("PAY-103", "Refund a payment in full", "1. Open a payment 2. Refund it -> the amount goes back to the card"),
        test("PAY-104", "Payment refused without 3-D Secure confirmation", "1. Pay 2. Cancel at the bank -> the payment is refused"),
        run("PAY-200", "2.1 release tests", &["PAY-101", "PAY-102", "PAY-103", "PAY-104"]),
        // the project
        linked(story("KIOSK-1", "Shoppers search products on the kiosk", "Shoppers search products by name on the touch screen.",
            "- Matching products are listed\n- No results shows a message", "Sales", &[]), &[("Relates", "SHOP-6", "Story")]),
        linked(done(story("KIOSK-2", "Add a product to the cart by scanning its barcode", "Shoppers scan a product and it is added to the cart.",
            "- An unknown barcode shows an error\n- Quantity can be changed", "Sales", &["KIOSK-101"])), &[("Relates", "SHOP-3", "Story")]),
        story("KIOSK-3", "Apply a discount code at the kiosk checkout", "Shoppers enter a discount code before they pay.",
            "- Expired code shows error\n- One code per order", "Sales", &[]),
        linked(story("KIOSK-4", "Pay by card at the terminal", "Shoppers pay with a card at the terminal of the kiosk, with chip or contactless.",
            "- Contactless up to 50 EUR without a PIN\n- A declined card shows the reason", "Payment", &[]), &[("Relates", "PAY-1", "Story")]),
        story("KIOSK-5", "Refund a purchase at the kiosk", "Staff refund a purchase to the card it was paid with.",
            "- Full and partial refund", "Payment", &[]),
        story("KIOSK-6", "Keep selling without a network connection", "The kiosk stores sales while the network is down and sends them later.",
            "- Up to 4 hours\n- No sale is lost or sent twice", "Operation", &[]),
        done(story("KIOSK-7", "Staff sign in with their badge", "Store staff log in at the kiosk with their badge.",
            "- An unknown badge is refused\n- Staff are logged out after 2 minutes", "Staff", &["KIOSK-102"])),
        story("KIOSK-8", "Kiosks are installed in 12 stores", "The kiosks are delivered, installed and calibrated in 12 stores.",
            "- An acceptance report is signed per store", "Rollout", &[]),
        story("KIOSK-9", "Customers see and print their invoices", "Customers list their earlier invoices at the kiosk and print one.",
            "- Newest first\n- Only their own invoices", "Sales", &[]),
        story("KIOSK-10", "Order from the web shop at the kiosk", "Shoppers collect products of the web shop in a cart and pay with their card on the payment page.",
            "- The cart shows the total\n- A declined card shows the reason", "Sales", &[]),
        test("KIOSK-101", "Scanned product is in the cart", "1. Scan a product -> it is in the cart with quantity 1"),
        test("KIOSK-102", "Unknown badge is refused", "1. Hold an unknown badge to the reader -> 'not recognised' is shown"),
        run("KIOSK-200", "1.0 integration tests", &["KIOSK-101", "SHOP-104", "SHOP-105", "PAY-101"]),
        // its variant for desktop computers
        linked(story("KDESK-1", "Search products", "Users search products by name with the keyboard.",
            "- Matching products are listed\n- No results shows a message", "Sales", &[]), &[("Relates", "SHOP-6", "Story")]),
        story("KDESK-2", "Scan a barcode with a USB scanner", "A product scanned with a USB scanner is added to the cart.",
            "- An unknown barcode shows an error\n- Quantity can be typed", "Sales", &[]),
        story("KDESK-3", "Sign in with user name and password", "Staff sign in with their user name and password.",
            "- Five wrong passwords lock the account\n- Staff are logged out after 15 minutes", "Staff", &["KDESK-101"]),
        story("KDESK-4", "Keep selling without a network connection", "Sales are stored while the network is down and sent later.",
            "- Up to 24 hours\n- No sale is lost or sent twice", "Operation", &["KDESK-102"]),
        story("KDESK-5", "Print a receipt on any printer", "Users print the receipt on a printer of the computer.",
            "- The last printer is remembered", "Sales", &[]),
        story("KDESK-6", "Installer for Windows", "The program is installed and updated with a signed installer.",
            "- Updates keep the settings", "Platform", &[]),
        linked(
            Issue {
                status: "In Progress".into(),
                ..issue("KDESK-7", "Bug", "Sale is sent twice when the network returns during a payment",
                    "A sale stored offline is in the back office twice.", "", &["Operation"], "High", &[])
            },
            &[("Relates", "KDESK-4", "Story")],
        ),
        test("KDESK-101", "Account is locked after five wrong passwords", "1. Enter a wrong password five times -> the account is locked"),
        test("KDESK-102", "Offline sales are sent once", "1. Disconnect the network 2. Sell a product 3. Connect -> the sale is sent once"),
        run("KDESK-200", "1.0 desktop tests", &["KDESK-101", "KDESK-102"]),
    ]
}

pub fn versions(project: &str) -> Option<Vec<Version>> {
    let v = |name: &str, date: &str| Version {
        name: name.into(),
        released: !date.is_empty(),
        release_date: date.into(),
        ..Default::default()
    };
    match project {
        "PAY" => Some(vec![v("2.0", "2026-05-04"), v("2.1", "2026-10-12")]),
        "KIOSK" | "KDESK" => Some(vec![v("1.0", "")]),
        _ => None,
    }
}

/// The version and the date of creation of the demo issues.
pub fn dated(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        "PAY-2" | "PAY-200" => ("2.1", "2026-09-07T09:00:00.000+0000"),
        "PAY-1" | "PAY-4" => ("2.0", "2026-03-02T09:00:00.000+0000"),
        "KIOSK-200" | "KDESK-200" => ("1.0", "2026-12-08T09:00:00.000+0000"),
        k if k.starts_with("KIOSK-") || k.starts_with("KDESK-") => {
            ("", "2026-11-09T09:00:00.000+0000")
        }
        k if k.starts_with("PAY-") => ("", "2026-06-15T09:00:00.000+0000"),
        _ => return None,
    })
}

pub fn runs(execution: &str) -> Option<&'static [&'static str]> {
    match execution {
        "PAY-200" => Some(&["PASS", "PASS", "PASS", "FAIL"]),
        "KIOSK-200" => Some(&["PASS", "PASS", "FAIL", "TODO"]),
        "KDESK-200" => Some(&["PASS", "FAIL"]),
        _ => None,
    }
}

/// The groups of a demo product: the refunds are a part of the payments, and what has no
/// component is told by its words.
const GROUPS: [(&str, &str, &[&str]); 6] = [
    (
        "Payments and refunds",
        "Taking payments, instalments and paying money back.",
        &["[payment", "[refund", "[checkout", "pay", "invoice"],
    ),
    (
        "Security and accounts",
        "Signing in, permissions and the protection of data.",
        &["[security", "[account", "[staff", "log in", "password"],
    ),
    (
        "Catalogue and cart",
        "Finding products and collecting them for an order.",
        &["[catalog", "[cart", "[sales", "search", "cart", "product"],
    ),
    (
        "Orders and delivery",
        "Placing orders and following them.",
        &["[order", "[deliver", "order", "deliver"],
    ),
    (
        "Reports",
        "Figures and lists for the operator.",
        &["[report", "report", "export"],
    ),
    (
        "Operation",
        "Running the system, also without a network.",
        &["[operation", "[platform", "offline", "network"],
    ),
];

fn group_of(line: &str) -> Option<&'static str> {
    let l = line.to_lowercase();
    let fits = |w: &&str| l.contains(*w);
    let of_part = GROUPS
        .iter()
        .find(|m| m.2.iter().filter(|w| w.starts_with('[')).any(&fits));
    let found = of_part.or_else(|| GROUPS.iter().find(|m| m.2.iter().any(&fits)));
    found.map(|m| m.0)
}

pub fn groups(user: &str) -> String {
    let lines = user.lines().filter(|l| l.starts_with("- "));
    let there: Vec<&str> = lines.filter_map(group_of).collect();
    let of = GROUPS.iter().filter(|m| there.contains(&m.0));
    let list: Vec<_> = of.map(|m| json!({"name": m.0, "what": m.1})).collect();
    json!({ "groups": list }).to_string()
}

pub fn place(user: &str) -> String {
    let (head, entries) = user.split_once("CAPABILITIES:").unwrap_or_default();
    let numbered = entries.lines().filter_map(|l| {
        let (n, text) = l.split_once(". ")?;
        Some((n.trim().parse::<u32>().ok()?, text))
    });
    let items: Vec<_> = numbered
        .map(|(n, text)| {
            let of = |m: &str| head.lines().find(|l| l.contains(&format!(". {m}")));
            let number = group_of(text)
                .and_then(of)
                .and_then(|l| l.split('.').next());
            json!({"n": n, "group": number.unwrap_or("G0")})
        })
        .collect();
    json!({ "items": items }).to_string()
}

/// What the delta of a demo requirement is about.
fn kind_of(key: &str) -> &'static str {
    match key {
        "KIOSK-4" | "KDESK-4" => "limit",
        "KIOSK-2" | "KIOSK-7" | "KDESK-2" | "PORTAL-3" => "interface",
        "KIOSK-9" | "PORTAL-1" | "PORTAL-2" => "data",
        "KIOSK-6" => "environment",
        _ => "function",
    }
}

/// The capabilities of the demo are found by their words, so nothing more is likely.
pub fn glance(user: &str) -> String {
    let numbers = user.split("=== Need ").skip(1);
    let numbers = numbers.filter_map(|b| b.split_whitespace().next()?.parse::<u32>().ok());
    let items: Vec<_> = numbers
        .map(|n| json!({"n": n, "act": "what the title says", "by": []}))
        .collect();
    json!({ "items": items }).to_string()
}

/// Demo verdicts on requirements that several products cover in parts.
pub fn joint(user: &str) -> String {
    let items: Vec<_> = user
        .split("=== Need ")
        .skip(1)
        .map(|block| {
            let mut head = block.split_whitespace();
            let n: u32 = head.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let key = head.next().unwrap_or("").trim_matches(['[', ']']);
            let open = block.lines().find_map(|l| l.strip_prefix("Leaves open: "));
            match key {
                "KIOSK-10" => json!({"n": n, "verdict": "covered", "kind": "none"}),
                _ => json!({"n": n, "verdict": "partial", "delta": open, "kind": kind_of(key)}),
            }
        })
        .collect();
    json!({ "items": items }).to_string()
}

/// Demo tests for what the projects add to the products.
pub fn delta_tests(user: &str) -> String {
    let step = |action: &str, data: &str, expected: &str| json!({"action": action, "data": data, "expected": expected});
    let items: Vec<_> = user
        .split("=== Requirement ")
        .skip(1)
        .map(|block| {
            let mut head = block.split_whitespace();
            let n: u32 = head.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let key = head.next().unwrap_or("").trim_matches(['[', ']']);
            let delta = block.lines().find_map(|l| l.strip_prefix("Delta")?.split_once(": "));
            let title = block.lines().nth(1).unwrap_or("").split(" | ").next().unwrap_or("");
            let about = delta.map_or(title, |d| d.1).trim_end_matches('.');
            let tests = match key {
                // the last one is about where the kiosks are installed
                _ if block.contains("tests already:") || key == "KIOSK-8" => json!([]),
                "KIOSK-4" => json!([
                    {"title": "Contactless payment of exactly 50 EUR without a PIN", "type": "edge", "priority": "High",
                     "preconditions": "The cart holds products for 50.00 EUR. The card terminal is connected.",
                     "steps": [step("Select Pay by card", "", "The terminal shows 50.00 EUR and asks for the card"),
                               step("Hold a contactless card to the terminal", "Test card with sufficient funds", "The payment is approved without a PIN, and the receipt is printed")]},
                    {"title": "Contactless payment of more than 50 EUR asks for the PIN", "type": "edge", "priority": "High",
                     "preconditions": "The cart holds products for 50.01 EUR. The card terminal is connected.",
                     "steps": [step("Select Pay by card", "", "The terminal shows 50.01 EUR"),
                               step("Hold a contactless card to the terminal", "Test card with sufficient funds", "The terminal asks for the PIN"),
                               step("Enter the PIN", "Correct PIN of the test card", "The payment is approved, and the receipt is printed")]}
                ]),
                "KIOSK-7" => json!([
                    {"title": "Automatic logout after 2 minutes without use", "type": "edge", "priority": "High",
                     "preconditions": "An employee is signed in with a badge.",
                     "steps": [step("Leave the kiosk unused", "1 min 55 s", "The employee is still signed in"),
                               step("Continue to leave it unused", "until 2 min 5 s", "The kiosk shows the sign-in page")]},
                    {"title": "Sign-in with a blocked badge is refused", "type": "negative", "priority": "High",
                     "preconditions": "A badge is blocked in the user administration.",
                     "steps": [step("Hold the badge to the reader", "Blocked badge", "The kiosk refuses the sign-in and stays on the sign-in page")]}
                ]),
                _ => json!([{"title": format!("Check: {about}"), "type": "functional", "priority": "Medium",
                    "preconditions": "The application is started with its test data.",
                    "steps": [step("Carry out what the requirement describes", "", &format!("{about}."))]}]),
            };
            json!({"requirement": n, "tests": tests})
        })
        .collect();
    json!({ "requirements": items }).to_string()
}

/// Demo verdicts on what several projects ask of a product.
pub fn clashes(user: &str) -> String {
    const KNOWN: [(&str, &str, &str, &str, &[&str]); 2] = [
        ("SHOP-3", "conflict", "interface", "Demo Store Kiosk adds products with its built-in barcode reader, Demo Store Kiosk Desktop with a USB scanner.", &["KIOSK-2", "KDESK-2"]),
        ("SHOP-2", "strictest", "function", "A badge for Demo Store Kiosk and an authenticator app for Demo Customer Portal: a login with a selectable second factor meets both.", &["PORTAL-3"]),
    ];
    let mut items = vec![];
    for block in user.split("=== Group ").skip(1) {
        let n: u32 = block
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let today = block.lines().nth(1).and_then(|l| l.split_once(" today: "));
        let cap = today
            .and_then(|t| t.1.split_whitespace().next())
            .unwrap_or("");
        items.push(match KNOWN.iter().find(|k| k.0 == cap) {
            Some((_, verdict, kind, note, of)) => {
                json!({"n": n, "verdict": verdict, "kind": kind, "note": note, "requirements": of})
            }
            None => json!({"n": n, "verdict": "same", "kind": "none"}),
        });
    }
    json!({ "items": items }).to_string()
}

/// Demo comparison of needs with capabilities, by key.
pub fn fit(user: &str) -> String {
    // the kiosk compared with its desktop variant
    const VARIANT: [(&str, &str, &str, &str); 5] = [
        ("KIOSK-1", "KDESK-1", "covered", ""),
        (
            "KIOSK-2",
            "KDESK-2",
            "partial",
            "Scans with the built-in reader; the quantity is set with buttons.",
        ),
        (
            "KIOSK-6",
            "KDESK-4",
            "partial",
            "Works for up to 4 hours without a network, not 24.",
        ),
        (
            "KIOSK-7",
            "KDESK-3",
            "partial",
            "Sign-in with a badge, and logout after 2 minutes, not 15.",
        ),
        ("KIOSK-8", "", "own", ""),
    ];
    const RULES: [(&str, &str, &str, &str); 16] = [
        ("KDESK-1", "SHOP-6", "covered", ""),
        ("KDESK-2", "SHOP-3", "partial", "Products are added with a USB scanner."),
        ("KIOSK-1", "SHOP-6", "covered", ""),
        ("KIOSK-2", "SHOP-3", "partial", "Products are added by scanning a barcode; the shop adds them only from the product page."),
        ("KIOSK-3", "SHOP-4", "covered", ""),
        ("KIOSK-4", "PAY-1", "partial", "Payment at the card terminal, contactless up to 50 EUR without a PIN."),
        ("KIOSK-5", "PAY-2", "covered", ""),
        ("KIOSK-6", "", "missing", "Sales are stored while the network is down and sent later."),
        ("KIOSK-7", "SHOP-2", "partial", "Sign-in with a badge, and logout after 2 minutes without use."),
        ("KIOSK-8", "", "own", ""),
        ("KIOSK-9", "", "missing", "A list of the customer's earlier invoices."),
        ("KIOSK-10", "SHOP-3", "partial", "The order is paid by card."),
        ("KIOSK-10", "PAY-1", "partial", "Products are collected in a cart."),
        ("PORTAL-1", "", "missing", "Invoices can be listed and downloaded as PDF."),
        ("PORTAL-2", "", "missing", "Customers change their addresses."),
        ("PORTAL-3", "SHOP-2", "partial", "A second factor from an authenticator app at login, with recovery codes."),
    ];
    let rules = match user.contains("Two variants of the same") {
        true => &VARIANT[..],
        false => &RULES[..],
    };
    let mut items = vec![];
    // what several needs have is described at the top
    let top = user.split("=== Need ").next().unwrap_or("");
    let described = |l: &str| {
        let (key, says) = l.split_once(": ")?;
        let above = says.starts_with(crate::portfolio::ask::ABOVE);
        let same = |t: &&str| t.starts_with(&format!("{key}: "));
        above.then(|| top.lines().find(same).map(String::from))?
    };
    for block in user.split("=== Need ").skip(1) {
        let mut head = block.split_whitespace();
        let n: u32 = head.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let key = head.next().unwrap_or("").trim_matches(['[', ']']);
        let (need, caps) = block.split_once("\nCapabilities:").unwrap_or((block, ""));
        let whole = |l: &str| described(l).unwrap_or_else(|| l.to_string());
        let caps = caps.lines().map(whole).collect::<Vec<_>>().join("\n");
        // the capabilities with their titles, as the words that say so
        let shown: HashMap<&str, &str> = caps
            .lines()
            .filter_map(|l| {
                let (key, text) = l.strip_prefix("- ")?.split_once(": ")?;
                let title = text.split(['|', '(', '[']).next().unwrap_or("");
                Some((key, title.trim()))
            })
            .collect();
        let mine = || rules.iter().filter(|r| r.0 == key);
        let hits: Vec<_> = mine().filter(|r| shown.contains_key(r.1)).collect();
        let by: Vec<Value> = (hits.iter())
            .map(|r| json!({"key": r.1, "quote": shown[r.1]}))
            .collect();
        let (verdict, delta) = match (hits.as_slice(), mine().next()) {
            ([one], _) => (one.2, one.3.to_string()),
            // one does what the other one leaves open
            ([_, _, ..], _) => ("covered", String::new()),
            (_, Some(r)) if r.2 == "own" => ("own", String::new()),
            (_, Some(r)) if !r.3.is_empty() => ("missing", r.3.to_string()),
            _ => {
                let title = need.lines().nth(1).unwrap_or("").split(['|', '(']).next();
                let title = title.unwrap_or("").trim();
                let delta = format!("The product does not offer this: {title}");
                ("missing", delta)
            }
        };
        let product = if verdict == "missing" {
            "Demo Web Shop"
        } else {
            ""
        };
        let first = caps.lines().find_map(|l| l.strip_prefix("- "));
        let first = first.and_then(|l| l.split(['|', '(', '[']).next());
        let (alike, alike_is) = match (verdict, first) {
            ("missing", Some(c)) => (format!("{}. This is another function.", c.trim()), "other"),
            ("covered", Some(_)) => (String::new(), "same"),
            ("partial", Some(_)) => (String::new(), "part"),
            _ => (String::new(), "other"),
        };
        let kind = if delta.is_empty() {
            "none"
        } else {
            kind_of(key)
        };
        items.push(
            json!({"n": n, "act": "what the title says", "alike": alike, "alike_is": alike_is, "by": by,
            "delta": delta, "kind": kind, "verdict": verdict, "product": product}),
        );
    }
    json!({ "items": items }).to_string()
}
