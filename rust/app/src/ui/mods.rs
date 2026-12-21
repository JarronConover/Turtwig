/*! Modifier keys for settings and scripts: what a click was made with (`.event.mods` in its action),
which modifiers are down now (`.app.mods`, the `mods` event), and whether they have been held alone long
enough to show hints (`held`, after `input.mods_hold_ms`). No gpui here, so it tests anywhere. */

use serde_json::{json, Value};

/** Which modifiers are down: cmd (⌘ on macOS), shift, alt (⌥), ctrl (⌃). */
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub cmd: bool,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    pub fn any(&self) -> bool {
        self.cmd || self.shift || self.alt || self.ctrl
    }

    /** `{cmd, shift, alt, ctrl}`, as a click's `.event.mods`. */
    pub fn to_json(&self) -> Value {
        json!({"cmd": self.cmd, "shift": self.shift, "alt": self.alt, "ctrl": self.ctrl})
    }
}

/** The live modifier state behind `.app.mods`. `held` turns on once the same modifiers have stayed down
for the hold time with no other key pressed (⌘ held for jump hints, ⌃ held for a switcher); any change
or key press turns it off. `gen` tells a hold timer whether the state it was started for still stands. */
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModsState {
    pub now: Mods,
    pub held: bool,
    pub gen: u64,
}

impl ModsState {
    /** New modifiers came in. True when they differ (the context and the `mods` event then change); the
    caller starts a hold timer for `self.gen` when any are down. */
    pub fn change(&mut self, m: Mods) -> bool {
        if m == self.now {
            return false;
        }
        self.now = m;
        self.held = false;
        self.gen += 1;
        true
    }

    /** A key was pressed: a combo (⌘1), not a hold. True when `held` was on and went off. */
    pub fn key_pressed(&mut self) -> bool {
        self.gen += 1;
        std::mem::take(&mut self.held)
    }

    /** The hold timer started at `gen` ran out. True when `held` just turned on. */
    pub fn hold_elapsed(&mut self, gen: u64) -> bool {
        if gen != self.gen || self.held || !self.now.any() {
            return false;
        }
        self.held = true;
        true
    }

    /** `{cmd, shift, alt, ctrl, held}`, as `.app.mods` and the `mods` event's `.mods`. */
    pub fn to_json(&self) -> Value {
        let mut v = self.now.to_json();
        v["held"] = Value::Bool(self.held);
        v
    }
}

/** Whether an action reads `.event` (`{{ .event.mods.cmd }}`), so it must be worked out when the click
happens rather than when the node is drawn. */
pub fn mentions_event(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains("{{") && s.contains(".event"),
        Value::Array(a) => a.iter().any(mentions_event),
        Value::Object(o) => o.values().any(mentions_event),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: Mods = Mods { cmd: true, shift: false, alt: false, ctrl: false };

    #[test]
    fn hold_turns_on_only_for_an_unchanged_set_with_no_key_pressed() {
        let mut s = ModsState::default();
        assert!(s.change(CMD));
        let g = s.gen;
        assert!(!s.change(CMD), "the same modifiers again is no change");
        assert!(s.hold_elapsed(g));
        assert!(s.held);
        assert_eq!(s.to_json(), json!({"cmd": true, "shift": false, "alt": false, "ctrl": false, "held": true}));
        assert!(!s.hold_elapsed(g), "already held");

        // ⌘1 before the timer: a combo, never a hold.
        s.change(Mods::default());
        s.change(CMD);
        let g = s.gen;
        assert!(!s.key_pressed());
        assert!(!s.hold_elapsed(g));
        assert!(!s.held);

        // A key while held hides the hints.
        let g = s.gen;
        assert!(s.hold_elapsed(g));
        assert!(s.key_pressed());
        assert!(!s.held);

        // Adding shift restarts the hold; letting go never holds.
        s.change(Mods { shift: true, ..CMD });
        let g = s.gen;
        s.change(Mods::default());
        assert!(!s.hold_elapsed(g));
        let g = s.gen;
        assert!(!s.hold_elapsed(g), "nothing down: nothing to hold");
    }

    #[test]
    fn letting_go_turns_held_off() {
        let mut s = ModsState::default();
        s.change(Mods { ctrl: true, ..Mods::default() });
        let g = s.gen;
        s.hold_elapsed(g);
        assert!(s.change(Mods::default()));
        assert!(!s.held);
        assert_eq!(s.to_json()["ctrl"], json!(false));
    }

    #[test]
    fn finds_event_reads_anywhere_in_an_action() {
        assert!(mentions_event(&json!({"do": "if", "cond": "{{ .event.mods.cmd }}", "then": "a", "else": "b"})));
        assert!(mentions_event(&json!([{"do": "x"}, {"do": "y", "mods": "{{ .event.mods }}"}])));
        assert!(!mentions_event(&json!({"do": "select", "worktree": "{{ .w.path }}"})));
        assert!(!mentions_event(&json!({"do": "notify", "text": "an .event without a template"})));
        assert!(!mentions_event(&json!("composer.send")));
    }
}
