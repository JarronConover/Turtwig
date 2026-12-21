/*! Regions: a node marked `"region": true` draws as its own cached GPUI view, redrawn only when what it
reads changes (see SETTINGS.md); what it registers while drawing is kept for the frames that reuse it. */

use super::expr::first_field;
use crate::workspace::Workspace;
use gpui_kit::*;
use jaq_json::Val;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

thread_local! {
    /** The regions being drawn, innermost last. */
    static OWNERS: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
    /** Drawers with a looping animation that wants frames (at this many a second), and when each last had one. */
    static WANTED: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    static LAST_TICK: RefCell<HashMap<String, std::time::Instant>> = RefCell::new(HashMap::new());
    /** Animation frames asked for, by drawer, since the last perf summary. */
    pub(crate) static ASKED: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
    /** Drawers waiting on a display frame for their next tick (one wait each). */
    static WAITING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/** An animation drawn by `owner` wants frames, `fps` a second. */
pub(crate) fn want_frame(owner: &str, fps: f64) {
    WANTED.with(|w| {
        let mut w = w.borrow_mut();
        let e = w.entry(owner.to_string()).or_insert(fps);
        *e = e.max(fps);
    });
}

/** After `owner` drew: once its animation's next frame is due, the view drawing now (`owner`'s) draws
again. Display frames count the time (timers lag when the app is in the background). */
pub(crate) fn frame_if_wanted(owner: &str, window: &mut Window) {
    if let Some(fps) = WANTED.with(|w| w.borrow_mut().remove(owner)) {
        if WAITING.with(|w| w.borrow_mut().insert(owner.to_string())) {
            tick_when_due(window, owner.to_string(), window.current_view(), fps);
        }
    }
}

fn tick_when_due(window: &mut Window, owner: String, view: EntityId, fps: f64) {
    window.on_next_frame(move |window, cx| {
        let due = LAST_TICK.with(|t| t.borrow().get(&owner).is_none_or(|at| at.elapsed().as_secs_f64() >= 0.95 / fps.max(1.)));
        if due {
            WAITING.with(|w| w.borrow_mut().remove(&owner));
            LAST_TICK.with(|t| t.borrow_mut().insert(owner.clone(), std::time::Instant::now()));
            ASKED.with(|a| *a.borrow_mut().entry(owner).or_default() += 1);
            cx.notify(view);
        } else {
            tick_when_due(window, owner, view, fps);
        }
    });
}

/** The region whose drawing is under way ("" for the window's own). */
pub(crate) fn owner() -> String {
    OWNERS.with(|o| o.borrow().last().cloned().unwrap_or_default())
}

/** Every region whose drawing is under way, outermost first. */
pub(crate) fn owners() -> Vec<String> {
    OWNERS.with(|o| o.borrow().clone())
}

pub(crate) fn push_owner(id: &str) {
    OWNERS.with(|o| o.borrow_mut().push(id.to_string()));
}

pub(crate) fn pop_owner() {
    OWNERS.with(|o| {
        o.borrow_mut().pop();
    });
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fingerprint(pub u64);

/** Node types that draw from the workspace rather than the context, so they bring their own news. */
pub(crate) const BUILTINS: &[&str] = &["transcript", "composer", "waiting", "screen", "diff", "attachments"];

/** The context paths a node's expressions read, the built-ins inside it, and whether it reads it all. */
#[derive(Default, Clone)]
pub(crate) struct Deps {
    pub paths: Vec<Vec<String>>,
    pub builtins: Vec<(String, Value)>,
    pub everything: bool,
}

/** Style keys that place and size a region's box rather than the node inside it. */
const OUTER: &[&str] = &["width", "height", "min_width", "min_height", "max_width", "max_height", "grow", "shrink", "basis", "margin", "position", "top", "left", "right", "bottom", "self", "aspect_ratio", "row_span"];

/** Roots read two levels deep: they hold many unrelated things (the transcript sits in `selected`). */
const DEEP: &[&str] = &["selected", "app", "state", "designer", "inbox", "settings", "data"];

pub(crate) fn deps_of(node: &Value, components: &Map<String, Value>) -> Deps {
    let mut paths = BTreeSet::new();
    let mut builtins = vec![];
    let mut everything = false;
    let mut seen = HashSet::new();
    walk(node, components, &mut paths, &mut builtins, &mut everything, &mut seen);
    Deps { paths: paths.into_iter().collect(), builtins, everything }
}

fn walk(v: &Value, comps: &Map<String, Value>, paths: &mut BTreeSet<Vec<String>>, builtins: &mut Vec<(String, Value)>, all: &mut bool, seen: &mut HashSet<String>) {
    match v {
        Value::String(s) => scan(s, paths, all),
        Value::Array(a) => a.iter().for_each(|x| walk(x, comps, paths, builtins, all, seen)),
        Value::Object(o) => {
            if let Some(kind) = o.get("type").and_then(Value::as_str) {
                if BUILTINS.contains(&kind) || crate::ext::has_node(kind) {
                    builtins.push((kind.to_string(), o.get("props").cloned().unwrap_or(Value::Null)));
                }
                // A control bound to `props.state` reads `.state.<key>` (a templated key: any state).
                if let Some(key) = o.get("props").and_then(|p| p.get("state")).and_then(Value::as_str).filter(|k| !k.is_empty()) {
                    let mut p = vec!["state".to_string()];
                    if !key.contains("{{") {
                        p.push(key.to_string());
                    }
                    paths.insert(p);
                }
                if let Some(c) = comps.get(kind).filter(|_| seen.insert(kind.to_string())) {
                    walk(c, comps, paths, builtins, all, seen);
                }
            }
            // `about` is prose: its full stops aren't the whole input.
            o.iter().filter(|(k, _)| k.as_str() != "about").for_each(|(_, x)| walk(x, comps, paths, builtins, all, seen));
        }
        _ => {}
    }
}

/** The paths an expression (or a template) reads: `.a.b` where a path starts. A bare `.`, `..` or `.[` reads
the whole input, so then everything counts, unless it sits after a `|` (or in an argument of a call after
one), where its input is what the left side already read. */
fn scan(s: &str, paths: &mut BTreeSet<Vec<String>>, all: &mut bool) {
    if !s.contains("{{") {
        return scan_expr(s, paths, all);
    }
    // Split the way ExprEngine::template does.
    let mut rest = s;
    while let Some(a) = rest.find("{{") {
        let after = &rest[a + 2..];
        let Some(e) = after.find("}}") else { return scan_expr(after, paths, all) };
        scan_expr(&after[..e], paths, all);
        rest = &after[e + 2..];
    }
}

struct Frame {
    close: u8,
    /** A `|` (not one after `as $x` or `label $x`) came earlier in this frame. */
    piped: bool,
    /** The frame's input is already relative (opened after a `|` in an outer frame). */
    inherited: bool,
    binding: bool,
    /** A string's `\( )`: closing it goes back into the string. */
    interp: bool,
    /** `any(gen; cond)`, `all(gen; cond)`: after the `;`, `.` is each of gen's outputs. */
    each_after_semi: bool,
}

fn scan_expr(s: &str, paths: &mut BTreeSet<Vec<String>>, all: &mut bool) {
    let b = s.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut frames = vec![Frame { close: 0, piped: false, inherited: false, binding: false, interp: false, each_after_semi: false }];
    // Functions defined here: a body's `.` is its caller's input, so a call where `.` is the context reads it.
    let mut defs: Vec<&str> = vec![];
    // Open `if`s: how many frames were open, and whether `.` was already relative there.
    let mut ifs: Vec<(usize, bool)> = vec![];
    let mut last_word = "";
    let mut in_string = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if in_string {
            match c {
                b'\\' if b.get(i + 1) == Some(&b'(') => {
                    let inherited = frames.last().is_some_and(|f| f.piped || f.inherited);
                    frames.push(Frame { close: b')', piped: false, inherited, binding: false, interp: true, each_after_semi: false });
                    in_string = false;
                    i += 2;
                }
                b'\\' => i += 2,
                b'"' => {
                    in_string = false;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }
        if !c.is_ascii_whitespace() && c != b'(' && !word(c) {
            last_word = "";
        }
        let depth = frames.len();
        let nested = depth > 1;
        let top = frames.last_mut().expect("the outer frame stays");
        match c {
            b'"' => {
                in_string = true;
                i += 1;
                continue;
            }
            b'(' | b'[' | b'{' => {
                let inherited = top.piped || top.inherited;
                let each_after_semi = c == b'(' && matches!(last_word, "any" | "all");
                frames.push(Frame { close: match c { b'(' => b')', b'[' => b']', _ => b'}' }, piped: false, inherited, binding: false, interp: false, each_after_semi });
                last_word = "";
                i += 1;
                continue;
            }
            b')' | b']' | b'}' if nested && top.close == c => {
                in_string = frames.pop().is_some_and(|f| f.interp);
                i += 1;
                continue;
            }
            b'|' if b.get(i + 1) != Some(&b'|') => {
                if top.binding {
                    top.binding = false;
                } else {
                    top.piped = true;
                }
                i += 1;
                continue;
            }
            b';' if nested && top.close == b';' => {
                frames.pop();
                i += 1;
                continue;
            }
            b';' => {
                top.piped = top.each_after_semi;
                top.binding = false;
                i += 1;
                continue;
            }
            b',' if top.close == b'}' => {
                top.piped = false;
                i += 1;
                continue;
            }
            _ => {}
        }
        if word(c) && (i == 0 || !word(b[i - 1]) && b[i - 1] != b'.' && b[i - 1] != b'$') {
            let mut k = i;
            while k < b.len() && word(b[k]) {
                k += 1;
            }
            let w = &s[i..k];
            match w {
                "as" | "label" => top.binding = true,
                "if" => ifs.push((depth, top.piped)),
                // An if's branches each get the if's input.
                "then" | "elif" | "else" | "end" => {
                    ifs.retain(|(d, _)| *d <= depth);
                    top.piped = ifs.last().is_some_and(|(d, piped)| *d == depth && *piped);
                    if w == "end" && ifs.last().is_some_and(|(d, _)| *d == depth) {
                        ifs.pop();
                    }
                }
                "def" => {
                    let name_at = k + b[k..].iter().take_while(|c| c.is_ascii_whitespace()).count();
                    let name_end = name_at + b[name_at..].iter().take_while(|c| word(**c)).count();
                    defs.push(&s[name_at..name_end]);
                    let Some(colon) = b[name_end..].iter().position(|c| *c == b':') else { return };
                    frames.push(Frame { close: b';', piped: false, inherited: true, binding: false, interp: false, each_after_semi: false });
                    last_word = "";
                    i = name_end + colon + 1;
                    continue;
                }
                _ if !(top.piped || top.inherited) && defs.contains(&w) => *all = true,
                _ => {}
            }
            last_word = w;
            i = k;
            continue;
        }
        if c != b'.' {
            i += 1;
            continue;
        }
        let prev = if i == 0 { b' ' } else { b[i - 1] };
        if word(prev) || matches!(prev, b']' | b')' | b'.' | b'$' | b'"' | b'?') {
            i += 1;
            continue;
        }
        let mut parts = vec![];
        let mut j = i;
        while j < b.len() && b[j] == b'.' {
            let start = j + 1;
            let mut k = start;
            while k < b.len() && word(b[k]) {
                k += 1;
            }
            if k == start {
                break;
            }
            parts.push(s[start..k].to_string());
            j = k;
        }
        if parts.is_empty() {
            // A dot before a digit is a number; any other lone one is the whole input.
            if !b.get(i + 1).is_some_and(u8::is_ascii_digit) && !(top.piped || top.inherited) {
                *all = true;
            }
            i += 1;
            continue;
        }
        let depth = if DEEP.contains(&parts[0].as_str()) { 2 } else { 1 };
        parts.truncate(depth);
        paths.insert(parts);
        i = j;
    }
}

/** Hashes of context values by the `Rc` they live in, so the shared bulk is hashed once per build. Each
entry holds its value, so no other value can come to live at that address while it's remembered. */
#[derive(Default)]
pub(crate) struct HashMemo {
    by_ptr: HashMap<usize, (Val, u64)>,
    generation: u64,
}

impl HashMemo {
    pub fn hash(&mut self, v: &Val) -> u64 {
        let ptr = match v {
            Val::Arr(a) => Rc::as_ptr(a) as *const () as usize,
            Val::Obj(o) => Rc::as_ptr(o) as *const () as usize,
            _ => 0,
        };
        if let Some((_, h)) = self.by_ptr.get(&ptr).filter(|_| ptr != 0) {
            return *h;
        }
        let mut s = std::collections::hash_map::DefaultHasher::new();
        v.hash(&mut s);
        let h = s.finish();
        if ptr != 0 {
            self.by_ptr.insert(ptr, (v.clone(), h));
        }
        h
    }

    pub fn len(&self) -> usize {
        self.by_ptr.len()
    }

    /** A new context: the old one's pointers may be reused. */
    pub fn reset(&mut self, generation: u64) {
        if generation != self.generation {
            self.by_ptr.clear();
            self.generation = generation;
        }
    }
}

pub(crate) fn path_value(ctx: &Val, path: &[String]) -> Val {
    path.iter().fold(ctx.clone(), |v, k| first_field(&v, k))
}

/** What a region registered while drawing, for the frames that reuse it. */
#[derive(Default, Clone)]
pub(crate) struct Kept {
    pub clickables: Vec<(String, String, Value)>,
    pub menus: Vec<(String, String, Rc<Vec<Value>>, Val)>,
    pub tooltips: Vec<(String, String)>,
    pub drops: Vec<super::drive::DropTarget>,
    pub hovers: Vec<(String, Option<Value>, Option<Value>)>,
    pub keys: Vec<(String, Vec<(String, Value)>, Option<Value>)>,
    pub focused: Option<String>,
}

/** Where each registry stood when a region began drawing. */
pub(crate) struct Marks {
    clickables: usize,
    menus: usize,
    tooltips: usize,
    drops: usize,
    hovers: usize,
    keys: usize,
    focused: Option<String>,
}

/** A region's view: draws its node through the workspace when GPUI asks, and only then. */
pub struct Region {
    ws: WeakEntity<Workspace>,
    id: String,
    node: Value,
    ctx: Val,
    path: String,
    motion_off: usize,
    /** The size it came out at when last drawn, for laying it out while it's reused. */
    size: Rc<std::cell::Cell<Option<(f32, f32)>>>,
}

impl Render for Region {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws) = self.ws.upgrade() else { return div().into_any_element() };
        let me = cx.entity().downgrade();
        let (id, node, ctx, path, motion_off) = (self.id.clone(), self.node.clone(), self.ctx.clone(), self.path.clone(), self.motion_off);
        let el = ws.update(cx, |ws, cx| ws.draw_region(&id, me, &node, &ctx, &path, motion_off, window, cx));
        frame_if_wanted(&self.id, window);
        let size = self.size.clone();
        let measure = canvas(move |b, _, _| size.set(Some((f32::from(b.size.width), f32::from(b.size.height)))), |_, _, _, _| {}).absolute().inset_0();
        div().relative().size_full().flex().flex_col().child(el).child(measure).into_any_element()
    }
}

impl Workspace {
    pub(crate) fn begin_kept(&self) -> Marks {
        let (tooltips, drops, hovers, keys, focused) = super::drive::ui(|u| (u.tooltips.len(), u.drops.len(), u.hovers.len(), u.keys.len(), u.focused.take()));
        Marks { clickables: self.clickables.len(), menus: self.menus.len(), tooltips, drops, hovers, keys, focused }
    }

    /** Draws a list row (lists draw them as they lay out, after their region's drawing) as `owner`'s:
    what it registers is kept with that region, and its animations redraw that region. */
    pub(crate) fn as_owner<R>(&mut self, owner: &str, window: &mut Window, f: impl FnOnce(&mut Self, &mut Window) -> R) -> R {
        let mark = (!owner.is_empty()).then(|| {
            push_owner(owner);
            self.begin_kept()
        });
        let out = f(self, window);
        if let Some(m) = mark {
            pop_owner();
            self.end_kept(owner, m);
        }
        frame_if_wanted(owner, window);
        out
    }

    /** Moves what was registered since `m` to region `id` (added to: a list draws its rows later). */
    pub(crate) fn end_kept(&mut self, id: &str, m: Marks) {
        let kept = self.kept.entry(id.to_string()).or_default();
        kept.clickables.extend(self.clickables.drain(m.clickables.min(self.clickables.len())..));
        kept.menus.extend(self.menus.drain(m.menus.min(self.menus.len())..));
        super::drive::ui(|u| {
            kept.tooltips.extend(u.tooltips.drain(m.tooltips.min(u.tooltips.len())..));
            kept.drops.extend(u.drops.drain(m.drops.min(u.drops.len())..));
            kept.hovers.extend(u.hovers.drain(m.hovers.min(u.hovers.len())..));
            kept.keys.extend(u.keys.drain(m.keys.min(u.keys.len())..));
            if let Some(f) = u.focused.take() {
                kept.focused = Some(f);
            }
            u.focused = m.focused;
        });
    }

    /** Changes when anything a region draws from does: the values at the paths it reads, its built-ins'
    news, and what all regions share (settings, window size, interactions the context doesn't hold). */
    fn region_fingerprint(&self, deps: &Deps, ctx: &Val, cx: &App) -> Fingerprint {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        (self.settings_rev, self.window_size.0.to_bits(), self.window_size.1.to_bits()).hash(&mut s);
        if deps.everything {
            self.ctx_generation.get().hash(&mut s);
        }
        let mut memo = self.hash_memo.borrow_mut();
        memo.reset(self.ctx_generation.get());
        for p in &deps.paths {
            memo.hash(&path_value(ctx, p)).hash(&mut s);
        }
        drop(memo);
        // Built-ins draw from the workspace. The costly ones (a transcript) name what they read, so most
        // updates of the workspace leave them be; the rest take any update of it as news. An extension's node
        // says what its news is (`AppExt::news`).
        if deps.builtins.iter().any(|(kind, _)| BUILTINS.contains(&kind.as_str()) && !matches!(kind.as_str(), "transcript" | "attachments" | "waiting")) {
            self.updates.hash(&mut s);
        }
        for (kind, props) in &deps.builtins {
            let props = self.exprs.resolve(props, ctx);
            self.builtin_news(kind, &props, cx).hash(&mut s);
        }
        Fingerprint(s.finish())
    }

    fn builtin_news(&self, kind: &str, props: &Value, cx: &App) -> u64 {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        (kind, props.to_string()).hash(&mut s);
        match kind {
            "transcript" | "waiting" | "composer" | "attachments" => {
                let id = props.get("chat").and_then(Value::as_str).map(str::to_string).or_else(|| self.current_chat().map(|c| c.id.clone()));
                id.hash(&mut s);
                if let Some(id) = &id {
                    self.transcripts.get(id).map(|t| (t.revision, t.start, t.items.len(), t.live.is_some())).hash(&mut s);
                    self.chat(id).map(|c| serde_json::to_string(c).unwrap_or_default()).hash(&mut s);
                    self.composer_texts.get(id).hash(&mut s);
                    // The message box grows a row when its text wraps, found while laying it out: draw the region
                    // again then, or a reused one keeps its old height and the buttons sit a row off until the next key.
                    self.composers.get(id).map(|c| c.read(cx).shown_rows()).hash(&mut s);
                    self.attachments_json(id).to_string().hash(&mut s);
                    self.queued.get(id).hash(&mut s);
                    self.quotes.get(id).hash(&mut s);
                    self.picks.get(id).hash(&mut s);
                    self.select_tip.as_ref().filter(|t| &t.chat == id).map(|t| format!("{:?}", t.at)).hash(&mut s);
                    // What the transcript's own view reads besides: opened steps, loading older lines, a
                    // dropped transcript's last reply, subagent chats, the selection (chip, follow), images.
                    let mut opened: Vec<&String> = self.expanded_tools.iter().filter(|k| k.starts_with(id.as_str())).collect();
                    opened.sort();
                    opened.hash(&mut s);
                    self.loading_earlier.get(id).hash(&mut s);
                    self.dropped.get(id).hash(&mut s);
                    self.sub_chats.iter().filter(|(p, _)| p == id).map(|(_, c)| (&c.id, &c.state, &c.name)).collect::<Vec<_>>().hash(&mut s);
                    self.current_chat().map(|c| c.id == *id).hash(&mut s);
                    self.thumbs.len().hash(&mut s);
                    self.row_times.len().hash(&mut s);
                }
            }
            "diff" => {
                self.selected.hash(&mut s);
                for (k, d) in &self.diffs {
                    (k, Rc::as_ptr(&d.files) as *const () as usize, d.loading, &d.error).hash(&mut s);
                }
            }
            k if !BUILTINS.contains(&k) => self.ext_news(k, props).hash(&mut s),
            _ => self.selected.hash(&mut s),
        }
        s.finish()
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_region(&mut self, id: &str, me: WeakEntity<Region>, node: &Value, ctx: &Val, path: &str, motion_off: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.kept.remove(id);
        crate::ui::anim::clear(id);
        self.thumbs.clear(id);
        self.region_views.insert(id.to_string(), me);
        self.region_children.remove(id);
        {
            let mut p = self.perf.borrow_mut();
            p.regions_drawn.push(id.to_string());
            p.region_renders += 1;
            p.frame_regions.push(id.to_string());
            *p.regions_total.entry(id.to_string()).or_default() += 1;
        }
        self.motion.borrow_mut().drew(id);
        let m = self.begin_kept();
        push_owner(id);
        let saved = std::mem::replace(&mut self.motion_off, motion_off);
        let mut els = self.render(node, ctx, path, window, cx);
        self.motion_off = saved;
        pop_owner();
        self.end_kept(id, m);
        if els.len() == 1 {
            els.pop().unwrap_or_else(|| div().into_any_element())
        } else {
            div().size_full().flex().flex_col().children(els).into_any_element()
        }
    }

    /** A node marked as a region: a box with the node's own size and placement holding its view, which is
    drawn again only when its fingerprint moved (the node itself fills the box). */
    pub(crate) fn place_region(&mut self, obj: &Map<String, Value>, ctx: &Val, path: &str, id: &str, st: &Map<String, Value>, cx: &mut Context<Self>) -> AnyElement {
        let mut node = obj.clone();
        node.remove("region");
        node.remove("for");
        // Where the node sits and how big it is belong to the box; inside, the node fills it.
        if let Value::Object(style) = node.entry("style").or_insert_with(|| Value::Object(Map::new())) {
            for k in OUTER {
                style.remove(*k);
            }
            style.insert("width".into(), "full".into());
            style.insert("height".into(), "full".into());
        }
        let mut outer: Map<String, Value> = OUTER.iter().filter_map(|k| st.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
        let node = Value::Object(node);
        let deps = match self.region_deps.get(path) {
            Some((rev, d)) if *rev == self.settings_rev => d.clone(),
            _ => {
                let d = deps_of(&node, &self.settings.components);
                self.region_deps.insert(path.to_string(), (self.settings_rev, d.clone()));
                d
            }
        };
        if deps.everything {
            self.perf.borrow_mut().reads_everything.insert(id.to_string());
        }
        let t = std::time::Instant::now();
        let fp = self.region_fingerprint(&deps, ctx, cx);
        // Which chats' transcripts this region draws, for `Event::ChatLive`.
        for (kind, props) in &deps.builtins {
            if kind == "transcript" {
                let props = self.exprs.resolve(props, ctx);
                let chat = props.get("chat").and_then(Value::as_str).map(str::to_string).or_else(|| self.current_chat().map(|c| c.id.clone()));
                if let Some(chat) = chat {
                    self.transcript_regions.entry(chat).or_default().insert(id.to_string());
                }
            }
        }
        {
            let mut perf = self.perf.borrow_mut();
            let spent = perf.spans.get("fingerprints").copied().unwrap_or(0.) + t.elapsed().as_secs_f32() * 1000.;
            perf.spans.insert("fingerprints", spent);
        }
        if std::env::var("ABX_REGION_DEBUG").is_ok() {
            let mut memo = self.hash_memo.borrow_mut();
            let now: Vec<(String, u64)> = deps.paths.iter().map(|p| (p.join("."), memo.hash(&path_value(ctx, p)))).collect();
            drop(memo);
            let before = self.region_debug.insert(id.to_string(), now.clone()).unwrap_or_default();
            for (k, h) in &now {
                if before.iter().any(|(bk, bh)| bk == k && bh != h) {
                    self.perf.borrow_mut().regions_fresh.push(format!("{id} <- {k}"));
                }
            }
        }
        let ws = cx.entity().downgrade();
        let (entity, fresh) = match self.regions.get(id).cloned() {
            Some((e, old)) if old == fp && !self.refresh_now => (e, false),
            Some((e, _)) => {
                let (n, c, p, mo) = (node, ctx.clone(), path.to_string(), self.motion_off);
                e.update(cx, |r, _| {
                    (r.node, r.ctx, r.path, r.motion_off) = (n, c, p, mo);
                    r.size.set(None);
                });
                (e, true)
            }
            None => {
                let (n, c, p, mo, i) = (node, ctx.clone(), path.to_string(), self.motion_off, id.to_string());
                (cx.new(|_| Region { ws, id: i, node: n, ctx: c, path: p, motion_off: mo, size: Default::default() }), true)
            }
        };
        // A list that jumps lays a row out, and once more in the same frame before it's painted: without the size it
        // comes out at, the row would have no height until something in it changed.
        let measured = entity.read(cx).size.get();
        let fresh = fresh || measured.is_none();
        self.regions.insert(id.to_string(), (entity.clone(), fp));
        self.regions_placed.insert(id.to_string());
        let parent = owner();
        crate::ext::region_placed(id, &parent, fresh);
        if !parent.is_empty() {
            self.region_children.entry(parent).or_default().push(id.to_string());
        }
        if self.motion.borrow().log_moves.iter().any(|p| id.starts_with(p.as_str())) {
            super::motion::log_line(&format!("region {id} fresh={fresh} measured={measured:?} frame={}", self.motion.borrow().frame));
        }
        let view = AnyView::from(entity);
        // Along its parent's axis a region's size is its content's; across it the parent stretches it.
        let (axis, along) = if self.in_row { ("width", 2) } else { ("height", 3) };
        let sized_by_content = !outer.contains_key(axis) && !outer.contains_key("grow") && !outer.contains_key("basis");
        let inside = if fresh {
            let mut p = self.perf.borrow_mut();
            p.regions_fresh.push(id.to_string());
            *p.fresh_total.entry(id.to_string()).or_default() += 1;
            drop(p);
            view.into_any_element()
        } else {
            // Reused, it's laid out from the box alone: one sized by its content keeps the height it had.
            if let Some((w, h)) = measured.filter(|_| sized_by_content) {
                outer.insert(axis.into(), Value::from(if along == 2 { w } else { h } as f64));
            }
            let mut full = StyleRefinement::default();
            full.size.width = Some(relative(1.).into());
            full.size.height = Some(relative(1.).into());
            view.cached(full).into_any_element()
        };
        let mut boxed = super::style::apply(div(), &outer, &self.settings.theme).flex().flex_col();
        if fresh && sized_by_content {
            boxed = if self.in_row { boxed.w_auto() } else { boxed.h_auto() };
        }
        boxed.child(inside).into_any_element()
    }

    /** Before a frame: what last frame's regions registered joins the window's own, and regions no longer
    placed are let go. */
    pub(crate) fn settle_regions(&mut self) {
        let mut placed = std::mem::take(&mut self.regions_placed);
        // A region reused from its cache didn't place the regions inside it; they're still on screen.
        let mut todo: Vec<String> = placed.iter().cloned().collect();
        while let Some(id) = todo.pop() {
            for kid in self.region_children.get(&id).into_iter().flatten() {
                if placed.insert(kid.clone()) {
                    todo.push(kid.clone());
                }
            }
        }
        self.region_children.retain(|id, _| placed.contains(id));
        self.regions.retain(|id, _| placed.contains(id));
        for regions in self.transcript_regions.values_mut() {
            regions.retain(|id| placed.contains(id));
        }
        self.transcript_regions.retain(|_, r| !r.is_empty());
        self.kept.retain(|id, _| placed.contains(id));
        self.region_views.retain(|id, _| placed.contains(id));
        for k in self.kept.values() {
            self.clickables.extend(k.clickables.iter().cloned());
            self.menus.extend(k.menus.iter().cloned());
        }
        let kept: Vec<Kept> = self.kept.values().cloned().collect();
        super::drive::ui(|u| {
            for k in &kept {
                u.tooltips.extend(k.tooltips.iter().cloned());
                u.drops.extend(k.drops.iter().cloned());
                u.hovers.extend(k.hovers.iter().cloned());
                u.keys.extend(k.keys.iter().cloned());
                if u.focused.is_none() {
                    u.focused = k.focused.clone();
                }
            }
        });
        crate::ui::anim::keep(&placed);
        self.thumbs.keep(&placed);
        // A list gone from the screen keeps where it was scrolled to, not its rows and the whole context they were built from.
        let (frame, lists) = (self.render_generation, &mut self.virtual_lists);
        self.lists_built.retain(|id, b| {
            let on = b.on_screen(&placed, frame);
            if let (false, Some(l)) = (on, lists.get_mut(id)) {
                l.2 = Default::default();
            }
            on
        });
        self.motion.borrow_mut().live_owners = placed.clone();
        self.drop_unplaced_fields(&placed);
        self.live_regions = placed;
        self.refresh_now = std::mem::take(&mut self.refresh_regions);
    }

    /** Asks `owner` (a region, or "" for the window) to draw again. */
    pub(crate) fn notify_owner(&self, owner: &str, cx: &mut Context<Self>) {
        match self.region_views.get(owner).and_then(WeakEntity::upgrade) {
            Some(r) => r.update(cx, |_, cx| cx.notify()),
            None => cx.notify(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::deps_of;
    use serde_json::{json, Map};

    #[test]
    fn reads_the_paths_its_expressions_start() {
        let node = json!({"for": ".app.drag as $d | .sections | map(.x)", "as": "s", "children": [
            {"if": ".state.sidebar_open and (.s.items | length) > 0", "props": {"text": "{{ $d.kind // .selected.chat.name }} 1.5"}}]});
        let d = deps_of(&node, &Map::new());
        let paths: Vec<String> = d.paths.iter().map(|p| p.join(".")).collect();
        assert_eq!(paths, ["app.drag", "s", "sections", "selected.chat", "state.sidebar_open", "x"]);
        assert!(!d.everything);
        assert!(deps_of(&json!({"props": {"text": "{{ . | length }}"}}), &Map::new()).everything);
        assert!(deps_of(&json!({"for": ".items[] | select(.ok)"}), &Map::new()).paths.iter().any(|p| p == &["ok"]));
        assert_eq!(deps_of(&json!({"type": "transcript"}), &Map::new()).builtins.len(), 1);
        let bound = |k: &str| deps_of(&json!({"type": "input", "props": {"state": k}}), &Map::new()).paths.iter().map(|p| p.join(".")).collect::<Vec<_>>();
        assert_eq!(bound("todo.quick"), ["state.todo.quick"]);
        assert!(bound("draft_{{ .id }}").contains(&"state".to_string()));
        assert!(!deps_of(&json!({"about": "One icon. Click opens it.", "props": {"text": "{{ .x }}"}}), &Map::new()).everything);
        let all = |t: &str| deps_of(&json!({"props": {"text": t}}), &Map::new()).everything;
        // After a pipe, `.` is what the left side read.
        for relative in ["{{ .n | if . < 10 then 1 else 2 end }}", "{{ .items | map(select(. != null)) }}", "{{ .n | \"\\(.)\" }}", "{{ .x | .[0] }}", "{{ .a | ., .b }}", "{{ .x | if . == \"a\" then 1 elif . == \"b\" then . else . end }}", "{{ .a | if .b then (.c | if . then . else . end) else . end | . }}"] {
            assert!(!all(relative), "{relative}");
        }
        assert!(!all("{{ def mmss: (if . < 0 then 0 else . end | floor) as $s | \"\\($s / 60 | floor)\"; .p | mmss }}"));
        assert!(!all("{{ .props.r.id as $id | if any((.s // [])[]; . == $id) then 1 else 2 end }}"));
        for whole in ["{{ def f: .; f }}", "{{ def f(g): g; f(.) }}", "{{ \"\\(.)\" }}", "{{ . as $c | . }}", "{{ {a: (.x | .), b: .} }}", "{{ if .a then .b | f else . end }}", "{{ if .a then 1 elif . then 2 else 3 end }}", "{{ if (.a | if . then 1 else 2 end) then . else 3 end }}", "{{ f(.a | .; .) }}", "{{ .x }} and {{ . }}", "{{ (.a | .) , . }}", "{{ .a | \"x\" }} {{ . }}"] {
            assert!(all(whole), "{whole}");
        }
    }
}
