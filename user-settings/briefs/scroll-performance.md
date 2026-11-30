# Scrolling and redraw performance (2026-11-30)

Jarron: "scrolling in all areas of the app is horrendously slow". Measured from inspect.json `perf` with
9 agent tiles open (3360x1860 window):

| Metric | Value |
|---|---|
| Idle frames/sec (nothing scrolling) | 45 (22 after animation_fps 30→12) |
| avg frame | 13.5–15 ms (render 6.7, tree 5.9–6.6, context_build 2.6) |
| max frame | 57–72 ms |
| regions_fresh vs regions_drawn | equal for every transcript region (77/78, 5/5): cached regions are re-rendered on EVERY frame |
| opening a cached chat | 56–68 ms, almost all in `flush` (41–56 ms) |

## Findings to verify
1. Region caching is not working for `transcript` nodes marked `region: true` (AgentTile child 2) and for
   `designer-in-tile`: every frame re-renders all of them, so one spinner anywhere repaints 9 transcripts.
   Find what invalidates them each frame (an animation inside the transcript, a `.now`/clock read, layout
   position/size changing, the parent being rebuilt, the scroll offset of the page) and fix it so a region is
   reused unless its own chat or style changed.
2. Spinners/pulses should repaint only their own small area, not trigger a full tree + region rebuild.
3. `flush` of 41–56 ms when switching to a cached chat: profile and cut it (likely uploading all glyph
   runs / textures again).
4. Wheel scrolling inside a transcript or scroll node should not rebuild the whole tree per wheel event:
   scroll offset changes should repaint only that scroll container (translate the cached content).

## Targets (measure with 9 tiles open, all idle)
- Idle with no spinner visible: 0 frames/sec. With one spinner: frames repaint only it (< 2 ms).
- Wheel-scrolling a transcript: steady 60 fps, avg frame < 8 ms, max < 16 ms.
- regions_fresh << regions_drawn when nothing in them changes.
- Opening a cached chat: < 16 ms.

Add a perf test or a bench that reproduces 9 tiles + scrolling and asserts these. Report before/after numbers.
Build, test, relaunch, push a branch, open a PR to main with gh, and reply with the numbers and the link.
