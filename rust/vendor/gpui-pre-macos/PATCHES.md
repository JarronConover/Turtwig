# gpui-pre-macos 0.3.9, patched for Turtwig

Copied from crates.io and wired in by `[patch.crates-io]` in `rust/Cargo.toml`. Changes:

- `src/window.rs`: `GPUI_DRAW_OCCLUDED=1` keeps a covered window's display link running and reports it
  visible, so a second instance (bin/perf-bench's) can be measured behind the one in use.
