# gpui-pre-macos 0.3.9, patched for a.box

Copied from crates.io (without its Cargo.lock) and wired in by `[patch.crates-io]` in `rust/Cargo.toml`. Ported from Turtwig
(JarronConover/Turtwig, PR #8). Changes:

- `src/window.rs`: with `GPUI_DRAW_OCCLUDED=1`, a covered window keeps its display link running and reports
  itself visible, so a test instance (a store checkout's, a benchmark's) keeps drawing behind the window in use
  and can be driven and screenshotted. Without the variable, AppKit's occlusion state stops its frames as before.

To move to a newer gpui-pre-macos: copy it here and redo this, or drop the patch once upstream has an equivalent.
