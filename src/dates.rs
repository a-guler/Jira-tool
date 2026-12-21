//! Dates and times, in one place: days in the computer's local time (due dates, "today"), and
//! moments in UTC, stored as RFC 3339 text.
use jiff::civil::Date;
use jiff::{SignedDuration, Span, Timestamp, ZonedDateTime};

/// A calendar day; written as YYYY-MM-DD.
pub type Day = Date;

/// Today where this computer is.
pub fn today() -> Day {
    ZonedDateTime::now().date()
}

/// This moment, to the second: "2026-12-21T21:48:46Z".
pub fn stamp() -> String {
    seconds(Timestamp::now())
}

/// A moment, to the second.
pub fn seconds(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// This moment with fractions of a second, where the order of quick changes matters.
pub fn stamp_exact() -> String {
    Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.f+00:00")
        .to_string()
}

/// The day a date or date-time starts with ("2026-12-21", "2026-12-21T10:00:00.000+0300").
pub fn day(s: &str) -> Option<Day> {
    Date::strptime("%Y-%m-%d", s.get(..10)?).ok()
}

/// `d` some days later (earlier when negative).
pub fn plus_days(d: Day, days: i64) -> Day {
    match Span::new().try_days(days) {
        Ok(n) => d.saturating_add(n),
        Err(_) if days < 0 => Day::MIN,
        Err(_) => Day::MAX,
    }
}

/// Days from `a` to `b` (negative when `b` is earlier).
pub fn days_between(a: Day, b: Day) -> i64 {
    a.duration_until(b).as_hours() / 24
}

/// How long `d` is in the past.
pub fn since(t: Timestamp) -> SignedDuration {
    t.duration_until(Timestamp::now())
}

/// A Jira or RFC 3339 time ("2026-12-10T14:00:17.000+0300", "2026-12-10T11:00:17Z").
pub fn time(s: &str) -> Option<Timestamp> {
    s.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_of_jira_and_of_this_app() {
        let z = time("2026-12-10T11:00:17Z").unwrap();
        for same in [
            "2026-12-10T14:00:17.000+0300",
            "2026-12-10T14:00:17+03:00",
            // as written by earlier versions of this app
            "2026-12-10T11:00:17.000000000+00:00",
            " 2026-12-10T11:00:17Z ",
        ] {
            assert_eq!(time(same), Some(z), "{same}");
        }
        assert_eq!(seconds(z), "2026-12-10T11:00:17Z");
        for not in ["", "2026-12-10", "yesterday", "2026-13-10T11:00:17Z"] {
            assert_eq!(time(not), None, "{not}");
        }
        assert!(time(&stamp()).is_some() && time(&stamp_exact()).is_some());
        assert!(stamp_exact().ends_with("+00:00"));
        assert!(since(time(&stamp()).unwrap()).as_secs() < 5);
    }

    #[test]
    fn days() {
        let d = day("2026-12-31T23:59:59.000+0300").unwrap();
        assert_eq!(d.to_string(), "2026-12-31");
        assert_eq!(plus_days(d, 1).to_string(), "2027-01-01");
        assert_eq!(plus_days(d, -365).to_string(), "2025-12-31");
        assert_eq!(days_between(d, plus_days(d, 400)), 400);
        assert_eq!(days_between(d, plus_days(d, -31)), -31);
        for not in ["", "2026-12", "2026-02-30", "31.12.2026"] {
            assert_eq!(day(not), None, "{not}");
        }
        assert_eq!(plus_days(d, i64::MAX), Day::MAX);
    }
}
