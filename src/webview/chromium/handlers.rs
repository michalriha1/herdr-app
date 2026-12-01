//! CEF's callbacks. They run on the main thread inside `do_message_loop_work`
//! (or a call into CEF) and only touch their page's [`View`] and the event
//! queue; the pump hands the rest to GPUI afterwards.

use std::{cell::RefCell, rc::Rc};

use cef::*;
use gpui::CursorStyle;

use super::{Event, READY, emit, gpu::Frames};
use crate::webview::Status;

/// What a page's handlers and its element share.
pub struct View {
    pub id: String,
    /// CSS px.
    pub width: i32,
    pub height: i32,
    pub scale: f32,
    pub page: Frames,
    pub popup: Frames,
    /// Where an open `<select>` sits (CSS px), while it is open.
    pub popup_rect: Option<Rect>,
    pub cursor: CursorStyle,
    pub status: Status,
    pub status_changed: bool,
    /// Something to draw since the element last drew.
    pub repaint: bool,
    pub closed: bool,
    /// Frames painted, for the log.
    pub frames: u64,
}

impl View {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            width: 0,
            height: 0,
            scale: 2.0,
            page: Frames::default(),
            popup: Frames::default(),
            popup_rect: None,
            cursor: CursorStyle::Arrow,
            status: Status::default(),
            status_changed: false,
            repaint: false,
            closed: false,
            frames: 0,
        }
    }
}

pub type Shared = Rc<RefCell<View>>;

// ---- App ----

#[derive(Clone)]
pub struct HerdrApp;

wrap_app! {
    pub struct AppBuilder {
        app: HerdrApp,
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
            Some(ProcessHandlerBuilder::new(HerdrApp))
        }
    }
}

wrap_browser_process_handler! {
    pub struct ProcessHandlerBuilder {
        app: HerdrApp,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            READY.set(true);
        }

        // Any thread.
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            super::schedule(delay_ms);
        }
    }
}

pub fn app() -> App {
    AppBuilder::new(HerdrApp)
}

// ---- Page handlers ----

wrap_render_handler! {
    pub struct RenderBuilder {
        view: Shared,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let view = self.view.borrow();
                *rect = Rect { x: 0, y: 0, width: view.width.max(1), height: view.height.max(1) };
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
                view.popup_rect = None;
                view.popup.clear();
                view.repaint = true;
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let mut view = self.view.borrow_mut();
            view.popup_rect = rect.cloned();
            view.repaint = true;
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let Some(info) = info else { return };
            let mut view = self.view.borrow_mut();
            let frames = if type_ == PaintElementType::POPUP { &mut view.popup } else { &mut view.page };
            let copied = frames.copy_surface(info.shared_texture_io_surface);
            if copied {
                view.repaint = true;
            }
            view.frames += 1;
            if view.frames == 1 || view.frames % 300 == 0 {
                tracing::debug!("chromium {}: GPU frame {} (copied: {copied}, format {:?})", view.id, view.frames, info.format);
            }
        }

        // Without GPU frames (shared textures off or unavailable).
        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            if buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            // SAFETY: CEF hands a width*height BGRA buffer valid for this call.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, (width * height * 4) as usize) };
            let mut view = self.view.borrow_mut();
            let frames = if type_ == PaintElementType::POPUP { &mut view.popup } else { &mut view.page };
            if frames.copy_pixels(pixels, width as usize, height as usize) {
                view.repaint = true;
            }
            view.frames += 1;
            if view.frames == 1 || view.frames % 300 == 0 {
                tracing::debug!("chromium {}: software frame {} ({width}x{height})", view.id, view.frames);
            }
        }

        fn start_dragging(
            &self,
            _browser: Option<&mut Browser>,
            drag_data: Option<&mut DragData>,
            _allowed_ops: DragOperationsMask,
            _x: ::std::os::raw::c_int,
            _y: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            // Not a system drag: Herdr's own, so a release over the sidebar
            // (a `url_drop` target) opens the link as a tab.
            if let Some(data) = drag_data {
                let url = CefString::from(&data.link_url()).to_string();
                let title = CefString::from(&data.link_title()).to_string();
                let text = CefString::from(&data.fragment_text()).to_string();
                if data.is_link() == 1 && !url.is_empty() {
                    emit(Event::Drag { urls: vec![url], text: Some(title).filter(|t| !t.is_empty()) });
                } else if !text.is_empty() {
                    emit(Event::Drag { urls: Vec::new(), text: Some(text) });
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
                let mut view = self.view.borrow_mut();
                view.status.url = url.map(|u| u.to_string()).unwrap_or_default();
                view.status_changed = true;
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let mut view = self.view.borrow_mut();
            view.status.title = title.map(|t| t.to_string()).unwrap_or_default();
            view.status_changed = true;
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: *mut u8,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> ::std::os::raw::c_int {
            let cursor = match type_ {
                t if t == CursorType::HAND => CursorStyle::PointingHand,
                t if t == CursorType::IBEAM => CursorStyle::IBeam,
                t if t == CursorType::VERTICALTEXT => CursorStyle::IBeamCursorForVerticalLayout,
                t if t == CursorType::CROSS => CursorStyle::Crosshair,
                t if t == CursorType::EASTWESTRESIZE || t == CursorType::COLUMNRESIZE => CursorStyle::ResizeLeftRight,
                t if t == CursorType::NORTHSOUTHRESIZE || t == CursorType::ROWRESIZE => CursorStyle::ResizeUpDown,
                t if t == CursorType::GRAB => CursorStyle::OpenHand,
                t if t == CursorType::GRABBING => CursorStyle::ClosedHand,
                t if t == CursorType::NOTALLOWED || t == CursorType::NODROP => CursorStyle::OperationNotAllowed,
                _ => CursorStyle::Arrow,
            };
            let mut view = self.view.borrow_mut();
            if view.cursor != cursor {
                view.cursor = cursor;
                view.repaint = true;
            }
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
            let mut view = self.view.borrow_mut();
            view.status.loading = is_loading == 1;
            view.status.can_go_back = can_go_back == 1;
            view.status.can_go_forward = can_go_forward == 1;
            view.status_changed = true;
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
            // New windows (target=_blank, Cmd- and middle-click) become tabs.
            let url = target_url.map(|u| u.to_string()).unwrap_or_default();
            let background = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB;
            let id = self.view.borrow().id.clone();
            emit(Event::Open { id, url, background });
            1
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.view.borrow_mut().closed = true;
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

pub fn client(view: &Shared) -> Client {
    ClientBuilder::new(
        RenderBuilder::new(view.clone()),
        DisplayBuilder::new(view.clone()),
        LoadBuilder::new(view.clone()),
        LifeSpanBuilder::new(view.clone()),
        MenuBuilder::new(view.clone()),
    )
}
