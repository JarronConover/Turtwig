/*! Settings are the whole app: views, components, theme, state, keys, and commands, as JSON with
comments, deep-merged over the box's layers and the built-in defaults (which are themselves just settings). */

pub use abox_ext::parse_color;
use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::PathBuf;

use crate::layers;

/** Core's defaults: what every a.box has before any layer (see `layers`). */
pub const DEFAULTS: &str = include_str!("../core-settings.jsonc");

/** No section is needed for the rest to load: one that is missing or half there never takes the file down. */
#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    /** The default host's connection; `local` (this Mac's daemon) and `hosts.<name>.connection` are read
    from `raw` (see `behavior::host_specs`). */
    #[serde(default)]
    pub connection: Connection,
    /** Named colors, fonts, and sizes; nodes refer to them as `@name`. Already resolved for the window's
    appearance: in light, `theme.light` is merged over the rest (see `resolve_theme`). */
    #[serde(default)]
    pub theme: std::rc::Rc<Map<String, Value>>,
    /** UI state and its starting values; actions change it, expressions read it as `.state`. */
    #[serde(default)]
    pub state: Map<String, Value>,
    /** Root views by name; `main` is the window. */
    #[serde(default)]
    pub views: Map<String, Value>,
    /** Reusable nodes, used as `{"type": "<Name>", "props": {...}}`. */
    #[serde(default)]
    pub components: Map<String, Value>,
    #[serde(default)]
    pub keys: Vec<Value>,
    /** Extra command palette entries: `{"label", "do", "if"}`. */
    #[serde(default)]
    pub commands: Vec<Value>,
    #[serde(default)]
    pub chat: std::rc::Rc<Value>,
    /** Layout glides, enter animations, and style easing (see SETTINGS.md, Motion). */
    #[serde(default)]
    pub motion: Value,
    /** Actions to run when something happens: chat.waiting, chat.finished, chat.stopped, designer.finished. */
    #[serde(default)]
    pub events: Map<String, Value>,
    /** Inline Rust scripts by name (more in `scripts/NAME.rs`); see SETTINGS.md, Scripts. */
    #[serde(default)]
    pub scripts: Map<String, Value>,
    /** `badge`: a template for the Dock icon's badge (empty or null hides it). */
    #[serde(default)]
    pub dock: Value,
    /** Where chats and worktrees run, by host (`box`, `mac`): `label`, `icon`, `color`. Read as `.hosts`. */
    #[serde(default)]
    pub hosts: Value,
    /** A sound per event (`chat.finished`, `chat.question`, `chat.waiting`, ...), plus `volume`, `when`, `enabled`. */
    #[serde(default)]
    pub sounds: Value,
    /** The designer: `add_dirs` (folders it may read besides the settings folder), `prompt`, and for Claude Code `tools`,
    `permission_mode`. Which agent it runs on is bin/agent's to say (agent.rs). */
    #[serde(default)]
    pub designer: Value,
    /** The logo (art, colors, tile) drawn by `logo` nodes, the Dock, and the bundle icon; see SETTINGS.md, Logo. */
    #[serde(default)]
    pub logo: Value,
    /** Look of the built-in diff view. */
    #[serde(default)]
    pub diff: Value,
    /** Every other top-level section (window, strings, dialogs, palette, mouse, sidebar, daemon, inspect, ...),
    read with `Settings::get("section.key")`. */
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    /** Problems with layers and `patch` (unknown names, ids and the like), shown with other settings problems. */
    #[serde(skip)]
    pub warnings: Vec<String>,
    /** The layers under these settings, for what they bring besides settings (scripts). */
    #[serde(skip)]
    pub layers: std::rc::Rc<Vec<layers::Layer>>,
    /** The merged settings as JSON (after `patch`), for `.settings` and runtime patches from scripts. */
    #[serde(skip)]
    pub raw: Value,
    /** Whether `theme` was resolved for a light appearance (`set_light` at the time it was built). */
    #[serde(skip)]
    pub light: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub ssh_host: String,
    /** Extra `ssh` arguments for the box connection. */
    pub ssh_options: Vec<String>,
    /** How often to copy skills, CLAUDE.md and the like to the box (`bin/env-push`); 0 (unless a layer
    says says otherwise) turns it off. */
    pub env_push_seconds: u64,
}

impl Default for Connection {
    fn default() -> Self {
        let ssh_options = ["-o", "ConnectTimeout=20", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"].map(String::from).to_vec();
        Self { ssh_host: String::new(), ssh_options, env_push_seconds: 0 }
    }
}

impl Default for Settings {
    fn default() -> Self {
        let (layers, mut warnings) = box_layers();
        let mut s = build(core_value(), &layers, None).expect("built-in settings are complete");
        warnings.append(&mut s.warnings);
        Self { warnings, layers: std::rc::Rc::new(layers), ..s }
    }
}

/** Files the app keeps for itself, not backed up: beside the test settings when AGENT_BOX_SETTINGS_DIR
is set, else ~/.agent-box/cache. */
pub fn cache_dir() -> PathBuf {
    match std::env::var("AGENT_BOX_SETTINGS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d).join("cache"),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/cache"),
    }
}

/** The settings folder: `AGENT_BOX_SETTINGS_DIR`, else ~/.agent-box/state/settings. */
pub fn dir() -> PathBuf {
    match std::env::var("AGENT_BOX_SETTINGS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/state/settings"),
    }
}

pub fn path() -> PathBuf {
    dir().join("settings.jsonc")
}

/** a.box's source checkout: `AGENT_BOX_SOURCE`, else `app.source_dir` from the user's file or the
built-in defaults (read before the merged settings exist, since the live defaults live there). */
pub fn source_dir() -> PathBuf {
    if let Ok(p) = std::env::var("AGENT_BOX_SOURCE") {
        if !p.is_empty() {
            return PathBuf::from(crate::script::expand(&p));
        }
    }
    let from = |text: &str| serde_json_lenient::from_str::<Value>(text).ok().and_then(|v| v.pointer("/app/source_dir").and_then(Value::as_str).map(str::to_string));
    let user = std::fs::read_to_string(path()).ok().and_then(|t| from(&t));
    let dir = user.or_else(|| from(DEFAULTS)).unwrap_or_else(|| "~/dev/agent-box".into());
    PathBuf::from(crate::script::expand(&dir))
}

/** A defaults file read live instead of the built-in copy: `AGENT_BOX_DEFAULTS`, or the source checkout's
`core-settings.jsonc` when it exists. Editing it reloads the app like any settings change.
Builds from before layers read `rust/app/default-settings.jsonc`, which was all of a.box. No file may have that
name again: such a build would take it for everything there is, while it waits to be restarted on a newer one. */
pub fn live_defaults_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AGENT_BOX_DEFAULTS") {
        return Some(PathBuf::from(p));
    }
    let p = source_dir().join("rust/app/core-settings.jsonc");
    p.exists().then_some(p)
}

pub fn defaults_text() -> String {
    live_defaults_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| DEFAULTS.to_string())
}

/** Core's defaults, parsed (the built-in copy when the live file doesn't parse). */
pub fn core_value() -> Value {
    serde_json_lenient::from_str(&defaults_text()).or_else(|_| serde_json_lenient::from_str(DEFAULTS)).expect("built-in settings parse")
}

/** What a person's settings go over on a box with classic. */
#[cfg(test)]
pub fn defaults_value() -> Value {
    layers::defaults(core_value(), &box_layers().0).0
}

/** The names of this box's layers, from its settings file, and what is wrong with them. On a box from before
layers, settings that don't mention them (an old copy put back, a file that doesn't parse) have what it had. */
fn layer_names() -> (Vec<String>, Vec<String>) {
    // Tests see the whole app, whatever the machine they run on has set up.
    if cfg!(test) {
        return (vec![layers::CLASSIC.into()], vec![]);
    }
    match std::fs::read_to_string(path()).ok().and_then(|t| layers::named_in(&t)) {
        None if crate::first_start::was_in_use() => (layers::IN_USE.iter().map(|n| n.to_string()).collect(), vec![]),
        setting => layers::names(setting.as_ref()),
    }
}

/** This box's layers, loaded, and what is wrong with them. */
pub fn box_layers() -> (Vec<layers::Layer>, Vec<String>) {
    let (names, mut problems) = layer_names();
    let (loaded, more) = layers::load_all(&names);
    problems.extend(more);
    (loaded, problems)
}

/** The user's file over the layers it names, over core's defaults. Objects merge key by key; `keys` merge by `id`,
else by `key` and `if` together, and `commands` by `id`, else `label`; an event given as a list of handlers adds
to the default's (by `id`); any other array replaces the default; `null` removes a default. */
pub fn load() -> Result<Settings> {
    let core: Value = serde_json_lenient::from_str(&defaults_text()).context("parsing the default settings")?;
    let p = path();
    let user = match p.exists() {
        true => {
            let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
            Some(serde_json_lenient::from_str(&text).with_context(|| format!("parsing {}", p.display()))?)
        }
        false => None,
    };
    let (layers, mut warnings) = box_layers();
    let mut s = build(core, &layers, user)?;
    warnings.append(&mut s.warnings);
    s.warnings = warnings;
    s.layers = std::rc::Rc::new(layers);
    Ok(s)
}

/** Core, then the layers, then the user's own settings, whose `patch` runs last. */
fn build(core: Value, layers: &[layers::Layer], user: Option<Value>) -> Result<Settings> {
    let (mut base, mut warnings) = layers::defaults(core, layers);
    if let Some(mut user) = user {
        let ops = layers::take_patch(&mut user);
        merge(&mut base, user, "");
        warnings.extend(crate::ui::patch::apply(&mut base, &ops));
    }
    let mut s = from_raw(base)?;
    s.warnings = warnings;
    Ok(s)
}

/** The user's own settings file, parsed (an empty object when it's missing or doesn't parse). */
pub fn user_value() -> Value {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json_lenient::from_str(&t).ok()).unwrap_or_else(|| Value::Object(Map::new()))
}

/** Writes one value into the user's settings file (comments and layout kept); `key` is dotted
(`daemon.state_repo_url`). */
pub fn set_value(key: &[String], value: &Value) -> Result<()> {
    let p = path();
    let text = std::fs::read_to_string(&p).unwrap_or_else(|_| "{\n}\n".into());
    let out = crate::jsonc_edit::set(&text, key, value).with_context(|| format!("editing {}", p.display()))?;
    std::fs::write(&p, out).with_context(|| format!("writing {}", p.display()))
}

/** Settings from already-merged JSON, with `theme` resolved for the current appearance (`is_light`). It has no
layers or warnings yet: to rebuild settings in use, `Settings::rebuilt` keeps theirs. */
fn from_raw(raw: Value) -> Result<Settings> {
    let mut s: Settings = serde_json::from_value(raw.clone()).context("settings")?;
    s.raw = raw;
    s.light = is_light();
    s.theme = std::rc::Rc::new(resolve_theme(&s.theme, s.light));
    Ok(s)
}

/** The window's effective appearance (`window.appearance`, with "system" following macOS), set by
`workspace::apply_appearance`; settings built afterwards resolve `theme` for it. */
static LIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_light(light: bool) {
    LIGHT.store(light, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_light() -> bool {
    LIGHT.load(std::sync::atomic::Ordering::Relaxed)
}

/** The theme as nodes see it: without its `light` section, which in a light appearance is merged over the
other tokens (objects key by key, like settings files; `null` removes a token). */
pub fn resolve_theme(theme: &Map<String, Value>, light: bool) -> Map<String, Value> {
    let mut out = theme.clone();
    let overrides = out.remove("light");
    if !light {
        return out;
    }
    let Some(Value::Object(o)) = overrides else { return out };
    let mut merged = Value::Object(out);
    merge(&mut merged, Value::Object(o), "theme");
    match merged {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn same_entry(list: &str, a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (a.get("id"), b.get("id")) {
        return x == y;
    }
    match list {
        "keys" => a.get("key").is_some() && a.get("key") == b.get("key") && a.get("if") == b.get("if"),
        "commands" => a.get("label").is_some() && a.get("label") == b.get("label"),
        _ => false,
    }
}

/** In `keys` and `commands`, `{"before": "cmd-q"}` on its own names the entry (by `id`, `key` or `label`) that the
new entries after it go in front of; null is the end of the list again. */
fn before(item: &Value) -> Option<&Value> {
    item.as_object().filter(|o| o.len() == 1)?.get("before")
}

fn merge(base: &mut Value, over: Value, path: &str) {
    merge_as(base, over, path, false)
}

/** Lays a layer on the settings below it, by the same rules. Its `null` for a key nothing below has stays: that
is the key's default, as in core's own file. */
pub fn merge_layer(base: &mut Value, over: Value) {
    merge_as(base, over, "", true)
}

fn merge_as(base: &mut Value, over: Value, path: &str, layer: bool) {
    let key = path.rsplit('.').next().unwrap_or(path);
    let is_event = path.strip_prefix("events.").is_some_and(|e| !e.is_empty());
    match (base, over) {
        // An event's handler list adds to the default's; an object keeps merging into it as before.
        (b, Value::Array(o)) if is_event && !b.is_null() => {
            let mut list = match std::mem::take(b) {
                Value::Array(a) => a,
                one => vec![one],
            };
            for item in o {
                match list.iter_mut().find(|x| same_entry("", x, &item)) {
                    Some(existing) => *existing = item,
                    None => list.push(item),
                }
            }
            *b = Value::Array(list);
        }
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                if k == "$schema" {
                    continue;
                }
                if v.is_null() {
                    if b.remove(&k).is_none_or(|had| had.is_null()) && layer {
                        b.insert(k, Value::Null);
                    }
                    continue;
                }
                let child = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                merge_as(b.entry(k.clone()).or_insert(Value::Null), v, &child, layer);
            }
        }
        (Value::Array(b), Value::Array(o)) if key == "keys" || key == "commands" => {
            // New entries go at the end, or where the last `{"before": ...}` in the list says.
            let mut place = None;
            for item in o {
                if let Some(anchor) = before(&item) {
                    place = b.iter().position(|x| ["id", "key", "label"].iter().any(|k| !anchor.is_null() && x.get(k) == Some(anchor)));
                    continue;
                }
                match (b.iter_mut().find(|x| same_entry(key, x, &item)), place.as_mut()) {
                    (Some(existing), _) => *existing = item,
                    (None, Some(at)) => {
                        b.insert(*at, item);
                        *at += 1;
                    }
                    (None, None) => b.push(item),
                }
            }
        }
        (b, o) => *b = o,
    }
}

impl Settings {
    /** These settings with other merged JSON (`raw` with runtime changes on top, or as it is after the appearance
    changed): what isn't in the JSON, the layers with their scripts and the warnings, stays. */
    pub fn rebuilt(&self, raw: Value) -> Result<Settings> {
        Ok(Settings { warnings: self.warnings.clone(), layers: self.layers.clone(), ..from_raw(raw)? })
    }

    /** A value by dotted path into any section, e.g. `get("strings.connecting")` or `get("chat.labels.thinking")`. */
    pub fn get(&self, path: &str) -> Option<&Value> {
        let mut parts = path.split('.');
        let first = parts.next()?;
        let mut v = match first {
            "chat" => &self.chat,
            "motion" => &self.motion,
            "diff" => &self.diff,
            "designer" => &self.designer,
            "hosts" => &self.hosts,
            other => self.extra.get(other)?,
        };
        for p in parts {
            v = v.get(p)?;
        }
        Some(v)
    }

    /** A user-facing string from `strings`, else `default`. */
    pub fn text(&self, key: &str, default: &str) -> String {
        self.extra.get("strings").and_then(|s| s.get(key)).and_then(Value::as_str).unwrap_or(default).to_string()
    }

    /** A string by dotted path, else `default`. */
    pub fn text_at(&self, path: &str, default: &str) -> String {
        self.get(path).and_then(Value::as_str).unwrap_or(default).to_string()
    }

    /** A list of strings by dotted path, else `default`. */
    pub fn strings(&self, path: &str, default: &[&str]) -> Vec<String> {
        self.get(path).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_else(|| default.iter().map(|s| s.to_string()).collect())
    }

    /** A number by dotted path, else `default`. */
    pub fn num(&self, path: &str, default: f64) -> f64 {
        self.get(path).and_then(Value::as_f64).unwrap_or(default)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn keys_merge_by_key_and_if_and_events_add_handler_lists() {
        let mut base = json!({
            "keys": [{"key": "cmd-k", "do": "a"}, {"key": "cmd-w", "if": ".x", "do": "b"}],
            "commands": [{"label": "L", "do": "c"}],
            "events": {"chat.finished": {"if": ".app.focused | not", "do": "n"}, "chat.waiting": {"do": "w"}},
        });
        super::merge(&mut base, json!({
            "keys": [{"key": "cmd-k", "do": "a2"}, {"key": "cmd-w", "if": ".y", "do": "b2"}, {"id": "k", "key": "cmd-j", "do": "j"}],
            "commands": [{"label": "L", "do": "c2"}],
            "events": {"chat.finished": [{"id": "mine", "do": "m"}], "chat.waiting": {"do": "w2"}},
        }), "");
        assert_eq!(base["keys"].as_array().unwrap().len(), 4);
        assert_eq!(base["keys"][0]["do"], "a2");
        assert_eq!(base["keys"][1]["do"], "b");
        assert_eq!(base["commands"][0]["do"], "c2");
        assert_eq!(base["events"]["chat.finished"], json!([{"if": ".app.focused | not", "do": "n"}, {"id": "mine", "do": "m"}]));
        assert_eq!(base["events"]["chat.waiting"], json!({"do": "w2"}));
    }

    #[test]
    fn theme_light_overrides_apply_only_in_light() {
        let theme = json!({
            "window": "#000000", "text": "#f5f5f5", "accent": "@primary", "primary": "#3f6cf0",
            "select": {"background": "@pill", "radius": 6}, "glow": "#ffffff",
            "light": {"window": "#fcfcfc", "text": "#18181b", "primary": "#2b50d8", "select": {"background": "#ffffff"}, "glow": null},
        });
        let theme = theme.as_object().unwrap();
        let dark = super::resolve_theme(theme, false);
        assert_eq!(dark["window"], "#000000");
        assert_eq!(dark["glow"], "#ffffff");
        assert!(dark.get("light").is_none(), "the light section is not a token");
        let light = super::resolve_theme(theme, true);
        assert_eq!(light["window"], "#fcfcfc");
        assert_eq!(light["text"], "#18181b");
        assert_eq!(light["accent"], "@primary", "tokens without an override stay");
        assert_eq!(light["select"], json!({"background": "#ffffff", "radius": 6}), "objects merge key by key");
        assert!(light.get("glow").is_none(), "null removes a token");
        assert!(light.get("light").is_none());
        // `@accent` resolves through the light `primary`.
        let c = crate::ui::style::color(&json!("@accent"), &light).unwrap();
        assert_eq!(c, super::parse_color("#2b50d8"));
    }

    #[test]
    fn from_raw_resolves_the_theme_for_the_current_appearance() {
        let mut raw = super::defaults_value();
        raw["theme"]["light"] = json!({"window": "#fcfcfc"});
        super::set_light(true);
        let light = super::from_raw(raw.clone()).unwrap();
        super::set_light(false);
        let dark = super::from_raw(raw).unwrap();
        assert!(light.light && !dark.light);
        assert_eq!(light.theme["window"], "#fcfcfc");
        assert_ne!(dark.theme["window"], "#fcfcfc");
        assert!(light.theme.get("light").is_none() && dark.theme.get("light").is_none());
        assert_eq!(light.raw["theme"]["light"]["window"], "#fcfcfc", "raw keeps the section for rebuilding");
    }

    #[test]
    fn the_defaults_define_each_agent_the_daemon_launches() {
        let v = super::defaults_value();
        let agents = &v["daemon"]["agents"];
        assert_eq!(agents["claude"]["session"], "assigned");
        assert_eq!(agents["codex"]["transcripts"], "codex");
        assert_eq!(agents["codex"]["prompt_char"], "›");
        assert!(agents["codex"]["resume"].as_array().is_some_and(|a| a.iter().any(|x| x == "{session}")));
    }

    /** A script's `ab.patch` and a change of appearance rebuild the settings: the layers' scripts stay. */
    #[test]
    fn rebuilding_settings_keeps_their_layers() {
        let s = super::Settings::default();
        assert_eq!(s.layers.len(), 1);
        let again = s.rebuilt(s.raw.clone()).unwrap();
        assert_eq!(again.layers[0].scripts, s.layers[0].scripts);
        assert!(!again.layers[0].scripts.is_empty());
    }

    /** A box with no layers: core alone is whole, and has nothing of chats, worktrees or agents' work. */
    #[test]
    fn core_alone_loads_and_is_a_bare_window() {
        let core: serde_json::Value = serde_json_lenient::from_str(super::DEFAULTS).unwrap();
        let s = super::build(core, &[], Some(json!({"strings": {"app_name": "mine"}}))).unwrap();
        assert_eq!(s.warnings, Vec::<String>::new());
        assert_eq!(s.text("app_name", ""), "mine");
        assert_eq!(s.connection.env_push_seconds, 0, "a bare box copies nothing between machines");
        for section in ["sidebar", "usage", "system", "worktree", "quest_journal", "dictation", "setup"] {
            assert!(s.get(section).is_none(), "{section} belongs to a layer");
        }
        // What the window draws is core's own or a node kind, all the way down.
        fn types(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(o) => {
                    out.extend(o.get("type").and_then(|t| t.as_str()).map(str::to_string));
                    o.values().for_each(|v| types(v, out));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|v| types(v, out)),
                _ => {}
            }
        }
        let mut used = vec![];
        types(&s.views["main"], &mut used);
        s.components.values().for_each(|c| types(c, &mut used));
        for t in used.iter().filter(|t| t.starts_with(char::is_uppercase)) {
            assert!(s.components.contains_key(t), "core uses the component {t}, which it doesn't have");
        }
        let text = super::DEFAULTS.to_string();
        for theirs in [".selected.", ".worktrees", ".chats", ".inbox", ".projects", "@claude", "terminal."] {
            let line = text.lines().find(|l| l.contains(theirs) && !l.trim_start().starts_with("//"));
            assert_eq!(line, None, "core's settings use {theirs}, which is a layer's");
        }
    }

    /** JSON with its objects' keys sorted: the same text whatever file a key came from. */
    fn canonical(v: &serde_json::Value) -> String {
        match v {
            serde_json::Value::Object(o) => {
                let sorted: std::collections::BTreeMap<_, _> = o.iter().collect();
                format!("{{{}}}", sorted.iter().map(|(k, v)| format!("{}:{}", json!(k), canonical(v))).collect::<Vec<_>>().join(","))
            }
            serde_json::Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
            other => other.to_string(),
        }
    }

    /** On a bare box a person (or a template) may set one value of a section only a layer has, or remove a core one. */
    #[test]
    fn a_section_that_is_half_there_or_gone_does_not_take_the_settings_down() {
        let core: serde_json::Value = serde_json_lenient::from_str(super::DEFAULTS).unwrap();
        let loads = |user: serde_json::Value| super::build(core.clone(), &[], Some(user.clone())).unwrap_or_else(|e| panic!("{user}: {e:#}"));
        let full = classic();
        for (section, all) in full.as_object().unwrap().iter().filter(|(k, _)| core.get(k).is_none() || *k == "chat" || *k == "connection") {
            for (k, v) in all.as_object().into_iter().flatten() {
                loads(json!({ section: { k: v } }));
            }
        }
        // An extension's section is handed on as it is: the extension has its own defaults (rust/ext/terminal/src/settings.rs).
        let s = loads(json!({"terminal": {"font_family": "X"}}));
        assert_eq!(s.get("terminal"), Some(&json!({"font_family": "X"})));
        for section in core.as_object().unwrap().keys() {
            loads(json!({ section: null }));
        }
    }

    /** Core with what a box in use gets on it: the a.box everyone had before layers. */
    fn classic() -> serde_json::Value {
        let core = serde_json_lenient::from_str(super::DEFAULTS).unwrap();
        let (merged, problems) = super::layers::defaults(core, &super::layers::IN_USE.iter().map(|n| super::layers::built_in(n)).collect::<Vec<_>>());
        assert_eq!(problems, Vec::<String>::new());
        merged
    }

    /** Moving a setting between core and abox-classic must not change the classic a.box. This is FNV-1a of the
    merged JSON with sorted keys (bin/tests/test_abxcfg.py checks the Python merge against it); it changes whenever a
    default does. If you meant to change one, put the number the failure prints here. If you only moved things,
    something got lost: `cargo test -- --ignored classic_is_the_old_a_box` says what. */
    #[test]
    fn core_and_classic_are_together_what_they_were() {
        const PINNED: u64 = 0x2615f101d27a6627;
        let now = canonical(&classic()).bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        assert_eq!(now, PINNED, "core + abox-classic changed. Meant to change a default? Set PINNED to {now:#x}. Only moved one? Something was lost.");
    }

    /** The one file the defaults were before layers (commit fdfd743), read from git, against core + abox-classic.
    Deliberate changes since are listed here. Run it with `cargo test -- --ignored classic_is_the_old_a_box`. */
    #[test]
    #[ignore]
    fn classic_is_the_old_a_box() {
        let out = std::process::Command::new("git").args(["show", "fdfd743:rust/app/default-settings.jsonc"]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let old: serde_json::Value = serde_json_lenient::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
        fn differ(a: &serde_json::Value, b: &serde_json::Value, at: &str, out: &mut Vec<String>) {
            use serde_json::Value::{Array, Object};
            match (a, b) {
                (Object(x), Object(y)) => {
                    for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                        match (x.get(k), y.get(k)) {
                            (Some(m), Some(n)) => differ(m, n, &format!("{at}.{k}"), out),
                            (Some(_), None) => out.push(format!("{at}.{k}: lost")),
                            _ => out.push(format!("{at}.{k}: new")),
                        }
                    }
                }
                (Array(x), Array(y)) if x.len() == y.len() => x.iter().zip(y).enumerate().for_each(|(i, (m, n))| differ(m, n, &format!("{at}[{i}]"), out)),
                _ if a != b => out.push(format!("{at}: {a} is now {b}")),
                _ => {}
            }
        }
        let mut changes = vec![];
        differ(&old, &classic(), "", &mut changes);
        // The connected agent (bin/agent) in place of `designer.claude`: its picker, the header's button, palette entries.
        let meant = [".components.AgentPicker", ".components.DesignerPanel.children[0].children[0].children", ".components.DesignerPanel.children[0].children[1].children",
            ".commands", ".designer.claude", ".designer.command", ".store.agent_command",
            // Core had these before that commit did.
            ".theme.light", ".input.mods_hold_ms", ".daemon.logs.bridge", ".daemon.host_exec_ack_ms", ".daemon.host_exec_strike_secs",
            // What was one person's: first_start.rs gives a box in use before the old values.
            ".daemon.hosts.box.claude_settings", ".quest_journal.branch_prefix", ".quest_journal.known",
            ".app.path", ".worktree.default_repo", ".daemon.default_repo", ".daemon.repos.redo", ".daemon.repos.internal-tools", ".daemon.repos.redo-data",
            ".daemon.hosts.box.repos", ".daemon.path_aliases", ".daemon.move_sync_paths", ".daemon.dispatcher_ledger", ".daemon.env_push.paths", ".daemon.env_push.hooks_match",
            // Settings that were in the code, and the sidebar's "Add a project…".
            ".store.url", ".daemon.factory", ".daemon.user_name", ".daemon.mr_ttl_secs", ".components.LegActionBar.about", ".components.Sidebar.children[0].children[3].children"];
        changes.retain(|c| !meant.contains(&c.split(": ").next().unwrap()));
        assert_eq!(changes, Vec::<String>::new());
    }
}
