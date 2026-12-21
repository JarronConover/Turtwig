/*! The `webkit` engine: one WKWebView per page, a subview of the window's content view (above GPUI's own view)
placed over the node's bounds. Cookies and site data live in WebKit's default persistent data store, except a
sign-in page's (`oauth:*`), which are its own and gone with it. A click in a page makes it the window's first
responder; GPUI's view never asks for the keyboard back on its own, so the registry hands it back
(`reclaim_keyboard`). */

use super::{eval_wrapper, page_took_keyboard, send, Go, Msg, NavState, Rect, Reply, WebBackend};
use block2::RcBlock;
use gpui_kit::Window;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{NSResponder, NSView};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURLRequest, NSURL};
use objc2_web_kit::{WKNavigation, WKNavigationAction, WKNavigationDelegate, WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

/** How many pages there are, for what WebKit finishes later (`end_shared_processes`). */
static LIVE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /** Why each page's last load failed, until its next one starts. */
    static FAILED: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/** Key paths watched on each view; each change is a `Msg::Nav`. */
const OBSERVED: [&str; 6] = ["URL", "title", "loading", "estimatedProgress", "canGoBack", "canGoForward"];
/** Without a Safari-like application name some sites (Google among them) serve their oldest pages. */
const APP_NAME: &str = "Version/18.0 Safari/605.1.15";

define_class!(
    #[unsafe(super(WKWebView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ABoxWebView"]
    #[ivars = String]
    struct BoxWebView;

    unsafe impl NSObjectProtocol for BoxWebView {}

    impl BoxWebView {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                page_took_keyboard(self.ivars());
            }
            ok
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ABoxWebViewObserver"]
    #[ivars = String]
    struct Observer;

    unsafe impl NSObjectProtocol for Observer {}

    unsafe impl WKNavigationDelegate for Observer {
        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            FAILED.with(|f| f.borrow_mut().remove(self.ivars()));
            self.nav();
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.nav();
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.nav();
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _: &WKWebView, _: Option<&WKNavigation>, e: &NSError) {
            self.failed(e);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _: &WKWebView, _: Option<&WKNavigation>, e: &NSError) {
            self.failed(e);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_ended(&self, view: &WKWebView) {
            // A crashed or reclaimed page comes back rather than staying blank.
            unsafe { view.reload() };
            self.nav();
        }
    }

    unsafe impl WKUIDelegate for Observer {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(&self, _: &WKWebView, _: &WKWebViewConfiguration, action: &WKNavigationAction, _: &WKWindowFeatures) -> *mut WKWebView {
            // target=_blank and window.open: the app decides (a browser opens a tab); no second view here.
            let url = unsafe { action.request().URL() }.and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default();
            if !url.is_empty() {
                send(Msg::Open { key: self.ivars().clone(), url });
            }
            std::ptr::null_mut()
        }
    }

    impl Observer {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(&self, _: Option<&NSString>, _: Option<&AnyObject>, _: Option<&AnyObject>, _: *mut c_void) {
            self.nav();
        }
    }
);

impl Observer {
    fn nav(&self) {
        send(Msg::Nav(self.ivars().clone()));
    }

    fn failed(&self, e: &NSError) {
        if is_failure(&e.domain().to_string(), e.code() as i64) {
            FAILED.with(|f| f.borrow_mut().insert(self.ivars().clone(), e.localizedDescription().to_string()));
        }
        self.nav();
    }
}

/** Whether a load that ended this way is worth telling the person about: not one stopped or replaced by another
(NSURLErrorCancelled), nor one that became a download (WebKitErrorFrameLoadInterruptedByPolicyChange). */
fn is_failure(domain: &str, code: i64) -> bool {
    !matches!((domain, code), ("NSURLErrorDomain", -999) | ("WebKitErrorDomain", 102))
}

struct WkPage {
    view: Retained<BoxWebView>,
    observer: Retained<Observer>,
}

pub struct WebKit {
    pages: HashMap<String, WkPage>,
    /** The process pool the pages share (its GPU and prewarmed processes outlive any one page). */
    pool: Option<Retained<AnyObject>>,
}

impl WebKit {
    pub fn new() -> Self {
        WebKit { pages: HashMap::new(), pool: None }
    }
}

/** WebKit's persistent data store (cookies, site data), shared by every page. */
fn data_store() -> Option<Retained<AnyObject>> {
    let cls = objc2::runtime::AnyClass::get(c"WKWebsiteDataStore")?;
    unsafe { msg_send![cls, defaultDataStore] }
}

/** A data store in memory only, for one page: its cookies and site data end with it. */
fn private_store() -> Option<Retained<AnyObject>> {
    let cls = objc2::runtime::AnyClass::get(c"WKWebsiteDataStore")?;
    unsafe { msg_send![cls, nonPersistentDataStore] }
}

/** With no page left, the shared processes go too: cookies are flushed to disk, then the networking
process and any spare WebContent processes end (WebKit starts them again with the next page). */
fn end_shared_processes(pool: Option<&AnyObject>) {
    if let Some(pool) = pool {
        if unsafe { msg_send![pool, respondsToSelector: sel!(_terminateAllWebContentProcesses)] } {
            let _: () = unsafe { msg_send![pool, _terminateAllWebContentProcesses] };
        }
    }
    let gpu = pool.and_then(|p| private_pid(p, sel!(_gpuProcessIdentifier)));
    let Some(store) = data_store() else { return };
    let end = move |store: &AnyObject| {
        // A page opened while the cookies were written uses these processes: they end with it instead.
        if LIVE.load(Ordering::SeqCst) > 0 {
            return;
        }
        if unsafe { msg_send![store, respondsToSelector: sel!(_terminateNetworkProcess)] } {
            let _: () = unsafe { msg_send![store, _terminateNetworkProcess] };
        }
        if let Some(pid) = gpu {
            end_gpu_process(pid);
        }
    };
    let cookies: Option<Retained<AnyObject>> = unsafe { msg_send![&*store, httpCookieStore] };
    let flush = sel!(_flushCookiesToDiskWithCompletionHandler:);
    match cookies.filter(|c| unsafe { msg_send![&**c, respondsToSelector: flush] }) {
        Some(c) => {
            let st = store.clone();
            let done = RcBlock::new(move || end(&st));
            let _: () = unsafe { msg_send![&*c, _flushCookiesToDiskWithCompletionHandler: &*done] };
        }
        // No way to be sure cookies are on disk: keep the networking process.
        None => {}
    }
}

/** WebKit has no call to end its GPU process, which holds ~18 MB once no page is left; it starts a new one
for the next page. Only the pid WebKit named, and only if it is still WebKit's GPU process. */
fn end_gpu_process(pid: i32) {
    if super::process_name(pid).contains("WebKit.GPU") {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe { kill(pid, 15) };
    }
}

/** GPUI's own view (the window's whole content) and the content view holding both it and the pages. */
fn views_of(window: &Window) -> Option<(Retained<NSView>, Retained<NSView>)> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    let gpui: &NSView = unsafe { (h.ns_view.as_ptr() as *const NSView).as_ref()? };
    let content = unsafe { gpui.superview()? };
    Some((gpui.retain(), content))
}

fn load(view: &BoxWebView, url: &str) {
    let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
    let req = NSURLRequest::requestWithURL(&u);
    unsafe { view.loadRequest(&req) };
}

fn set_radius(view: &BoxWebView, radius: f64) {
    unsafe {
        view.setWantsLayer(true);
        let layer: *mut AnyObject = msg_send![view, layer];
        if let Some(layer) = layer.as_ref() {
            let _: () = msg_send![layer, setCornerRadius: radius];
            let _: () = msg_send![layer, setMasksToBounds: radius > 0.];
        }
    }
}

/** The window's first responder, when it's a view inside `page`. */
fn responder_in(page: &NSView, window: &Window) -> bool {
    let Some((gpui, _)) = views_of(window) else { return false };
    let Some(win) = gpui.window() else { return false };
    let Some(r) = win.firstResponder() else { return false };
    let r: &AnyObject = &r;
    let is_view: bool = unsafe { msg_send![r, isKindOfClass: NSView::class()] };
    is_view && unsafe { &*(r as *const AnyObject as *const NSView) }.isDescendantOf(page)
}

/** A pid from one of WebKit's private accessors (`_webProcessIdentifier` and the like), when it has it. */
fn private_pid(obj: &AnyObject, name: Sel) -> Option<i32> {
    let has: bool = unsafe { msg_send![obj, respondsToSelector: name] };
    if !has {
        return None;
    }
    let p: i32 = unsafe { objc2::runtime::MessageReceiver::send_message(obj, name, ()) };
    (p > 0).then_some(p)
}

impl WebBackend for WebKit {
    fn name(&self) -> &'static str {
        "webkit"
    }

    fn create(&mut self, key: &str, url: &str, radius: f64, window: &Window) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let (_, content) = views_of(window).ok_or("no window view")?;
        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe { config.setApplicationNameForUserAgent(Some(&NSString::from_str(APP_NAME))) };
        // A sign-in keeps its cookies to itself, so no other page here is signed in by it. No such store: no page,
        // rather than one that leaves the session behind.
        if super::reserved(key) {
            let store = private_store().ok_or("WebKit has no private data store")?;
            let _: () = unsafe { msg_send![&*config, setWebsiteDataStore: &*store] };
        }
        let this = BoxWebView::alloc(mtm).set_ivars(key.to_string());
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(1., 1.));
        let view: Retained<BoxWebView> = unsafe { msg_send![super(this), initWithFrame: frame, configuration: &*config] };
        let observer: Retained<Observer> = unsafe { msg_send![super(Observer::alloc(mtm).set_ivars(key.to_string())), init] };
        unsafe {
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*observer)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*observer)));
            view.setAllowsBackForwardNavigationGestures(true);
            view.setAllowsMagnification(true);
            for p in OBSERVED {
                let _: () = msg_send![&*view, addObserver: &*observer, forKeyPath: &*NSString::from_str(p), options: 0usize, context: std::ptr::null_mut::<c_void>()];
            }
            // Test instances draw while covered (GPUI_DRAW_OCCLUDED); WebKit stops painting an occluded window.
            let sel = sel!(_setWindowOcclusionDetectionEnabled:);
            let can: bool = msg_send![&*view, respondsToSelector: sel];
            if can && std::env::var("GPUI_DRAW_OCCLUDED").is_ok_and(|v| v == "1") {
                let _: () = msg_send![&*view, _setWindowOcclusionDetectionEnabled: false];
            }
            view.setHidden(true);
            content.addSubview(&view);
        }
        if self.pool.is_none() {
            self.pool = unsafe { msg_send![&*config, processPool] };
        }
        set_radius(&view, radius);
        if !url.is_empty() {
            load(&view, url);
        }
        self.pages.insert(key.to_string(), WkPage { view, observer });
        LIVE.store(self.pages.len(), Ordering::SeqCst);
        Ok(())
    }

    fn place(&mut self, key: &str, r: Rect, window: &Window) {
        let (Some(p), Some((gpui, _))) = (self.pages.get(key), views_of(window)) else { return };
        // GPUI's points from the top left; the content view's from the bottom left.
        let g = gpui.frame();
        let frame = NSRect::new(NSPoint::new(g.origin.x + r.x, g.origin.y + g.size.height - r.y - r.h), NSSize::new(r.w, r.h));
        p.view.setFrame(frame);
    }

    fn set_radius(&mut self, key: &str, radius: f64) {
        if let Some(p) = self.pages.get(key) {
            set_radius(&p.view, radius);
        }
    }

    fn set_visible(&mut self, key: &str, visible: bool, window: &Window) -> bool {
        let Some(p) = self.pages.get(key) else { return false };
        let had_keys = !visible && responder_in(&p.view, window);
        p.view.setHidden(!visible);
        had_keys
    }

    fn release(&mut self, key: &str) {
        let Some(p) = self.pages.remove(key) else { return };
        LIVE.store(self.pages.len(), Ordering::SeqCst);
        FAILED.with(|f| f.borrow_mut().remove(key));
        unsafe {
            p.view.stopLoading();
            for k in OBSERVED {
                let _: () = msg_send![&*p.view, removeObserver: &*p.observer, forKeyPath: &*NSString::from_str(k)];
            }
            p.view.setNavigationDelegate(None);
            p.view.setUIDelegate(None);
            p.view.removeFromSuperview();
        }
        if self.pages.is_empty() {
            end_shared_processes(self.pool.as_deref());
        }
    }

    fn go(&mut self, key: &str, go: Go) -> Result<(), String> {
        let p = self.pages.get(key).ok_or_else(|| format!("no webview {key}"))?;
        unsafe {
            match go {
                Go::Load(url) => load(&p.view, url),
                Go::Back => {
                    p.view.goBack();
                }
                Go::Forward => {
                    p.view.goForward();
                }
                Go::Reload => {
                    p.view.reload();
                }
                Go::Stop => p.view.stopLoading(),
            }
        }
        Ok(())
    }

    fn eval(&mut self, key: &str, js: &str, reply: Reply) -> Result<(), String> {
        let p = self.pages.get(key).ok_or_else(|| format!("no webview {key}"))?;
        let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
            let error = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
            let result = unsafe { res.as_ref() }
                .filter(|o| unsafe { msg_send![*o, isKindOfClass: NSString::class()] })
                .map(|o| unsafe { &*(o as *const AnyObject as *const NSString) }.to_string())
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            send(Msg::Eval { reply: reply.clone(), result, error });
        });
        unsafe { p.view.evaluateJavaScript_completionHandler(&NSString::from_str(&eval_wrapper(js)), Some(&block)) };
        Ok(())
    }

    fn nav(&self, key: &str) -> Option<NavState> {
        let v = &self.pages.get(key)?.view;
        unsafe {
            Some(NavState {
                url: v.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(),
                title: v.title().map(|s| s.to_string()).unwrap_or_default(),
                loading: v.isLoading(),
                can_back: v.canGoBack(),
                can_forward: v.canGoForward(),
                progress: v.estimatedProgress(),
                error: FAILED.with(|f| f.borrow().get(key).cloned()),
            })
        }
    }

    fn keyboard_in_page(&self, window: &Window) -> bool {
        self.pages.values().any(|p| responder_in(&p.view, window))
    }

    fn reclaim_keyboard(&mut self, window: &Window) {
        let Some((gpui, _)) = views_of(window) else { return };
        if let Some(win) = gpui.window() {
            win.makeFirstResponder(Some(&gpui));
        }
    }

    fn memory(&self) -> Value {
        // Each page's WebContent process, plus the GPU and networking processes the pages share (counted
        // even with no page open, since they can outlive the pages).
        let mut pids = vec![];
        for p in self.pages.values() {
            let v: &AnyObject = &p.view;
            pids.extend(private_pid(v, sel!(_webProcessIdentifier)));
        }
        if let Some(pool) = self.pool.as_deref() {
            pids.extend(private_pid(pool, sel!(_gpuProcessIdentifier)));
        }
        if let Some(store) = data_store() {
            pids.extend(private_pid(&store, sel!(_networkProcessIdentifier)));
        }
        super::memory_of(&pids)
    }
}
