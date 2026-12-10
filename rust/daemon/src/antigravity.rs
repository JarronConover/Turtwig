/*! Antigravity (agy) transcripts: `brain/<conversation>/.system_generated/logs/transcript_full.jsonl`, one
step a line ({step_index, source, type, content, model?, tool_calls?}). A PLANNER_RESPONSE may call tools;
their results are the GENERIC steps right after it, in order, and name no call. So a call's id is the step
its result will be (`agy-<step>`), which pairs them without reading earlier lines. */

use serde_json::{json, Value};

pub fn entry(line: &[u8]) -> Value {
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return Value::Null };
    let step = v["step_index"].as_u64().unwrap_or(0);
    let content = v["content"].as_str().unwrap_or("");
    match v["type"].as_str().unwrap_or("") {
        "USER_INPUT" => json!({"type": "user", "timestamp": v["created_at"], "message": {"role": "user", "content": [{"type": "text", "text": request(content)}]}}),
        "PLANNER_RESPONSE" => {
            let mut blocks = vec![];
            if let Some(thinking) = v["thinking"].as_str().filter(|t| !t.trim().is_empty()) {
                blocks.push(json!({"type": "thinking", "thinking": thinking}));
            }
            if !content.is_empty() {
                blocks.push(json!({"type": "text", "text": content}));
            }
            for (i, call) in v["tool_calls"].as_array().into_iter().flatten().enumerate() {
                let (name, input) = tool(call["name"].as_str().unwrap_or("tool"), &call["args"]);
                blocks.push(json!({"type": "tool_use", "id": format!("agy-{}", step + 1 + i as u64), "name": name, "input": input}));
            }
            json!({"type": "assistant", "timestamp": v["created_at"], "message": {"role": "assistant", "model": v["model"], "content": blocks}})
        }
        "GENERIC" => {
            let mut text = content.to_string();
            crate::server::cut(&mut text);
            json!({"type": "user", "timestamp": v["created_at"], "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": format!("agy-{step}"), "content": text}]}})
        }
        other => json!({"type": other}),
    }
}

/** What you typed: the <USER_REQUEST> of the step (the rest is metadata the CLI adds). */
fn request(content: &str) -> String {
    let inner = content.split_once("<USER_REQUEST>").and_then(|(_, r)| r.split_once("</USER_REQUEST>")).map(|(r, _)| r);
    inner.unwrap_or(content).trim().to_string()
}

/** Its tools under the names (and input keys) the chat view already knows, where there's one. */
fn tool(name: &str, args: &Value) -> (String, Value) {
    let s = |k: &str| args[k].clone();
    match name {
        "run_command" => ("Bash".into(), json!({"command": s("CommandLine"), "description": s("toolSummary")})),
        "read_file" | "view_file" => ("Read".into(), json!({"file_path": s("Path").as_str().map_or(s("AbsolutePath"), |p| json!(p))})),
        "write_file" | "write_to_file" => ("Write".into(), json!({"file_path": s("Path").as_str().map_or(s("TargetFile"), |p| json!(p))})),
        "edit_file" | "replace_file_content" => ("Edit".into(), json!({
            "file_path": s("Path").as_str().map_or(s("TargetFile"), |p| json!(p)),
            "old_string": s("Target").as_str().map_or(s("TargetContent"), |p| json!(p)),
            "new_string": s("Replacement").as_str().map_or(s("ReplacementContent"), |p| json!(p)),
        })),
        "grep_search" => ("Grep".into(), json!({"pattern": s("Query"), "path": s("SearchPath")})),
        "find_by_name" => ("Glob".into(), json!({"pattern": s("Pattern"), "path": s("SearchDirectory")})),
        _ => (name.to_string(), args.clone()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn steps_become_entries_and_results_pair_with_calls() {
        let u = super::entry(br#"{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>\nhi there\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}"#);
        assert_eq!(u["message"]["content"][0]["text"], "hi there");
        let a = super::entry(br#"{"step_index":1,"type":"PLANNER_RESPONSE","model":"m","thinking":"plan it","content":"ok","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}},{"name":"read_file","args":{"Path":"/a"}}]}"#);
        assert_eq!(a["message"]["content"][0], json!({"type": "thinking", "thinking": "plan it"}));
        assert_eq!(a["message"]["content"][1], json!({"type": "text", "text": "ok"}));
        assert_eq!(a["message"]["content"][2], json!({"type": "tool_use", "id": "agy-2", "name": "Bash", "input": {"command": "ls", "description": null}}));
        assert_eq!(a["message"]["content"][3]["id"], "agy-3");
        assert_eq!(a["message"]["model"], "m");
        let r = super::entry(br#"{"step_index":3,"type":"GENERIC","content":"1: hi"}"#);
        assert_eq!(r["message"]["content"][0]["tool_use_id"], "agy-3");
    }
}
