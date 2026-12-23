//! The release sign-off report, signing off, its documents and Jira comment, and the burndowns.
use std::sync::Arc;

use serde_json::{json, Value};

use jira_test_assistant::config::Settings;
use jira_test_assistant::server::{router, App};
use jira_test_assistant::signoff::{criteria_in, Counts, Lang};
use jira_test_assistant::store::Store;

async fn serve() -> String {
    serve_with(Settings::demo()).await
}

async fn serve_with(settings: Settings) -> String {
    let app =
        Arc::new(App::new(settings, Arc::new(Store::open(":memory:").unwrap()), None).unwrap());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router(app)).await.unwrap() });
    base
}

fn criterion<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no criterion {id} in {r}"))
}

fn keys<'a>(v: &'a Value, field: &str) -> Vec<&'a str> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x[field].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_release_is_signed_off_from_its_report() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    let url = format!("{base}/api/projects/SHOP/signoff");
    let r: Value = c
        .get(format!("{url}?version=2.4"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["version"], "2.4");
    assert_eq!(r["released"], false);
    // the stories of 2.4: only SHOP-2 has tests; none is done
    assert_eq!(r["stories"]["total"], 3);
    assert_eq!(
        keys(&r["stories"]["without_tests"], "key"),
        ["SHOP-3", "SHOP-4"]
    );
    // the newest result of each test: SHOP-101/102 passed and SHOP-103 failed in SHOP-401,
    // SHOP-104 waits in SHOP-402; SHOP-105 is in the test plan, but in no execution
    assert_eq!(r["tests"]["total"], 5);
    assert_eq!(r["tests"]["passed"], 2);
    assert_eq!(r["tests"]["failed"], 1);
    assert_eq!(r["tests"]["not_run"], 2);
    assert_eq!(r["tests"]["pass_rate"], 66.7);
    assert_eq!(keys(&r["failing"], "test"), ["SHOP-103"]);
    assert_eq!(r["failing"][0]["execution"], "SHOP-401");
    assert_eq!(keys(&r["not_run"], "test"), ["SHOP-104", "SHOP-105"]);
    // SHOP-402 has 2.4 in Affects Version/s only, and is found all the same
    assert_eq!(keys(&r["executions"], "key"), ["SHOP-402", "SHOP-401"]);
    assert_eq!(keys(&r["plans"], "key"), ["SHOP-400"]);
    // the exit criteria and the suggestion: the pass rate is under 80%
    assert_eq!(
        criterion(&r, "coverage")["text"],
        "2 of 3 stories have no tests"
    );
    assert_eq!(
        criterion(&r, "executed")["text"],
        "2 of 5 tests have not run yet"
    );
    assert_eq!(
        criterion(&r, "pass_rate")["text"],
        "Pass rate 67% (goal 95%)"
    );
    // SHOP-9 was found by the release's execution SHOP-402: it has no story and no failed test
    assert_eq!(criterion(&r, "critical_bugs")["ok"], false);
    assert_eq!(keys(&r["bugs"], "key"), ["SHOP-9"]);
    assert_eq!(criterion(&r, "done")["advisory"], true);
    assert_eq!(r["suggested"], "no_go");
    // the documents work the criteria out again in their language, from the report's numbers
    assert_eq!(
        json!(criteria_in(Lang::En, &Counts::of(&r))),
        r["criteria"],
        "the report's numbers give its criteria"
    );
    // the burndown of both executions, from Xray's run dates, to the release date
    let b = &r["burndown"];
    assert_eq!(b["source"], "dates");
    assert_eq!(b["total"], 6);
    let pts = b["points"].as_array().unwrap();
    assert_eq!(pts.last().unwrap()["day"], r["release_date"]);
    assert_eq!(pts.last().unwrap()["ideal"], 0.0);
    let today = jira_test_assistant::dates::today().to_string();
    let now = pts.iter().find(|p| p["day"] == today.as_str()).unwrap();
    assert_eq!(
        now["remaining"], 3,
        "SHOP-103's run is done, SHOP-104 and SHOP-402's two are not"
    );
    assert!(pts
        .iter()
        .filter(|p| p["day"].as_str().unwrap() > today.as_str())
        .all(|p| p["remaining"].is_null()));
    assert_eq!(r["signoffs"], json!([]));

    // an unknown version, and the report as Markdown before anyone signed
    let missing = c.get(format!("{url}?version=9.9")).send().await.unwrap();
    assert_eq!(missing.status(), 404);
    let md = c
        .get(format!("{url}?version=2.4&format=md"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        md.headers()["content-disposition"],
        "attachment; filename=\"test-signoff-SHOP-2.4.md\""
    );
    let md = md.text().await.unwrap();
    assert!(md.starts_with("# Test sign-off: SHOP 2.4"), "{md}");
    assert!(
        md.contains("**Suggested decision: No go** (not signed off yet)"),
        "{md}"
    );

    // what a sign-off needs
    for (body, why) in [
        (
            json!({"version": "2.4", "decision": "maybe", "signed_by": "Ayşe"}),
            "decision",
        ),
        (
            json!({"version": "2.4", "decision": "go", "signed_by": " "}),
            "who",
        ),
        (
            json!({"version": "9.9", "decision": "go", "signed_by": "Ayşe"}),
            "version",
        ),
    ] {
        let res = c.post(&url).json(&body).send().await.unwrap();
        assert!(res.status().is_client_error(), "{why}: {}", res.status());
    }
    // the tester signs off with known risks
    let s: Value = c
        .post(&url)
        .json(
            &json!({"version": "2.4", "decision": "go_with_risks", "signed_by": "Ayşe",
            "notes": "SHOP-103 fails on Safari only: fixed in 2.4.1."}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = s["id"].as_i64().unwrap();
    assert_eq!(s["decision"], "go_with_risks");
    assert_eq!(s["report"]["suggested"], "no_go");
    assert!(s["report"].get("signoffs").is_none());
    // the report lists it, without its copy of the report
    let r: Value = c
        .get(format!("{url}?version=2.4"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["signoffs"][0]["id"], id);
    assert_eq!(r["signoffs"][0]["signed_by"], "Ayşe");
    assert!(r["signoffs"][0].get("report").is_none());

    // the signed document as Markdown and as Jira wiki text
    let md = c
        .get(format!("{url}/{id}?format=md"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        md.contains("**Decision: Go with known risks** — signed off by Ayşe"),
        "{md}"
    );
    assert!(md.contains("SHOP-103 fails on Safari only"), "{md}");
    assert!(md.contains("| ❌ | 2 of 3 stories have no tests |"), "{md}");
    let wiki = c
        .get(format!("{url}/{id}?format=wiki"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(wiki.starts_with("h1. Test sign-off: SHOP 2.4"), "{wiki}");
    assert!(
        wiki.contains("|(x)|2 of 3 stories have no tests|"),
        "{wiki}"
    );
    let missing = c.get(format!("{url}/999")).send().await.unwrap();
    assert_eq!(missing.status(), 404);

    // posted as a comment on the test plan, and logged with the app's Jira changes
    let res = c
        .post(format!("{url}/{id}/comment"))
        .json(&json!({"issue": "PORTAL-1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400, "not an issue of the project");
    let res = c
        .post(format!("{url}/999/comment"))
        .json(&json!({"issue": "SHOP-400"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let res: Value = c
        .post(format!("{url}/{id}/comment"))
        .json(&json!({"issue": "SHOP-400"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res["ok"], true);
    let log: Value = c
        .get(format!("{base}/api/jira-log?project=SHOP"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        log.as_array()
            .unwrap()
            .iter()
            .any(|e| e["issue"] == "SHOP-400" && e["action"] == "commented"),
        "{log}"
    );
}

#[tokio::test]
async fn an_execution_burns_down_to_its_due_date() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let b: Value = c
        .get(format!(
            "{base}/api/projects/SHOP/executions/SHOP-401/burndown"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b["key"], "SHOP-401");
    assert_eq!(b["source"], "dates");
    assert_eq!(b["total"], 4);
    let pts = b["points"].as_array().unwrap();
    // created with four tests to run; three ran on three days; one is left today
    assert_eq!(pts[0]["remaining"], 4);
    assert_eq!(pts[0]["ideal"], 4.0);
    let rem: Vec<i64> = pts.iter().filter_map(|p| p["remaining"].as_i64()).collect();
    assert!(rem.windows(2).all(|w| w[1] <= w[0]), "{rem:?}");
    assert_eq!(*rem.last().unwrap(), 1);
    assert!(b["end"].is_string());
    // an execution of another project, one Jira does not know
    for (exec, status) in [("PORTAL-1", 400), ("SHOP-999", 404)] {
        let res = c
            .get(format!(
                "{base}/api/projects/SHOP/executions/{exec}/burndown"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), status, "{exec}");
    }
}

#[tokio::test]
async fn the_sign_off_document_follows_the_output_language() {
    let mut settings = Settings::demo();
    settings.output_language = "Türkçe".into();
    let base = serve_with(settings).await;
    let c = jira_test_assistant::http::client();
    c.post(format!("{base}/api/projects/SHOP/analyze"))
        .send()
        .await
        .unwrap();
    let url = format!("{base}/api/projects/SHOP/signoff");
    // the report itself stays in English: the app's screens translate it
    let r: Value = c
        .get(format!("{url}?version=2.4"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        criterion(&r, "coverage")["text"],
        "2 of 3 stories have no tests"
    );
    let md = c
        .get(format!("{url}?version=2.4&format=md"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for want in [
        "# Test onayı: SHOP 2.4\n",
        "**Önerilen karar: Yayına çıkamaz** (henüz onaylanmadı)",
        "## Çıkış kriterleri",
        "| ❌ | 3 hikâyeden 2 tanesinin testi yok |",
        "| ❌ | 5 testten 2 tanesi henüz koşulmadı |",
        "| ❌ | Başarı oranı %67 (hedef %95) |",
        "| ❌ | 1 açık kritik hata veya NCR |",
        "| ❌ | 3 hikâye henüz bitmedi (tavsiye niteliğinde) |",
        "- Testler: 5 (2 test koşumu): 2 başarılı, 1 başarısız, 2 koşulmadı (başarı oranı %67)",
        "## Başarısız testler (1)",
        "| Test | Özet | Koşum | Hatalar |",
        "## Testi olmayan hikâyeler (2)",
        "Onaylayan: ____________   Tarih: ____________",
        "_Jira Test Assistant ile hazırlandı._",
    ] {
        assert!(md.contains(want), "{want}\n{md}");
    }
    for english in ["sign-off", "Criterion", "stories", "Summary", "Prepared"] {
        assert!(!md.contains(english), "{english}\n{md}");
    }
    // signed: the document, the Jira wiki text and the comment posted to Jira
    let s: Value = c
        .post(&url)
        .json(
            &json!({"version": "2.4", "decision": "go_with_risks", "signed_by": "Ayşe",
            "notes": "SHOP-103 yalnızca Safari'de kalıyor."}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = s["id"].as_i64().unwrap();
    let wiki = c
        .get(format!("{url}/{id}?format=wiki"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for want in [
        "h1. Test onayı: SHOP 2.4\n",
        "*Karar: Bilinen risklerle yayına çıkabilir* — onaylayan: Ayşe, tarih: ",
        "|| ||Kriter||\n|(x)|3 hikâyeden 2 tanesinin testi yok|",
        "h2. Bilinen sorunlar ve kabul edilen riskler\nSHOP-103 yalnızca Safari'de kalıyor.",
        ", karar: Bilinen risklerle yayına çıkabilir\n",
    ] {
        assert!(wiki.contains(want), "{want}\n{wiki}");
    }
    let res: Value = c
        .post(format!("{url}/{id}/comment"))
        .json(&json!({"issue": "SHOP-400"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res["ok"], true);
    let log: Value = c
        .get(format!("{base}/api/jira-log?project=SHOP"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let comment = log
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "commented")
        .unwrap();
    assert!(
        comment["detail"]
            .as_str()
            .unwrap()
            .starts_with("h1. Test onayı: SHOP 2.4"),
        "{comment}"
    );
}

#[tokio::test]
async fn releases_can_be_compared_in_numbers() {
    let base = serve().await;
    let c = jira_test_assistant::http::client();
    let numbers = async |version: &str| -> (u16, Value) {
        let url = format!("{base}/api/projects/SHOP/signoff?format=numbers&version={version}");
        let r = c.get(url).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    };
    let (code, n) = numbers("2.4").await;
    assert_eq!(code, 200, "{n}");
    assert_eq!(
        (&n["stories"], &n["stories_with_tests"]),
        (&json!(3), &json!(1))
    );
    assert_eq!(n["coverage_pct"], 33.3);
    // no analysis yet: there is no score, which is not a score of 0
    assert_eq!(n["coverage_score"], Value::Null);
    assert_eq!(
        (&n["tests"], &n["tests_run"], &n["failed"]),
        (&json!(5), &json!(3), &json!(1))
    );
    assert_eq!(
        (&n["tests_run_pct"], &n["pass_rate"]),
        (&json!(60.0), &json!(66.7))
    );
    assert_eq!(
        (&n["suggested"], &n["signed"]),
        (&json!("no_go"), &Value::Null)
    );

    // a released one with a bug that is still open, and no test runs: no rate instead of 0%
    let (_, old) = numbers("2.3").await;
    assert_eq!((&old["released"], &old["tests"]), (&json!(true), &json!(0)));
    assert_eq!(
        (&old["pass_rate"], &old["tests_run_pct"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        (&old["found"]["total"], &old["found"]["open"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(numbers("9.9").await.0, 404);
}
