# Turtwig core

A Mac app that starts as an empty box. It has a window, a command palette, a designer you tell what you want, settings, a
store, and a connection to your machines. What it becomes is up to you: a place to run coding agents, a mail client, a list
for today. You shape it live, with settings and scripts, and share what you made.

Core is the part every box has in common. It knows nothing about any one use. A better engine, a missing building block, more
speed: that goes into core, and every box gets it.

What it believes:

1. **Just a box.** The app is a framework. Everything you see is settings, and changes while it runs.
2. **Agents are full users.** They see and can do everything you can, through `bin/abx`.
3. **Here and there are one.** Your Mac and a machine that stays on work as one box.
4. **Ships as source.** Your Turtwig is built from a git checkout on your Mac, so you (or your agent) can change any of it.

## Install

On a Mac, with access to this project on GitLab:

```bash
git clone https://gitlab.com/redo/redoapp/internal/ade/core.git ~/dev/turtwig && ~/dev/turtwig/bin/install
```

It needs Apple's command line tools, Rust with its wasm target, and cmake. What is missing it lists, each with the command
that gets it. The first build takes a few minutes. Then Turtwig opens, empty: open the designer (⌘⇧D) and say what you want, or
add a template from the store.

If there is a Turtwig on the Mac already, nothing is touched until you say so.

A fresh install looks and works like Jarron's: `user-settings/` (settings.jsonc,
scripts/, ui-state.json) is built into the app and seeded into
`~/.agent-box/state/settings` on first launch, with home paths as `~` and no
chats or shells from his machine. Files already there are never overwritten,
so `git pull` and a rebuild bring a newer baseline without touching yours;
"Reset to Turtwig baseline" in the palette backs your files up to
`settings.bak-<stamp>/` and adopts it.

## You have a fork of Turtwig

Keep your changes, and get core's updates from then on. This line gets core into a folder of its own and looks at your Turtwig
from there. Run it as often as you like:

```bash
[ -d ~/dev/abox-core ] || git clone -q https://gitlab.com/redo/redoapp/internal/ade/core.git ~/dev/abox-core && git -C ~/dev/abox-core pull -q && ~/dev/abox-core/bin/core move plan
```

`plan` only reads. It says which Turtwig it looked at (another one: `--from DIR`) and where each of your changes goes: to core,
an extension, your settings, or yours to keep, and what has no place. Then, each step telling you the next:

| | |
| --- | --- |
| `core move apply` | a new checkout on core with your changes on it, built and tried; your Turtwig stays as it is |
| `core move try` | opens that in a window of its own, to look around |
| `core move adopt` | switches your Turtwig over, in the folder it's in now |
| `core move undo` | puts everything back as it was, also after adopt |

Edits you made to the default settings become settings of your own, so core's updates to the rest still reach you. Chats and
their history are never touched.

## Updates

Turtwig updates itself: it fetches core's `main` every minute, builds, and restarts once you've left it alone for a while. Connected
to the store, it takes core from there instead, once it's been checked. Commits of your own stay on top. If one clashes with
core, nothing changes and you get a note.

```bash
bin/core status     # which core you're on, how far behind, what is yours
bin/core update     # now
bin/core undo       # back to before the last update
```

## Build on it

[docs/building-on-core.md](docs/building-on-core.md): pieces, templates, whole paradigms and extensions, what you can rely on,
and how to send a change to core. [docs/classic.md](docs/classic.md): Turtwig for coding agents, the layer most boxes have today.
