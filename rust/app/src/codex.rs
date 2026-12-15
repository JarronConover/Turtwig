/*! Codex as the designer: `codex exec` runs one message and ends, and the next one resumes its thread. This is what it
is started with, and its events as the transcript entries the panel reads. */

use crate::designer::Out;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/** A string as TOML, which reads JSON's escapes. */
fn quoted(s: &str) -> String {
    Value::String(s.into()).to_string()
}

/** The arguments of one run in `dir`, with the message on stdin. The limits are the ones Claude Code gets here: nothing
is asked (nobody is there to answer), it changes files in `dir` only, reads `read` besides, and has no internet, no
hooks and no tools of the person's other setup. Codex works through shell commands, so its own sandbox holds them to
that. --strict-config: a Codex that doesn't know one of these stops instead of running without it. */
pub fn args(dir: &Path, read: &[PathBuf], instructions: Option<&str>, resume: Option<&str>, keep: bool) -> Vec<String> {
    let mut files = vec![format!("{}=\"read\"", quoted(":minimal"))];
    files.extend(read.iter().filter(|d| d.is_dir() && d.as_path() != dir).map(|d| format!("{}=\"read\"", quoted(&d.to_string_lossy()))));
    files.push(format!("{}=\"write\"", quoted(&dir.to_string_lossy())));
    let mut out: Vec<String> = vec!["exec".into()];
    out.extend(resume.map(|_| "resume".to_string()));
    out.extend(["--strict-config", "--ignore-user-config", "--ignore-rules", "--skip-git-repo-check"].map(String::from));
    for config in [
        format!("permissions={{abox={{filesystem={{{}}},network={{enabled=false}}}}}}", files.join(",")),
        "default_permissions=\"abox\"".into(),
        "approval_policy=\"never\"".into(),
        "web_search=\"disabled\"".into(),
    ].into_iter().chain(instructions.map(|i| format!("developer_instructions={}", quoted(i)))) {
        out.extend(["-c".into(), config]);
    }
    for feature in ["apps", "plugins", "hooks", "browser_use", "computer_use", "skill_mcp_dependency_install"] {
        out.extend(["--disable".into(), feature.into()]);
    }
    out.push(if keep { "--json" } else { "--ephemeral" }.into());
    out.extend(resume.map(str::to_string));
    out.push("-".into());
    out
}

fn assistant(block: Value) -> Out {
    Out::Entry(json!({"type": "assistant", "message": {"role": "assistant", "content": [block]}}))
}

/** One run's events (`--json` lines) as the panel's entries. */
pub struct Reader {
    /** Codex numbers its items from 0 in every run; the panel tells steps apart by id. */
    run: String,
    open: HashSet<String>,
    finished: bool,
    error: Option<String>,
}

impl Reader {
    pub fn new(run: String) -> Self {
        Reader { run, open: HashSet::new(), finished: false, error: None }
    }

    pub fn event(&mut self, v: &Value) -> Vec<Out> {
        match v["type"].as_str().unwrap_or("") {
            "thread.started" => v["thread_id"].as_str().map(|t| Out::Session(t.to_string())).into_iter().collect(),
            "item.started" | "item.updated" => self.item(&v["item"], false),
            "item.completed" => self.item(&v["item"], true),
            "turn.completed" => {
                (self.finished, self.error) = (true, None);
                vec![]
            }
            "turn.failed" => {
                self.error = v["error"]["message"].as_str().map(str::to_string).or(self.error.take());
                vec![]
            }
            // It also says these while it retries; only a run that then fails shows one.
            "error" => {
                self.error = v["message"].as_str().map(str::to_string);
                vec![]
            }
            _ => vec![],
        }
    }

    /** The run ended: what went wrong, when it did. */
    pub fn end(self, stderr: &str) -> Option<String> {
        if self.finished {
            return None;
        }
        Some(self.error.filter(|e| !e.is_empty()).unwrap_or_else(|| match stderr.trim() {
            "" => "Codex stopped before it answered".into(),
            said => said.to_string(),
        }))
    }

    fn item(&mut self, it: &Value, done: bool) -> Vec<Out> {
        let s = |k: &str| it[k].as_str().unwrap_or("").to_string();
        let words = |v: &Value| v["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        let mut failed = matches!(it["status"].as_str(), Some("failed" | "declined"));
        let (name, input, result) = match it["type"].as_str().unwrap_or("") {
            "agent_message" | "reasoning" | "error" if !done => return vec![],
            "agent_message" => return vec![assistant(json!({"type": "text", "text": s("text")}))],
            "reasoning" => return vec![assistant(json!({"type": "thinking", "thinking": s("text")}))],
            // A notice, not the end of the run.
            "error" => return vec![Out::Entry(json!({"type": "system", "level": "warning", "content": s("message")}))],
            "command_execution" => {
                failed |= it["exit_code"].as_i64().is_some_and(|c| c != 0);
                ("Bash".to_string(), json!({"command": s("command")}), s("aggregated_output"))
            }
            "file_change" => {
                let changes: Vec<&Value> = it["changes"].as_array().into_iter().flatten().collect();
                let name = match changes.first().and_then(|c| c["kind"].as_str()) {
                    Some("add") => "Write",
                    Some("delete") => "Delete",
                    _ => "Edit",
                };
                let paths: Vec<&str> = changes.iter().filter_map(|c| c["path"].as_str()).collect();
                (name.to_string(), json!({"file_path": paths.join(", ")}), String::new())
            }
            "mcp_tool_call" => {
                let error = it["error"]["message"].as_str().unwrap_or("").to_string();
                let said = words(&it["result"]);
                (format!("mcp__{}__{}", s("server"), s("tool")), it["arguments"].clone(), if error.is_empty() { said } else { error })
            }
            "web_search" => ("WebSearch".to_string(), json!({"query": s("query")}), String::new()),
            "todo_list" => {
                let todos: Vec<Value> = it["items"].as_array().into_iter().flatten()
                    .map(|t| json!({"content": t["text"], "status": if t["completed"] == true { "completed" } else { "pending" }}))
                    .collect();
                ("TodoWrite".to_string(), json!({"todos": todos}), String::new())
            }
            "" => return vec![],
            // Anything newer: a step named for what it is.
            other => {
                let input: Map<String, Value> = it.as_object().into_iter().flatten()
                    .filter(|(k, v)| !matches!(k.as_str(), "type" | "id" | "status") && !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone())).collect();
                (other.to_string(), Value::Object(input), String::new())
            }
        };
        let id = format!("{}-{}", self.run, s("id"));
        let mut out = vec![];
        if self.open.insert(id.clone()) {
            out.push(assistant(json!({"type": "tool_use", "id": id, "name": name, "input": input})));
        }
        if done {
            self.open.remove(&id);
            out.push(Out::Entry(json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": result, "is_error": failed}
            ]}})));
        }
        out
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /** What a run prints, written by hand after the events `codex exec --json` documents. */
    pub const RUN: &str = r#"{"type":"thread.started","thread_id":"0199-aa"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"Looking at the settings"}}
{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'rg accent SETTINGS.md'","aggregated_output":"","exit_code":null,"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'rg accent SETTINGS.md'","aggregated_output":"accent: a color\n","exit_code":0,"status":"completed"}}
{"type":"error","message":"Reconnecting... 1/5"}
{"type":"item.completed","item":{"id":"item_2","type":"file_change","changes":[{"path":"settings.jsonc","kind":"update"}],"status":"completed"}}
{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"The accent is green now."}}
{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":5}}"#;

    fn read(run: &str, text: &str) -> (Vec<Value>, Vec<String>, Option<String>) {
        let mut r = Reader::new(run.into());
        let (mut entries, mut sessions) = (vec![], vec![]);
        for out in text.lines().flat_map(|l| r.event(&serde_json::from_str(l).unwrap())) {
            match out {
                Out::Entry(e) => entries.push(e),
                Out::Session(s) => sessions.push(s),
                _ => panic!("only entries and the thread come from events"),
            }
        }
        (entries, sessions, r.end("stderr"))
    }

    fn block(e: &Value) -> &Value {
        &e["message"]["content"][0]
    }

    #[test]
    fn a_run_reads_as_the_panels_entries() {
        let (entries, sessions, error) = read("7", RUN);
        assert_eq!(sessions, ["0199-aa"]);
        assert_eq!(error, None, "a retry that worked out isn't an error");
        let kinds: Vec<&str> = entries.iter().map(|e| block(e)["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["thinking", "tool_use", "tool_result", "tool_use", "tool_result", "text"]);
        assert_eq!(block(&entries[1])["name"], "Bash");
        assert_eq!(block(&entries[2])["tool_use_id"], block(&entries[1])["id"]);
        assert_eq!(block(&entries[2])["content"], "accent: a color\n");
        assert_eq!(block(&entries[3])["input"]["file_path"], "settings.jsonc");
        assert_eq!(block(&entries[5])["text"], "The accent is green now.");
        // The next run numbers its items from 0 again.
        assert_ne!(block(&read("8", RUN).0[1])["id"], block(&entries[1])["id"]);
    }

    #[test]
    fn a_run_that_fails_says_why() {
        let failed = r#"{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"ls","aggregated_output":"no","exit_code":1,"status":"failed"}}
{"type":"turn.failed","error":{"message":"You've hit your usage limit"}}"#;
        let (entries, _, error) = read("1", failed);
        assert_eq!(block(&entries[1])["is_error"], true);
        assert_eq!(error.as_deref(), Some("You've hit your usage limit"));
        assert_eq!(read("1", "").2.as_deref(), Some("stderr"), "a Codex that never started says it on stderr");
    }

    #[test]
    fn every_run_carries_the_limits() {
        let dir = std::env::temp_dir();
        for resume in [None, Some("0199-aa")] {
            let a = args(&dir, &[dir.join("not-there")], Some("Say \"hi\"\nthen stop"), resume, true);
            let all = a.join(" ");
            assert_eq!(a[..2].contains(&"resume".to_string()), resume.is_some());
            assert_eq!(a.last().unwrap(), "-");
            assert!(all.contains(&format!("permissions={{abox={{filesystem={{\":minimal\"=\"read\",\"{}\"=\"write\"}},network={{enabled=false}}}}}}", dir.display())), "{all}");
            for part in ["default_permissions=\"abox\"", "approval_policy=\"never\"", "web_search=\"disabled\"", "--strict-config", "--ignore-user-config", "--ignore-rules", "--disable hooks", "--disable apps"] {
                assert!(all.contains(part), "{part}: {all}");
            }
            assert!(all.contains(r#"developer_instructions="Say \"hi\"\nthen stop""#), "{all}");
            assert!(!all.contains("bypass") && !all.contains("danger"));
        }
    }
}
