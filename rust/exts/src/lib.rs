/*! The native extensions compiled into this a.box. Written by `bin/ext sync` from rust/extensions.toml. */

pub static EXTS: &[&dyn abox_ext::AppExt] = &[];

/** The nodes and actions of every extension in rust/ext, so one that isn't compiled in can be named. */
pub static OFFERS: &[(&str, &[&str])] = &[
    ("oauth", &["oauth.connect", "oauth.cancel", "oauth.disconnect"]),
    ("terminal", &["terminal", "terminal.new", "terminal.select", "terminal.close", "terminal.detach", "terminal.type", "terminal.scroll", "terminal.copy", "terminal.select_text", "terminal.paste", "shell.open"]),
    ("webview", &["webview", "webview.load", "webview.back", "webview.forward", "webview.reload", "webview.stop", "webview.release", "webview.eval"]),
];
