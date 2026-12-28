//! The small window for running tests. It stays above the other windows while the big one is
//! minimized; both show the same page and the same kept results.
//!
//! The pages ask for it by going to `/__small?do=…`, which is never loaded (see `asked`).
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

const NAME: &str = "small";
const SIZE: (f64, f64) = (400.0, 560.0);
/// Smaller than this the buttons of a step do not fit.
const LEAST: (f64, f64) = (340.0, 380.0);
/// The height of the window when it shows one line.
const LINE: f64 = 66.0;

/// Where the window was, in logical pixels.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Place {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Tells the pages that they can open the small window, and whether it can take pictures.
pub const SAYS: &str = if cfg!(windows) {
    "window.desktopApp = { shot: true };"
} else {
    "window.desktopApp = { shot: false };"
};

pub struct Small {
    /// The place is kept here for the next start.
    file: PathBuf,
    place: Mutex<Option<Place>>,
    /// One line instead of the whole window: its size is not kept
    line: Mutex<bool>,
    /// What the big window shows when the small one is closed
    back: Mutex<Value>,
}

impl Small {
    pub fn new(data_dir: &std::path::Path) -> Small {
        let file = data_dir.join("small-window.json");
        let kept = std::fs::read(&file).ok();
        let place = kept.and_then(|t| serde_json::from_slice(&t).ok());
        Small {
            file,
            place: Mutex::new(place),
            line: Mutex::new(false),
            back: Mutex::new(Value::Null),
        }
    }
}

/// A request of the page for the small window: true when `url` was one.
pub fn asked(app: &AppHandle, url: &Url) -> bool {
    if url.path() != "/__small" {
        return false;
    }
    let (app, url) = (app.clone(), url.clone());
    // on its own thread: Windows waits for ever when a window is made in this event
    std::thread::spawn(move || {
        if let Err(e) = act(&app, &url) {
            tracing::warn!("the small window: {e:#}");
            // the big window waits for the small one: it goes on without it
            if app.get_webview_window(NAME).is_none() {
                tell_main(&app, &json!({ "error": true }));
            }
        }
    });
    true
}

fn act(app: &AppHandle, url: &Url) -> Result<()> {
    let of = |k: &str| {
        let mut q = url.query_pairs();
        q.find(|(n, _)| n == k).map(|(_, v)| v.into_owned())
    };
    let small = || app.get_webview_window(NAME).context("it is not open");
    match of("do").as_deref() {
        Some("open") => open(app, url),
        Some("line") => line(app, &small()?, of("on").as_deref() == Some("1")),
        // asked in the big window: the page of the small one ends its work first
        Some("end") => Ok(small()?.close()?),
        Some("shot") => shot(app, &small()?),
        Some("close") => {
            let kept: serde_json::Map<String, Value> = url
                .query_pairs()
                .filter(|(k, _)| k != "do")
                .map(|(k, v)| (k.into_owned(), json!(v)))
                .collect();
            *app.state::<Small>().back.lock().unwrap() = json!(kept);
            Ok(small()?.destroy()?)
        }
        other => anyhow::bail!("unknown request {other:?}"),
    }
}

fn open(app: &AppHandle, asked: &Url) -> Result<()> {
    let mut url = asked.clone();
    url.set_path("/");
    let pass = ["project", "exec", "test"];
    let given: Vec<(String, String)> = asked
        .query_pairs()
        .filter(|(k, _)| pass.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    url.query_pairs_mut()
        .clear()
        .append_pair("small", "1")
        .extend_pairs(&given);
    let state = app.state::<Small>();
    *state.back.lock().unwrap() = Value::Null;
    let main = app.get_webview_window("main");
    if let Some(w) = app.get_webview_window(NAME) {
        w.navigate(url)?;
        w.unminimize()?;
        w.set_focus()?;
    } else {
        *state.line.lock().unwrap() = false;
        let p = place(app, main.as_ref());
        let exec = given.iter().find(|(k, _)| k == "exec");
        let title = exec.map_or("Jira Test Assistant", |(_, v)| v.as_str());
        let ask = app.clone();
        let links = app.clone();
        let w = WebviewWindowBuilder::new(app, NAME, WebviewUrl::External(url))
            .on_navigation(move |u| !self::asked(&ask, u))
            .on_new_window(move |u, _| {
                super::open_outside(&links, &u);
                tauri::webview::NewWindowResponse::Deny
            })
            .enable_clipboard_access()
            .initialization_script(SAYS)
            .title(title)
            .always_on_top(true)
            .maximizable(false)
            .inner_size(p.w, p.h)
            .min_inner_size(LEAST.0, LINE)
            .position(p.x, p.y)
            .build()?;
        let app = app.clone();
        w.on_window_event(move |e| event(&app, e));
    }
    if let Some(m) = main {
        m.minimize()?;
    }
    Ok(())
}

/// Where the window opens: where it was last, else at the bottom right of the screen the big
/// window is on. A place on a screen that is gone is not used.
fn place(app: &AppHandle, main: Option<&WebviewWindow>) -> Place {
    let kept = *app.state::<Small>().place.lock().unwrap();
    let screens = app.available_monitors().unwrap_or_default();
    if let Some(p) = kept {
        let seen = screens.iter().any(|m| {
            let k = m.scale_factor();
            let (at, size) = (
                m.position().to_logical::<f64>(k),
                m.size().to_logical::<f64>(k),
            );
            holds((at.x, at.y, size.width, size.height), &p)
        });
        if seen {
            return p;
        }
    }
    let (w, h) = SIZE;
    let here = main.and_then(|m| m.current_monitor().ok().flatten());
    let Some(m) = here.or_else(|| screens.into_iter().next()) else {
        let (x, y) = (60.0, 60.0);
        return Place { x, y, w, h };
    };
    let (k, free) = (m.scale_factor(), m.work_area());
    let at = free.position.to_logical::<f64>(k);
    let size = free.size.to_logical::<f64>(k);
    // room for the frame and the title bar, which are not part of the inner size
    Place {
        x: (at.x + size.width - w - 32.0).max(at.x),
        y: (at.y + size.height - h - 56.0).max(at.y),
        w,
        h,
    }
}

/// The title bar of a window at `p` can be reached on a screen (x, y, width, height).
fn holds(s: (f64, f64, f64, f64), p: &Place) -> bool {
    let middle = p.x + p.w / 2.0;
    middle >= s.0 && middle < s.0 + s.2 && p.y >= s.1 - 8.0 && p.y < s.1 + s.3 - 40.0
}

/// One line, or the whole window again.
fn line(app: &AppHandle, w: &WebviewWindow, on: bool) -> Result<()> {
    let state = app.state::<Small>();
    let was = std::mem::replace(&mut *state.line.lock().unwrap(), on);
    if was == on {
        return Ok(());
    }
    let k = w.scale_factor()?;
    let now = w.inner_size()?.to_logical::<f64>(k);
    if on {
        w.set_size(LogicalSize::new(now.width, LINE))?;
        return Ok(());
    }
    let h = state.place.lock().unwrap().map_or(SIZE.1, |p| p.h);
    w.set_size(LogicalSize::new(now.width, h.max(LEAST.1)))?;
    // it grows downwards: up again when it would leave the screen
    if let Some(m) = w.current_monitor()? {
        let free = m.work_area();
        let bottom = (free.position.to_logical::<f64>(k).y) + free.size.to_logical::<f64>(k).height
            - h.max(LEAST.1)
            - 40.0;
        let at = w.outer_position()?.to_logical::<f64>(k);
        if at.y > bottom {
            w.set_position(LogicalPosition::new(at.x, bottom.max(0.0)))?;
        }
    }
    Ok(())
}

fn event(app: &AppHandle, e: &WindowEvent) {
    match e {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => remember(app),
        WindowEvent::CloseRequested { api, .. } => {
            // the page writes down what was typed last, and then asks for `close`
            let Some(w) = app.get_webview_window(NAME) else {
                return;
            };
            api.prevent_close();
            let said = w.eval("window.smallLeave && window.smallLeave()");
            std::thread::spawn(move || {
                if said.is_ok() {
                    std::thread::sleep(Duration::from_secs(2));
                }
                // a page that does not answer keeps nobody from closing the window
                let _ = w.destroy();
            });
        }
        WindowEvent::Destroyed => {
            let state = app.state::<Small>();
            if let Some(p) = *state.place.lock().unwrap() {
                let kept = serde_json::to_vec(&p).map(|t| std::fs::write(&state.file, t));
                if !matches!(kept, Ok(Ok(()))) {
                    tracing::warn!("the place of the small window was not kept");
                }
            }
            let back = state.back.lock().unwrap().take();
            tell_main(app, &back);
        }
        _ => {}
    }
}

/// Bring the big window back and tell its page what the small one showed last.
fn tell_main(app: &AppHandle, back: &Value) {
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.unminimize();
        let _ = m.set_focus();
        let _ = m.eval(format!("window.smallClosed && window.smallClosed({back})"));
    }
}

fn remember(app: &AppHandle) {
    let state = app.state::<Small>();
    let Some(w) = app.get_webview_window(NAME) else {
        return;
    };
    if w.is_minimized().unwrap_or(true) {
        return;
    }
    let line = *state.line.lock().unwrap();
    let (Ok(k), Ok(at), Ok(size)) = (w.scale_factor(), w.outer_position(), w.inner_size()) else {
        return;
    };
    let (at, size) = (at.to_logical::<f64>(k), size.to_logical::<f64>(k));
    let mut place = state.place.lock().unwrap();
    // one line keeps the height of the whole window
    let h = match line {
        true => place.map_or(SIZE.1, |p| p.h),
        false if size.height < LEAST.1 => return,
        false => size.height,
    };
    *place = Some(Place {
        x: at.x,
        y: at.y,
        w: size.width.max(LEAST.0),
        h,
    });
}

/// Let the user cut out a part of the screen with the tool of Windows. The small window is not on
/// the picture; when the picture is in the clipboard, the page takes it from there.
#[cfg(windows)]
fn shot(app: &AppHandle, w: &WebviewWindow) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    // SAFETY: takes no arguments and only reads a counter
    let copies =
        || unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
    let before = copies();
    let _ = w.set_content_protected(true);
    let opened = app.opener().open_url("ms-screenclip:", None::<&str>);
    let mut taken = false;
    if opened.is_ok() {
        // Esc in the tool says nothing: the tool was there when this window lost the focus
        let mut away = false;
        for n in 0..240 {
            std::thread::sleep(Duration::from_millis(250));
            if copies() != before {
                taken = true;
                break;
            }
            // the user came back without a picture, or the tool never came
            if !w.is_focused().unwrap_or(false) {
                away = true;
            } else if away || n > 40 {
                std::thread::sleep(Duration::from_millis(600));
                taken = copies() != before;
                break;
            }
        }
        // the tool puts more than one format there
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = w.set_content_protected(false);
    if taken {
        w.set_focus()?;
    }
    w.eval(format!("window.smallShot && window.smallShot({taken})"))?;
    opened.context("the snipping tool did not open")
}

#[cfg(not(windows))]
fn shot(_: &AppHandle, _: &WebviewWindow) -> Result<()> {
    anyhow::bail!("pictures are taken with the tool of the system here")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_on_a_screen_that_is_gone_is_not_used() {
        let p = |x: f64, y: f64| Place {
            x,
            y,
            w: 400.0,
            h: 560.0,
        };
        let one = (0.0, 0.0, 1920.0, 1080.0);
        assert!(holds(one, &p(1500.0, 400.0)));
        // partly outside, but it can be moved
        assert!(holds(one, &p(-100.0, 0.0)));
        // on a second screen at the right, and with its title bar above or below the screen
        assert!(!holds(one, &p(2000.0, 100.0)));
        assert!(!holds(one, &p(100.0, -300.0)));
        assert!(!holds(one, &p(100.0, 1060.0)));
        assert!(holds((1920.0, 0.0, 1280.0, 720.0), &p(2000.0, 100.0)));
    }
}
