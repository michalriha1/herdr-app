//! Chromium web views (CEF) in Herdr's own process: `WebView` with
//! `engine: "chromium"`.
//!
//! Pages render off-screen on the GPU. Each frame CEF lends as an IOSurface is
//! copied on the GPU into a pixel buffer GPUI draws as a surface, in the
//! page's place in the layout, so menus, popovers and toasts draw over pages
//! like over anything else. Input comes from the element: mouse and wheel
//! over the page, keys while it has focus.
//!
//! CEF starts with the first page and runs on the main thread: it asks for
//! `do_message_loop_work` calls ([`schedule`]) and a GPUI task makes them.
//! The CEF runtime (framework and helper apps) is found at `$HERDR_CEF_APP`,
//! inside Herdr's own bundle, or where `extras/herdr-cef/install.sh` puts it.

mod app;
mod gpu;
mod handlers;
mod input;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

use cef::{Browser, CefString, ImplBrowser, ImplBrowserHost, ImplFrame, KeyEvent, KeyEventType, MouseButtonType};
use futures::{StreamExt, channel::mpsc};
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, DispatchPhase, EntityId, FocusHandle, Hitbox, HitboxBehavior,
    InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, ScrollDelta, ScrollWheelEvent, Styled, Window, px,
};

use handlers::{Shared, View};

/// The longest CEF waits for work when it asked for none.
const MAX_WAIT: Duration = Duration::from_millis(33);

/// Something a handler saw, for the pump to act on with the app at hand.
pub enum Event {
    /// A new window the page asked for: a tab.
    Open { id: String, url: String, background: bool },
    /// A link or text dragged out of the page.
    Drag { urls: Vec<String>, text: Option<String> },
}

struct Page {
    view: Shared,
    browser: Option<Browser>,
    /// The `url` prop it last loaded.
    url: String,
    focus: FocusHandle,
    /// The GPUI view showing it, told to draw again on a new frame.
    entity: Option<EntityId>,
    window: Option<AnyWindowHandle>,
    origin: Point<Pixels>,
    hidden: bool,
    /// Whether CEF was told the page has focus.
    focused: bool,
    /// Whether herdr's focused pane was this page's, at the last render.
    pane_focused: bool,
    want_focus: bool,
    /// A mouse button pressed in the page and not yet released.
    held: Option<MouseButton>,
    hovered: bool,
}

enum Started {
    No,
    Yes,
    Failed(String),
}

thread_local! {
    static PAGES: RefCell<HashMap<String, Page>> = RefCell::new(HashMap::new());
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static STARTED: RefCell<Started> = const { RefCell::new(Started::No) };
    static READY: Cell<bool> = const { Cell::new(false) };
    static PUMPING: Cell<bool> = const { Cell::new(false) };
}

/// Wakes the pump: CEF asks for work in `delay` ms (any thread).
static WAKE: OnceLock<mpsc::UnboundedSender<i64>> = OnceLock::new();

fn emit(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

fn schedule(delay_ms: i64) {
    if let Some(wake) = WAKE.get() {
        let _ = wake.unbounded_send(delay_ms);
    }
}

// ---- Start, pump, stop ----

const FRAMEWORK: &str = "Contents/Frameworks/Chromium Embedded Framework.framework";

/// The app bundle that holds CEF's framework and helper apps.
fn runtime() -> Option<PathBuf> {
    let from_env = std::env::var_os("HERDR_CEF_APP").map(PathBuf::from);
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.parent()?.to_owned()));
    let installed = crate::mods::home().join(".local/share/herdr-cef/herdr-cef.app");
    [from_env, bundled, Some(installed)].into_iter().flatten().find(|app| app.join(FRAMEWORK).exists())
}

/// `<app>/Contents/Frameworks/<name> Helper.app/Contents/MacOS/<name> Helper`.
fn helper(app: &Path) -> Option<PathBuf> {
    let frameworks = app.join("Contents/Frameworks");
    std::fs::read_dir(&frameworks).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = name.strip_suffix(" Helper.app")?;
        Some(entry.path().join("Contents/MacOS").join(format!("{stem} Helper")))
    })
}

/// Cookies and caches, one profile per Herdr home (two homes, two Chromiums).
fn profile() -> PathBuf {
    let home = crate::mods::app_dir();
    let mut hash: u32 = 2166136261;
    for b in home.to_string_lossy().bytes() {
        hash = (hash ^ b as u32).wrapping_mul(16777619);
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::mods::home().join(".local/state"));
    state.join("herdr-app").join(format!("chromium-{hash:08x}"))
}

fn start(cx: &mut App) -> Result<(), String> {
    let state = STARTED.with_borrow(|s| match s {
        Started::Yes => Some(Ok(())),
        Started::Failed(message) => Some(Err(message.clone())),
        Started::No => None,
    });
    if let Some(state) = state {
        return state;
    }
    let result = boot(cx);
    if let Err(message) = &result {
        tracing::warn!("chromium: {message}");
    }
    STARTED.set(match &result {
        Ok(()) => Started::Yes,
        Err(message) => Started::Failed(message.clone()),
    });
    result
}

fn boot(cx: &mut App) -> Result<(), String> {
    let app_path = runtime().ok_or("The Chromium runtime is not installed: run extras/herdr-cef/install.sh")?;
    let framework = app_path.join(FRAMEWORK);
    let helper = helper(&app_path).ok_or_else(|| format!("no helper app in {}", app_path.display()))?;
    let library = std::ffi::CString::new(framework.join("Chromium Embedded Framework").to_string_lossy().as_bytes())
        .map_err(|e| e.to_string())?;
    // SAFETY: a NUL-terminated path; CEF keeps the library loaded until exit.
    if unsafe { cef::load_library(Some(&*library.as_ptr())) } != 1 {
        return Err(format!("cannot load {}", framework.display()));
    }
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    app::install();

    let (wake, mut wakes) = mpsc::unbounded();
    let _ = WAKE.set(wake);
    let profile = profile();
    let _ = std::fs::create_dir_all(&profile);
    let text = |p: &Path| CefString::from(p.to_string_lossy().as_ref());
    let settings = cef::Settings {
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        no_sandbox: 1,
        persist_session_cookies: 1,
        root_cache_path: text(&profile),
        cache_path: text(&profile.join("Default")),
        framework_dir_path: text(&framework),
        browser_subprocess_path: text(&helper),
        main_bundle_path: text(&app_path),
        log_file: text(&profile.join("chromium.log")),
        log_severity: cef::LogSeverity::WARNING,
        ..Default::default()
    };
    let args = cef::args::Args::new();
    let mut cef_app = handlers::app();
    tracing::info!("chromium: starting CEF from {}", app_path.display());
    if cef::initialize(Some(args.as_main_args()), Some(&settings), Some(&mut cef_app), std::ptr::null_mut()) != 1 {
        return Err(format!("CEF did not start; see {}", profile.join("chromium.log").display()));
    }

    cx.spawn(async move |cx| {
        let mut due = Instant::now();
        loop {
            let now = Instant::now();
            if now < due {
                let timer = cx.background_executor().timer(due - now);
                match futures::future::select(wakes.next(), std::pin::pin!(timer)).await {
                    futures::future::Either::Left((Some(delay), _)) => {
                        let at = Instant::now() + Duration::from_millis(delay.max(0) as u64);
                        due = due.min(at);
                        continue;
                    }
                    futures::future::Either::Left((None, _)) => break,
                    futures::future::Either::Right(_) => {}
                }
            }
            cx.update(pump);
            due = Instant::now() + MAX_WAIT;
        }
    })
    .detach();
    cx.on_app_quit(|_| {
        stop();
        async {}
    })
    .detach();
    Ok(())
}

/// One round of CEF's work, then what it produced, to GPUI.
fn pump(cx: &mut App) {
    if PUMPING.replace(true) {
        return;
    }
    cef::do_message_loop_work();
    PUMPING.set(false);

    if READY.get() {
        create_pending();
    }
    for event in EVENTS.with_borrow_mut(std::mem::take) {
        match event {
            Event::Open { id, url, background } => {
                if !super::open_tab(&id, &url, background) {
                    with_browser(&id, |browser| load(browser, &url));
                }
            }
            Event::Drag { urls, text } => cx.start_drag(gpui::ExternalUrls { urls, text }, Point::default()),
        }
    }
    let mut notify = Vec::new();
    let mut statuses = Vec::new();
    PAGES.with_borrow(|pages| {
        for (id, page) in pages {
            let mut view = page.view.borrow_mut();
            if std::mem::take(&mut view.repaint)
                && let Some(entity) = page.entity
            {
                notify.push(entity);
            }
            if std::mem::take(&mut view.status_changed) {
                statuses.push((id.clone(), view.status.clone()));
            }
        }
    });
    for entity in notify {
        cx.notify(entity);
    }
    for (id, status) in statuses {
        super::publish(&id, status);
    }
}

/// Makes browsers for pages laid out since CEF got ready.
fn create_pending() {
    let pending: Vec<(String, Shared, String)> = PAGES.with_borrow(|pages| {
        pages
            .iter()
            .filter(|(_, p)| p.browser.is_none() && p.view.borrow().width > 0)
            .map(|(id, p)| (id.clone(), p.view.clone(), p.url.clone()))
            .collect()
    });
    for (id, view, url) in pending {
        let mut client = handlers::client(&view);
        let window_info = cef::WindowInfo { windowless_rendering_enabled: 1, shared_texture_enabled: 1, ..Default::default() };
        let settings = cef::BrowserSettings {
            windowless_frame_rate: 60,
            background_color: 0xFFFF_FFFF,
            ..Default::default()
        };
        let url = CefString::from(url.as_str());
        let browser = cef::browser_host_create_browser_sync(
            Some(&window_info),
            Some(&mut client),
            Some(&url),
            Some(&settings),
            None,
            None,
        );
        match browser {
            Some(browser) => {
                tracing::debug!("chromium {id}: page created");
                let focused = PAGES.with_borrow_mut(|pages| {
                    let page = pages.get_mut(&id)?;
                    page.browser = Some(browser.clone());
                    Some(page.focused)
                });
                if focused == Some(true)
                    && let Some(host) = browser.host()
                {
                    host.set_focus(1);
                }
            }
            None => tracing::warn!("chromium {id}: CEF could not create the page"),
        }
    }
}

/// At quit: pages close, then CEF.
fn stop() {
    if !matches!(STARTED.with_borrow(|s| matches!(s, Started::Yes)), true) {
        return;
    }
    let browsers: Vec<(Browser, Shared)> = PAGES.with_borrow_mut(|pages| {
        pages.drain().filter_map(|(_, p)| Some((p.browser?, p.view))).collect()
    });
    for (browser, _) in &browsers {
        if let Some(host) = browser.host() {
            host.close_browser(1);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && !browsers.iter().all(|(_, v)| v.borrow().closed) {
        cef::do_message_loop_work();
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(browsers);
    cef::shutdown();
}

// ---- Pages ----

fn with_browser(id: &str, f: impl FnOnce(&Browser)) -> bool {
    match PAGES.with_borrow(|pages| pages.get(id).and_then(|p| p.browser.clone())) {
        Some(browser) => {
            f(&browser);
            true
        }
        None => false,
    }
}

fn load(browser: &Browser, url: &str) {
    if let Some(frame) = browser.main_frame() {
        frame.load_url(Some(&CefString::from(url)));
    }
}

pub fn has(id: &str) -> bool {
    PAGES.with_borrow(|pages| pages.contains_key(id))
}

/// `webviewGo` for a Chromium page.
pub fn go(id: &str, action: &str, url: Option<&str>) -> Result<(), String> {
    if action == "focus" {
        PAGES.with_borrow_mut(|pages| pages.get_mut(id).map(|p| p.want_focus = true));
        crate::mods::request(crate::mods::Request::Refresh);
        return Ok(());
    }
    let mut result = Ok(());
    let found = with_browser(id, |browser| match action {
        "back" => browser.go_back(),
        "forward" => browser.go_forward(),
        "reload" => browser.reload(),
        "stop" => browser.stop_load(),
        "load" => match url {
            Some(url) => {
                load(browser, url);
            }
            None => result = Err("load needs a url".to_owned()),
        },
        other => result = Err(format!("unknown web view action `{other}`")),
    });
    if !found {
        // Not created yet: a load is where it starts.
        if action == "load"
            && let Some(url) = url
        {
            PAGES.with_borrow_mut(|pages| pages.get_mut(id).map(|p| p.url = url.to_owned()));
            return Ok(());
        }
        return Err(format!("no web view `{id}`"));
    }
    result
}

pub fn close(id: &str) {
    if let Some(page) = PAGES.with_borrow_mut(|pages| pages.remove(id))
        && let Some(host) = page.browser.as_ref().and_then(|b| b.host())
    {
        host.close_browser(1);
    }
}

/// After a draw: pages of `window` the frame left out are hidden (CEF stops
/// painting them), the others shown.
pub fn sync(window: &Window, frames: &[gpui::NativeViewFrame], key: &dyn Fn(&str) -> u64) {
    let handle = window.window_handle();
    let changed: Vec<(Browser, bool)> = PAGES.with_borrow_mut(|pages| {
        pages
            .iter_mut()
            .filter(|(_, p)| p.window == Some(handle))
            .filter_map(|(id, page)| {
                let shown = frames.iter().any(|f| {
                    f.id == key(id) && f.visible.size.width > px(1.) && f.visible.size.height > px(1.)
                });
                if page.hidden != shown {
                    return None;
                }
                page.hidden = !shown;
                Some((page.browser.clone()?, !shown))
            })
            .collect()
    });
    for (browser, hidden) in changed {
        if let Some(host) = browser.host() {
            host.was_hidden(hidden as i32);
        }
    }
}

// ---- Element ----

/// The page, filling its parent. `pane`: herdr's pane showing it, if known;
/// when that pane gains focus, so does the page.
pub fn element(id: &str, url: &str, pane: Option<&str>, window: &mut Window, cx: &mut App) -> AnyElement {
    if let Err(message) = start(cx) {
        return gpui::div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .text_sm()
            .child(message)
            .into_any_element();
    }
    let focus_handle = cx.focus_handle();
    let (focus, take_focus, reload) = PAGES.with_borrow_mut(|pages| {
        let page = pages.entry(id.to_owned()).or_insert_with(|| Page {
            view: Rc::new(RefCell::new(View::new(id))),
            browser: None,
            url: url.to_owned(),
            focus: focus_handle,
            entity: None,
            window: None,
            origin: Point::default(),
            hidden: false,
            focused: false,
            pane_focused: false,
            want_focus: false,
            held: None,
            hovered: false,
        });
        let reload = (page.url != url).then(|| {
            page.url = url.to_owned();
            page.browser.clone()
        });
        let pane_focused = pane.is_some() && crate::mods::focused_pane().as_deref() == pane;
        let take = (pane_focused && !page.pane_focused) || std::mem::take(&mut page.want_focus);
        page.pane_focused = pane_focused;
        (page.focus.clone(), take, reload.flatten())
    });
    if let Some(browser) = reload {
        load(&browser, url);
    }
    if take_focus {
        let focus = focus.clone();
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
    }
    let (down, up) = (id.to_owned(), id.to_owned());
    let (prepaint_id, paint_id) = (id.to_owned(), id.to_owned());
    gpui::div()
        .id(gpui::ElementId::Name(format!("chromium-{id}").into()))
        .size_full()
        .bg(gpui::white())
        .track_focus(&focus)
        .key_context("Chromium")
        .on_key_down(move |event, _window, cx| {
            if key_down(&down, event) {
                cx.stop_propagation();
            }
        })
        .on_key_up(move |event, _window, cx| {
            if key_up(&up, event) {
                cx.stop_propagation();
            }
        })
        .child(
            gpui::canvas(
                move |bounds, window, _cx| prepaint(&prepaint_id, bounds, window),
                move |bounds, hitbox, window, _cx| paint(&paint_id, bounds, hitbox, window),
            )
            .size_full(),
        )
        .into_any_element()
}

fn prepaint(id: &str, bounds: Bounds<Pixels>, window: &mut Window) -> Hitbox {
    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
    window.insert_native_view(super::key(id), bounds);
    let scale = window.scale_factor();
    let (width, height) = (f32::from(bounds.size.width).round() as i32, f32::from(bounds.size.height).round() as i32);
    let entity = window.current_view();
    let handle = window.window_handle();
    let found = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(id)?;
        page.entity = Some(entity);
        page.window = Some(handle);
        page.origin = bounds.origin;
        let focused = page.focus.is_focused(window);
        let focus_changed = page.focused != focused;
        page.focused = focused;
        let mut view = page.view.borrow_mut();
        let resized = view.width != width || view.height != height;
        let rescaled = view.scale != scale;
        view.width = width;
        view.height = height;
        view.scale = scale;
        Some((page.browser.clone(), resized, rescaled, focus_changed.then_some(focused)))
    });
    let Some((Some(browser), resized, rescaled, focus)) = found else {
        if READY.get() {
            schedule(0);
        }
        return hitbox;
    };
    if let Some(host) = browser.host() {
        if rescaled {
            host.notify_screen_info_changed();
        }
        if resized || rescaled {
            host.was_resized();
        }
        if let Some(focused) = focus {
            host.set_focus(focused as i32);
        }
    }
    hitbox
}

fn paint(id: &str, bounds: Bounds<Pixels>, hitbox: Hitbox, window: &mut Window) {
    let Some(view) = PAGES.with_borrow(|pages| pages.get(id).map(|p| p.view.clone())) else { return };
    {
        let view = view.borrow();
        if let Some(frame) = view.page.shown() {
            window.paint_surface(bounds, frame);
        }
        if let (Some(popup), Some(rect)) = (view.popup.shown(), view.popup_rect.as_ref()) {
            let origin = bounds.origin + gpui::point(px(rect.x as f32), px(rect.y as f32));
            let size = gpui::size(px(rect.width as f32), px(rect.height as f32));
            window.paint_surface(Bounds::new(origin, size), popup);
        }
        window.set_cursor_style(view.cursor, &hitbox);
    }

    let page_id = id.to_owned();
    let over = hitbox.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !over.is_hovered(window) {
            return;
        }
        mouse_down(&page_id, event, window, cx);
    });
    let page_id = id.to_owned();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, _cx| {
        if phase == DispatchPhase::Bubble {
            mouse_up(&page_id, event);
        }
    });
    let page_id = id.to_owned();
    let over = hitbox.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _cx| {
        if phase == DispatchPhase::Bubble {
            mouse_move(&page_id, event, over.is_hovered(window));
        }
    });
    let page_id = id.to_owned();
    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
            return;
        }
        wheel(&page_id, event);
        cx.stop_propagation();
    });
}

// ---- Input ----

/// The page's browser and a point in it (CSS px) for a window position.
fn target(id: &str, position: Point<Pixels>) -> Option<(Browser, cef::MouseEvent, Option<MouseButton>)> {
    PAGES.with_borrow(|pages| {
        let page = pages.get(id)?;
        let at = position - page.origin;
        let event = cef::MouseEvent { x: f32::from(at.x).round() as i32, y: f32::from(at.y).round() as i32, modifiers: 0 };
        Some((page.browser.clone()?, event, page.held))
    })
}

fn button_type(button: MouseButton) -> Option<MouseButtonType> {
    match button {
        MouseButton::Left => Some(MouseButtonType::LEFT),
        MouseButton::Right => Some(MouseButtonType::RIGHT),
        MouseButton::Middle => Some(MouseButtonType::MIDDLE),
        _ => None,
    }
}

fn mouse_down(id: &str, event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
    let Some(kind) = button_type(event.button) else { return };
    let focus = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(id)?;
        page.held = Some(event.button);
        Some(page.focus.clone())
    });
    if let Some(focus) = focus {
        window.focus(&focus, cx);
    }
    super::clicked(id);
    let Some((browser, mut at, _)) = target(id, event.position) else { return };
    at.modifiers = input::flags(&event.modifiers, Some(event.button));
    if let Some(host) = browser.host() {
        host.set_focus(1);
        host.send_mouse_click_event(Some(&at), kind, 0, event.click_count.clamp(1, 3) as i32);
    }
}

fn mouse_up(id: &str, event: &MouseUpEvent) {
    let held = PAGES.with_borrow_mut(|pages| pages.get_mut(id).and_then(|p| p.held.take()));
    if held != Some(event.button) {
        return;
    }
    let Some(kind) = button_type(event.button) else { return };
    let Some((browser, mut at, _)) = target(id, event.position) else { return };
    at.modifiers = input::flags(&event.modifiers, None);
    if let Some(host) = browser.host() {
        host.send_mouse_click_event(Some(&at), kind, 1, event.click_count.clamp(1, 3) as i32);
    }
}

fn mouse_move(id: &str, event: &MouseMoveEvent, hovered: bool) {
    let was = PAGES.with_borrow_mut(|pages| {
        let page = pages.get_mut(id)?;
        Some(std::mem::replace(&mut page.hovered, hovered))
    });
    let Some(was) = was else { return };
    let Some((browser, mut at, held)) = target(id, event.position) else { return };
    // A held button keeps the page's (a selection, a slider), inside or out.
    if !hovered && held.is_none() && !was {
        return;
    }
    at.modifiers = input::flags(&event.modifiers, held.or(event.pressed_button));
    if let Some(host) = browser.host() {
        let leave = !hovered && held.is_none();
        host.send_mouse_move_event(Some(&at), leave as i32);
    }
}

fn wheel(id: &str, event: &ScrollWheelEvent) {
    let Some((browser, mut at, _)) = target(id, event.position) else { return };
    at.modifiers = input::flags(&event.modifiers, None);
    let (dx, dy) = match event.delta {
        ScrollDelta::Pixels(d) => (f32::from(d.x), f32::from(d.y)),
        ScrollDelta::Lines(d) => (d.x * 40., d.y * 40.),
    };
    if let Some(host) = browser.host() {
        host.send_mouse_wheel_event(Some(&at), dx.round() as i32, dy.round() as i32);
    }
}

/// Cmd shortcuts the page handles; the rest stay Herdr's.
fn shortcut(browser: &Browser, key: &str, shift: bool) -> bool {
    let frame = || browser.focused_frame().or_else(|| browser.main_frame());
    match (key, shift) {
        ("c", false) => frame().map(|f| f.copy()).is_some(),
        ("x", false) => frame().map(|f| f.cut()).is_some(),
        ("v", false) => frame().map(|f| f.paste()).is_some(),
        ("a", false) => frame().map(|f| f.select_all()).is_some(),
        ("z", false) => frame().map(|f| f.undo()).is_some(),
        ("z", true) => frame().map(|f| f.redo()).is_some(),
        ("[", false) => {
            browser.go_back();
            true
        }
        ("]", false) => {
            browser.go_forward();
            true
        }
        ("r", false) => {
            browser.reload();
            true
        }
        _ => false,
    }
}

fn key_event(event_type: KeyEventType, key: &input::Key, modifiers: u32) -> KeyEvent {
    KeyEvent {
        size: std::mem::size_of::<cef::sys::cef_key_event_t>(),
        type_: event_type,
        modifiers,
        windows_key_code: key.windows,
        native_key_code: key.mac,
        character: key.character,
        unmodified_character: key.character,
        ..Default::default()
    }
}

/// Whether the page took the key.
fn key_down(id: &str, event: &KeyDownEvent) -> bool {
    let Some(browser) = PAGES.with_borrow(|pages| pages.get(id).and_then(|p| p.browser.clone())) else { return false };
    let keystroke = &event.keystroke;
    let mods = &keystroke.modifiers;
    if mods.platform {
        return shortcut(&browser, keystroke.key.as_str(), mods.shift);
    }
    let Some(key) = input::key(&keystroke.key, keystroke.key_char.as_deref()) else { return false };
    let Some(host) = browser.host() else { return false };
    let mut flags = input::flags(mods, None);
    if event.is_held {
        flags |= input::IS_REPEAT;
    }
    host.send_key_event(Some(&key_event(KeyEventType::RAWKEYDOWN, &key, flags)));
    if key.types && !mods.control {
        host.send_key_event(Some(&key_event(KeyEventType::CHAR, &key, flags)));
    }
    true
}

fn key_up(id: &str, event: &KeyUpEvent) -> bool {
    let keystroke = &event.keystroke;
    if keystroke.modifiers.platform {
        return false;
    }
    let Some(browser) = PAGES.with_borrow(|pages| pages.get(id).and_then(|p| p.browser.clone())) else { return false };
    let Some(key) = input::key(&keystroke.key, keystroke.key_char.as_deref()) else { return false };
    let Some(host) = browser.host() else { return false };
    host.send_key_event(Some(&key_event(KeyEventType::KEYUP, &key, input::flags(&keystroke.modifiers, None))));
    true
}
