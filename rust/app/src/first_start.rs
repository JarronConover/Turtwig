/*! The first start of this a.box on a settings folder: what has to happen once, before any settings load.

`<settings>/box.json` remembers it: `{"version": 1, "existing": bool, "at": "...", "steps": [...]}`. `existing` is
whether the folder had been used before (a settings file, saved window state or a designer conversation), so a box
from before layers keeps everything it had and a new one starts bare. Each step in `STEPS` runs once per folder,
in order; add a step at the end and it runs on boxes that had their first start already, too. A step must be safe
to run twice and never change something the person set: when settings from before all this are put back (an undo, a
backup), which shows in their having no `layers`, the steps run again. */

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

const STEPS: &[(&str, Step)] = &[("layers", keep_classic), ("agent", keep_agent), ("claude_settings", keep_claude_settings), ("branch_prefix", keep_branch_prefix), ("old_defaults", keep_old_defaults)];

/** Runs what hasn't run yet; returns what went wrong (it is tried again at the next start or settings change). */
pub fn run() -> Vec<String> {
    let dir = settings::dir();
    if !due(&read(&dir), STEPS) && !put_back(&dir) {
        return vec![];
    }
    // The settings load right after this, so what it wrote in them is no news.
    crate::workspace::OwnWrite::during(|| run_in(&dir, STEPS))
}

/** Whether this folder was in use before layers. There, settings that say nothing about layers mean `layers::IN_USE`:
they come from before (a backup or an undo put them back, or the file didn't parse at the first start). */
pub fn was_in_use() -> bool {
    was_in_use_in(&settings::dir())
}

fn was_in_use_in(dir: &Path) -> bool {
    existing(dir, &read(dir))
}

fn read(dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(dir.join("box.json")).ok().and_then(|t| serde_json_lenient::from_str(&t).ok()).unwrap_or_default()
}

fn existing(dir: &Path, b: &Map<String, Value>) -> bool {
    b.get("existing").and_then(Value::as_bool).unwrap_or_else(|| ["settings.jsonc", "ui-state.json", "designer-session"].iter().any(|f| dir.join(f).exists()))
}

/** The settings file is from before layers, though this box has had its first start. */
fn put_back(dir: &Path) -> bool {
    existing(dir, &read(dir)) && person(dir).is_ok_and(|s| s.is_some_and(|s| s.is_object() && s.get("layers").is_none()))
}

/** The person's settings file, if there is one. */
fn person(dir: &Path) -> Result<Option<Value>> {
    let path = dir.join("settings.jsonc");
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json_lenient::from_str(&text).map(Some).with_context(|| format!("parsing {}", path.display()))
}

/** Writes one setting into the person's file, its comments kept. */
fn put(dir: &Path, key: &[&str], value: &Value) -> Result<()> {
    let path = dir.join("settings.jsonc");
    let text = std::fs::read_to_string(&path).ok().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "{\n}\n".into());
    let key: Vec<String> = key.iter().map(|k| k.to_string()).collect();
    std::fs::write(&path, crate::jsonc_edit::set(&text, &key, value)?).with_context(|| format!("writing {}", path.display()))
}

fn due(b: &Map<String, Value>, steps: &[(&str, Step)]) -> bool {
    steps.iter().any(|(name, _)| !done(b, name))
}

fn done(b: &Map<String, Value>, step: &str) -> bool {
    b.get("steps").and_then(Value::as_array).is_some_and(|a| a.iter().any(|s| s == step))
}

fn run_in(dir: &Path, steps: &[(&str, Step)]) -> Vec<String> {
    let mut b = read(dir);
    let again = put_back(dir);
    if !due(&b, steps) && !again {
        return vec![];
    }
    let start = Start { dir, existing: existing(dir, &b) };
    b.entry("version").or_insert(json!(1));
    b.insert("existing".into(), json!(start.existing));
    b.entry("at").or_insert_with(|| json!(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)));
    let mut problems = vec![];
    let mut ran: Vec<Value> = b.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    for (name, step) in steps {
        let before = done(&b, name);
        if before && !again {
            continue;
        }
        match step(&start) {
            Ok(()) if before => {}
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

/** A box from before layers had what is now in abox-classic, and could publish and send core changes (store-tools): it
says so in its settings. */
fn keep_classic(s: &Start) -> Result<()> {
    if !s.existing || person(s.dir)?.is_some_and(|p| p.get("layers").is_some()) {
        return Ok(());
    }
    put(s.dir, &["layers"], &json!(layers::IN_USE))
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

/** The box (the Linux machine, host `box`) used to run Claude Code without permission prompts unless told otherwise.
Where that was so, it is now the person's own setting; their machine gets it with the rest of `daemon` (bin/abxcfg.py
goes on with the old value until then). */
fn keep_claude_settings(s: &Start) -> Result<()> {
    let p = person(s.dir)?.unwrap_or_default();
    let said = p.pointer("/daemon/hosts/box").is_some_and(|b| b.is_null() || b.get("claude_settings").is_some());
    if !s.existing || said || !(reaches_box(&p) || is_box()) {
        return Ok(());
    }
    let old = json!({"enableAllProjectMcpServers": true, "permissions": {"defaultMode": "bypassPermissions"}, "skipDangerousModePermissionPrompt": true});
    put(s.dir, &["daemon", "hosts", "box", "claude_settings"], &old)
}

/** These settings connect the app to the box over ssh. */
fn reaches_box(p: &Value) -> bool {
    ["/connection/ssh_host", "/hosts/box/connection/ssh_host", "/daemon/ssh_host", "/daemon/hosts/box/ssh"].iter().any(|k| p.pointer(k).and_then(Value::as_str).is_some_and(|h| !h.is_empty()))
}

/** The app runs on the box itself. */
fn is_box() -> bool {
    !cfg!(test) && match std::env::var("AGENT_BOX_HOST") {
        Ok(h) if !h.is_empty() => h == "box",
        _ => std::env::var("CODER_AGENT_URL").is_ok_and(|u| !u.is_empty()),
    }
}

/** The quest journal named its branches `tj/…`. Where it is in use it goes on doing that. */
fn keep_branch_prefix(s: &Start) -> Result<()> {
    let p = person(s.dir)?.unwrap_or_default();
    let journal = p.get("quest_journal");
    if !s.existing || journal.and_then(|j| j.get("enabled")) != Some(&json!(true)) || journal.is_some_and(|j| j.get("branch_prefix").is_some()) {
        return Ok(());
    }
    put(s.dir, &["quest_journal", "branch_prefix"], &json!("tj/"))
}

/** abox-classic came with these in a box in use before: its repos, and the folders and links that went with them. They
are now the person's own settings, so each one they say nothing of is written there. */
fn keep_old_defaults(s: &Start) -> Result<()> {
    let p = person(s.dir)?.unwrap_or_default();
    if !s.existing || !p["layers"].as_array().is_some_and(|l| l.iter().any(|l| l == layers::CLASSIC)) {
        return Ok(());
    }
    let old: Map<String, Value> = serde_json::from_str(include_str!("../old-defaults.json"))?;
    for (key, value) in &old {
        let path: Vec<&str> = key.split('.').collect();
        // A null on the way there is the person's choice too.
        let said = (1..=path.len()).any(|n| p.pointer(&format!("/{}", path[..n].join("/"))).is_some_and(|v| n == path.len() || v.is_null()));
        if !said {
            put(s.dir, &path, value)?;
        }
    }
    Ok(())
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

    fn all_steps() -> Value {
        json!(STEPS.iter().map(|(n, _)| *n).collect::<Vec<_>>())
    }

    #[test]
    fn a_box_in_use_keeps_the_old_defaults_that_were_in_effect() {
        let start = |name: &str, settings: &str, existing: bool| {
            let d = folder(name);
            std::fs::write(d.join("settings.jsonc"), settings).unwrap();
            std::fs::write(d.join("box.json"), json!({"version": 1, "existing": existing}).to_string()).unwrap();
            assert_eq!(run_in(&d, &STEPS[2..]), Vec::<String>::new());
            let p = person(&d).unwrap().unwrap();
            std::fs::remove_dir_all(d).unwrap();
            (p.pointer("/daemon/hosts/box/claude_settings/permissions/defaultMode").cloned(), p.pointer("/quest_journal/branch_prefix").cloned())
        };
        let remote = r#"{ "layers": [], "connection": { "ssh_host": "dev.example" }, "quest_journal": { "enabled": true } }"#;
        assert_eq!(start("old-both", remote, true), (Some(json!("bypassPermissions")), Some(json!("tj/"))));
        assert_eq!(start("old-new-box", remote, false), (None, None));
        assert_eq!(start("old-unused", r#"{ "layers": [], "quest_journal": { "font": "Serif" } }"#, true), (None, None));
        let said = r#"{ "layers": [], "connection": { "ssh_host": "dev.example" }, "daemon": { "hosts": { "box": { "claude_settings": {} } } },
                       "quest_journal": { "enabled": true, "branch_prefix": "" } }"#;
        assert_eq!(start("old-said", said, true), (None, Some(json!(""))));
    }

    #[test]
    fn a_box_in_use_gets_the_old_repos_where_it_says_nothing_of_them() {
        let start = |name: &str, settings: &str, existing: bool| {
            let d = folder(name);
            std::fs::write(d.join("settings.jsonc"), settings).unwrap();
            assert_eq!(run_in(&d, &[("old_defaults", keep_old_defaults)]), Vec::<String>::new());
            if !existing {
                std::fs::write(d.join("settings.jsonc"), settings).unwrap();
                std::fs::write(d.join("box.json"), r#"{"version": 1, "existing": false}"#).unwrap();
                run_in(&d, &[("old_defaults", keep_old_defaults)]);
            }
            let p = person(&d).unwrap().unwrap();
            std::fs::remove_dir_all(d).unwrap();
            p
        };
        let old: Map<String, Value> = serde_json::from_str(include_str!("../old-defaults.json")).unwrap();
        let p = start("repos-used", r#"{ "layers": ["abox-classic"], "connection": {} }"#, true);
        for (key, value) in &old {
            assert_eq!(p.pointer(&format!("/{}", key.replace('.', "/"))), Some(value), "{key}");
        }
        let mine = r#"{ "layers": ["abox-classic"], "connection": {}, "worktree": { "default_repo": "app" }, "daemon": { "default_repo": "app", "repos": { "app": { "primary": "~/app" } }, "factory": null } }"#;
        let p = start("repos-mine", mine, true);
        assert_eq!((&p["daemon"]["default_repo"], &p["daemon"]["factory"], &p["daemon"]["repos"]["app"]["primary"]), (&json!("app"), &Value::Null, &json!("~/app")));
        for (name, settings, existing) in [("repos-new", mine, false), ("repos-bare", r#"{ "layers": [] }"#, true)] {
            assert_eq!(start(name, settings, existing), serde_json::from_str::<Value>(settings).unwrap(), "{name}");
        }
    }

    #[test]
    fn settings_put_back_from_before_get_what_the_first_start_gave_them() {
        let d = folder("undo");
        let old = r#"{ "connection": { "ssh_host": "dev.example" } } // mine"#;
        std::fs::write(d.join("settings.jsonc"), old).unwrap();
        run_in(&d, &STEPS[..1]);
        run_in(&d, &STEPS[2..]);
        let after = std::fs::read_to_string(d.join("settings.jsonc")).unwrap();
        std::fs::write(d.join("settings.jsonc"), old).unwrap();
        assert!(put_back(&d));
        run_in(&d, &[STEPS[0], STEPS[2], STEPS[3], STEPS[4]]);
        assert_eq!(std::fs::read_to_string(d.join("settings.jsonc")).unwrap(), after);
        assert!(!put_back(&d));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_box_in_use_gets_the_layers_for_what_it_had_once_and_keeps_its_comments() {
        let d = folder("used");
        std::fs::write(d.join("settings.jsonc"), "{\n  // my colors\n  \"theme\": { \"accent\": \"#ff0000\" } // red\n}\n").unwrap();
        assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
        let text = std::fs::read_to_string(d.join("settings.jsonc")).unwrap();
        assert!(text.contains("// my colors") && text.contains("// red"), "{text}");
        assert_eq!(layers_of(&d), Some(json!(["abox-classic", "store-tools"])));
        let b = read(&d);
        assert_eq!((&b["version"], &b["existing"], &b["steps"]), (&json!(1), &json!(true), &all_steps()));
        // Taking the layer out later is the person's choice; settings from before layers still mean classic.
        std::fs::write(d.join("settings.jsonc"), "{ \"layers\": [] }").unwrap();
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), Some(json!([])));
        assert!(was_in_use_in(&d));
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
        assert!(!was_in_use_in(&d));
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
        for own in [json!([]), json!(["abox-classic"]), json!(["mine", "store-tools"])] {
            let d = folder("set");
            let text = json!({ "layers": own }).to_string();
            std::fs::write(d.join("settings.jsonc"), &text).unwrap();
            run_in(&d, &STEPS[..1]);
            assert_eq!(std::fs::read_to_string(d.join("settings.jsonc")).unwrap(), text);
            std::fs::remove_dir_all(&d).unwrap();
        }
        let d = folder("state");
        std::fs::write(d.join("ui-state.json"), "{}").unwrap();
        run_in(&d, STEPS);
        assert_eq!(layers_of(&d), Some(json!(["abox-classic", "store-tools"])));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_file_that_does_not_parse_is_left_alone_and_tried_again() {
        let d = folder("broken");
        std::fs::write(d.join("settings.jsonc"), "{ \"theme\": ").unwrap();
        assert_eq!(run_in(&d, STEPS).len(), STEPS.len());
        assert_eq!(std::fs::read_to_string(d.join("settings.jsonc")).unwrap(), "{ \"theme\": ");
        assert!(was_in_use_in(&d), "until then the box still runs with what it had");
        std::fs::write(d.join("settings.jsonc"), "{ \"theme\": {} }").unwrap();
        assert_eq!(run_in(&d, STEPS), Vec::<String>::new());
        assert_eq!(layers_of(&d), Some(json!(["abox-classic", "store-tools"])));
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
        assert_eq!(read(&d)["steps"], json!(["layers", "agent", "claude_settings", "branch_prefix", "old_defaults", "mark"]));
        std::fs::remove_dir_all(d).unwrap();
    }
}
