# Building on a.box core

Core is an empty box: a window, the palette (⌘K), the designer, settings, the store, and a connection to your machines.
Everything else is put in, by you or by someone whose work you install. This page is how to make something to put in.

Four sizes, smallest first. Start with the smallest that does the job.

| You make | It is | Rebuild? |
| --- | --- | --- |
| a **piece** | one component, theme change, key or script, in your settings | no |
| a **template** | a few pieces published together in the store | no |
| a **paradigm** | a set of pieces that belong together and make the box a different kind of app | no |
| an **extension** | Rust compiled into the app, for what settings and scripts can't do | yes |

You can also ask the designer (⌘⇧D) for any of the first three. It writes the same files.

## Your settings

One folder, `~/.agent-box/state/settings`:

- `settings.jsonc` is yours. It only holds what differs from core.
- `scripts/` holds your scripts. Each is one Rust file.
- `SETTINGS.md` is the full reference, written by your a.box for exactly what it has: every node type, action, event and key.

Save a file and the app changes at once. `bin/abx problems` says what is wrong with it, if anything.

Settings are put together in this order: core's defaults, then each of your `layers`, then your own file. Objects merge key
by key, `null` takes a key out, and a list replaces the one before it. `keys` and `commands` are the exception: yours are
added. To change one thing inside a layout, don't copy the layout. Write a `patch` that names the node by its `id`. Then
everything you didn't touch keeps getting updates.

## A piece

A button in the title bar that counts. Put this in `settings.jsonc`:

<!-- example: settings.jsonc -->
```jsonc
{
  "components": {
    "Counter": {
      "about": "How often you clicked it.",
      "type": "row",
      "style": { "height": 24, "padding": [0, 10], "align": "center", "radius": 12, "background": "@pill", "cursor": "pointer", "hover": { "background": "@pill_hover" } },
      "tooltip": "Count one more",
      "on": { "click": "counter.add" },
      "children": [
        { "type": "text", "props": { "text": "{{ .state.counter // 0 }}" }, "style": { "font_size": 12, "color": "@text_muted" } }
      ]
    }
  },
  "patch": [
    { "insert": { "type": "Counter", "id": "counter" }, "before": "strip-drag" }
  ],
  "commands": [{ "label": "Count one more", "do": "counter.add" }]
}
```

- `{{ … }}` is [jq](https://jqlang.org/manual/) over what the app knows. `bin/abx state` prints all of that.
- `@pill` is a color of the theme, so the button fits whatever theme someone has.
- `counter.add` is an action. Core has many (SETTINGS.md lists them). This one comes from a script, `scripts/counter.rs`:

<!-- example: scripts/counter.rs -->
```rust
fn init() {
    ab::action("counter.add", |args, _ctx| {
        let by = args["by"].as_i64().unwrap_or(1);
        let now = ab::ctx("state.counter").as_i64().unwrap_or(0);
        ab::set("counter", now + by);
    });
}
```

A script can also run shell commands, read and write files, make requests, listen to events and keep timers. The functions are
in `rust/script-sdk/src/lib.rs`, each with a line about it.

Check it from a terminal, as an agent would: `bin/abx click counter`, then `bin/abx state context.state.counter`.

## A template

A template is pieces published in the store, so others can install them with one click and undo that with another. Connect
your box first (⌘K, "Connect to store"). What sends things to the store isn't core: it's the layer `packages/store-tools`,
and you turn it on once (a box from before core has it on already). Then ⌘K, "Publish my settings changes to the store", or for the changes of a branch:

```bash
bin/store-checkout turn-on store-tools
bin/store-checkout publish --branch my-counter --dry-run   # shows what it would send
bin/store-checkout publish --branch my-counter
```

It works out the pieces, tries them on a clean core, and sends the store a draft that you confirm there.

What makes a template easy to install:

- Put things in with `patch` and `insert`. Replace a whole view only when that is the point.
- Start your ids, state keys and action names with your template's name (`counter.add`, not `add`).
- Use theme colors (`@text`, `@accent`), not fixed ones.
- If it needs an extension, say which capability (`node:webview`), never which listing. The store offers what has it.

## A paradigm

A paradigm is a set of pieces that make the box one kind of app: a mail client, a place to run coding agents, a day planner.
As a file it is a layer: a folder in `packages/` that goes over core as a whole, with your own settings still on top.
`packages/abox-classic` is one, a.box as it was before core.

<!-- example: packages/day/package.json -->
```json
{
  "name": "day",
  "title": "Day",
  "about": "One list for today.",
  "settings": "settings.jsonc",
  "scripts": [{ "file": "scripts/day.rs" }],
  "extensions": []
}
```

<!-- example: packages/day/settings.jsonc -->
```jsonc
{
  "state": { "day_items": [] },
  "components": {
    "DayList": {
      "about": "Today's list, with a box to add to it.",
      "type": "column",
      "style": { "grow": 1, "padding": 24, "gap": 8 },
      "children": [
        { "type": "text", "id": "day-title", "props": { "text": "Today" }, "style": { "font_size": 20, "font_weight": "semibold" } },
        { "for": ".state.day_items", "as": "item", "key": ".item", "type": "text", "props": { "text": "{{ .item }}" } },
        {
          "type": "input", "id": "day-new", "props": { "state": "day_new", "placeholder": "Add something" },
          "on": { "submit": [{ "do": "day.add", "text": "{{ .input }}" }, { "do": "state.set", "key": "day_new", "value": "" }] }
        }
      ]
    }
  },
  "patch": [{ "id": "home", "replace": { "type": "DayList" } }]
}
```

<!-- example: packages/day/scripts/day.rs -->
```rust
fn init() {
    ab::action("day.add", |args, _ctx| {
        let text = args["text"].as_str().unwrap_or("").trim().to_string();
        let mut items = ab::ctx("state.day_items").as_array().cloned().unwrap_or_default();
        if !text.is_empty() {
            items.push(json!(text));
            ab::set("day_items", items);
        }
    });
}
```

Turn it on in your `settings.jsonc` with `"layers": ["day"]`. Order matters: a later layer goes over an earlier one. A
folder in `packages/` isn't part of core until core takes it in, so commit it, and it stays on top of core when you update.

What belongs in one paradigm: things that only make sense together. What works alone (a theme, a clock) is better as its own
template, so people can have it without the rest.

## An extension

Write one when you need something settings and scripts can't reach: a new kind of node that draws itself, a system API, a
library. It is a Rust crate in `rust/ext/NAME`, and core never names it: without it, everything else still builds and runs.

<!-- example: rust/ext/dice/Cargo.toml -->
```toml
[package]
name = "abox-ext-dice"
edition.workspace = true
version.workspace = true
description = "The `dice` node and the `dice.roll` action"

# What a.box says is missing when a layout asks for it in a build without this extension.
[package.metadata.abox]
nodes = ["dice"]
actions = ["dice.roll"]

[dependencies]
abox-ext = { path = "../../ext-api" }
gpui-kit = "0.7.3"
serde_json.workspace = true
```

<!-- example: rust/ext/dice/src/lib.rs -->
```rust
/*! A die: the `dice` node shows a number, and the `dice.roll` action puts a new one in `state.dice`. */

use abox_ext::{AppExt, Caller, Host, Node};
use gpui_kit::*;
use serde_json::{json, Map, Value};

pub struct Dice;

pub static EXT: Dice = Dice;

impl AppExt for Dice {
    fn name(&self) -> &'static str {
        "dice"
    }
    fn capabilities(&self) -> Vec<(&'static str, &'static str)> {
        vec![("node:dice", "the `dice` node and the `dice.roll` action")]
    }
    fn nodes(&self) -> &'static [(&'static str, &'static str)] {
        &[("dice", "a die: `value` (1), `size` (24)")]
    }
    fn actions(&self) -> &'static [(&'static str, &'static str)] {
        &[("dice.roll", "{sides? (6)}: puts a new number in `state.dice`")]
    }
    fn node(&self, node: Node, host: &mut dyn Host) -> Vec<AnyElement> {
        let number = |name: &str, default: f64| node.props.get(name).and_then(Value::as_f64).unwrap_or(default);
        let die = div().size(px(number("size", 24.) as f32)).flex().items_center().justify_center().rounded(px(6.));
        vec![die.border_1().border_color(host.color("@text_muted", "#888888")).child(number("value", 1.).to_string()).into_any_element()]
    }
    fn action(&self, _name: &str, args: &Map<String, Value>, _caller: Caller, host: &mut dyn Host) {
        let sides = args.get("sides").and_then(Value::as_u64).unwrap_or(6).max(1);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.subsec_nanos()).unwrap_or(0);
        host.set_state("dice", json!((nanos as u64 / 1000) % sides + 1));
        host.refresh();
    }
}
```

```bash
bin/ext add dice          # lists it in rust/extensions.toml and writes what links it in
rust/app/bundle.sh        # builds your a.box with it
```

Then this works in any layout:

```jsonc
{ "type": "dice", "id": "die", "props": { "value": "{{ .state.dice // 1 }}" }, "on": { "click": "dice.roll" } }
```

Give a node what it shows as `props`, as here, and don't let it read state itself: a part of the window is only drawn again
when something its expressions read has changed.
The whole API, with a line about each part, is `rust/ext-api/src/lib.rs`. An extension can also have a half that runs in the
daemon on each of your machines (`rust/ext-daemon`), which is how the terminal reaches a remote one.

## What you can build on

These don't change under you. When one has to, the old name keeps working.

- Ids of nodes in core's layouts, and the names and props of node types.
- Names and arguments of actions and events, and the names expressions read (`.state`, `.settings`, `.data`, `.app`, …).
- How settings merge, and the `patch` operations.
- The `ab` functions scripts call.
- Capability names, and the `AppExt` and `DaemonExt` traits: new methods come with a default.

These can change at any time: the code under `rust/app` and `rust/daemon`, the place of a node that has no `id`, and anything
SETTINGS.md doesn't mention.

## Trying a change

Never try things on the box you work in. On Linux, `bin/testbox` starts a throwaway one with its own settings, daemon and
screen, with nothing of yours in it:

```bash
bin/testbox start try --settings my-settings   # a folder with settings.jsonc, and scripts/ if you have any
bin/testbox abx try problems                   # what is wrong with it, if anything
bin/testbox abx try click counter
bin/testbox shot try /tmp/try.png              # what its window looks like
bin/testbox stop try --delete
```

The folder says what the box is made of: put `"layers": []` in its `settings.jsonc` for core alone (without `layers` it counts
as a box from before core, which has `abox-classic` and `store-tools`). It runs the newest build in `rust/target` (`cargo build -p agent-box-app -p agent-boxd` in `rust/`). Without `--settings` it is
core as a new person sees it. Every example on this page was tried this way.

## Sending a change to core

Core takes what every box gains from: the engine, its speed, a missing node or event, a fix. What makes the box one kind of
app is a template, however good. When in doubt, it's a template. `core-paths.txt` lists the files that are core.

1. Start from the newest core: `bin/core update`.
2. Make a branch, and keep changes to core in commits of their own.
3. See how it sorts: `bin/core split --base origin/main --head my-branch` names commits that mix core with something else.
4. Run the tests: `python3 -m unittest discover -s bin/tests`, then the same with `-s packages/store-tools/tests` (and any other
   `packages/*/tests`), and for Rust `cargo test` in `rust/`.
5. Send it, either as a merge request on [core's project](https://gitlab.com/redo/redoapp/internal/ade/core), or from a box
   that is connected to the store: `bin/store-checkout turn-on store-tools` once, then
   `bin/store-checkout contribute --branch my-branch`.

Until it's in, it stays on your box as a commit on top of core. Once it is, the next update notices and drops yours.
