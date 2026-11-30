# Ship Jarron's current setup as Turtwig's built-in baseline (2026-11-22)

## Goal
A fresh Turtwig install (any Mac, no ~/.agent-box/state/settings yet) starts looking and working exactly like
Jarron's app today: same settings, scripts and UI state. Later versions keep this as the base.

## Source of truth
`user-settings/` in the repo (merged in PRs #3 and #5):
- `user-settings/settings.jsonc`
- `user-settings/scripts/*.rs`
- `user-settings/ui-state.json`

## Change
1. Embed those files in the app binary at build time (include_str! / include_dir!, or a build.rs that
   copies them), so the baseline always matches the commit the app was built from.
2. On launch, for each of settings.jsonc, scripts/, ui-state.json: if it does not exist in the settings folder,
   write the embedded baseline there. Never overwrite a file the user already has.
3. Make the baseline portable before embedding (a build step or a one-time cleanup of the files in
   user-settings/, whichever is cleaner):
   - Replace `/Users/jarron.conover` with `~` (or `$HOME` at seed time) in settings and scripts.
   - In ui-state.json drop machine-bound entries: keys holding chat UUIDs (tile_slots / tile_color:<uuid>
     entries for chats, orchestrator_chat, sticky_prompt, focus/selection of chats), Redo tiles' `work` ids,
     terminal tile ids bound to local shells, redo_draft:*, tile_pending, and anything under `data`
     that a script fetches (redo_agents, slack feed, redo_chat). Keep: theme picks, notes pages (title,
     items, completed), Slack channel picks, layout prefs (sidebar_rail, scroll_lock, grid prefs), colors
     for non-chat tiles.
4. Keep the existing settings model: default-settings.jsonc stays the app's full defaults; the embedded
   settings.jsonc is the seeded user overrides on top (so future default improvements still flow in).
5. Add a palette command "Reset to Turtwig baseline" that backs up the current folder to
   settings.bak-<date>/ and re-seeds from the embedded baseline.
6. Document it in SETTINGS.md and the README (fresh install = Jarron's baseline; `git pull` + rebuild
   updates the baseline but never overwrites existing files; use the reset command to adopt a new one).
7. Tests: seeding into an empty dir creates the three; an existing settings.jsonc is untouched; paths are
   portable; no chat UUIDs remain in the seeded ui-state.

Build, test, relaunch, push a branch, open a PR to main with gh, and reply with the link.
