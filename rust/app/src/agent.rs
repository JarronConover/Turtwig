/*! The agent the person connected. There is no default: until they connect one, nothing here starts an agent and the
designer asks. `bin/agent` is the only code that reads and writes the choice; this asks it, off the UI thread, and
keeps the answer for the window (`.connected_agent`). */

use crate::workspace::Workspace;
use gpui_kit::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const NO_AGENT: &str = "Connect an agent";

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    /** claude, codex, or command (any other program, which speaks Claude Code's stream-json for the designer). */
    pub kind: String,
    pub name: String,
    pub command: Vec<String>,
    pub slot_override: bool,
}

impl Agent {
    pub fn parse(v: &Value) -> Option<Agent> {
        let command: Vec<String> = v["command"].as_array()?.iter().filter_map(Value::as_str).map(str::to_string).collect();
        (!command.is_empty()).then(|| Agent {
            kind: v["kind"].as_str().unwrap_or("command").to_string(),
            name: v["name"].as_str().unwrap_or("The agent").to_string(),
            command,
            slot_override: v["slot_override"] == true,
        })
    }

    pub fn json(&self) -> Value {
        json!({"kind": self.kind, "name": self.name, "command": self.command, "slot_override": self.slot_override})
    }

    /** Its command, to add arguments to. Its own folder goes on PATH first: a Codex that npm installed needs the
    node beside it. */
    pub fn start(&self, path: &str) -> Command {
        let mut cmd = Command::new(&self.command[0]);
        let beside = Path::new(&self.command[0]).parent().filter(|d| d.is_absolute()).map(|d| format!("{}:", d.display())).unwrap_or_default();
        cmd.args(&self.command[1..]).env("PATH", format!("{beside}{path}"));
        cmd
    }

    /** The command for a shell. */
    pub fn shell(&self) -> String {
        self.command.iter().map(|c| crate::behavior::sh_quote(c)).collect::<Vec<_>>().join(" ")
    }
}

/** How to reach `bin/agent`. */
#[derive(Clone)]
pub struct Tool {
    pub bin: PathBuf,
    pub path: String,
    pub settings: PathBuf,
}

impl Tool {
    /** Runs `agent ARGS --json`: what it printed, or what went wrong in words for the person. */
    pub fn run(&self, args: &[&str]) -> Result<Value, (String, String)> {
        let failed = |m: String| ("failed".to_string(), m);
        let tool = self.bin.join("agent");
        let out = Command::new(&tool)
            .args(args)
            .arg("--json")
            .env("PATH", &self.path)
            .env("AGENT_BOX_SETTINGS_DIR", &self.settings)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| failed(format!("Couldn't run {}: {e}", tool.display())))?;
        let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        if out.status.success() {
            return Ok(said);
        }
        match (said["error"].as_str(), said["message"].as_str()) {
            (Some(code), Some(message)) => Err((code.into(), message.into())),
            _ => Err(failed(String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("bin/agent failed").to_string())),
        }
    }

    /** The agent of a slot (designer or store); Ok(None): none is connected. */
    pub fn connected(&self, slot: &str) -> Result<Option<Agent>, String> {
        match self.run(&["connected", "--slot", slot]) {
            Ok(v) => Ok(Agent::parse(&v)),
            Err((code, _)) if code == "no_agent" => Ok(None),
            Err((_, message)) => Err(message),
        }
    }
}

/** What the window knows of it. */
#[derive(Default)]
pub struct Connected {
    /** The first answer came: before it, the window says nothing about agents. */
    pub known: bool,
    pub designer: Option<Agent>,
    pub store: Option<Agent>,
    /** The agents on this machine, as `agent find` lists them; None: not looked yet. */
    pub found: Option<Value>,
    /** find, connect or disconnect, while it runs. */
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    /** Why the last answer didn't come (settings that don't parse); cleared by the next one. */
    unread: Option<String>,
    asked: u64,
}

impl Connected {
    pub fn json(&self) -> Value {
        json!({
            "known": self.known, "designer": self.designer.as_ref().map(Agent::json), "store": self.store.as_ref().map(Agent::json),
            "found": self.found, "busy": self.busy, "error": self.error.as_ref().or(self.unread.as_ref()),
        })
    }
}

impl Workspace {
    fn agent_tool(&self) -> Tool {
        Tool { bin: self.bin_dir(), path: self.path_env(), settings: crate::settings::dir() }
    }

    /** Asks again which agent each slot has (at the start, and when the settings changed). */
    pub(crate) fn refresh_agent(&mut self, cx: &mut Context<Self>) {
        self.agents.asked += 1;
        let (asked, tool) = (self.agents.asked, self.agent_tool());
        cx.spawn(async move |this, cx| {
            let (designer, store) = cx.background_spawn(async move { (tool.connected("designer"), tool.connected("store")) }).await;
            this.update(cx, |ws, cx| {
                if ws.agents.asked == asked {
                    ws.set_agents(designer, store, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_agents(&mut self, designer: Result<Option<Agent>, String>, store: Result<Option<Agent>, String>, cx: &mut Context<Self>) {
        // Unreadable settings (a save half way through an edit) say nothing about the agent: keep the last answer.
        let (designer, store) = match (designer, store) {
            (Ok(d), Ok(s)) => (d, s),
            (Err(e), _) | (_, Err(e)) => {
                self.agents.unread = Some(e);
                return self.agents_changed(cx);
            }
        };
        let was_unread = self.agents.unread.take().is_some();
        let first = !std::mem::replace(&mut self.agents.known, true);
        if self.agents.designer != designer || self.agents.store != store || first || was_unread {
            self.agents.store = store;
            self.agents.designer = designer.clone();
            self.designer_agent(designer, cx);
            self.agents_changed(cx);
        }
        // The picker has its list ready. Looking only asks each program its version.
        let picking = self.agents.designer.is_none() || self.state.get("agent_picker") == Some(&Value::Bool(true));
        if picking && self.agents.found.is_none() && self.agents.busy.is_none() {
            self.find_agents(cx);
        }
    }

    fn agents_changed(&mut self, cx: &mut Context<Self>) {
        self.ctx_rev += 1;
        cx.notify();
    }

    /** Runs `work` on bin/agent off the window's thread; its answer goes to `then`, its error into the panel. */
    fn agent_task(
        &mut self,
        what: &'static str,
        work: impl FnOnce(&Tool) -> Result<Value, (String, String)> + Send + 'static,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Value, &mut Context<Self>) + 'static,
    ) {
        if self.agents.busy.is_some() {
            return;
        }
        (self.agents.busy, self.agents.error) = (Some(what), None);
        let tool = self.agent_tool();
        self.agents_changed(cx);
        cx.spawn(async move |this, cx| {
            let said = cx.background_spawn(async move { work(&tool) }).await;
            this.update(cx, |ws, cx| {
                ws.agents.busy = None;
                match said {
                    Ok(v) => then(ws, v, cx),
                    Err((_, message)) => ws.agents.error = Some(message),
                }
                ws.agents_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn find_agents(&mut self, cx: &mut Context<Self>) {
        self.agent_task("find", |tool| tool.run(&["find"]), cx, |ws, found, _| ws.agents.found = Some(found));
    }

    /** `agent.connect` {kind} or {command: text | [..], name?}, {slot?}; `agent.disconnect` {slot?}. */
    pub(crate) fn change_agent(&mut self, connect: bool, a: &Value, cx: &mut Context<Self>) {
        let text = |k: &str| a[k].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let mut args = vec![if connect { "connect" } else { "disconnect" }.to_string()];
        if connect {
            let command = match &a["command"] {
                Value::Array(parts) => Some(parts.iter().filter_map(Value::as_str).map(crate::behavior::sh_quote).collect::<Vec<_>>().join(" ")),
                _ => text("command"),
            };
            match (command, text("kind")) {
                (Some(c), _) => args.push(format!("--command={c}")),
                (None, Some(k)) => args.push(k),
                (None, None) => {
                    self.agents.error = Some("Type a command".into());
                    return self.agents_changed(cx);
                }
            }
            if let Some(n) = text("name") {
                args.push(format!("--name={n}"));
            }
        }
        if let Some(slot) = text("slot") {
            args.push(format!("--slot={slot}"));
        }
        let work = move |tool: &Tool| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if connect {
                // A program can take its time to answer. `OwnWrite` holds up `settings.set`, so that wait comes first.
                tool.run(&[&args[..], &["--check"]].concat())?;
            }
            crate::workspace::OwnWrite::during(|| tool.run(&args))
        };
        self.agent_task(if connect { "connect" } else { "disconnect" }, work, cx, move |ws, _, cx| {
            ws.set_state("agent_picker".into(), Value::Bool(false));
            ws.set_state("agent_other".into(), Value::Bool(false));
            // Reads the file bin/agent wrote, and asks it again who is connected.
            ws.reload_settings(cx);
        });
    }

    /** The designer was asked for something with no agent connected: its panel opens on the picker, and what was typed
    waits in the message box. */
    pub(crate) fn ask_for_agent(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_state("designer_open".into(), Value::Bool(true));
        if !text.is_empty() {
            let put = json!({"do": "composer.set", "chat": crate::designer::CHAT_ID, "text": text});
            self.run_action(&put, window, cx);
        }
        if self.agents.found.is_none() {
            self.find_agents(cx);
        }
        self.agents_changed(cx);
    }

    /** The designer's agent for something about to run. Asked right here only in the moment before the first answer. */
    pub(crate) fn designer_agent_now(&mut self, cx: &mut Context<Self>) -> Option<Agent> {
        if !self.agents.known {
            let tool = self.agent_tool();
            self.agents.asked += 1;
            let (designer, store) = (tool.connected("designer"), tool.connected("store"));
            self.set_agents(designer, store, cx);
        }
        self.agents.designer.clone()
    }
}
