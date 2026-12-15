/*! Whether an action comes from the person's own mouse button or key, for the few that are theirs alone to take.
A script's action then gets `by_hand: true` in its arguments. The app sets it, and takes out any it was called with:
an agent's `ui.*` and `abx do`, a script, a timer and a link can't make one. No gpui here, so it tests anywhere. */

use std::cell::Cell;

thread_local! {
    /** The app is making up input events itself (`ui.keystroke`, `ui.text_drag`...). */
    static MADE_UP: Cell<bool> = const { Cell::new(false) };
    /** The last button or key that came in was a real one. */
    static REAL: Cell<bool> = const { Cell::new(false) };
    /** The action that runs next was clicked or keyed by hand. */
    static NEXT: Cell<bool> = const { Cell::new(false) };
}

/** Runs `f`, which hands the app input events that no person made. */
pub fn made_up<R>(f: impl FnOnce() -> R) -> R {
    MADE_UP.with(|m| m.set(true));
    let r = f();
    MADE_UP.with(|m| m.set(false));
    r
}

/** A button or key came in; called before anything handles it. */
pub fn input() {
    REAL.with(|r| r.set(!MADE_UP.with(Cell::get)));
}

/** Whether what's handled now was caused by a real button or key. */
pub fn real() -> bool {
    REAL.with(Cell::get)
}

/** Marks the action that runs next, for the length of that one call. */
pub fn mark(on: bool) {
    NEXT.with(|n| n.set(on));
}

/** Takes the mark: what the action goes on to do by itself doesn't have it. */
pub fn take() -> bool {
    NEXT.with(|n| n.replace(false))
}

/** A script action's arguments, with `by_hand` as the app knows it and not as it was called. */
pub fn args(a: &serde_json::Map<String, serde_json::Value>, by_hand: bool) -> serde_json::Map<String, serde_json::Value> {
    let mut a = a.clone();
    a.remove("by_hand");
    if by_hand {
        a.insert("by_hand".into(), true.into());
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_input_marks_an_action_and_only_once() {
        input();
        assert!(real());
        made_up(input);
        assert!(!real(), "an event the app made up");
        input();
        mark(real());
        assert!(take());
        assert!(!take(), "what the action starts isn't by hand");
        let forged = serde_json::json!({"do": "x", "by_hand": true});
        let forged = forged.as_object().unwrap();
        assert!(!args(forged, false).contains_key("by_hand"));
        assert_eq!(args(forged, true)["by_hand"], true);
    }
}
