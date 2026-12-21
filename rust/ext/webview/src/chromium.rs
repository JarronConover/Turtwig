/*! The `chromium` engine: Chromium Embedded Framework (the `cef` crate), each page a native child view of the
window's content view placed over the node's bounds, as `webkit` does. CEF runs inside a.box's own run loop
(external message pump); its helper processes are this same executable, bundled as
`Contents/Frameworks/AgentBox Helper*.app` beside `Chromium Embedded Framework.framework` (bundle.sh --chromium).
Cookies and site data live in `~/Library/Application Support/a.box/chromium`. */

use super::{eval_wrapper, page_took_keyboard, send, Go, Msg, NavState, Rect, Reply, WebBackend};
use cef::*;
use gpui_kit::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel, ClassType, Message};
use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;

const HELPER: &str = "AgentBox Helper";

thread_local! {
    /** Navigation state per page key, kept by CEF's handlers. */
    static NAV: RefCell<HashMap<String, NavState>> = RefCell::new(HashMap::new());
    /** Browsers by key, once CEF made them. */
    static BROWSERS: RefCell<HashMap<String, Browser>> = RefCell::new(HashMap::new());
    /** Pending `webview.eval` replies by DevTools message id. */
    static EVALS: RefCell<HashMap<i32, Reply>> = RefCell::new(HashMap::new());
    static NEXT_EVAL: Cell<i32> = const { Cell::new(1) };
    static PUMPING: Cell<bool> = const { Cell::new(false) };
    static READY: Cell<bool> = const { Cell::new(false) };
}

/** The bundle's Frameworks folder (where the framework and helpers are), when this runs from one. */
fn frameworks_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("../Frameworks").canonicalize().ok()?;
    dir.join("Chromium Embedded Framework.framework/Chromium Embedded Framework").exists().then_some(dir)
}

/** For `main`: a CEF helper process (renderer, GPU, network...) runs here and never reaches the app. */
pub fn run_helper_if_asked() {
    if !std::env::args().any(|a| a.starts_with("--type=")) {
        return;
    }
    let exe = std::env::current_exe().expect("helper path");
    let loader = library_loader::LibraryLoader::new(&exe, true);
    if !loader.load() {
        std::process::exit(1);
    }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = args::Args::new();
    let code = execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut());
    std::process::exit(code.max(0));
}

// CEF's pump: it asks for work on its own schedule; the work runs on the main queue.
extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

extern "C" fn pump_now(_: *mut c_void) {
    if PUMPING.with(|p| p.replace(true)) {
        return;
    }
    do_message_loop_work();
    PUMPING.with(|p| p.set(false));
    create_waiting();
}

fn schedule_pump(delay_ms: i64) {
    unsafe {
        let when = dispatch_time(0, delay_ms.max(0) * 1_000_000);
        dispatch_after_f(when, std::ptr::addr_of!(_dispatch_main_q), std::ptr::null_mut(), pump_now);
    }
}

wrap_app! {
    struct BoxApp;

    impl App {
        fn on_before_command_line_processing(&self, _process_type: Option<&CefString>, command_line: Option<&mut CommandLine>) {
            let Some(cl) = command_line else { return };
            // No Keychain prompt for Chromium's cookie key (it would ask on first use), no component updates.
            for s in ["use-mock-keychain", "disable-component-update"] {
                cl.append_switch(Some(&CefString::from(s)));
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(BoxProcessHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct BoxProcessHandler;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            READY.with(|r| r.set(true));
            schedule_pump(0);
        }

        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            schedule_pump(delay_ms);
        }
    }
}

wrap_client! {
    struct BoxClient {
        key: String,
    }

    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(BoxDisplay::new(self.key.clone()))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(BoxLoad::new(self.key.clone()))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(BoxLifeSpan::new(self.key.clone()))
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(BoxFocus::new(self.key.clone()))
        }
    }
}

fn nav_update(key: &str, f: impl FnOnce(&mut NavState)) {
    NAV.with(|n| f(n.borrow_mut().entry(key.to_string()).or_default()));
    send(Msg::Nav(key.to_string()));
}

wrap_display_handler! {
    struct BoxDisplay {
        key: String,
    }

    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let url = url.map(|u| u.to_string()).unwrap_or_default();
                nav_update(&self.key, |n| n.url = url);
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let title = title.map(|t| t.to_string()).unwrap_or_default();
            nav_update(&self.key, |n| n.title = title);
        }

        fn on_loading_progress_change(&self, _browser: Option<&mut Browser>, progress: f64) {
            nav_update(&self.key, |n| n.progress = progress);
        }
    }
}

wrap_load_handler! {
    struct BoxLoad {
        key: String,
    }

    impl LoadHandler {
        fn on_loading_state_change(&self, _browser: Option<&mut Browser>, is_loading: i32, can_go_back: i32, can_go_forward: i32) {
            nav_update(&self.key, |n| {
                n.loading = is_loading != 0;
                n.can_back = can_go_back != 0;
                n.can_forward = can_go_forward != 0;
            });
        }
    }
}

wrap_life_span_handler! {
    struct BoxLifeSpan {
        key: String,
    }

    impl LifeSpanHandler {
        #[allow(clippy::too_many_arguments)]
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            // target=_blank and window.open: the app decides (a browser opens a tab); no popup here.
            let url = target_url.map(|u| u.to_string()).unwrap_or_default();
            if !url.is_empty() {
                send(Msg::Open { key: self.key.clone(), url });
            }
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                BROWSERS.with(|m| m.borrow_mut().insert(self.key.clone(), b.clone()));
                let reg = b.host().and_then(|h| h.add_dev_tools_message_observer(Some(&mut EvalObserver::new())));
                // A load asked for while CEF was making the browser goes there now.
                let late = with_page(&self.key, |p| {
                    p._devtools = reg;
                    (p.url != p.created_url && !p.url.is_empty()).then(|| p.url.clone())
                })
                .flatten();
                if let (Some(url), Some(f)) = (late, b.main_frame()) {
                    f.load_url(Some(&CefString::from(url.as_str())));
                }
            }
        }

        // Without this CEF closes the browser by asking a.box's own window to close (performClose:).
        fn do_close(&self, _browser: Option<&mut Browser>) -> i32 {
            1
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            BROWSERS.with(|m| m.borrow_mut().remove(&self.key));
            NAV.with(|n| n.borrow_mut().remove(&self.key));
        }
    }
}

wrap_focus_handler! {
    struct BoxFocus {
        key: String,
    }

    impl FocusHandler {
        fn on_got_focus(&self, _browser: Option<&mut Browser>) {
            page_took_keyboard(&self.key);
        }
    }
}

wrap_dev_tools_message_observer! {
    struct EvalObserver;

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, message_id: i32, success: i32, result: Option<&[u8]>) {
            let Some(reply) = EVALS.with(|e| e.borrow_mut().remove(&message_id)) else { return };
            let body: Value = result.and_then(|r| serde_json::from_slice(r).ok()).unwrap_or(Value::Null);
            let (result, error) = if success == 0 {
                (Value::Null, Some(body["message"].as_str().unwrap_or("eval failed").to_string()))
            } else if let Some(ex) = body.get("exceptionDetails") {
                (Value::Null, Some(ex["exception"]["description"].as_str().or(ex["text"].as_str()).unwrap_or("exception").to_string()))
            } else {
                let text = body["result"]["value"].as_str().unwrap_or("null");
                (serde_json::from_str(text).unwrap_or(Value::Null), None)
            };
            send(Msg::Eval { reply, result, error });
        }
    }
}

/** A page: where it should be and whether it's shown, applied once CEF has made its view. */
struct CefPage {
    url: String,
    rect: Rect,
    visible: bool,
    radius: f64,
    content: Retained<NSView>,
    gpui: Retained<NSView>,
    requested: bool,
    /** The url the browser was made with (`url` moves on if a load comes before CEF has made it). */
    created_url: String,
    _devtools: Option<Registration>,
}

impl CefPage {
    fn view(&self, key: &str) -> Option<Retained<NSView>> {
        let host = BROWSERS.with(|m| m.borrow().get(key).and_then(|b| b.host()))?;
        let v = host.window_handle() as *mut NSView;
        unsafe { v.as_ref() }.map(|v| v.retain())
    }

    /** Applies placement, radius and visibility to CEF's view. */
    fn apply(&self, key: &str) {
        let Some(view) = self.view(key) else { return };
        let r = self.rect;
        let g = self.gpui.frame();
        view.setFrame(NSRect::new(NSPoint::new(g.origin.x + r.x, g.origin.y + g.size.height - r.y - r.h), NSSize::new(r.w.max(1.), r.h.max(1.))));
        view.setHidden(!self.visible);
        unsafe {
            view.setWantsLayer(true);
            let layer: *mut AnyObject = msg_send![&*view, layer];
            if let Some(layer) = layer.as_ref() {
                let _: () = msg_send![layer, setCornerRadius: self.radius];
                let _: () = msg_send![layer, setMasksToBounds: self.radius > 0.];
            }
        }
        if let Some(host) = BROWSERS.with(|m| m.borrow().get(key).and_then(|b| b.host())) {
            host.was_hidden((!self.visible) as i32);
            host.was_resized();
        }
    }

}

thread_local! {
    static PAGES: RefCell<HashMap<String, CefPage>> = RefCell::new(HashMap::new());
}

fn with_page<R>(key: &str, f: impl FnOnce(&mut CefPage) -> R) -> Option<R> {
    let r = PAGES.with(|p| p.borrow_mut().get_mut(key).map(f));
    if r.is_some() {
        PAGES.with(|p| {
            if let Some(page) = p.borrow().get(key) {
                page.apply(key);
            }
        });
    }
    r
}

/** Makes the browsers asked for before CEF was ready. */
fn create_waiting() {
    if !READY.with(|r| r.get()) {
        return;
    }
    let keys: Vec<String> = PAGES.with(|p| p.borrow().iter().filter(|(_, x)| !x.requested).map(|(k, _)| k.clone()).collect());
    for key in keys {
        PAGES.with(|p| {
            let mut p = p.borrow_mut();
            let Some(page) = p.get_mut(&key) else { return };
            page.requested = true;
            page.created_url = page.url.clone();
            let r = page.rect;
            let g = page.gpui.frame();
            let info = WindowInfo {
                bounds: cef::Rect { x: (g.origin.x + r.x) as i32, y: (g.origin.y + g.size.height - r.y - r.h) as i32, width: r.w.max(1.) as i32, height: r.h.max(1.) as i32 },
                parent_view: Retained::as_ptr(&page.content) as *const NSView as *mut c_void,
                hidden: (!page.visible) as i32,
                runtime_style: RuntimeStyle::ALLOY,
                ..Default::default()
            };
            let mut client = BoxClient::new(key.clone());
            let url = CefString::from(if page.url.is_empty() { "about:blank" } else { page.url.as_str() });
            let settings = BrowserSettings::default();
            browser_host_create_browser(Some(&info), Some(&mut client), Some(&url), Some(&settings), None, None);
        });
    }
}

/** GPUI's NSApplication must answer CEF's event-handling questions (CrAppControlProtocol). */
fn teach_nsapp() {
    static HANDLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn is_handling(_: &AnyObject, _: Sel) -> Bool {
        Bool::new(HANDLING.load(std::sync::atomic::Ordering::Relaxed))
    }
    extern "C" fn set_handling(_: &AnyObject, _: Sel, v: Bool) {
        HANDLING.store(v.as_bool(), std::sync::atomic::Ordering::Relaxed);
    }
    extern "C" {
        fn object_getClass(obj: *const AnyObject) -> *mut AnyClass;
        fn class_addMethod(cls: *mut AnyClass, name: Sel, imp: *const c_void, types: *const std::ffi::c_char) -> Bool;
        fn objc_getProtocol(name: *const std::ffi::c_char) -> *mut c_void;
        fn class_addProtocol(cls: *mut AnyClass, protocol: *mut c_void) -> Bool;
    }
    let Some(app_cls) = AnyClass::get(c"NSApplication") else { return };
    let app: *mut AnyObject = unsafe { msg_send![app_cls, sharedApplication] };
    unsafe {
        let cls = object_getClass(app);
        class_addMethod(cls, sel!(isHandlingSendEvent), is_handling as *const c_void, c"c@:".as_ptr());
        class_addMethod(cls, sel!(setHandlingSendEvent:), set_handling as *const c_void, c"v@:c".as_ptr());
        for p in [c"CrAppProtocol", c"CrAppControlProtocol", c"CefAppProtocol"] {
            let proto = objc_getProtocol(p.as_ptr());
            if !proto.is_null() {
                class_addProtocol(cls, proto);
            }
        }
    }
}

pub struct Chromium {
    _loader: library_loader::LibraryLoader,
}

impl Chromium {
    pub fn new() -> Result<Self, String> {
        let fw = frameworks_dir().ok_or("CEF isn't bundled with this a.box (no Chromium Embedded Framework.framework)")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let loader = library_loader::LibraryLoader::new(&exe, false);
        if !loader.load() {
            return Err("CEF's framework didn't load".into());
        }
        let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
        teach_nsapp();
        let root = std::env::var("HOME").map(PathBuf::from).unwrap_or_default().join("Library/Application Support/a.box/chromium");
        let _ = std::fs::create_dir_all(&root);
        let helper = fw.join(format!("{HELPER}.app/Contents/MacOS/{HELPER}"));
        let settings = Settings {
            no_sandbox: 1,
            external_message_pump: 1,
            browser_subprocess_path: CefString::from(helper.to_string_lossy().as_ref()),
            framework_dir_path: CefString::from(fw.join("Chromium Embedded Framework.framework").to_string_lossy().as_ref()),
            main_bundle_path: CefString::from(fw.join("..").join("..").canonicalize().unwrap_or_default().to_string_lossy().as_ref()),
            root_cache_path: CefString::from(root.to_string_lossy().as_ref()),
            cache_path: CefString::from(root.join("Default").to_string_lossy().as_ref()),
            persist_session_cookies: 1,
            log_severity: LogSeverity::WARNING,
            ..Default::default()
        };
        let args = args::Args::new();
        let mut app = BoxApp::new();
        if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
            return Err("CEF didn't start (cef_initialize failed)".into());
        }
        schedule_pump(0);
        Ok(Chromium { _loader: loader })
    }
}

fn views_of(window: &Window) -> Option<(Retained<NSView>, Retained<NSView>)> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    let gpui: &NSView = unsafe { (h.ns_view.as_ptr() as *const NSView).as_ref()? };
    let content = unsafe { gpui.superview()? };
    Some((gpui.retain(), content))
}

fn responder_in(page: &NSView, window: &Window) -> bool {
    let Some((gpui, _)) = views_of(window) else { return false };
    let Some(win) = gpui.window() else { return false };
    let Some(r) = win.firstResponder() else { return false };
    let r: &AnyObject = &r;
    let is_view: bool = unsafe { msg_send![r, isKindOfClass: NSView::class()] };
    is_view && unsafe { &*(r as *const AnyObject as *const NSView) }.isDescendantOf(page)
}

/** CEF's child processes: this process's children (renderers, GPU, network, storage). */
fn child_pids() -> Vec<i32> {
    extern "C" {
        fn proc_listchildpids(ppid: i32, buffer: *mut i32, buffersize: i32) -> i32;
    }
    let mut buf = [0i32; 256];
    let n = unsafe { proc_listchildpids(std::process::id() as i32, buf.as_mut_ptr(), (buf.len() * 4) as i32) };
    buf[..(n.max(0) as usize).min(buf.len())].iter().copied().filter(|p| *p > 0 && super::process_name(*p).contains(HELPER)).collect()
}

impl WebBackend for Chromium {
    fn name(&self) -> &'static str {
        "chromium"
    }

    fn create(&mut self, key: &str, url: &str, radius: f64, window: &Window) -> Result<(), String> {
        let (gpui, content) = views_of(window).ok_or("no window view")?;
        PAGES.with(|p| {
            p.borrow_mut().insert(key.to_string(), CefPage { url: url.to_string(), rect: Rect::default(), visible: false, radius, content, gpui, requested: false, created_url: String::new(), _devtools: None })
        });
        create_waiting();
        Ok(())
    }

    fn place(&mut self, key: &str, rect: Rect, _: &Window) {
        with_page(key, |p| p.rect = rect);
    }

    fn set_radius(&mut self, key: &str, radius: f64) {
        with_page(key, |p| p.radius = radius);
    }

    fn set_visible(&mut self, key: &str, visible: bool, window: &Window) -> bool {
        let had = !visible && PAGES.with(|p| p.borrow().get(key).and_then(|x| x.view(key))).is_some_and(|v| responder_in(&v, window));
        with_page(key, |p| p.visible = visible);
        had
    }

    fn release(&mut self, key: &str) {
        if let Some(p) = PAGES.with(|p| p.borrow_mut().remove(key)) {
            if let Some(v) = p.view(key) {
                v.setHidden(true);
            }
        }
        if let Some(host) = BROWSERS.with(|m| m.borrow().get(key).and_then(|b| b.host())) {
            host.close_browser(1);
        }
    }

    fn go(&mut self, key: &str, go: Go) -> Result<(), String> {
        let Some(b) = BROWSERS.with(|m| m.borrow().get(key).cloned()) else {
            // Not made yet: a load goes where it starts.
            if let Go::Load(u) = go {
                PAGES.with(|p| {
                    if let Some(x) = p.borrow_mut().get_mut(key) {
                        x.url = u.to_string();
                    }
                });
                return Ok(());
            }
            return Err(format!("no webview {key}"));
        };
        match go {
            Go::Load(url) => {
                if let Some(f) = b.main_frame() {
                    f.load_url(Some(&CefString::from(url)));
                }
            }
            Go::Back => b.go_back(),
            Go::Forward => b.go_forward(),
            Go::Reload => b.reload(),
            Go::Stop => b.stop_load(),
        }
        Ok(())
    }

    fn eval(&mut self, key: &str, js: &str, reply: Reply) -> Result<(), String> {
        let host = BROWSERS.with(|m| m.borrow().get(key).and_then(|b| b.host())).ok_or_else(|| format!("no webview {key}"))?;
        let id = NEXT_EVAL.with(|n| n.replace(n.get() + 1));
        let mut params = dictionary_value_create().ok_or("no dictionary")?;
        params.set_string(Some(&CefString::from("expression")), Some(&CefString::from(eval_wrapper(js).as_str())));
        params.set_bool(Some(&CefString::from("returnByValue")), 1);
        EVALS.with(|e| e.borrow_mut().insert(id, reply));
        if host.execute_dev_tools_method(id, Some(&CefString::from("Runtime.evaluate")), Some(&mut params)) == 0 {
            EVALS.with(|e| e.borrow_mut().remove(&id));
            return Err("Runtime.evaluate wasn't sent".into());
        }
        Ok(())
    }

    fn nav(&self, key: &str) -> Option<NavState> {
        PAGES.with(|p| p.borrow().contains_key(key)).then(|| NAV.with(|n| n.borrow().get(key).cloned().unwrap_or_default()))
    }

    fn keyboard_in_page(&self, window: &Window) -> bool {
        PAGES.with(|p| p.borrow().iter().any(|(k, x)| x.view(k).is_some_and(|v| responder_in(&v, window))))
    }

    fn reclaim_keyboard(&mut self, window: &Window) {
        let Some((gpui, _)) = views_of(window) else { return };
        if let Some(win) = gpui.window() {
            win.makeFirstResponder(Some(&gpui));
        }
    }

    fn memory(&self) -> Value {
        let pids = child_pids();
        let mut m = super::memory_of(&pids);
        m["helpers"] = json!(pids.len());
        m
    }
}
