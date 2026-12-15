/*! The first start of this a.box on a settings folder: what has to happen once, before any settings load.

`<settings>/box.json` remembers it: `{"version": 1, "existing": bool, "at": "...", "steps": [...]}`. `existing` is
whether the folder had been used before (a settings file, saved window state or a designer conversation), so a box
from before layers keeps everything it had and a new one starts bare. Each step in `STEPS` runs once per folder,
in order; add a step at the end and it runs on boxes that had their first start already, too. A step must be safe
to run twice and never change something the person set. */

use crate::{layers, settings};
use anyhow::{Context as _, Result};
use serde_json::{json, Map, Value};
use std::path::Path;

/** What a step gets. */
pub struct Start<'a> {
    /** The settings folder. */
    pub dir: &'a Path,
    /** The folder was in use before its first start with this code. */
    pub existing: bool,
}

type Step = fn(&Start) -> Result<()>;

const STEPS: &[(&str, Step)] = &[("layers", keep_classic), ("agent", keep_agent)];

/** Runs what hasn't run yet; returns what went wrong (it is tried again at the next start or settings change). */
pub fn run() -> Vec<String> {
    run_in(&settings::dir(), STEPS)
}

/** Whether this folder was in use before layers and hasn't been told which it has: it gets what it had. */
pub fn needs_classic() -> bool {
    needs_classic_in(&settings::dir())
}

fn needs_classic_in(dir: &Path) -> bool {
    let b = read(dir);
    existing(dir, &b) && !done(&b, "layers")
}

fn read(dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(dir.join("box.json")).ok().and_then(|t| serde_json_lenient::from_str(&t).ok()).unwrap_or_default()
}

fn existing(dir: &Path, b: &Map<String, Value>) -> bool {
    b.get("existing").and_then(Value::as_bool).unwrap_or_else(|| ["settings.jsonc", "ui-state.json", "designer-session"].iter().any(|f| dir.join(f).exists()))
}

fn done(b: &Map<String, Value>, step: &str) -> bool {
    b.get("steps").and_then(Value::as_array).is_some_and(|a| a.iter().any(|s| s == step))
}

fn run_in(dir: &Path, steps: &[(&str, Step)]) -> Vec<String> {
    let mut b = read(dir);
    if steps.iter().all(|(name, _)| done(&b, name)) {
        return vec![];
    }
    let start = Start { dir, existing: existing(dir, &b) };
    b.entry("version").or_insert(json!(1));
    b.insert("existing".into(), json!(start.existing));
    b.entry("at").or_insert_with(|| json!(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)));
    let mut problems = vec![];
    let mut ran: Vec<Value> = b.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    for (name, step) in steps {
        if done(&b, name) {
            continue;
        }
        match step(&start) {
            Ok(()) => ran.push(json!(name)),
            Err(e) => problems.push(format!("first start ({name}): {e:#}")),
        }
    }
    b.insert("steps".into(), Value::Array(ran));
    if let Err(e) = write(dir, &Value::Object(b)) {
        problems.push(format!("first start: {e:#}"));
    }
    problems
}

/** Whole or not at all: half a box.json would make a new box look used. */
fn write(dir: &Path, v: &Value) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (to, part) = (dir.join("box.json"), dir.join(format!(".box.json.{}", std::process::id())));
    std::fs::write(&part, serde_json::to_string_pretty(v)? + "\n").and_then(|_| std::fs::rename(&part, &to)).with_context(|| format!("writing {}", to.display()))
}

/** A box from before layers had what is now the abox-classic layer: it says so in its settings. */
fn keep_classic(s: &Start) -> Result<()> {
    if !s.existing {
        return Ok(());
    }
    add_classic(&s.dir.join("settings.jsonc"))
}

fn add_classic(path: &Path) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) if !t.trim().is_empty() => t,
        _ => "{\n}\n".into(),
    };
    let have: Value = serde_json_lenient::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if have.get("layers").is_some() {
        return Ok(());
    }
    let out = crate::jsonc_edit::set(&text, &["layers".into()], &json!([layers::CLASSIC]))?;
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))
}

/** A box from before agents were connected ran Claude Code by itself. If it was used and is still here, it is now the
connected agent; a new box is asked instead. `bin/agent keep` decides, and never replaces a choice. */
fn keep_agent(s: &Start) -> Result<()> {
    if !s.existing {
        return Ok(());
    }
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".into());
    let bin = if cfg!(test) { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin") } else { settings::source_dir().join("bin") };
    let tool = crate::agent::Tool { bin, path, settings: s.dir.to_path_buf() };
    tool.run(&["keep"]).map(|_| ()).map_err(|(_, message)| anyhow::anyhow!(message))
}

/** Copies a saved settings file over the current one. One saved (at `made`, in ms) before this box had `layers`
keeps the layers it has now: they are what the box was when the copy was made. */
pub fn restore(saved: &Path, made: i64) -> Result<()> {
    restore_in(&settings::dir(), saved, made)
}

fn restore_in(dir: &Path, saved: &Path, made: i64) -> Result<()> {
    let path = dir.join("settings.jsonc");
    let b = read(dir);
    let at = b.get("at").and_then(Value::as_str).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp_millis());
    let old = std::fs::read_to_string(saved).with_context(|| format!("reading {}", saved.display()))?;
    let now = std::fs::read_to_string(&path).ok().and_then(|t| layers::named_in(&t));
    let text = match now.filter(|_| existing(dir, &b) && at.is_some_and(|at| made < at) && layers::named_in(&old).is_none()) {
        Some(layers) => crate::jsonc_edit::set(&old, &["layers".into()], &layers).unwrap_or(old),
        None => old,
    };
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("abx-first-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn layers_of(dir: &Path) -> Option<Value> {
        layers::named_in(&std::fs::read_to_string(dir.join("settings.jsonc")).ok()?)
    }

    #[test]
    fn a_box_in_use_gets_the_classic_layer_once_and_keeps_its_comments() {
        let d = folder("used");
        std::fs::write(d.join("settings.jsonc"), "{\n  // my colors\n  \"theme\": { \"accent\": \"#ff0000\" } // red\n}\n").unwrap();
        assert!(needs_classic_in(&d));
        assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
        let text = std::fs::read_to_string(d.join("settings.jsonc")).unwrap();
        assert!(text.contains("// my colors") && text.contains("// red"), "{text}");
        assert_eq!(layers_of(&d), Some(json!(["abox-classic"])));
        let b = read(&d);
        assert_eq!((&b["version"], &b["existing"], &b["steps"]), (&json!(1), &json!(true), &json!(["layers", "agent"])));
        assert!(!needs_classic_in(&d));
        // Taking the layer out later is the person's choice.
        std::fs::write(d.join("settings.jsonc"), "{}").unwrap();
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_new_box_gets_no_layers_even_after_it_has_settings() {
        let d = folder("new");
        assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
        assert!(!d.join("settings.jsonc").exists());
        assert_eq!(read(&d)["existing"], json!(false));
        std::fs::write(d.join("settings.jsonc"), "{}").unwrap();
        std::fs::write(d.join("ui-state.json"), "{}").unwrap();
        // A step added later (or a box.json written by hand, with no steps) still knows the box was new.
        std::fs::write(d.join("box.json"), r#"{"version": 1, "existing": false}"#).unwrap();
        assert!(!needs_classic_in(&d));
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_box_in_use_keeps_its_agent_and_a_new_one_has_none() {
        let agent_of = |d: &Path| serde_json_lenient::from_str::<Value>(&std::fs::read_to_string(d.join("settings.jsonc")).unwrap_or("{}".into())).unwrap().get("agent").cloned();
        for (name, used) in [("agent-used", true), ("agent-new", false)] {
            let d = folder(name);
            let program = d.join("claude");
            if used {
                std::fs::write(&program, "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
                std::fs::write(d.join("settings.jsonc"), format!("{{\n  // mine\n  \"designer\": {{ \"claude\": \"{}\" }}\n}}\n", program.display())).unwrap();
            }
            assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
            let want = used.then(|| json!({"kind": "claude", "name": "Claude Code", "command": [program]}));
            assert_eq!(agent_of(&d), want);
            // Disconnected since: it stays so at every later start.
            std::fs::write(d.join("settings.jsonc"), "{ \"agent\": null }").unwrap();
            run_in(&d, STEPS);
            assert_eq!(agent_of(&d), Some(Value::Null));
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn layers_already_set_stay_and_a_used_box_without_a_settings_file_gets_one() {
        let d = folder("set");
        std::fs::write(d.join("settings.jsonc"), "{ \"layers\": [] }").unwrap();
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), Some(json!([])));
        std::fs::remove_dir_all(&d).unwrap();
        let d = folder("state");
        std::fs::write(d.join("ui-state.json"), "{}").unwrap();
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), Some(json!(["abox-classic"])));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_file_that_does_not_parse_is_left_alone_and_tried_again() {
        let d = folder("broken");
        std::fs::write(d.join("settings.jsonc"), "{ \"theme\": ").unwrap();
        assert_eq!(run_in(&d, STEPS).len(), STEPS.len());
        assert_eq!(std::fs::read_to_string(d.join("settings.jsonc")).unwrap(), "{ \"theme\": ");
        assert!(needs_classic_in(&d), "until then the box still runs with what it had");
        std::fs::write(d.join("settings.jsonc"), "{ \"theme\": {} }").unwrap();
        assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
        assert_eq!(layers_of(&d), Some(json!(["abox-classic"])));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_step_added_later_runs_on_boxes_that_had_their_first_start() {
        fn mark(s: &Start) -> Result<()> {
            std::fs::write(s.dir.join("mark"), s.existing.to_string()).map_err(Into::into)
        }
        let d = folder("later");
        std::fs::write(d.join("ui-state.json"), "{}").unwrap();
        run_in(&d, STEPS);
        assert_eq!(run_in(&d, &[STEPS[0], ("mark", mark)]), Vec::<String>::new());
        assert_eq!(std::fs::read_to_string(d.join("mark")).unwrap(), "true");
        assert_eq!(read(&d)["steps"], json!(["layers", "agent", "mark"]));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn settings_put_back_from_before_layers_keep_the_layers() {
        let d = folder("undo");
        std::fs::write(d.join("box.json"), r#"{"version": 1, "existing": true, "at": "2026-01-01T00:00:00Z", "steps": ["layers"]}"#).unwrap();
        std::fs::write(d.join("saved"), "{ \"theme\": {} }").unwrap();
        let put_back = |made: i64| {
            std::fs::write(d.join("settings.jsonc"), "{ \"layers\": [\"abox-classic\", \"more\"] }").unwrap();
            restore_in(&d, &d.join("saved"), made).unwrap();
            layers_of(&d)
        };
        assert_eq!(put_back(1_700_000_000_000), Some(json!(["abox-classic", "more"])));
        assert_eq!(put_back(1_900_000_000_000), None, "a later copy without layers was the person's doing");
        std::fs::remove_dir_all(d).unwrap();
    }
}
