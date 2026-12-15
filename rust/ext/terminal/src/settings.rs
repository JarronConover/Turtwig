/*! The `terminal` settings section. Everything in it has a default here, so a layout without one still has a terminal. */

use serde::Deserialize;
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TerminalSettings {
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    pub padding: [f32; 2],
    pub foreground: String,
    pub background: String,
    /** Open the selected folder's shell as soon as it's selected (false: when a `terminal` node shows it). */
    pub open_on_select: bool,
    /** Folders whose terminals stay attached, newest selected first; the others' shells run on without a view. */
    pub keep_views: usize,
    /** Key combos (`cmd-backspace`, `alt-left`, `shift-enter`) to the text they send; `{"paste": true}`
    pastes the clipboard; null leaves the combo to the app. Checked before the terminal's own keys. */
    pub keys: Map<String, Value>,
    /** Everything else under `terminal`: palette, cursor, size, scrollback, wheel, select, copy_key. */
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        let keys = json!({
            "cmd-backspace": "\u{15}", "alt-backspace": "\u{1b}\u{7f}", "cmd-delete": "\u{b}", "alt-delete": "\u{1b}d",
            "cmd-left": "\u{1}", "cmd-right": "\u{5}", "alt-left": "\u{1b}b", "alt-right": "\u{1b}f",
            "shift-enter": "\u{1b}\r", "cmd-v": {"paste": true}, "cmd-k": "\u{c}",
        });
        Self {
            font_family: "Menlo".into(),
            font_size: 13.,
            line_height: 1.25,
            padding: [14., 6.],
            foreground: "#f5f5f7".into(),
            background: "#1e1e1f".into(),
            open_on_select: true,
            keep_views: 8,
            keys: keys.as_object().cloned().unwrap_or_default(),
            extra: Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_section_keeps_the_other_defaults() {
        let s: TerminalSettings = serde_json::from_value(json!({"font_size": 15, "wheel": "tmux"})).unwrap();
        assert_eq!((s.font_size, s.line_height, s.keep_views, s.font_family.as_str()), (15., 1.25, 8, "Menlo"));
        assert_eq!(s.extra["wheel"], "tmux");
        assert_eq!(s.keys["cmd-left"], "\u{1}");
        // A list of keys given replaces the whole list: one removed there must stay removed.
        let s: TerminalSettings = serde_json::from_value(json!({"keys": {"cmd-left": "x"}})).unwrap();
        assert_eq!(s.keys.len(), 1);
    }
}
