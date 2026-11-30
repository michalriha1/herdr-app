//! Browsers, their CEF handlers, and the commands the mod sends them.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use cef::*;
use serde_json::{Value, json};

use crate::{
    emit,
    frames::{Encoder, Job, STRIPS, Strip, forget},
    input,
};

/// One page's view: its size and the pixels CEF last painted.
#[derive(Default)]
pub struct View {
    id: String,
    /// CSS px.
    width: i32,
    height: i32,
    scale: f32,
    /// Device pixels, BGRA.
    page: Option<(Vec<u8>, i32, i32)>,
    /// An open `<select>` or similar, painted separately, and where it sits (CSS px).
    popup: Option<(Vec<u8>, i32, i32)>,
    popup_rect: Option<Rect>,
    /// Painted since the last frame was sent.
    dirty: bool,
    /// Device-px rows repainted since then; None with `dirty` means all.
    rows: Option<(i32, i32)>,
    /// The device size of the last frame sent: another size resends everything.
    sent: (i32, i32),
    seq: u64,
}

impl View {
    /// Marks device rows `y0..y1` repainted.
    fn touch(&mut self, y0: i32, y1: i32) {
        if self.dirty && self.rows.is_none() {
            return;
        }
        self.rows = Some(match self.rows {
            Some((a, b)) if self.dirty => (a.min(y0), b.max(y1)),
            _ => (y0, y1),
        });
        self.dirty = true;
    }

    fn touch_all(&mut self) {
        self.dirty = true;
        self.rows = None;
    }

    fn touch_popup(&mut self) {
        if let Some(rect) = self.popup_rect.clone() {
            let s = self.scale;
            self.touch((rect.y as f32 * s) as i32 - 1, ((rect.y + rect.height) as f32 * s) as i32 + 1);
        }
    }
}

type Shared = Rc<RefCell<View>>;

thread_local! {
    static VIEWS: RefCell<HashMap<String, (Shared, Browser)>> = RefCell::new(HashMap::new());
    static READY: RefCell<bool> = const { RefCell::new(false) };
    /// Opens that arrived before CEF finished starting.
    static WAITING: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

// ---- App ----

#[derive(Clone)]
pub struct HostApp;

wrap_app! {
    pub struct AppBuilder {
        app: HostApp,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefStringUtf16>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(command_line) = command_line else { return };
            // No Keychain prompt for "Chromium Safe Storage".
            command_line.append_switch(Some(&"use-mock-keychain".into()));
            command_line.append_switch(Some(&"noerrdialogs".into()));
            command_line.append_switch(Some(&"hide-crash-restore-bubble".into()));
            command_line.append_switch(Some(&"disable-session-crashed-bubble".into()));
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(ProcessHandlerBuilder::new(HostApp))
        }
    }
}

wrap_browser_process_handler! {
    pub struct ProcessHandlerBuilder {
        app: HostApp,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            READY.with_borrow_mut(|ready| *ready = true);
        }
    }
}

pub fn app() -> App {
    AppBuilder::new(HostApp)
}

// ---- Handlers ----

wrap_render_handler! {
    pub struct RenderBuilder {
        view: Shared,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let view = self.view.borrow();
                rect.x = 0;
                rect.y = 0;
                rect.width = view.width.max(1);
                rect.height = view.height.max(1);
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> ::std::os::raw::c_int {
            let Some(info) = info else { return 0 };
            let view = self.view.borrow();
            info.device_scale_factor = view.scale;
            info.rect = Rect { x: 0, y: 0, width: view.width.max(1), height: view.height.max(1) };
            info.available_rect = info.rect.clone();
            1
        }

        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
            if show == 0 {
                let mut view = self.view.borrow_mut();
                view.touch_popup();
                view.popup = None;
                view.popup_rect = None;
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let mut view = self.view.borrow_mut();
            view.touch_popup();
            view.popup_rect = rect.cloned();
            view.touch_popup();
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            if buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let len = (width * height * 4) as usize;
            // SAFETY: CEF hands a width*height BGRA buffer valid for this call.
            let source = unsafe { std::slice::from_raw_parts(buffer, len) };
            let mut view = self.view.borrow_mut();
            if type_ == PaintElementType::POPUP {
                view.popup = Some((source.to_vec(), width, height));
                view.touch_popup();
                return;
            }
            let same_size = view.page.as_ref().is_some_and(|(_, w, h)| *w == width && *h == height);
            if !same_size {
                view.page = Some((source.to_vec(), width, height));
                view.touch_all();
                return;
            }
            // Copy only the repainted rows. CEF's dirty rects are in view
            // (CSS) px; take the scaled and unscaled spans both, to be safe.
            let s = view.scale;
            let mut span: Option<(i32, i32)> = None;
            for r in dirty_rects.unwrap_or_default() {
                let a = r.y.min((r.y as f32 * s) as i32);
                let b = (r.y + r.height).max(((r.y + r.height) as f32 * s).ceil() as i32);
                span = Some(match span { Some((x, y)) => (x.min(a), y.max(b)), None => (a, b) });
            }
            let (y0, y1) = span.map(|(a, b)| (a.clamp(0, height), b.clamp(0, height))).unwrap_or((0, height));
            if let Some((page, _, _)) = view.page.as_mut() {
                let row = (width * 4) as usize;
                let (a, b) = (y0 as usize * row, y1 as usize * row);
                page[a..b].copy_from_slice(&source[a..b]);
            }
            view.touch(y0, y1);
        }

        fn start_dragging(
            &self,
            _browser: Option<&mut Browser>,
            drag_data: Option<&mut DragData>,
            _allowed_ops: DragOperationsMask,
            x: ::std::os::raw::c_int,
            y: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            // The mod can't start a system drag; it finishes this one itself
            // (a release over the sidebar opens the link as a tab).
            if let Some(data) = drag_data {
                let url = CefString::from(&data.link_url()).to_string();
                let title = CefString::from(&data.link_title()).to_string();
                let text = CefString::from(&data.fragment_text()).to_string();
                let id = self.view.borrow().id.clone();
                if data.is_link() == 1 && !url.is_empty() {
                    emit(&id, json!({ "ev": "drag", "url": url, "title": title, "x": x, "y": y }));
                } else if !text.is_empty() {
                    emit(&id, json!({ "ev": "drag", "text": text, "x": x, "y": y }));
                }
            }
            0
        }
    }
}

wrap_display_handler! {
    pub struct DisplayBuilder {
        view: Shared,
    }

    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if frame.is_some_and(|f| f.is_main() == 1) {
                let id = self.view.borrow().id.clone();
                emit(&id, json!({ "ev": "state", "url": url.map(|u| u.to_string()).unwrap_or_default() }));
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let id = self.view.borrow().id.clone();
            emit(&id, json!({ "ev": "state", "title": title.map(|t| t.to_string()).unwrap_or_default() }));
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: *mut u8,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> ::std::os::raw::c_int {
            let kind = match type_ {
                t if t == CursorType::HAND => "pointer",
                t if t == CursorType::IBEAM || t == CursorType::VERTICALTEXT => "text",
                t if t == CursorType::CROSS => "crosshair",
                t if t == CursorType::EASTWESTRESIZE || t == CursorType::COLUMNRESIZE => "ew-resize",
                t if t == CursorType::NORTHSOUTHRESIZE || t == CursorType::ROWRESIZE => "ns-resize",
                t if t == CursorType::GRAB => "grab",
                t if t == CursorType::GRABBING => "grabbing",
                t if t == CursorType::NOTALLOWED || t == CursorType::NODROP => "not-allowed",
                _ => "default",
            };
            let id = self.view.borrow().id.clone();
            emit(&id, json!({ "ev": "cursor", "kind": kind }));
            1
        }
    }
}

wrap_load_handler! {
    pub struct LoadBuilder {
        view: Shared,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            let id = self.view.borrow().id.clone();
            emit(&id, json!({ "ev": "state", "loading": is_loading == 1, "canGoBack": can_go_back == 1, "canGoForward": can_go_forward == 1 }));
        }
    }
}

wrap_life_span_handler! {
    pub struct LifeSpanBuilder {
        view: Shared,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            // New windows become Herdr tabs; the mod decides.
            let url = target_url.map(|u| u.to_string()).unwrap_or_default();
            let background = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB;
            let id = self.view.borrow().id.clone();
            emit(&id, json!({ "ev": "open", "url": url, "background": background }));
            1
        }
    }
}

wrap_context_menu_handler! {
    pub struct MenuBuilder {
        view: Shared,
    }

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            // An off-screen page has nowhere to show a native menu.
            if let Some(model) = model {
                model.clear();
            }
        }
    }
}

wrap_client! {
    pub struct ClientBuilder {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        life: LifeSpanHandler,
        menu: ContextMenuHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.menu.clone())
        }
    }
}

// ---- Commands ----

fn num(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

fn with_browser(id: &str, f: impl FnOnce(&Browser, &Shared)) -> bool {
    let found = VIEWS.with_borrow(|views| views.get(id).map(|(view, browser)| (view.clone(), browser.clone())));
    match found {
        Some((view, browser)) => {
            f(&browser, &view);
            true
        }
        None => false,
    }
}

fn open(command: &Value) {
    let Some(id) = command["id"].as_str() else { return };
    let width = num(command, "width").max(1.0) as i32;
    let height = num(command, "height").max(1.0) as i32;
    let scale = (num(command, "scale") as f32).clamp(1.0, 4.0);
    if with_browser(id, |browser, view| {
        resize(browser, view, width, height, scale);
        // A reopened page (the mod reloaded): send its current picture again.
        view.borrow_mut().sent = (0, 0);
        view.borrow_mut().touch_all();
        if let Some(host) = browser.host() {
            host.invalidate(PaintElementType::VIEW);
        }
    }) {
        return;
    }
    let view: Shared = Rc::new(RefCell::new(View { id: id.to_owned(), width, height, scale, ..Default::default() }));
    let mut client = ClientBuilder::new(
        RenderBuilder::new(view.clone()),
        DisplayBuilder::new(view.clone()),
        LoadBuilder::new(view.clone()),
        LifeSpanBuilder::new(view.clone()),
        MenuBuilder::new(view.clone()),
    );
    let window_info = WindowInfo { windowless_rendering_enabled: 1, ..Default::default() };
    let settings = BrowserSettings { windowless_frame_rate: 60, ..Default::default() };
    let url = CefString::from(command["url"].as_str().unwrap_or("about:blank"));
    match browser_host_create_browser_sync(Some(&window_info), Some(&mut client), Some(&url), Some(&settings), None, None) {
        Some(browser) => {
            VIEWS.with_borrow_mut(|views| views.insert(id.to_owned(), (view, browser)));
        }
        None => emit(id, json!({ "ev": "error", "message": "CEF could not create the page" })),
    }
}

fn resize(browser: &Browser, view: &Shared, width: i32, height: i32, scale: f32) {
    let (changed, rescaled) = {
        let mut v = view.borrow_mut();
        let changed = v.width != width || v.height != height || v.scale != scale;
        let rescaled = v.scale != scale;
        v.width = width;
        v.height = height;
        v.scale = scale;
        (changed, rescaled)
    };
    if let Some(host) = browser.host() {
        if rescaled {
            host.notify_screen_info_changed();
        }
        if changed {
            host.was_resized();
        }
    }
}

/// Runs one command from the mod; returns a reply for commands that have one.
pub fn handle(command: &Value, _encoder: &Encoder) -> Option<Value> {
    let op = command["op"].as_str().unwrap_or_default();
    let id = command["id"].as_str().unwrap_or_default();
    if op == "open" {
        if READY.with_borrow(|ready| *ready) {
            open(command);
        } else {
            WAITING.with_borrow_mut(|waiting| waiting.push(command.clone()));
        }
        return None;
    }
    if op == "close" {
        close(id);
        return None;
    }
    let found = with_browser(id, |browser, view| {
        let host = browser.host();
        let mods = input::modifiers(command);
        let at = || MouseEvent { x: num(command, "x") as i32, y: num(command, "y") as i32, modifiers: mods };
        match op {
            "resize" => resize(
                browser,
                view,
                num(command, "width").max(1.0) as i32,
                num(command, "height").max(1.0) as i32,
                (num(command, "scale") as f32).clamp(1.0, 4.0),
            ),
            "hidden" => {
                if let Some(host) = &host {
                    host.was_hidden(command["hidden"].as_bool().unwrap_or(false) as i32);
                }
            }
            "focus" => {
                if let Some(host) = &host {
                    host.set_focus(command["on"].as_bool().unwrap_or(true) as i32);
                }
            }
            "mouse" => {
                let Some(host) = &host else { return };
                match command["kind"].as_str() {
                    Some("move") => host.send_mouse_move_event(Some(&at()), 0),
                    Some("leave") => host.send_mouse_move_event(Some(&at()), 1),
                    Some(kind @ ("down" | "up")) => {
                        let button = match command["button"].as_str() {
                            Some("right") => MouseButtonType::RIGHT,
                            Some("middle") => MouseButtonType::MIDDLE,
                            _ => MouseButtonType::LEFT,
                        };
                        let clicks = command["clicks"].as_i64().unwrap_or(1).clamp(1, 3) as i32;
                        host.send_mouse_click_event(Some(&at()), button, (kind == "up") as i32, clicks);
                    }
                    _ => {}
                }
            }
            "wheel" => {
                if let Some(host) = &host {
                    host.send_mouse_wheel_event(Some(&at()), num(command, "dx") as i32, num(command, "dy") as i32);
                }
            }
            "key" => {
                let Some(host) = &host else { return };
                let Some(key) = input::key(command["key"].as_str().unwrap_or_default(), command["char"].as_str()) else {
                    return;
                };
                let mut modifiers = mods;
                if command["repeat"].as_bool().unwrap_or(false) {
                    modifiers |= input::IS_REPEAT;
                }
                let event = |type_: KeyEventType| KeyEvent {
                    size: std::mem::size_of::<sys::cef_key_event_t>(),
                    type_,
                    modifiers,
                    windows_key_code: key.windows,
                    native_key_code: key.mac,
                    character: key.character,
                    unmodified_character: key.character,
                    ..Default::default()
                };
                if command["kind"] == "up" {
                    host.send_key_event(Some(&event(KeyEventType::KEYUP)));
                } else {
                    host.send_key_event(Some(&event(KeyEventType::RAWKEYDOWN)));
                    let command_key = modifiers & (input::COMMAND | input::CONTROL) != 0;
                    if key.types && !command_key {
                        host.send_key_event(Some(&event(KeyEventType::CHAR)));
                    }
                }
            }
            "text" => {
                if let (Some(host), Some(text)) = (&host, command["text"].as_str()) {
                    host.ime_commit_text(Some(&CefString::from(text)), None, 0);
                }
            }
            "edit" => {
                if let Some(frame) = browser.focused_frame().or_else(|| browser.main_frame()) {
                    match command["action"].as_str() {
                        Some("copy") => frame.copy(),
                        Some("cut") => frame.cut(),
                        Some("paste") => frame.paste(),
                        Some("selectAll") => frame.select_all(),
                        Some("undo") => frame.undo(),
                        Some("redo") => frame.redo(),
                        _ => {}
                    }
                }
            }
            "nav" => match command["action"].as_str() {
                Some("back") => browser.go_back(),
                Some("forward") => browser.go_forward(),
                Some("reload") => browser.reload(),
                Some("stop") => browser.stop_load(),
                Some("load") => {
                    if let (Some(frame), Some(url)) = (browser.main_frame(), command["url"].as_str()) {
                        frame.load_url(Some(&CefString::from(url)));
                    }
                }
                _ => {}
            },
            "zoom" => {
                if let Some(host) = &host {
                    host.set_zoom_level(num(command, "level"));
                }
            }
            "drag-end" => {
                if let Some(host) = &host {
                    host.drag_source_system_drag_ended();
                }
            }
            _ => {}
        }
    });
    (!found && !id.is_empty()).then(|| json!({ "ev": "error", "id": id, "message": format!("no page `{id}`") }))
}

/// Sends each page's repainted strips to the encoder when it has none in flight.
pub fn flush_frames(encoder: &Encoder) {
    if READY.with_borrow(|ready| *ready) {
        for command in WAITING.with_borrow_mut(std::mem::take) {
            open(&command);
        }
    }
    VIEWS.with_borrow(|views| {
        for (id, (view, _)) in views {
            if encoder.busy(id) {
                continue;
            }
            let mut v = view.borrow_mut();
            if !v.dirty {
                continue;
            }
            let Some((page, width, height)) = v.page.as_ref() else { continue };
            let (width, height) = (*width, *height);
            let full = v.sent != (width, height);
            let (y0, y1) = if full { (0, height) } else { v.rows.unwrap_or((0, height)) };
            let row = (width * 4) as usize;
            let popup = match (v.popup.as_ref(), v.popup_rect.as_ref()) {
                (Some(p), Some(r)) => Some((p, (r.x as f32 * v.scale) as i32, (r.y as f32 * v.scale) as i32)),
                _ => None,
            };
            let mut strips = Vec::new();
            for index in 0..STRIPS {
                let top = height * index as i32 / STRIPS as i32;
                let bottom = height * (index as i32 + 1) / STRIPS as i32;
                if bottom <= top || bottom <= y0 || top >= y1 {
                    continue;
                }
                let mut bgra = page[top as usize * row..bottom as usize * row].to_vec();
                if let Some(((pixels, pw, ph), px, py)) = popup {
                    blit(&mut bgra, width, bottom - top, pixels, *pw, *ph, px, py - top);
                }
                strips.push(Strip { index, y: top, height: bottom - top, bgra });
            }
            v.dirty = false;
            v.rows = None;
            v.sent = (width, height);
            if strips.is_empty() {
                continue;
            }
            v.seq += 1;
            encoder.submit(Job { id: id.clone(), seq: v.seq, width: width as u32, height: height as u32, scale: v.scale, full, strips });
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn blit(dst: &mut [u8], dw: i32, dh: i32, src: &[u8], sw: i32, sh: i32, x: i32, y: i32) {
    for row in 0..sh {
        let dy = y + row;
        if dy < 0 || dy >= dh {
            continue;
        }
        let x0 = x.max(0);
        let x1 = (x + sw).min(dw);
        if x0 >= x1 {
            continue;
        }
        let s = ((row * sw + (x0 - x)) * 4) as usize;
        let d = ((dy * dw + x0) * 4) as usize;
        let n = ((x1 - x0) * 4) as usize;
        dst[d..d + n].copy_from_slice(&src[s..s + n]);
    }
}

pub fn close(id: &str) {
    if let Some((_, browser)) = VIEWS.with_borrow_mut(|views| views.remove(id))
        && let Some(host) = browser.host()
    {
        host.close_browser(1);
    }
    if let Some(dir) = crate::frames_dir() {
        forget(&dir, id);
    }
}

pub fn close_all() {
    let ids: Vec<String> = VIEWS.with_borrow(|views| views.keys().cloned().collect());
    for id in ids {
        close(&id);
    }
}
