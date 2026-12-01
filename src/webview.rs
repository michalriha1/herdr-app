//! Native web views that mods place with `WebView` (the `herdr` module).
//!
//! On macOS each one is a WKWebView kept inside GPUI's own NSView. The element
//! only says where it would draw (`Window::insert_native_view`); after every
//! draw GPUI reports which views the frame placed, cached views included, and
//! [`sync`] moves, shows or hides each one. A view the frame left out (its tab
//! is hidden, its pane closed, a popover covers it) is hidden, not destroyed:
//! the page keeps its state until the mod calls `webviewClose(id)`.
//!
//! `engine: "chromium"` shows the page in Chromium instead (feature `cef`,
//! see `chromium`): drawn by GPUI like any element, so nothing to hide.
//!
//! Other platforms show a short note in its place.

use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    time::Instant,
};

use gpui::{AnyElement, App, IntoElement, ParentElement, Styled, Window};
use herdr_shell::{ComponentArgs, HostValue};
use serde_json::{Value, json};

#[cfg(all(target_os = "macos", feature = "cef"))]
mod chromium;
#[cfg(target_os = "macos")]
mod macos;

/// What `webview(id)` tells a mod.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

/// What the element and the page's delegate share. Kept apart from the
/// platform views so delegate callbacks (which AppKit may run while a view
/// call is in progress) never borrow the views.
#[derive(Clone, Debug, Default)]
struct Meta {
    status: Status,
    /// The pane showing it, when the mod said: a click in the page focuses it.
    pane: Option<String>,
    /// The mod that opens links meant for a new window, as a tab.
    new_tab_mod: Option<String>,
    /// When the page was last clicked: herdr's focus catches up a moment later.
    clicked: Option<Instant>,
    /// "chromium", or None for the platform's web view; new tabs keep it.
    engine: Option<String>,
}

thread_local! {
    static META: RefCell<HashMap<String, Meta>> = RefCell::new(HashMap::new());
}

/// What the mod passed: `WebView.new(id, { url, pane?, newTabMod?, engine? })`.
struct Props {
    url: String,
    pane: Option<String>,
    new_tab_mod: Option<String>,
    engine: Option<String>,
}

fn props(value: &HostValue) -> Props {
    let value = crate::mods::from_host(value);
    let text = |key: &str| value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    Props {
        url: text("url").map(|u| normalize_url(&u)).unwrap_or_else(|| "about:blank".into()),
        pane: text("pane"),
        new_tab_mod: text("newTabMod"),
        engine: text("engine").filter(|e| e == "chromium"),
    }
}

/// Typed text to a URL: `example.com` gets https://, words become a search.
pub fn normalize_url(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "about:blank".into();
    }
    if text.contains("://") || text.starts_with("about:") || text.starts_with("data:") || text.starts_with("file:") {
        return text.to_owned();
    }
    let looks_like_host = !text.contains(char::is_whitespace)
        && (text.contains('.') || text.starts_with("localhost") || text.contains(':'));
    if looks_like_host {
        let local = text.starts_with("localhost") || text.starts_with("127.") || text.starts_with("0.0.0.0");
        return format!("{}://{text}", if local { "http" } else { "https" });
    }
    let query: String = text
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("https://duckduckgo.com/?q={query}")
}

fn key(id: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "herdr-webview".hash(&mut hasher);
    id.hash(&mut hasher);
    hasher.finish()
}

/// A fresh id for a web view a page opens (a link meant for a new window).
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("web-{now:x}{:x}", SEQ.fetch_add(1, Ordering::Relaxed))
}

/// The `WebView` component: fills its parent.
pub fn element(args: ComponentArgs<'_>, _window: &mut Window, _cx: &mut App) -> AnyElement {
    let id = args.id().to_owned();
    let props = props(args.props());
    META.with_borrow_mut(|meta| {
        let entry = meta.entry(id.clone()).or_default();
        entry.pane = props.pane.clone();
        entry.new_tab_mod = props.new_tab_mod.clone();
        entry.engine = props.engine.clone();
    });
    if props.engine.is_some() {
        #[cfg(all(target_os = "macos", feature = "cef"))]
        return chromium::element(&id, &props.url, props.pane.as_deref(), _window, _cx);
        #[cfg(not(all(target_os = "macos", feature = "cef")))]
        return note("Chromium web views need a Herdr built with the `cef` feature (macOS).");
    }
    if !cfg!(target_os = "macos") {
        return note(&format!("Web views need macOS for now. {}", props.url));
    }
    gpui::canvas(
        move |bounds, window, _cx| {
            #[cfg(target_os = "macos")]
            macos::place(&id, &props.url, window);
            window.insert_native_view(key(&id), bounds);
        },
        |_, _, _, _| {},
    )
    .size_full()
    .into_any_element()
}

fn note(text: &str) -> AnyElement {
    gpui::div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_sm()
        .child(text.to_owned())
        .into_any_element()
}

/// After each draw: moves every view of `window` the frame placed, hides the rest.
pub fn sync(window: &mut Window, frames: &[gpui::NativeViewFrame]) {
    #[cfg(all(target_os = "macos", feature = "cef"))]
    chromium::sync(window, frames, &|id| key(id));
    #[cfg(target_os = "macos")]
    macos::sync(window, frames, &|id| key(id));
    #[cfg(not(target_os = "macos"))]
    let _ = (window, frames);
}

/// Starts reporting native views after each draw. Call once at start.
pub fn init() {
    gpui::set_native_view_observer(sync);
}

/// `webview(id)` for mods: null until the view exists.
pub fn status(id: &str) -> Value {
    META.with_borrow(|meta| match meta.get(id) {
        Some(m) => json!({
            "url": m.status.url, "title": m.status.title, "loading": m.status.loading,
            "canGoBack": m.status.can_go_back, "canGoForward": m.status.can_go_forward,
        }),
        None => Value::Null,
    })
}

/// `webviewGo(id, action, url?)`: back, forward, reload, stop, load, focus.
pub fn go(id: &str, action: &str, url: Option<&str>) -> Result<(), String> {
    #[cfg(all(target_os = "macos", feature = "cef"))]
    if chromium::has(id) {
        return chromium::go(id, action, url.map(normalize_url).as_deref());
    }
    #[cfg(target_os = "macos")]
    return macos::go(id, action, url.map(normalize_url).as_deref());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (id, action, url);
        Err("web views need macOS".into())
    }
}

/// `webviewClose(id)`: the page is gone for good.
pub fn close(id: &str) {
    #[cfg(all(target_os = "macos", feature = "cef"))]
    chromium::close(id);
    #[cfg(target_os = "macos")]
    macos::close(id);
    META.with_borrow_mut(|meta| meta.remove(id));
    crate::mods::request(crate::mods::Request::Refresh);
}

/// From the page's delegate: what it shows now. Mods re-render on a change.
fn publish(id: &str, status: Status) {
    let changed = META.with_borrow_mut(|meta| {
        let entry = meta.entry(id.to_owned()).or_default();
        let changed = entry.status != status;
        entry.status = status;
        changed
    });
    if changed {
        crate::mods::request(crate::mods::Request::Refresh);
    }
}

/// From the page: a click. Herdr focuses its pane, so its keys act on it.
fn clicked(id: &str) {
    let pane = META.with_borrow_mut(|meta| {
        let entry = meta.get_mut(id)?;
        entry.clicked = Some(Instant::now());
        entry.pane.clone()
    });
    if let Some(pane) = pane
        && crate::mods::focused_pane().as_deref() != Some(pane.as_str())
    {
        crate::mods::request(crate::mods::Request::Run { name: "pane.focus".into(), args: json!({ "pane": pane }) });
    }
}

/// Whether herdr moved its focus elsewhere since the page was clicked, so the
/// page should give the keyboard back.
fn lost_focus(id: &str) -> bool {
    let Some((pane, clicked)) = META.with_borrow(|meta| meta.get(id).map(|m| (m.pane.clone(), m.clicked))) else {
        return false;
    };
    let Some(pane) = pane else { return false };
    if clicked.is_some_and(|at| at.elapsed().as_millis() < 750) {
        return false;
    }
    crate::mods::focused_pane().is_some_and(|focused| focused != pane)
}

/// From the page: a link meant for a new window. Opens a tab of the mod that
/// asked (`newTabMod`), or returns false so the page loads it in place.
fn open_tab(id: &str, url: &str, background: bool) -> bool {
    let Some((name, engine)) =
        META.with_borrow(|meta| meta.get(id).and_then(|m| Some((m.new_tab_mod.clone()?, m.engine.clone()))))
    else {
        return false;
    };
    let mut props = json!({ "url": url, "id": new_id() });
    if let Some(engine) = engine {
        props["engine"] = json!(engine);
    }
    crate::mods::request(crate::mods::Request::Run {
        name: "tab.new".into(),
        args: json!({ "mod": name, "props": props, "focus": !background }),
    });
    true
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn typed_text_becomes_a_url() {
        assert_eq!(normalize_url("https://claude.ai/x"), "https://claude.ai/x");
        assert_eq!(normalize_url(" example.com/a "), "https://example.com/a");
        assert_eq!(normalize_url("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_url("about:blank"), "about:blank");
        assert_eq!(normalize_url("rust gpui"), "https://duckduckgo.com/?q=rust+gpui");
        assert_eq!(normalize_url(""), "about:blank");
    }
}
