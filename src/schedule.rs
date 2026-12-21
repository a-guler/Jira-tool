//! When automatic analysis may run: an optional daily time window in the computer's local time,
//! e.g. 22:00–06:00, so big analyses use the AI gateway while it is quiet.
use jiff::civil::Time;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};

/// A daily window. `from == to` means all day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub from: Time,
    pub to: Time,
}

/// Parse "HH:MM" (also "H:MM"). Empty = none.
pub fn parse_time(v: &str) -> Result<Option<Time>, String> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    Time::strptime("%H:%M", v)
        .or_else(|_| Time::strptime("%H:%M:%S", v))
        .map(Some)
        .map_err(|_| format!("\"{v}\" is not a time like 22:00"))
}

impl Window {
    /// The window from the two settings; None when both are empty (any time).
    pub fn from_settings(from: &str, to: &str) -> Option<Window> {
        match (parse_time(from), parse_time(to)) {
            (Ok(Some(from)), Ok(Some(to))) => Some(Window { from, to }),
            _ => None,
        }
    }

    pub fn contains(&self, t: Time) -> bool {
        match self.from.cmp(&self.to) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less => self.from <= t && t < self.to,
            // over midnight, e.g. 22:00–06:00
            std::cmp::Ordering::Greater => t >= self.from || t < self.to,
        }
    }

    /// Length of the window.
    pub fn length(&self) -> SignedDuration {
        let d = self.from.duration_until(self.to);
        if d <= SignedDuration::ZERO {
            d + SignedDuration::from_hours(24)
        } else {
            d
        }
    }

    /// When the window that `now` is in opened (None when `now` is outside it).
    pub fn opened(&self, now: &ZonedDateTime) -> Option<ZonedDateTime> {
        if !self.contains(now.time()) {
            return None;
        }
        let today = now.date().to_datetime(self.from);
        let start = if today <= now.datetime() {
            Ok(today)
        } else {
            today.yesterday()
        };
        Some(at_local(start, now))
    }

    /// When the window opens next (now, if it is open).
    pub fn next_open(&self, now: &ZonedDateTime) -> ZonedDateTime {
        if self.contains(now.time()) {
            return now.clone();
        }
        let today = now.date().to_datetime(self.from);
        let start = if today > now.datetime() {
            Ok(today)
        } else {
            today.tomorrow()
        };
        at_local(start, now)
    }
}

/// A wall clock time where `now` is; `now` when there is none.
fn at_local(t: Result<jiff::civil::DateTime, jiff::Error>, now: &ZonedDateTime) -> ZonedDateTime {
    t.and_then(|t| t.to_zoned_datetime(now.time_zone().clone()))
        .unwrap_or_else(|_| now.clone())
}

/// Is a project due for automatic analysis? `every` is the interval; with a window, a project
/// that was not analysed since the window opened is also due once `every - window length` has
/// passed, so a nightly run does not drift later each night.
pub fn due(
    last: Option<Timestamp>,
    now: &ZonedDateTime,
    every: SignedDuration,
    window: Option<&Window>,
) -> bool {
    if let Some(w) = window {
        if !w.contains(now.time()) {
            return false;
        }
    }
    let Some(last) = last else { return true };
    let elapsed = last.duration_until(now.timestamp());
    if elapsed >= every {
        return true;
    }
    match window.and_then(|w| Some((w, w.opened(now)?))) {
        Some((w, opened)) => last < opened.timestamp() && elapsed >= every - w.length(),
        None => false,
    }
}

/// How a project's last run ended, when it left no report. The scheduler waits before it tries
/// again: a cancelled run or one that used up its token budget waits the whole interval, a
/// failed one [`RETRY_FAILED`].
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    Cancelled,
    LimitReached,
    Failed,
}

/// Hours before a failed automatic analysis is tried again (less when the interval is shorter).
pub const RETRY_FAILED: i64 = 1;

/// Is it still too early for another automatic run after one that ended without a report?
pub fn resting(
    ended: Ended,
    at: Timestamp,
    now: &ZonedDateTime,
    every: SignedDuration,
    window: Option<&Window>,
) -> bool {
    match ended {
        Ended::Failed => {
            at.duration_until(now.timestamp()) < every.min(SignedDuration::from_hours(RETRY_FAILED))
        }
        Ended::Cancelled | Ended::LimitReached => !due(Some(at), now, every, window),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_without_a_report_is_not_repeated_at_once() {
        let every = SignedDuration::from_hours(24);
        let rest = |e, h, m| resting(e, at(5, 10, 0).timestamp(), &at(5, h, m), every, None);
        assert!(rest(Ended::Cancelled, 10, 5) && rest(Ended::LimitReached, 23, 0));
        assert!(rest(Ended::Failed, 10, 5) && !rest(Ended::Failed, 11, 0));
        assert!(!resting(
            Ended::LimitReached,
            at(5, 10, 0).timestamp(),
            &at(6, 10, 0),
            every,
            None
        ));
        // short intervals: a failed run does not wait longer than the interval
        assert!(!resting(
            Ended::Failed,
            at(5, 10, 0).timestamp(),
            &at(5, 10, 30),
            SignedDuration::from_mins(30),
            None
        ));
    }

    fn t(h: i8, m: i8) -> Time {
        Time::constant(h, m, 0, 0)
    }
    fn at(d: i8, h: i8, m: i8) -> ZonedDateTime {
        let t = jiff::civil::date(2026, 3, d).at(h, m, 0, 0);
        t.to_zoned_datetime(jiff::tz::TimeZone::UTC).unwrap()
    }

    #[test]
    fn windows() {
        let night = Window {
            from: t(22, 0),
            to: t(6, 0),
        };
        assert!(night.contains(t(23, 0)) && night.contains(t(2, 0)) && night.contains(t(22, 0)));
        assert!(!night.contains(t(6, 0)) && !night.contains(t(12, 0)));
        assert_eq!(night.length(), SignedDuration::from_hours(8));
        assert_eq!(night.opened(&at(5, 2, 0)), Some(at(4, 22, 0)));
        assert_eq!(night.opened(&at(5, 23, 0)), Some(at(5, 22, 0)));
        assert_eq!(night.opened(&at(5, 12, 0)), None);
        let day = Window {
            from: t(9, 0),
            to: t(17, 0),
        };
        assert!(day.contains(t(9, 0)) && !day.contains(t(17, 0)) && !day.contains(t(3, 0)));
        assert!(Window {
            from: t(0, 0),
            to: t(0, 0)
        }
        .contains(t(13, 0)));
        assert_eq!(parse_time("22:00"), Ok(Some(t(22, 0))));
        assert_eq!(parse_time("9:05"), Ok(Some(t(9, 5))));
        assert_eq!(parse_time(" "), Ok(None));
        assert!(parse_time("25:00").is_err() && parse_time("tonight").is_err());
        assert_eq!(Window::from_settings("22:00", ""), None);
    }

    #[test]
    fn nightly_runs_do_not_drift() {
        let night = Window {
            from: t(22, 0),
            to: t(6, 0),
        };
        let day = SignedDuration::from_hours(24);
        // never analysed: due as soon as the window opens, not before
        assert!(!due(None, &at(5, 21, 0), day, Some(&night)));
        assert!(due(None, &at(5, 22, 0), day, Some(&night)));
        // finished at 03:30 last night: due again when tonight's window opens (18.5 h later)
        assert!(due(
            Some(at(5, 3, 30).timestamp()),
            &at(5, 22, 5),
            day,
            Some(&night)
        ));
        // but not twice in the same night
        assert!(!due(
            Some(at(5, 22, 40).timestamp()),
            &at(5, 23, 30),
            day,
            Some(&night)
        ));
        // analysed by hand in the afternoon: tonight is too soon for "every 24 h" (8 h later)...
        assert!(!due(
            Some(at(5, 14, 0).timestamp()),
            &at(5, 22, 0),
            day,
            Some(&night)
        ));
        // ...so it runs the night after
        assert!(due(
            Some(at(5, 14, 0).timestamp()),
            &at(6, 22, 0),
            day,
            Some(&night)
        ));
        // hourly inside the window
        assert!(due(
            Some(at(5, 22, 0).timestamp()),
            &at(5, 23, 0),
            SignedDuration::from_hours(1),
            Some(&night)
        ));
        // no window: plain interval
        assert!(!due(Some(at(5, 3, 0).timestamp()), &at(6, 2, 0), day, None));
        assert!(due(Some(at(5, 3, 0).timestamp()), &at(6, 3, 0), day, None));
    }
}
