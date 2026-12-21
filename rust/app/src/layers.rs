/*! Layers: what a box is, on top of core. A layer is a package, a folder `packages/<name>` in the checkout
with a `package.json` (`name`, `title`, `about`, `settings`, `scripts`, `extensions`) and a settings file in the
language everyone uses. The `layers` key of a person's settings names a box's layers, in order; each goes over
core's built-in settings and the layers before it, and the person's own settings go over them all. */

use crate::settings;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/** Copies of the packages that ship with the app, for when it runs away from its checkout. */
struct Builtin {
    name: &'static str,
    files: &'static [(&'static str, &'static str)],
}

const BUILTIN: &[Builtin] = &[
    Builtin {
        name: CLASSIC,
        files: &[
            ("package.json", include_str!("../../../packages/abox-classic/package.json")),
            ("settings.jsonc", include_str!("../../../packages/abox-classic/settings.jsonc")),
            ("scripts/quest_rail.rs", include_str!("../../../packages/abox-classic/scripts/quest_rail.rs")),
            ("scripts/quest_log.rs", include_str!("../../../packages/abox-classic/scripts/quest_log.rs")),
        ],
    },
    Builtin {
        name: "store-tools",
        files: &[
            ("package.json", include_str!("../../../packages/store-tools/package.json")),
            ("settings.jsonc", include_str!("../../../packages/store-tools/settings.jsonc")),
            ("scripts/store_publish.rs", include_str!("../../../packages/store-tools/scripts/store_publish.rs")),
        ],
    },
];

/** What every a.box was before layers: chats, worktrees, the sidebar. */
pub const CLASSIC: &str = "abox-classic";

/** What a box in use before layers has until its settings say otherwise: all it could do then. bin/abxcfg.py (`IN_USE`)
and bin/ext say the same. */
pub const IN_USE: &[&str] = &[CLASSIC, "store-tools"];

/** One layer as loaded. */
#[derive(Debug, Clone)]
pub struct Layer {
    pub name: String,
    pub about: String,
    pub settings: Value,
    /** The settings file as written, for the reference. */
    pub text: String,
    pub scripts: Vec<Script>,
    /** What it needs that isn't here. */
    pub problems: Vec<String>,
}

/** A script that runs while its layer is on. */
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /** Its file name, which a script of your own takes the place of. */
    pub name: String,
    pub source: String,
    /** jq against `.settings`: whether it runs (none: always). */
    pub when: Option<String>,
}

/** The folder layers are read from, live, while the app runs beside a checkout: the one whose default settings
it reads, else its source checkout. */
pub fn folder() -> Option<PathBuf> {
    let beside = settings::live_defaults_path().filter(|p| p.ends_with("rust/app/core-settings.jsonc")).and_then(|p| p.ancestors().nth(4).map(Path::to_path_buf));
    beside.into_iter().chain([settings::source_dir()]).map(|root| root.join("packages")).find(|p| p.is_dir())
}

/** A package's name is a folder's, never a path to somewhere else. */
fn plain_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/** A layer from `folder`, else the app's own copy; None when neither has it. */
pub fn load(name: &str, folder: Option<&Path>) -> Result<Option<Layer>, String> {
    if !plain_name(name) {
        return Ok(None);
    }
    let live = folder.map(|f| f.join(name)).filter(|d| d.join("package.json").is_file());
    let builtin = BUILTIN.iter().find(|b| b.name == name);
    if live.is_none() && builtin.is_none() {
        return Ok(None);
    }
    let read = |file: &str| -> Result<String, String> {
        let inside = Path::new(file).components().all(|c| matches!(c, std::path::Component::Normal(_)));
        match &live {
            _ if !inside => Err(format!("layer `{name}`: {file} is outside its folder")),
            Some(dir) => std::fs::read_to_string(dir.join(file)).map_err(|e| format!("layer `{name}`: reading {file}: {e}")),
            None => builtin.and_then(|b| b.files.iter().find(|(f, _)| *f == file)).map(|(_, text)| text.to_string()).ok_or_else(|| format!("layer `{name}`: no {file}")),
        }
    };
    let parse = |file: &str| -> Result<Value, String> { serde_json_lenient::from_str(&read(file)?).map_err(|e| format!("layer `{name}`: parsing {file}: {e}")) };
    let package = parse("package.json")?;
    let about = package.get("about").or_else(|| package.get("title")).and_then(Value::as_str).unwrap_or_default().to_string();
    let file = package.get("settings").and_then(Value::as_str).unwrap_or("settings.jsonc");
    let mut problems = vec![];
    let mut scripts = vec![];
    for s in package.get("scripts").and_then(Value::as_array).into_iter().flatten() {
        let Some(path) = s.as_str().or_else(|| s.get("file").and_then(Value::as_str)) else { continue };
        match read(path) {
            Ok(source) => scripts.push(Script { name: path.rsplit('/').next().unwrap_or(path).into(), source, when: s.get("if").and_then(Value::as_str).map(str::to_string) }),
            Err(e) => problems.push(e),
        }
    }
    for e in package.get("extensions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !crate::ext::exts().iter().any(|x| x.name() == e) {
            problems.push(format!("layer `{name}` needs the extension `{e}`, which this app was built without"));
        }
    }
    let settings = parse(file)?;
    if !settings.is_object() {
        return Err(format!("layer `{name}`: {file} isn't a settings object"));
    }
    Ok(Some(Layer { name: name.into(), about, text: read(file)?, settings, scripts, problems }))
}

/** The names in a `layers` setting, and what is wrong with it. */
pub fn names(setting: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let list = match setting {
        None | Some(Value::Null) => return (vec![], vec![]),
        Some(Value::Array(a)) => a,
        Some(_) => return (vec![], vec!["`layers` is a list of layer names, like [\"abox-classic\"]".into()]),
    };
    let (mut names, mut problems) = (vec![], vec![]);
    for v in list {
        match v.as_str() {
            Some(n) if names.iter().any(|x| x == n) => {}
            Some(n) => names.push(n.to_string()),
            None => problems.push(format!("`layers` is a list of names; {v} isn't one")),
        }
    }
    (names, problems)
}

/** The layers a settings file asks for, read from its text: also when the rest of the file doesn't parse, so a
typo in it doesn't take the box apart. */
pub fn named_in(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json_lenient::from_str::<Value>(text) {
        return v.get("layers").cloned();
    }
    let list = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let list = list.split_once("\"layers\"")?.1.trim_start().strip_prefix(':')?.trim_start();
    serde_json_lenient::from_str(&list[..=list.find(']')?]).ok()
}

/** The named layers, in order, and what is wrong with them: one that isn't there or doesn't parse is left out. */
pub fn load_all(names: &[String]) -> (Vec<Layer>, Vec<String>) {
    let folder = folder();
    let (mut layers, mut problems) = (vec![], vec![]);
    for name in names {
        match load(name, folder.as_deref()) {
            Ok(Some(l)) => {
                problems.extend(l.problems.iter().cloned());
                layers.push(l);
            }
            Ok(None) => problems.push(format!("there is no layer named `{name}` (settings key `layers`); this box runs without it")),
            Err(e) => problems.push(e),
        }
    }
    (layers, problems)
}

/** Core's settings with layers over them: what a person's own settings go on. A layer's `patch` ops run here, so
they edit core and the layers, never what the person wrote. */
pub fn defaults(core: Value, layers: &[Layer]) -> (Value, Vec<String>) {
    let mut base = core;
    let mut patches = vec![("core".to_string(), take_patch(&mut base))];
    for l in layers {
        let mut over = l.settings.clone();
        patches.push((format!("layer `{}`", l.name), take_patch(&mut over)));
        // Which layers a box has is the person's to say.
        over.as_object_mut().map(|o| o.remove("layers"));
        settings::merge_layer(&mut base, over);
    }
    let problems = patches.iter().flat_map(|(from, ops)| crate::ui::patch::apply(&mut base, ops).into_iter().map(move |p| format!("{from}: {p}"))).collect();
    (base, problems)
}

pub fn take_patch(v: &mut Value) -> Vec<Value> {
    match v.as_object_mut().and_then(|o: &mut Map<String, Value>| o.remove("patch")) {
        Some(Value::Array(ops)) => ops,
        _ => vec![],
    }
}

#[cfg(test)]
pub fn built_in(name: &str) -> Layer {
    load(name, None).expect("it loads").expect("it is built in")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layer(name: &str, settings: Value) -> Layer {
        Layer { name: name.into(), about: String::new(), text: String::new(), settings, scripts: vec![], problems: vec![] }
    }

    #[test]
    fn layers_go_over_core_in_order_and_their_patches_run_last() {
        let core = json!({
            "components": {"Panel": {"children": [{"id": "note", "props": {"text": "core"}}]}, "Home": {"type": "box"}},
            "keys": [{"key": "cmd-k", "do": "a"}, {"key": "cmd-q", "do": "q"}],
            "strings": {"a": "core", "b": "core"},
        });
        let one = layer("one", json!({
            "patch": [{"id": "note", "set": {"props": {"text": "one"}}}],
            "components": {"Home": null},
            "keys": [{"before": "cmd-q"}, {"key": "cmd-n", "do": "n"}, {"key": "cmd-t", "do": "t"}, {"before": null}, {"key": "cmd-z", "do": "z"}],
            "strings": {"a": "one", "gone": null},
        }));
        let two = layer("two", json!({"strings": {"a": "two"}, "patch": [{"id": "nobody", "remove": true}]}));
        let (v, problems) = defaults(core, &[one, two]);
        assert_eq!(v["strings"], json!({"a": "two", "b": "core", "gone": null}), "a layer's null that removes nothing is that key's default");
        assert!(v["components"].get("Home").is_none());
        assert_eq!(v["components"]["Panel"]["children"][0]["props"]["text"], "one");
        let order: Vec<&str> = v["keys"].as_array().unwrap().iter().filter_map(|k| k["key"].as_str()).collect();
        assert_eq!(order, ["cmd-k", "cmd-n", "cmd-t", "cmd-q", "cmd-z"]);
        assert!(v.get("patch").is_none());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("layer `two`: patch[0]"), "{problems:?}");
    }

    #[test]
    fn an_unknown_or_broken_layer_is_a_problem_and_the_rest_still_load() {
        let dir = std::env::temp_dir().join(format!("abx-layers-{}", std::process::id()));
        for (name, package, settings) in [("good", r#"{"name": "good", "scripts": ["scripts/a.rs", "../../x.rs"], "extensions": ["no-such"]}"#, "{ /* hi */ }"), ("bad", "{}", "{ \"a\": ")] {
            std::fs::create_dir_all(dir.join(name).join("scripts")).unwrap();
            std::fs::write(dir.join(name).join("package.json"), package).unwrap();
            std::fs::write(dir.join(name).join("settings.jsonc"), settings).unwrap();
            std::fs::write(dir.join(name).join("scripts/a.rs"), "fn init() {}").unwrap();
        }
        let good = load("good", Some(&dir)).unwrap().unwrap();
        assert_eq!(good.scripts, [Script { name: "a.rs".into(), source: "fn init() {}".into(), when: None }]);
        assert_eq!(good.problems.len(), 2, "{:?}", good.problems);
        assert!(load("bad", Some(&dir)).unwrap_err().contains("parsing settings.jsonc"));
        assert!(load("nope", Some(&dir)).unwrap().is_none());
        assert!(load("../layers", Some(&dir)).unwrap().is_none(), "a name is never a path");
        std::fs::remove_dir_all(dir).unwrap();
        let (layers, problems) = load_all(&["nope".into(), CLASSIC.into()]);
        assert_eq!(layers.len(), 1);
        assert!(problems[0].contains("no layer named `nope`"), "{problems:?}");
    }

    #[test]
    fn the_layers_setting_is_read_even_from_a_file_that_does_not_parse() {
        assert_eq!(names(Some(&json!(["a", "b", "a", 3]))).0, ["a", "b"]);
        assert_eq!(names(Some(&json!(["a", 3]))).1.len(), 1);
        assert_eq!(names(Some(&json!("a"))).1.len(), 1);
        assert_eq!(names(None), (vec![], vec![]));
        let broken = "{\n  // \"layers\": [\"old\"],\n  \"layers\": [\"abox-classic\"],\n  \"theme\": { \"window\": \n}";
        assert_eq!(named_in(broken), Some(json!(["abox-classic"])));
        assert_eq!(named_in("{ \"theme\": "), None);
    }

    /** The built-in copies name every file the package does, so the app is whole away from its checkout. */
    #[test]
    fn the_built_in_layers_are_complete() {
        let tools = built_in("store-tools");
        assert_eq!((tools.scripts.len(), &tools.problems), (1, &vec![]));
        assert_eq!(tools.settings, json!({}), "a box in use looks as it did");
        let l = built_in(CLASSIC);
        // It says which extension this build lacks; a file it lacks would be a fault.
        let lacks = |e: &str| !crate::ext::exts().iter().any(|x| x.name() == e);
        assert_eq!(l.problems, ["terminal"].into_iter().filter(|e| lacks(e)).map(|e| format!("layer `abox-classic` needs the extension `{e}`, which this app was built without")).collect::<Vec<_>>());
        assert_eq!(l.scripts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["quest_rail.rs", "quest_log.rs"]);
        assert!(!l.about.is_empty());
    }
}
