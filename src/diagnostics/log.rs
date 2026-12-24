//! The app's log, kept so that it can be looked at in the app: the desktop app has no window that
//! shows it. The last lines are in memory, and in a file next to the database for the next start.
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::File;
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::sync::Locked;

/// Lines that are kept.
const KEEP: usize = 1500;
/// The file is written again with only these when it gets longer than this.
const LONGEST_FILE: u64 = 2_000_000;
/// Characters of a line.
const LONGEST_LINE: usize = 2000;

/// One line of the log.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    pub at: String,
    /// "error", "warn", "info" or "debug"
    pub level: String,
    /// Where in the app: a line of its source, or an address of its server
    pub place: String,
    pub text: String,
    /// The job it belongs to, see [`crate::progress::job_now`]; 0: none
    pub job: u64,
    /// The request of the page it belongs to: "GET /api/projects/{key}/sprint"; empty: none
    pub during: String,
}

impl Line {
    /// Something went wrong.
    pub fn is_problem(&self) -> bool {
        matches!(self.level.as_str(), "error" | "warn")
    }
}

#[derive(Default)]
struct Log {
    lines: VecDeque<Line>,
    file: Option<(File, u64)>,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    lines: VecDeque::new(),
    file: None,
});
static DETAILED: AtomicBool = AtomicBool::new(false);

/// Also keep what is only of use to find a fault.
pub fn set_detailed(on: bool) {
    DETAILED.store(on, Ordering::Relaxed);
}

pub fn is_detailed() -> bool {
    DETAILED.load(Ordering::Relaxed)
}

/// Collects the message of an event, and the `place` where it names one.
#[derive(Default)]
struct Words {
    text: String,
    place: Option<String>,
}

impl Visit for Words {
    fn record_str(&mut self, f: &Field, v: &str) {
        match f.name() {
            "place" => self.place = Some(v.into()),
            "message" => self.text.push_str(v),
            name => drop(write!(self.text, " {name}={v}")),
        }
    }
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        match f.name() {
            "place" => self.place = Some(format!("{v:?}")),
            "message" => drop(write!(self.text, "{v:?}")),
            name => drop(write!(self.text, " {name}={v:?}")),
        }
    }
}

/// A request of the page that is being answered.
struct Request {
    what: String,
    /// The log says already why it failed
    told: AtomicBool,
}

tokio::task_local! {
    static REQUEST: Request;
}

/// Answer the request `what` of the page with `work`. That it fails or takes long is written
/// down. `status`: that of an answer.
pub async fn request<R>(
    what: String,
    work: impl Future<Output = R>,
    status: impl Fn(&R) -> u16,
) -> R {
    let began = Instant::now();
    let now = Request {
        what: what.clone(),
        told: AtomicBool::new(false),
    };
    let work = async {
        let r = work.await;
        let (status, secs) = (status(&r), began.elapsed().as_secs_f64());
        let told = REQUEST.with(|r| r.told.load(Ordering::Relaxed));
        let place = what.as_str();
        match status {
            500.. if !told => tracing::warn!(place, "answered {status} after {secs:.1} s"),
            400.. => tracing::debug!(place, "answered {status} after {secs:.1} s"),
            _ if secs >= SLOW || !place.starts_with("GET ") => {
                tracing::debug!(place, "answered after {secs:.1} s")
            }
            _ => {}
        }
        r
    };
    REQUEST.scope(now, work).await
}

/// Seconds after which an answer to the page is slow.
const SLOW: f64 = 2.0;

/// The log says why the request of the page fails.
pub fn told() {
    let _ = REQUEST.try_with(|r| r.told.store(true, Ordering::Relaxed));
}

const OWN: &str = "jira_test_assistant";

/// Of the app itself everything, of the libraries it uses what went wrong.
fn is_kept(m: &Metadata<'_>) -> bool {
    m.is_event()
        && match m.target().starts_with(OWN) {
            true => *m.level() <= Level::DEBUG,
            false => *m.level() <= Level::WARN,
        }
}

struct Keeper;

impl<S: Subscriber> Layer<S> for Keeper {
    fn on_event(&self, e: &Event<'_>, _: Context<'_, S>) {
        let m = e.metadata();
        if *m.level() > Level::INFO && !is_detailed() {
            return;
        }
        let mut words = Words::default();
        e.record(&mut words);
        // a place that is named is enough
        let during = REQUEST.try_with(|r| r.what.clone());
        let during = during.ok().filter(|_| words.place.is_none());
        let during = during.unwrap_or_default();
        let place = words.place.unwrap_or_else(|| {
            let file = m.file().unwrap_or(m.target()).replace('\\', "/");
            // a library is in a folder of the computer it was built on
            let file = match file.rfind("/src/") {
                Some(at) if file.starts_with('/') || file.contains(':') => &file[at + 1..],
                _ => &file,
            };
            format!("{file}:{}", m.line().unwrap_or(0))
        });
        add(Line {
            at: crate::dates::stamp_exact(),
            level: m.level().as_str().to_lowercase(),
            place,
            text: words.text.chars().take(LONGEST_LINE).collect(),
            job: crate::progress::job_now(),
            during,
        });
    }
}

fn add(line: Line) {
    let json = serde_json::to_string(&line).unwrap_or_default();
    let mut log = LOG.locked();
    log.lines.push_back(line);
    if log.lines.len() > KEEP {
        log.lines.pop_front();
    }
    let Some((file, size)) = &mut log.file else {
        return;
    };
    // a full disk must not stop the app
    let _ = writeln!(file, "{json}");
    *size += json.len() as u64 + 1;
    if *size > LONGEST_FILE {
        let all = log.lines.iter().map(|l| json_line(l)).collect::<String>();
        if let Some((file, size)) = &mut log.file {
            *size = start_again(file, &all);
        }
    }
}

fn json_line(l: &Line) -> String {
    serde_json::to_string(l).unwrap_or_default() + "\n"
}

fn start_again(file: &mut File, text: &str) -> u64 {
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.write_all(text.as_bytes());
    text.len() as u64
}

/// The file for the log of a database.
pub fn file_of(db: &Path) -> PathBuf {
    db.with_extension("log")
}

/// Keep the log also in `file`, and take over what is there from the last time.
pub fn keep_in(file: &Path) -> std::io::Result<()> {
    let mut f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let old = String::from_utf8_lossy(&bytes);
    let old = old.lines().filter_map(|l| serde_json::from_str(l).ok());
    let mut log = LOG.locked();
    let mut lines: VecDeque<Line> = old.collect();
    lines.append(&mut log.lines);
    while lines.len() > KEEP {
        lines.pop_front();
    }
    let all: String = lines.iter().map(json_line).collect();
    let size = start_again(&mut f, &all);
    log.lines = lines;
    log.file = Some((f, size));
    Ok(())
}

/// The lines, oldest first.
pub fn lines() -> Vec<Line> {
    LOG.locked().lines.iter().cloned().collect()
}

pub fn clear() {
    let mut log = LOG.locked();
    log.lines.clear();
    if let Some((file, size)) = &mut log.file {
        *size = start_again(file, "");
    }
}

/// Write the log to the terminal and keep it. For the start of the app; a crash of a part of the
/// app is written down as well.
pub fn start() {
    let shown = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let done = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(shown))
        .with(Keeper.with_filter(filter_fn(is_kept)))
        .try_init();
    if done.is_err() {
        return; // somebody else keeps the log
    }
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let said = p.payload();
        let said = said.downcast_ref::<&str>().map(|s| s.to_string());
        let said = said.or_else(|| p.payload().downcast_ref::<String>().cloned());
        let place = p.location().map(|l| {
            let file = l.file().replace('\\', "/");
            format!("{file}:{}", l.line())
        });
        tracing::error!(
            place = place.unwrap_or_default().as_str(),
            "internal error: {}",
            said.unwrap_or_default()
        );
        usual(p);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_is_kept_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("jta-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = file_of(&dir.join("assistant.db"));
        assert!(file.ends_with("assistant.log"));
        let line = |text: &str| Line {
            at: "2026-01-01T00:00:00Z".into(),
            level: "warn".into(),
            place: "src/jira.rs:1".into(),
            text: text.into(),
            job: 7,
            during: String::new(),
        };
        let old = format!("{}not a line\n", json_line(&line("from before")));
        std::fs::write(&file, old).unwrap();
        keep_in(&file).unwrap();
        add(line("new"));
        let mine = |l: &Line| l.job == 7;
        let texts: Vec<String> = lines().into_iter().filter(mine).map(|l| l.text).collect();
        assert_eq!(texts, ["from before", "new"]);
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(kept.contains("from before") && kept.contains("\"new\""));
        assert!(!kept.contains("not a line"));

        // events go through the layer, with the job and the place
        let s = tracing_subscriber::registry().with(Keeper.with_filter(filter_fn(is_kept)));
        tracing::subscriber::with_default(s, || {
            tracing::warn!("{} not read: {}", "SHOP", "down");
            tracing::warn!(place = "GET /api/x", "answered 500");
            tracing::debug!("only of use to find a fault");
            set_detailed(true);
            tracing::debug!("now it is kept");
            set_detailed(false);
        });
        let all = lines();
        let of = |t: &str| all.iter().find(|l| l.text == t);
        let read = of("SHOP not read: down").unwrap();
        assert!(
            read.place.starts_with("src/diagnostics/log.rs:"),
            "{}",
            read.place
        );
        assert!(read.is_problem());
        assert_eq!(of("answered 500").unwrap().place, "GET /api/x");
        assert!(of("only of use to find a fault").is_none());
        assert!(!of("now it is kept").unwrap().is_problem());

        clear();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        LOG.locked().file = None;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
