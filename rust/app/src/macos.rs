/*! Native macOS bits: Notification Center banners (clicking one reports its chat back to the app), the
Dock badge, and bouncing the Dock icon. */

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};
use objc2_foundation::{NSError, NSString, NSUserNotification, NSUserNotificationCenter, NSUserNotificationCenterDelegate};
use std::sync::atomic::{AtomicBool, Ordering};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
    UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::sync::OnceLock;

/** Clicked banners' ids. Made once per process: a window opened again (a new Workspace) gets the same receiver,
so clicks keep working after the window is closed and reopened. */
static CLICKS: OnceLock<(flume::Sender<String>, flume::Receiver<String>)> = OnceLock::new();
/** Notification Center refuses ad-hoc-signed apps; then banners go through the older NSUserNotification API. */
static MODERN: AtomicBool = AtomicBool::new(false);

/** Notification Center throws for a bare binary; only an app bundle may use it. */
fn bundled() -> bool {
    // A test instance never asks for permission or posts a banner (main.rs, `background`).
    if std::env::var("AGENT_BOX_BACKGROUND").is_ok_and(|v| v == "1") {
        return false;
    }
    std::env::current_exe().map(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")).unwrap_or(false)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentBoxNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(&self, _: &UNUserNotificationCenter, _: &UNNotification, done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
            done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::Sound | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &block2::DynBlock<dyn Fn()>) {
            let id = response.notification().request().identifier().to_string();
            if let Some((tx, _)) = CLICKS.get() {
                let _ = tx.send(id);
            }
            done.call(());
        }
    }

    unsafe impl NSUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didActivateNotification:))]
        fn did_activate(&self, _: &NSUserNotificationCenter, n: &NSUserNotification) {
            if let (Some((tx, _)), Some(id)) = (CLICKS.get(), n.identifier()) {
                let _ = tx.send(id.to_string());
            }
        }

        #[unsafe(method(userNotificationCenter:shouldPresentNotification:))]
        fn should_present(&self, _: &NSUserNotificationCenter, _: &NSUserNotification) -> bool {
            true
        }
    }
);

/** Installs the delegate and asks for permission once; returns clicked notifications' ids. */
pub fn init() -> Option<flume::Receiver<String>> {
    let mtm = MainThreadMarker::new()?;
    if !bundled() {
        return None;
    }
    if let Some((_, rx)) = CLICKS.get() {
        return Some(rx.clone());
    }
    let (tx, rx) = flume::unbounded();
    CLICKS.set((tx, rx.clone())).ok()?;
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    #[allow(deprecated)]
    unsafe {
        NSUserNotificationCenter::defaultUserNotificationCenter().setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }
    std::mem::forget(delegate);
    let done = RcBlock::new(|granted: Bool, err: *mut NSError| {
        let why = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string()).unwrap_or_default();
        MODERN.store(granted.as_bool(), Ordering::SeqCst);
        if !granted.as_bool() {
            log(&format!("Notification Center refused ({why}); using NSUserNotification"));
        }
    });
    center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound | UNAuthorizationOptions::Badge, &done);
    Some(rx)
}

/** A banner's extras: `sound` None for silence, "" for the default sound, else a sound's name;
`subtitle`; `group` (banners in a group stack together). */
pub struct NotifyOptions {
    pub sound: Option<String>,
    pub subtitle: Option<String>,
    pub group: Option<String>,
}

/** Posts a banner; `id` comes back from `init`'s receiver when it's clicked. */
pub fn notify(id: &str, title: &str, body: &str, o: &NotifyOptions) {
    if !bundled() {
        return;
    }
    if !MODERN.load(Ordering::SeqCst) {
        #[allow(deprecated)]
        {
            let n = NSUserNotification::new();
            n.setTitle(Some(&NSString::from_str(title)));
            n.setInformativeText(Some(&NSString::from_str(body)));
            n.setIdentifier(Some(&NSString::from_str(id)));
            if let Some(sub) = &o.subtitle {
                n.setSubtitle(Some(&NSString::from_str(sub)));
            }
            match o.sound.as_deref() {
                Some("") => n.setSoundName(Some(unsafe { objc2_foundation::NSUserNotificationDefaultSoundName })),
                Some(name) => n.setSoundName(Some(&NSString::from_str(name))),
                None => {}
            }
            NSUserNotificationCenter::defaultUserNotificationCenter().deliverNotification(&n);
        }
        return;
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    if let Some(sub) = &o.subtitle {
        content.setSubtitle(&NSString::from_str(sub));
    }
    if let Some(g) = &o.group {
        content.setThreadIdentifier(&NSString::from_str(g));
    }
    match o.sound.as_deref() {
        Some("") => content.setSound(Some(&UNNotificationSound::defaultSound())),
        // A named sound plays through the app (Notification Center only takes files in the bundle).
        Some(name) => play_sound(name, 1.),
        None => {}
    }
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(id), &content, None);
    let done = RcBlock::new(|err: *mut NSError| {
        if let Some(e) = unsafe { err.as_ref() } {
            log(&format!("notify failed: {}", e.localizedDescription()));
        }
    });
    UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, Some(&done));
}

/** Notification Center problems (denied permission, failed posts) go to ~/.agent-box/notify.log. */
fn log(line: &str) {
    use std::io::Write;
    let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/notify.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

thread_local! {
    static PLAYING: std::cell::RefCell<Vec<Retained<objc2_app_kit::NSSound>>> = const { std::cell::RefCell::new(vec![]) };
}

/** Plays a system sound by name (`Glass`, `Ping`, ...) or an audio file; `~/` paths work. */
pub fn play_sound(name: &str, volume: f32) {
    use objc2_app_kit::NSSound;
    let path = crate::script::expand(name);
    let sound = if path.contains('/') {
        NSSound::initWithContentsOfFile_byReference(<NSSound as objc2::AnyThread>::alloc(), &NSString::from_str(&path), true)
    } else {
        NSSound::soundNamed(&NSString::from_str(name))
    };
    let Some(sound) = sound else {
        log(&format!("no sound named {name}"));
        return;
    };
    sound.setVolume(volume.clamp(0., 1.));
    sound.play();
    PLAYING.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|s| s.isPlaying());
        p.push(sound);
    });
}

/** Replaces the Dock icon while the app runs; None puts the bundle's icon back. */
pub fn set_app_icon(png: Option<&[u8]>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let image = png.and_then(|b| objc2_app_kit::NSImage::initWithData(<objc2_app_kit::NSImage as objc2::AnyThread>::alloc(), &objc2_foundation::NSData::with_bytes(b)));
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(image.as_deref()) };
}

pub fn set_badge(label: Option<&str>) {
    let Some(mtm) = MainThreadMarker::new() else {
        log("set_badge off the main thread");
        return;
    };
    let tile = NSApplication::sharedApplication(mtm).dockTile();
    tile.setBadgeLabel(label.map(NSString::from_str).as_deref());
    tile.display();
}

/** The main window's number, for `screencapture -l`. */
pub fn window_number() -> Option<i64> {
    let mtm = MainThreadMarker::new()?;
    let windows = NSApplication::sharedApplication(mtm).windows();
    windows.iter().find(|w| w.isVisible()).map(|w| w.windowNumber() as i64)
}

/** `GPUI_DRAW_OCCLUDED=1` (a test instance measured behind the window in use): every window reports itself
visible, so GPUI keeps its display link running and draws while covered. GPUI stops a window's frames when
AppKit's `occlusionState` says it can't be seen; this answers for `NSWindow` (GPUI's windows inherit it)
instead of patching GPUI. Call it before the first window opens. */
pub fn draw_while_occluded() {
    if std::env::var("GPUI_DRAW_OCCLUDED").ok().as_deref() != Some("1") {
        return;
    }
    // NSWindowOcclusionStateVisible.
    extern "C-unwind" fn visible(_: &NSObject, _: objc2::runtime::Sel) -> usize {
        1 << 1
    }
    unsafe {
        let class = objc2::class!(NSWindow) as *const objc2::runtime::AnyClass as *mut objc2::runtime::AnyClass;
        let imp: objc2::runtime::Imp = std::mem::transmute(visible as extern "C-unwind" fn(&NSObject, objc2::runtime::Sel) -> usize);
        objc2::ffi::class_replaceMethod(class, objc2::sel!(occlusionState), imp, c"Q@:".as_ptr());
    }
}

/** For test instances (`AGENT_BOX_BACKGROUND=1`): the windows sit at desktop level under every other window,
let clicks through, and stay out of Mission Control and window cycling. `screencapture -l` still captures them. */
pub fn background_windows() {
    use objc2::runtime::AnyObject;
    let Some(mtm) = MainThreadMarker::new() else { return };
    // kCGDesktopWindowLevel; collection behavior Transient | IgnoresCycle.
    let (level, behavior): (isize, usize) = (i32::MIN as isize + 20, 8 | 64);
    for w in NSApplication::sharedApplication(mtm).windows().iter() {
        let w: &AnyObject = &w;
        unsafe {
            let _: () = msg_send![w, setLevel: level];
            let _: () = msg_send![w, setIgnoresMouseEvents: Bool::YES];
            let _: () = msg_send![w, setCollectionBehavior: behavior];
        }
    }
}

/** Starts macOS dictation into the focused text field, as Edit > Start Dictation does. False when no
responder took it. */
pub fn start_dictation() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    let none: Option<&objc2::runtime::AnyObject> = None;
    let ok: Bool = unsafe { msg_send![&*app, sendAction: objc2::sel!(startDictation:), to: none, from: none] };
    ok.as_bool()
}

/** Takes out repeats of the items macOS adds to the Edit menu (Start Dictation, Emoji & Symbols): it adds
them once for every menu bar set, even when a newer one replaced it. */
pub fn dedupe_menu_extras() {
    use objc2::runtime::{AnyObject, Sel};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let extras = [objc2::sel!(startDictation:), objc2::sel!(orderFrontCharacterPalette:)];
    unsafe {
        let bar: *mut AnyObject = msg_send![&*app, mainMenu];
        if bar.is_null() {
            return;
        }
        let n: isize = msg_send![bar, numberOfItems];
        for i in 0..n {
            let top: *mut AnyObject = msg_send![bar, itemAtIndex: i];
            let menu: *mut AnyObject = msg_send![top, submenu];
            if menu.is_null() {
                continue;
            }
            let mut seen: Vec<Sel> = vec![];
            let mut j: isize = 0;
            while j < msg_send![menu, numberOfItems] {
                let item: *mut AnyObject = msg_send![menu, itemAtIndex: j];
                let action: Option<Sel> = msg_send![item, action];
                match action.filter(|a| extras.contains(a)) {
                    Some(a) if seen.contains(&a) => {
                        let _: () = msg_send![menu, removeItemAtIndex: j];
                        continue;
                    }
                    Some(a) => seen.push(a),
                    None => {}
                }
                j += 1;
            }
        }
    }
}

/** Bounces the Dock icon once, or until the app is active when `critical`. */
pub fn bounce(critical: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let kind = if critical { NSRequestUserAttentionType::CriticalRequest } else { NSRequestUserAttentionType::InformationalRequest };
    NSApplication::sharedApplication(mtm).requestUserAttention(kind);
}
