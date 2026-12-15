/*! The app's side of native extensions (`abox_ext::AppExt`): finds the one a node, action or call belongs to,
gives it the workspace as a `Host`, and carries its wakes in. Which extensions exist is `abox_exts::EXTS`
(rust/extensions.toml); nothing here names one. */

use crate::ui::expr::to_val;
use crate::workspace::Workspace;
use abox_ext::{AppExt, Caller, Host, Node, Wake};
use gpui_kit::*;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::HashSet;

pub fn exts() -> &'static [&'static dyn AppExt] {
    abox_exts::EXTS
}

/** Whether a documentation table has `name` (a row may hold several: `a.x / a.y`). */
fn lists(table: &[(&str, &str)], name: &str) -> bool {
    table.iter().any(|(n, _)| n.split(" / ").any(|n| n == name))
}

fn with_node(kind: &str) -> Option<&'static dyn AppExt> {
    exts().iter().copied().find(|e| lists(e.nodes(), kind))
}

fn with_action(name: &str) -> Option<&'static dyn AppExt> {
    exts().iter().copied().find(|e| lists(e.actions(), name))
}

/** The workspace as extensions see it. */
struct Cx<'a, 'w, 'c> {
    ws: &'a mut Workspace,
    window: &'w mut Window,
    cx: &'a mut Context<'c, Workspace>,
}

impl Host for Cx<'_, '_, '_> {
    fn setting(&self, path: &str) -> Option<Value> {
        self.ws.settings.get(path).cloned()
    }
    fn note(&self, text: String) {
        self.ws.exprs.note(text);
    }
    fn color(&self, name: &str, default: &str) -> Hsla {
        crate::ui::style::color(&Value::from(name), &self.ws.settings.theme).unwrap_or_else(|| crate::settings::parse_color(default))
    }
    fn event(&mut self, name: &str, payload: Value) {
        let fields = payload.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), to_val(v))).collect()).unwrap_or_default();
        self.ws.fire_event_as(name, fields, Some(payload), self.window, self.cx);
        self.cx.notify();
    }
    fn run(&mut self, action: Value) {
        self.ws.run_action(&action, self.window, self.cx);
    }
    fn then(&mut self, then: &Value, fields: &[(&str, Value)]) {
        let ctx = crate::ui::expr::with(&self.ws.context(), fields.iter().map(|(k, v)| (k.to_string(), to_val(v))).collect());
        let next = self.ws.exprs.resolve_action(then, &ctx);
        self.ws.run_action(&next, self.window, self.cx);
    }
    fn reply(&mut self, id: u64, result: Value, error: Option<String>) {
        self.ws.pending_script.push(json!({"type": "reply", "id": id, "result": result, "error": error}));
        self.cx.notify();
    }
    fn refresh(&mut self) {
        self.cx.notify();
    }
    fn window(&mut self) -> (&mut Window, &mut App) {
        (self.window, self.cx)
    }
}

/** Whether an extension adds this action. */
pub fn has_action(name: &str) -> bool {
    with_action(name).is_some()
}

/** `ab::call_sync` from a script: whichever extension answers to that name. */
pub fn sync_call(script: &str, name: &str, args: &Value) -> Option<Result<Value, String>> {
    exts().iter().find_map(|e| e.sync_call(script, name, args))
}

pub fn region_placed(id: &str, parent: &str, fresh: bool) {
    for e in exts() {
        e.region_placed(id, parent, fresh);
    }
}

pub fn keyboard_taken(window: &mut Window) {
    for e in exts() {
        e.keyboard_taken(window);
    }
}

pub fn inspect() -> Value {
    Value::Object(exts().iter().map(|e| (e.name().to_string(), e.inspect())).collect())
}

thread_local! {
    /** Menus open now. */
    static MENUS: RefCell<HashSet<EntityId>> = RefCell::new(HashSet::new());
}

/** Keeps track of an open menu, for `AppExt::last`'s `covered`. */
pub fn watch_menu(cx: &mut Context<gpui_kit::component::menu::PopupMenu>) {
    if exts().is_empty() {
        return;
    }
    let menu = cx.entity_id();
    let closed = move || MENUS.with(|m| m.borrow_mut().remove(&menu));
    MENUS.with(|m| m.borrow_mut().insert(menu));
    cx.subscribe_self(move |_, _: &DismissEvent, _| {
        closed();
    })
    .detach();
    cx.on_release(move |_, _| {
        closed();
    })
    .detach();
}

impl Workspace {
    /** The content of an extension's node; None when no extension has that type. */
    pub(crate) fn ext_node(&mut self, kind: &str, id: &str, props: &Map<String, Value>, window: &mut Window, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let e = with_node(kind)?;
        Some(e.node(Node { kind, id, props, regions: crate::ui::region::owners() }, &mut Cx { ws: self, window, cx }))
    }

    /** Runs an extension's action; false when none has it. */
    pub(crate) fn ext_action(&mut self, name: &str, args: &Map<String, Value>, caller: Caller, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(e) = with_action(name) else { return false };
        e.action(name, args, caller, &mut Cx { ws: self, window, cx });
        true
    }

    /** Starts an extension's `ab::call`; false when none has it. */
    pub(crate) fn ext_call(&mut self, name: &str, args: &Value, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(e) = exts().iter().find(|e| lists(e.calls(), name)) else { return false };
        e.call(name, args, id, &mut Cx { ws: self, window, cx });
        true
    }

    /** Carries extensions' wakes into the app (started once, with the first frame). */
    pub(crate) fn ensure_ext_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ext_pump.is_some() || exts().is_empty() {
            return;
        }
        let rx = abox_ext::wakes().1.clone();
        self.ext_pump = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = rx.recv_async().await {
                let mut names: Vec<&str> = vec![];
                let mut runs = vec![];
                for w in std::iter::once(first).chain(rx.try_iter()) {
                    match w {
                        Wake::Ext(n) if !names.contains(&n) => names.push(n),
                        Wake::Ext(_) => {}
                        Wake::Run(a) => runs.push(a),
                    }
                }
                let alive = this.update_in(cx, |ws, window, cx| {
                    for a in runs {
                        ws.run_action(&a, window, cx);
                    }
                    for e in exts().iter().filter(|e| names.contains(&e.name())) {
                        e.woken(&mut Cx { ws: &mut *ws, window: &mut *window, cx: &mut *cx });
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /** What extensions draw over the content: the layers under core's overlays, and the window's last children. */
    pub(crate) fn ext_layers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (Vec<AnyElement>, Vec<AnyElement>) {
        if exts().is_empty() {
            return (vec![], vec![]);
        }
        let covered = self.palette_open || self.dialog.is_some() || self.confirm.is_some() || self.image_view.is_some() || self.settings_sheet || MENUS.with(|m| !m.borrow().is_empty());
        let mut host = Cx { ws: self, window, cx };
        let layers = exts().iter().filter_map(|e| e.layer(&mut host)).collect();
        let last = exts().iter().filter_map(|e| e.last(covered, &mut host)).collect();
        (layers, last)
    }
}

#[cfg(test)]
mod tests {
    use super::lists;

    #[test]
    fn a_table_row_may_hold_several_names() {
        let t = [("a.load / a.stop", ""), ("b", "")];
        assert!(lists(&t, "a.load") && lists(&t, "a.stop") && lists(&t, "b"));
        assert!(!lists(&t, "a") && !lists(&t, "a.load / a.stop"));
    }

    /** Core's names win, so an extension that repeats one would never hear of it; and two can't share one. */
    #[test]
    fn extensions_add_names_core_and_each_other_lack() {
        let names = |t: &[(&'static str, &'static str)]| t.iter().flat_map(|(n, _)| n.split(" / ")).collect::<Vec<&'static str>>();
        let core: Vec<&str> = crate::ui::docs::core_names();
        let mut seen: std::collections::HashSet<(&str, &str)> = Default::default();
        for e in super::exts() {
            assert!(seen.insert(("ext", e.name())), "{} twice", e.name());
            for (kind, t) in [("node", e.nodes()), ("action", e.actions()), ("call", e.calls())] {
                for n in names(t) {
                    assert!(!core.contains(&n), "{}: core has {n}", e.name());
                    assert!(seen.insert((kind, n)), "{}: {n} is another extension's", e.name());
                }
            }
        }
    }
}
