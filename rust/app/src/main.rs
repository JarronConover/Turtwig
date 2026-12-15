// The UI context is one large json! literal.
#![recursion_limit = "256"]

mod agent;
mod behavior;
mod codex;
mod completions;
mod designer;
mod diff;
mod dictation;
mod ext;
mod first_start;
mod http_images;
mod jsonc_edit;
mod layers;
mod live_markdown;
mod logo;
mod optimistic;
mod persist;
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod macos;
#[cfg(target_os = "macos")]
mod video;
mod remote;
#[cfg(target_os = "macos")]
mod spelling;
/** Off macOS (the Linux test box) there is no native spell checker or dictation, and no menu extras. */
#[cfg(not(target_os = "macos"))]
mod spelling {
    use std::ops::Range;
    pub fn misspelled(_: &str, _: Option<&str>) -> Vec<Range<usize>> { vec![] }
    pub fn guesses(_: &str, _: Range<usize>, _: Option<&str>) -> Vec<String> { vec![] }
    pub fn learn(_: &str) {}
    pub fn shown(_: &str, found: Vec<Range<usize>>, _: &[Range<usize>], _: Option<usize>) -> Vec<Range<usize>> { found }
}
#[cfg(not(target_os = "macos"))]
mod macos {
    pub fn dedupe_menu_extras() {}
    pub fn start_dictation() -> bool { false }
}
mod script;
mod settings;
mod system;
mod terminal;
mod transcript;
mod usage;
mod ui;
mod workspace;

use gpui_kit::*;

/** A keystroke as settings spell keys: `cmd-` for the platform modifier on every OS (gpui unparses it as
`super-` on Linux, where Super stands in for ⌘). */
pub(crate) fn pressed_key(k: &Keystroke) -> String {
    let s = k.unparse();
    #[cfg(not(target_os = "macos"))]
    let s = s.replacen("super-", "cmd-", 1);
    s
}

/** Whether a key as settings spell it is `pressed` (`pressed_key`'s spelling): modifiers count in any order, so
`cmd-alt-]` and `alt-cmd-]` are the same key. */
pub(crate) fn key_matches(spec: &str, pressed: &str) -> bool {
    const MODS: [&str; 5] = ["fn-", "ctrl-", "alt-", "cmd-", "shift-"];
    fn parts(mut s: &str) -> (u8, &str) {
        let mut held = 0;
        // What's left is the key itself, which can be `-`.
        while let Some((i, rest)) = MODS.iter().enumerate().find_map(|(i, m)| s.strip_prefix(m).filter(|r| !r.is_empty()).map(|r| (i, r))) {
            held |= 1 << i;
            s = rest;
        }
        (held, s)
    }
    spec == pressed || parts(spec) == parts(pressed)
}

#[cfg(test)]
mod key_tests {
    use super::key_matches;

    #[test]
    fn modifiers_count_in_any_order() {
        assert!(key_matches("cmd-alt-]", "alt-cmd-]"));
        assert!(key_matches("shift-cmd-p", "cmd-shift-p"));
        assert!(key_matches("cmd--", "cmd--"));
        assert!(key_matches("shift-cmd--", "cmd-shift--"));
        assert!(!key_matches("cmd-alt-]", "cmd-]"));
        assert!(!key_matches("cmd-]", "alt-cmd-]"));
        assert!(!key_matches("cmd-p", "cmd-shift-p"));
    }
}

/** Settings `window`: title, width, height, traffic_lights {x, y}, appearance ("dark" | "light" | "system"),
remember_frame, activate_on_start. */
fn window_setting(key: &str) -> Option<serde_json::Value> {
    settings::load().ok().and_then(|s| s.get(&format!("window.{key}")).cloned())
}

fn open_main(cx: &mut App) {
    let num = |k: &str, d: f32| window_setting(k).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
    let lights = window_setting("traffic_lights");
    let light = |k: &str, d: f32| lights.as_ref().and_then(|l| l.get(k)).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d);
    let title = window_setting("title").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "a.box".into());
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(light("x", 20.)), px(light("y", 15.)))),
        }),
        window_bounds: Some(remembered_frame().unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(num("width", 1500.)), px(num("height", 940.))), cx)))),
        // The app drags and zooms the window itself (window.move / window.zoom on its header rows); left to AppKit,
        // a double click anywhere in the titlebar strip zooms, buttons included. window.native_titlebar: true
        // hands the strip back to AppKit.
        app_owns_titlebar_drag: window_setting("native_titlebar").and_then(|v| v.as_bool()) != Some(true),
        ..Default::default()
    };
    let (handle, shell) = gpui_kit::open_window(options, cx, |window, cx| {
        let ws = cx.new(|cx| workspace::Workspace::new(window, cx));
        let anim = cx.new(|_| ui::anim::AnimLayer::default());
        cx.new(|_| Shell { ws, anim })
    })
    .expect("open the main window");
    let ws = shell.read(cx).ws.downgrade();
    MAIN.with(|m| *m.borrow_mut() = Some((handle, ws)));
    if background() {
        #[cfg(target_os = "macos")]
        macos::background_windows();
        return;
    }
    if window_setting("activate_on_start").and_then(|v| v.as_bool()) != Some(false) {
        cx.activate(true);
    }
}

/** A test instance that must stay out of the way: no Dock icon or menu bar, never activated, its window behind
everything (`AGENT_BOX_BACKGROUND=1`, set only by test tooling). */
fn background() -> bool {
    std::env::var("AGENT_BOX_BACKGROUND").is_ok_and(|v| v == "1")
}

/** The window's content: the workspace, drawn again only when it (or something in it) changed, and the
spinners turning over it. */
struct Shell {
    ws: Entity<workspace::Workspace>,
    anim: Entity<ui::anim::AnimLayer>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = std::time::Instant::now();
        let perf = self.ws.read(cx).perf.clone();
        let frame_end = canvas(|_, _, _| {}, move |_, _, _, _| perf.borrow_mut().record(started)).absolute().size_0();
        let mut full = StyleRefinement::default();
        full.size.width = Some(relative(1.).into());
        full.size.height = Some(relative(1.).into());
        div().relative().size_full().child(AnyView::from(self.ws.clone()).cached(full).reuse_nested()).child(self.anim.clone()).child(frame_end)
    }
}

/** Where the window was when it last moved or resized (`window.remember_frame`, on by default). */
fn remembered_frame() -> Option<WindowBounds> {
    if window_setting("remember_frame").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(settings::dir().join("window.json")).ok()?).ok()?;
    let n = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| x as f32);
    let (w, h) = (n("width")?, n("height")?);
    if w < 200. || h < 150. {
        return None;
    }
    let b = Bounds { origin: point(px(n("x")?), px(n("y")?)), size: size(px(w), px(h)) };
    Some(if v.get("fullscreen").and_then(|x| x.as_bool()) == Some(true) { WindowBounds::Fullscreen(b) } else { WindowBounds::Windowed(b) })
}

/** The built-in icon set, plus `icons/NAME.svg` from the settings folder (which wins) and a few brand marks it lacks. */
struct Assets;

const GITLAB_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="m23.6 9.6-.03-.09-3.27-8.52a.85.85 0 0 0-1.62.09l-2.2 6.75H7.53L5.32 1.08a.85.85 0 0 0-1.62-.09L.43 9.51l-.03.09a6.07 6.07 0 0 0 2.01 7.01l.01.01.03.02 4.98 3.73 2.46 1.86 1.5 1.13a1 1 0 0 0 1.22 0l1.5-1.13 2.46-1.86 5.01-3.75.01-.01a6.07 6.07 0 0 0 2.01-7.01z"/></svg>"#;

impl gpui_kit::AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(name) = path.strip_prefix("icons/") {
            if let Ok(bytes) = std::fs::read(settings::dir().join("icons").join(name)) {
                return Ok(Some(bytes.into()));
            }
            if let Some(svg) = usage::gauge_svg(name) {
                return Ok(Some(svg.into_bytes().into()));
            }
            if name == "gitlab.svg" {
                return Ok(Some(GITLAB_SVG.into()));
            }
        }
        gpui_kit::AssetSource::load(&gpui_kit::assets::AllAssets, path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        gpui_kit::AssetSource::list(&gpui_kit::assets::AllAssets, path)
    }
}

fn main() {
    for e in ext::exts() {
        e.process_started();
    }
    // `--iconset DIR` writes the bundle icon's PNGs from the settings' logo (bundle.sh turns them into AppIcon.icns).
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--iconset") {
        if let Err(e) = logo::write_iconset(std::path::Path::new(args.get(2).map(String::as_str).unwrap_or("AppIcon.iconset"))) {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    for problem in first_start::run() {
        eprintln!("{problem}");
    }
    let app = gpui_kit::application().with_assets(Assets);
    // Clicking the Dock icon (or opening the app again) after closing the window brings it back.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_main(cx);
        }
    });
    // `abox://` links (bundle.sh registers the scheme) arrive here, also the one that launched the app.
    let (url_tx, url_rx) = flume::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = url_tx.send(urls);
    });
    app.run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        macos::draw_while_occluded();
        if background() {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        }
        gpui_kit::init(cx);
        cx.set_http_client(std::sync::Arc::new(http_images::CurlClient));
        terminal::init(cx);
        // The component kit's light or dark look (the app's own colors are `theme`).
        let settings = settings::load().unwrap_or_default();
        let os = cx.window_appearance();
        workspace::apply_appearance(&settings, os, cx);
        cx.on_action(|_: &workspace::Quit, cx| cx.quit());
        workspace::set_menu_bar(&settings, cx);
        open_main(cx);
        cx.spawn(async move |cx| {
            while let Ok(urls) = url_rx.recv_async().await {
                let _ = cx.update(|cx| urls.iter().for_each(|u| open_system_url(u, cx)));
            }
        })
        .detach();
    });
}

thread_local! {
    /** The main window and its workspace (its root view is gpui-kit's Root, so it can't be found by type). */
    static MAIN: std::cell::RefCell<Option<(AnyWindowHandle, WeakEntity<workspace::Workspace>)>> = const { std::cell::RefCell::new(None) };
}

/** Hands a URL the system opened in a.box to the main window's workspace (opening the window first if it was closed). */
fn open_system_url(url: &str, cx: &mut App) {
    let deliver = |cx: &mut App| {
        let Some((handle, ws)) = MAIN.with(|m| m.borrow().clone()) else { return false };
        handle.update(cx, |_, window, cx| ws.update(cx, |ws, cx| ws.open_system_url(url, window, cx)).is_ok()).unwrap_or(false)
    };
    if !deliver(cx) {
        open_main(cx);
        deliver(cx);
    }
}
