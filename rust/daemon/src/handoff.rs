/*! `agent-boxd export CHAT`: a chat's conversation as plain Markdown (what you wrote and what the agent
answered, without tool calls), for a chat on another agent to pick up (`bin/chat handoff`). */

use serde_json::Value;
use std::io::BufRead;

use crate::agents;

/** The markers around pasted text (its content stays). */
static PASTED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"</?pasted_content[^>]*>").unwrap());
/** Messages that are the CLI's, not yours: command echoes and output, reminders, background notices. */
static NOISE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^<(command-|local-command|system-reminder|task-notification|bash-|user-prompt-submit-hook)").unwrap()
});

/** The chat's conversation as Markdown, read through its agent's transcript parser. */
pub fn export(chat_id: &str) -> Result<String, String> {
    crate::config::load();
    let chat = crate::server::registry_chat(chat_id).ok_or("no such chat")?;
    let agent = agents::of(&chat);
    let name = agents::text(&agent, "name", &agent);
    let path = agents::transcript_path(&chat).filter(|p| p.exists()).ok_or("the chat has no conversation yet")?;
    let parse = agents::parser(&agent);
    let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let mut out = String::new();
    for line in std::io::BufReader::new(file).split(b'\n').map_while(Result::ok) {
        let e = parse(&line);
        if e.get("isSidechain").and_then(Value::as_bool) == Some(true) || e.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let (who, text) = match e.get("type").and_then(Value::as_str) {
            Some("user") => ("Me", said(&e["message"]["content"])),
            Some("assistant") => (name.as_str(), said(&e["message"]["content"])),
            _ => continue,
        };
        let text = PASTED.replace_all(&text, "");
        let text = text.trim();
        // Command echoes, reminders and other tagged lines aren't conversation.
        if text.is_empty() || NOISE.is_match(text) {
            continue;
        }
        out.push_str(&format!("## {who}\n\n{text}\n\n"));
    }
    if out.is_empty() {
        return Err("the chat has no conversation yet".into());
    }
    Ok(out)
}

/** The text blocks of a message's content (a string, or blocks of which only `text` ones count). */
fn said(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

pub fn cli(args: &[String]) -> i32 {
    let Some(id) = args.first() else {
        eprintln!("usage: agent-boxd export CHAT");
        return 2;
    };
    match export(id) {
        Ok(md) => {
            print!("{md}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn only_text_blocks_are_said() {
        let c = json!([{"type": "thinking", "thinking": "hm"}, {"type": "text", "text": "a"}, {"type": "tool_use"}, {"type": "text", "text": "b"}]);
        assert_eq!(super::said(&c), "a\n\nb");
        assert_eq!(super::said(&json!("hi")), "hi");
    }

    #[test]
    fn pasted_markers_go_and_command_echoes_are_noise() {
        assert_eq!(super::PASTED.replace_all("<pasted_content id=\"a\">\nx\n</pasted_content id=\"a\">", ""), "\nx\n");
        assert!(super::NOISE.is_match("<command-name>/model</command-name>"));
        assert!(!super::NOISE.is_match("a <b> c"));
    }
}
