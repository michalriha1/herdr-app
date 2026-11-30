//! WKWebView inside GPUI's NSView. Main thread only, like everything AppKit.

use std::{cell::RefCell, collections::HashMap, ffi::c_void, ptr::null_mut};

use gpui::{NativeViewFrame, Window};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSResponder, NSView};
use objc2_foundation::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration,
    NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest, ns_string,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationType,
    WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::Status;

/// What KVO reports; each change republishes the status.
const OBSERVED: [&str; 5] = ["title", "URL", "loading", "canGoBack", "canGoForward"];

/// A popover or menu at least this big (in both directions) over a page hides
/// it: AppKit draws the page above everything GPUI draws.
const OCCLUSION_MIN: f32 = 24.;

pub struct Ivars {
    id: String,
}

define_class!(
    #[unsafe(super(WKWebView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HerdrWebView"]
    #[ivars = Ivars]
    pub struct HerdrWebView;

    impl HerdrWebView {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            super::clicked(&self.ivars().id);
            unsafe { msg_send![super(self), mouseDown: event] }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            super::clicked(&self.ivars().id);
            unsafe { msg_send![super(self), rightMouseDown: event] }
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            self.publish();
        }
    }

    unsafe impl NSObjectProtocol for HerdrWebView {}

    unsafe impl WKNavigationDelegate for HerdrWebView {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let policy = self.policy(action);
            handler.call((policy,));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.publish();
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.publish();
        }
    }

    unsafe impl WKUIDelegate for HerdrWebView {
        /// `target=_blank` and `window.open`: a new tab (or here, when the mod
        /// gave no `newTabMod`). Never a second web view of WebKit's making.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            if let Some(url) = action_url(action)
                && !super::open_tab(&self.ivars().id, &url, false)
            {
                load(self, &url);
            }
            None
        }
    }
);

impl HerdrWebView {
    fn new(id: &str, mtm: MainThreadMarker) -> Retained<Self> {
        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        // Sites that refuse embedded browsers (Google sign-in) look for Safari.
        unsafe { config.setApplicationNameForUserAgent(Some(ns_string!("Version/18.0 Safari/605.1.15"))) };
        let this = Self::alloc(mtm).set_ivars(Ivars { id: id.to_owned() });
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.));
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame, configuration: &*config] };
        unsafe {
            this.setNavigationDelegate(Some(ProtocolObject::from_ref(&*this)));
            this.setUIDelegate(Some(ProtocolObject::from_ref(&*this)));
            this.setAllowsBackForwardNavigationGestures(true);
            this.setAllowsMagnification(true);
            // Safari's Develop menu can inspect it.
            let _: () = msg_send![&*this, setInspectable: true];
            for key in OBSERVED {
                this.addObserver_forKeyPath_options_context(
                    &this,
                    &NSString::from_str(key),
                    NSKeyValueObservingOptions::New,
                    null_mut(),
                );
            }
        }
        this.setHidden(true);
        this
    }

    fn publish(&self) {
        let text = |s: Option<Retained<NSString>>| s.map(|s| s.to_string()).unwrap_or_default();
        let status = unsafe {
            Status {
                url: self.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(),
                title: text(self.title()),
                loading: self.isLoading(),
                can_go_back: self.canGoBack(),
                can_go_forward: self.canGoForward(),
            }
        };
        super::publish(&self.ivars().id, status);
    }

    /// Cmd- or middle-clicked links open in a background tab; schemes a web
    /// view can't show (mailto:, slack:, ...) go to the system.
    fn policy(&self, action: &WKNavigationAction) -> WKNavigationActionPolicy {
        let Some(url) = action_url(action) else { return WKNavigationActionPolicy::Allow };
        let scheme = url.split(':').next().unwrap_or_default().to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https" | "about" | "data" | "blob" | "file" | "javascript") {
            let _ = std::process::Command::new("open").arg(&url).spawn();
            return WKNavigationActionPolicy::Cancel;
        }
        let link = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
        let new_tab = unsafe { action.modifierFlags() }.contains(NSEventModifierFlags::Command)
            || unsafe { action.buttonNumber() } == 2;
        if link && new_tab && super::open_tab(&self.ivars().id, &url, true) {
            return WKNavigationActionPolicy::Cancel;
        }
        WKNavigationActionPolicy::Allow
    }
}

impl Drop for HerdrWebView {
    fn drop(&mut self) {
        for key in OBSERVED {
            unsafe { self.removeObserver_forKeyPath(self, &NSString::from_str(key)) };
        }
    }
}

fn action_url(action: &WKNavigationAction) -> Option<String> {
    let request = unsafe { action.request() };
    let url = request.URL()?;
    url.absoluteString().map(|s| s.to_string())
}

fn load(view: &WKWebView, url: &str) {
    let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        tracing::warn!("web view: not a URL: {url}");
        return;
    };
    let request = NSURLRequest::requestWithURL(&url);
    unsafe { view.loadRequest(&request) };
}

struct Placed {
    view: Retained<HerdrWebView>,
    /// GPUI's view it lives in (one per window).
    parent: *const c_void,
    /// The `url` prop it last loaded: a change loads the new one.
    requested: String,
}

thread_local! {
    static VIEWS: RefCell<HashMap<String, Placed>> = RefCell::new(HashMap::new());
}

fn gpui_view(window: &Window) -> Option<Retained<NSView>> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::AppKit(handle) => unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) },
        _ => None,
    }
}

/// From the element's prepaint: makes the view, puts it in this window, and
/// loads `url` when the prop changed.
pub fn place(id: &str, url: &str, window: &Window) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(parent) = gpui_view(window) else { return };
    let parent_ptr = Retained::as_ptr(&parent).cast::<c_void>();
    let new = VIEWS.with_borrow_mut(|views| {
        if let Some(placed) = views.get_mut(id) {
            if placed.parent != parent_ptr {
                // A second window shows this page: it moves.
                placed.view.removeFromSuperview();
                parent.addSubview(&placed.view);
                placed.parent = parent_ptr;
            }
            let reload = placed.requested != url;
            placed.requested = url.to_owned();
            return reload.then(|| placed.view.clone());
        }
        let view = HerdrWebView::new(id, mtm);
        parent.addSubview(&view);
        views.insert(id.to_owned(), Placed { view: view.clone(), parent: parent_ptr, requested: url.to_owned() });
        Some(view)
    });
    if let Some(view) = new {
        load(&view, url);
    }
}

/// See [`super::sync`].
pub fn sync(window: &mut Window, frames: &[NativeViewFrame], key: &dyn Fn(&str) -> u64) {
    let Some(parent) = gpui_view(window) else { return };
    let parent_ptr = Retained::as_ptr(&parent).cast::<c_void>();
    let height = parent.bounds().size.height;
    let flipped = parent.isFlipped();
    let views: Vec<(String, Retained<HerdrWebView>)> = VIEWS.with_borrow(|views| {
        views
            .iter()
            .filter(|(_, placed)| placed.parent == parent_ptr)
            .map(|(id, placed)| (id.clone(), placed.view.clone()))
            .collect()
    });
    let keyboard = parent.window().and_then(|w| w.firstResponder());
    for (id, view) in views {
        let frame = frames.iter().find(|f| f.id == key(&id));
        let shown = frame.filter(|f| {
            let empty = f.visible.size.width <= gpui::px(1.) || f.visible.size.height <= gpui::px(1.);
            let covered = f.occluded_by.iter().any(|c| {
                c.size.width >= gpui::px(OCCLUSION_MIN) && c.size.height >= gpui::px(OCCLUSION_MIN)
            });
            !empty && !covered
        });
        let has_keyboard = keyboard.as_ref().is_some_and(|r| inside(r, &view));
        match shown {
            Some(f) => {
                let b = f.visible;
                let (x, y, w, h) = (f32::from(b.origin.x) as f64, f32::from(b.origin.y) as f64, f32::from(b.size.width) as f64, f32::from(b.size.height) as f64);
                let y = if flipped { y } else { height - y - h };
                let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
                if view.frame() != rect {
                    tracing::debug!("web view {id}: frame {x},{y} {w}x{h} (window height {height}, flipped {flipped})");
                    view.setFrame(rect);
                }
                if view.isHidden() {
                    tracing::debug!("web view {id}: shown");
                    view.setHidden(false);
                }
                if has_keyboard && super::lost_focus(&id) {
                    give_keyboard_back(&parent);
                }
            }
            None => {
                if !view.isHidden() {
                    let why = if frame.is_some() { "covered" } else { "not on screen" };
                    tracing::debug!("web view {id}: hidden ({why}: {:?})", frame.map(|f| &f.occluded_by));
                    view.setHidden(true);
                }
                if has_keyboard {
                    give_keyboard_back(&parent);
                }
            }
        }
    }
}

/// Whether `responder` is `view` or a view inside it.
fn inside(responder: &NSResponder, view: &NSView) -> bool {
    let is_view: bool = unsafe { msg_send![responder, isKindOfClass: NSView::class()] };
    is_view && unsafe { msg_send![responder, isDescendantOf: view] }
}

fn give_keyboard_back(parent: &NSView) {
    if let Some(window) = parent.window() {
        window.makeFirstResponder(Some(parent));
    }
}

pub fn go(id: &str, action: &str, url: Option<&str>) -> Result<(), String> {
    let view = VIEWS
        .with_borrow(|views| views.get(id).map(|p| p.view.clone()))
        .ok_or_else(|| format!("no web view `{id}`"))?;
    unsafe {
        match action {
            "back" => drop(view.goBack()),
            "forward" => drop(view.goForward()),
            "reload" => drop(view.reload()),
            "stop" => view.stopLoading(),
            "load" => load(&view, url.ok_or("load needs a url")?),
            "focus" => {
                if let Some(window) = view.window() {
                    window.makeFirstResponder(Some(&view));
                }
            }
            other => return Err(format!("unknown web view action `{other}`")),
        }
    }
    Ok(())
}

pub fn close(id: &str) {
    if let Some(placed) = VIEWS.with_borrow_mut(|views| views.remove(id)) {
        unsafe {
            placed.view.stopLoading();
            placed.view.setNavigationDelegate(None);
            placed.view.setUIDelegate(None);
        }
        if let Some(window) = placed.view.window()
            && let Some(responder) = window.firstResponder()
            && inside(&responder, &placed.view)
            && let Some(parent) = unsafe { placed.view.superview() }
        {
            window.makeFirstResponder(Some(&parent));
        }
        placed.view.removeFromSuperview();
    }
}
