/*! Live abilities: Rust scripts (settings `scripts` and `scripts/NAME.rs`) compiled to WebAssembly and run
by wasmtime, rebuilt on every change. Each reaches the app through the `ab` crate's JSON messages. */

use crate::settings;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::io::{Read as _, Write as _};
use std::rc::Rc;
use std::time::Duration;

/** Everything `ab::call(name, args, f)` reaches, for SETTINGS.md; the `fs.*` and `env` ones also answer at once with `ab::call_sync`. */
pub const CALLS: &[(&str, &str)] = &[
    ("http", "{url, method?, headers?, body? (text, or JSON sent as such), timeout_secs?, args?}: an HTTP request (curl, no shell): `{status, ok, headers, body, code, stdout, stderr}`"),
    ("clipboard.read", "the clipboard's text: `{text}`"),
    ("clipboard.write", "{text}: put text on the clipboard"),
    ("fs.list", "{path}: the folder's entries `[{name, path, dir}]`"),
    ("fs.exists", "{path}: true or false"),
    ("fs.stat", "{path}: `{size, dir, modified}` or null"),
    ("fs.mkdir", "{path}: make the folder (and its parents)"),
    ("fs.remove", "{path}: remove a file or an empty folder"),
    ("fs.watch", "{path}: (via `ab::fs::watch(path, f)`) f(paths) runs when anything under path changes"),
    ("proc.spawn", "(via `ab::spawn(cmd, json!({cwd, env, stdin, shell}), f)`) a process on the Mac whose output streams in line by line to f; the returned handle's `write(data)` and `kill()` reach it"),
    ("proc.write / proc.kill", "{proc, data?}: write to a spawned process's stdin, or end it"),
    ("inspect", "what inspect.json holds right now (layout, transcripts, views, scripts, dialog, ...)"),
    ("env", "{name}: an environment variable of the app's process"),
];

/** One script's WebAssembly instance: its store (with the host side of the bridge) and the exports the
app calls. */
struct Instance {
    name: String,
    module: wasmtime::Module,
    /** None while suspended (`script.suspend`): its memory is freed, the compiled module kept. */
    live: Option<Live>,
    /** The script's own ids (timers, replies, processes) -> the ids the app sees. */
    ids: HashMap<u64, u64>,
    /** The events it listens to (`ab::on`); None for scripts built before scripts said, which hear every event. */
    listens: Option<std::collections::HashSet<String>>,
    /** Deliveries since start, and the time spent in them (inspect's scripts.instances, for the bench). */
    delivered: u64,
    busy: std::time::Duration,
    /** What it was last delivered ("event start", "action my_app.open", "reply"). */
    last: String,
}

struct Live {
    store: wasmtime::Store<Host>,
    alloc: wasmtime::TypedFunc<u32, u32>,
    deliver: wasmtime::TypedFunc<(u32, u32), ()>,
    memory: wasmtime::Memory,
}

/** The app's context as a script sees it: `ab::ctx(path)` reads one part of it without serializing the rest;
the whole text (`ab::context()`) is built the first time a script asks for it. */
#[derive(Clone)]
pub struct Ctx {
    val: jaq_json::Val,
    text: Rc<std::cell::OnceCell<Rc<str>>>,
    /** Which context this is: a script keeps its parse of `ab::context()` while it stays the same (the SDK asks
    `context_gen` first). Copies that share the text share it too. */
    gen: u64,
}

static CTX_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Default for Ctx {
    fn default() -> Ctx {
        Ctx::text("{}")
    }
}

impl Ctx {
    pub fn new(val: jaq_json::Val) -> Ctx {
        Ctx { val, text: Rc::new(std::cell::OnceCell::new()), gen: CTX_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }
    }

    /** From JSON text (tests, and the empty context before the first build). */
    pub fn text(text: &str) -> Ctx {
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let c = Ctx::new(crate::ui::expr::to_val(&v));
        let _ = c.text.set(Rc::from(text));
        c
    }

    /** The same context with `.app.layout` as drawn now. Its text stays: that never holds the layout. */
    pub fn with_layout(&self, layout: jaq_json::Val) -> Ctx {
        use crate::ui::expr::{first_field, with};
        let app = with(&first_field(&self.val, "app"), vec![("layout".into(), layout)]);
        Ctx { val: with(&self.val, vec![("app".into(), app)]), text: self.text.clone(), gen: self.gen }
    }

    fn whole(&self) -> Rc<str> {
        self.text
            .get_or_init(|| {
                let mut v = crate::ui::expr::to_json(&self.val);
                // Where every node is drawn is big and changes every frame; scripts get it from ab.inspect.
                if let Some(Value::Object(app)) = v.get_mut("app") {
                    app.remove("layout");
                }
                // Chats are listed once, at `.chats`: a worktree's `chats` (under `.worktrees`, `.projects[].items`
                // and `.selected`) hold their ids, so every script doesn't parse each chat four times over.
                let ids = |v: &mut Value| {
                    if let Some(Value::Array(chats)) = v.get_mut("chats") {
                        *chats = chats.iter().map(|c| c.get("id").cloned().unwrap_or(Value::Null)).collect();
                    }
                };
                for w in v.get_mut("worktrees").and_then(Value::as_array_mut).into_iter().flatten() {
                    ids(w);
                }
                for p in v.get_mut("projects").and_then(Value::as_array_mut).into_iter().flatten() {
                    for w in p.get_mut("items").and_then(Value::as_array_mut).into_iter().flatten() {
                        ids(w);
                    }
                }
                if let Some(sel) = v.get_mut("selected") {
                    ids(sel);
                    if let Some(w) = sel.get_mut("worktree") {
                        ids(w);
                    }
                }
                Rc::from(v.to_string())
            })
            .clone()
    }

    /** The part at a dotted path (`state.my_app`, `settings.my_app.items`, `inbox.unread`). */
    pub fn at(&self, path: &str) -> Value {
        use jaq_json::Val;
        let mut cur = self.val.clone();
        for key in path.split('.').filter(|k| !k.is_empty()) {
            cur = match &cur {
                Val::Obj(m) => m.get(&Val::from(key.to_string())).cloned().unwrap_or(Val::Null),
                Val::Arr(a) => key.parse::<usize>().ok().and_then(|i| a.get(i).cloned()).unwrap_or(Val::Null),
                _ => Val::Null,
            };
        }
        crate::ui::expr::to_json(&cur)
    }
}

#[derive(Default)]
struct Host {
    /** The script's name, for calls answered per script. */
    script: String,
    outbox: Vec<Value>,
    context: Ctx,
    /** A sync call's answer, until the script `take`s it. */
    answer: Vec<u8>,
}

/** A script still to compile: where its source goes, and what its build is cached under. */
pub struct Build {
    pub name: String,
    pub source: String,
    pub hash: String,
}

/** Where scripts build and how: from settings `scripts_options` (and `app.source_dir` for the `ab` crate). */
#[derive(Clone)]
pub struct Options {
    pub build_dir: PathBuf,
    pub sdk_dir: PathBuf,
    pub dependencies: Map<String, Value>,
    pub time_limit_ms: u64,
    pub path: String,
}

pub struct Scripts {
    instances: Vec<Instance>,
    /** App-side id -> (instance, the script's id). */
    owners: HashMap<u64, (usize, u64)>,
    next_id: u64,
    builds: Vec<Build>,
    options: Options,
    pub actions: Vec<String>,
    action_owner: HashMap<String, usize>,
    pub errors: Vec<String>,
    /** Scripts still compiling, by name. */
    pub building: Vec<String>,
    /** Bumped on every (re)load, so a build that finishes for an older load is dropped. */
    pub generation: u64,
    /** What scripts started from the build cache sent from `init` (keys, commands, patches, actions), for the
    app to carry out (`take_started`): `load` has no window to run them in. */
    started: Vec<Value>,
    /** Actions no script owned yet, sent while some were still building: they go to the script that
    registers them when its build lands (`release_held`). */
    held: Vec<Value>,
}

pub fn scripts_dir() -> PathBuf {
    settings::dir().join("scripts")
}

const TICK_MS: u64 = 10;

/** One engine for every load: compiled code is reused, and a ticker thread lets a running script be cut off. */
fn engine() -> &'static wasmtime::Engine {
    static ENGINE: std::sync::OnceLock<wasmtime::Engine> = std::sync::OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut config = wasmtime::Config::new();
        config.epoch_interruption(true);
        let engine = wasmtime::Engine::new(&config).expect("the WebAssembly engine");
        let ticker = engine.clone();
        std::thread::Builder::new()
            .name("script-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(TICK_MS));
                ticker.increment_epoch();
            })
            .ok();
        engine
    })
}

/** `wasm` compiled, kept for the next load: a settings change starts every script again, and compiling them all
anew held the window for seconds. Keeps what the last loads used. */
fn compiled(wasm: &[u8]) -> Result<wasmtime::Module, String> {
    static KEPT: std::sync::Mutex<Vec<(u64, wasmtime::Module)>> = std::sync::Mutex::new(Vec::new());
    const MOST: usize = 64;
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        wasm.hash(&mut h);
        h.finish()
    };
    let mut kept = KEPT.lock().unwrap();
    let module = match kept.iter().position(|(h, _)| *h == hash) {
        Some(i) => kept.remove(i).1,
        None => wasmtime::Module::new(engine(), wasm).map_err(|e| e.to_string())?,
    };
    if kept.len() >= MOST {
        kept.remove(0);
    }
    kept.push((hash, module.clone()));
    Ok(module)
}

fn sanitize(name: &str) -> String {
    let stem = name.strip_suffix(".rs").unwrap_or(name);
    let s: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if s.is_empty() { "script".into() } else { s }
}

/** The SDK's text, with what extensions add to it (src/ext.rs names their `sdk.rs` files): when any of it
changes, scripts build again. */
fn sdk_source(dir: &std::path::Path) -> String {
    let src = dir.join("src");
    let ext = std::fs::read_to_string(src.join("ext.rs")).unwrap_or_default();
    let parts = ext.lines().filter_map(|l| l.strip_prefix("#[path = \"")?.strip_suffix("\"]")).map(|p| std::fs::read_to_string(src.join(p)).unwrap_or_default());
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap_or_default();
    parts.fold(lib, |all, p| all + &p)
}

fn hash_of(parts: &[&str]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    format!("{:016x}", h.finish())
}

impl Scripts {
    /** Loads `settings.scripts` (name -> Rust source) and every `scripts/NAME.rs`: built ones start now,
    the rest wait in `take_builds` for the app to compile them in the background. */
    pub fn load(inline: &Map<String, Value>, options: Options, generation: u64) -> Option<Scripts> {
        let mut sources: Vec<(String, String)> = inline.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect();
        let mut files: Vec<_> = std::fs::read_dir(scripts_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "rs")).collect();
        files.sort();
        for f in files {
            if let Ok(src) = std::fs::read_to_string(&f) {
                sources.push((f.file_name().unwrap_or_default().to_string_lossy().into_owned(), src));
            }
        }
        let sdk = sdk_source(&options.sdk_dir);
        let deps = Value::Object(options.dependencies.clone()).to_string();
        let mut s = Scripts {
            instances: vec![],
            owners: HashMap::new(),
            next_id: 0,
            builds: vec![],
            options,
            actions: vec![],
            action_owner: HashMap::new(),
            errors: vec![],
            building: vec![],
            generation,
            started: vec![],
            held: vec![],
        };
        for (name, source) in sources {
            let hash = hash_of(&[&source, &sdk, &deps]);
            match std::fs::read(s.cached(&name, &hash)) {
                Ok(wasm) => {
                    let out = s.start(&name, &wasm, Ctx::text("{}"));
                    s.started.extend(out);
                }
                Err(_) => {
                    s.building.push(name.clone());
                    s.builds.push(Build { name, source, hash });
                }
            }
        }
        Some(s)
    }

    /** What cached scripts sent from `init` while `load` started them, once. */
    pub fn take_started(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.started)
    }

    fn cached(&self, name: &str, hash: &str) -> PathBuf {
        self.options.build_dir.join("cache").join(format!("{}-{hash}.wasm", sanitize(name)))
    }

    /** The scripts that need compiling (each once), with what `build` needs for them. */
    pub fn take_builds(&mut self) -> Vec<(Build, Options)> {
        let opts = self.options.clone();
        self.builds.drain(..).map(|b| (b, opts.clone())).collect()
    }

    /** A build finished: start the script (its `init` runs; what it sends comes back), or note why not. */
    pub fn built(&mut self, name: &str, result: Result<Vec<u8>, String>, context: Ctx) -> Vec<Value> {
        self.building.retain(|n| n != name);
        match result {
            Ok(wasm) => self.start(name, &wasm, context),
            Err(e) => {
                self.errors.push(format!("script {name}: {e}"));
                vec![]
            }
        }
    }

    fn start(&mut self, name: &str, wasm: &[u8], context: Ctx) -> Vec<Value> {
        let made = compiled(wasm).and_then(|module| self.instantiate(name, &module, context).map(|live| (module, live)));
        match made {
            Ok((module, mut live)) => {
                let index = self.instances.len();
                let out: Vec<Value> = std::mem::take(&mut live.store.data_mut().outbox);
                self.instances.push(Instance { name: name.to_string(), module, live: Some(live), ids: HashMap::new(), listens: None, delivered: 0, busy: Default::default(), last: String::new() });
                self.route_out(index, out)
            }
            Err(e) => {
                self.errors.push(format!("script {name}: {e}"));
                vec![]
            }
        }
    }

    /** Drops a script's instance (its memory goes back to the system) and returns the app-side ids it owned,
    so the app ends its timers, watches and processes. Its actions stay listed; they wait for `resume`. */
    pub fn suspend(&mut self, name: &str) -> Option<Vec<u64>> {
        let index = self.instances.iter().position(|i| i.name == name && i.live.is_some())?;
        let inst = &mut self.instances[index];
        inst.live = None;
        let owned: Vec<u64> = inst.ids.drain().map(|(_, g)| g).collect();
        for g in &owned {
            self.owners.remove(g);
        }
        Some(owned)
    }

    /** Starts a suspended script again from its compiled module: its `init` runs, then `start` with
    `{"resumed": true}`. */
    pub fn resume(&mut self, name: &str, context: Ctx) -> Option<Vec<Value>> {
        let index = self.instances.iter().position(|i| i.name == name && i.live.is_none())?;
        match self.instantiate(name, &self.instances[index].module, context.clone()) {
            Ok(mut live) => {
                let out: Vec<Value> = std::mem::take(&mut live.store.data_mut().outbox);
                self.instances[index].live = Some(live);
                self.instances[index].listens = None;
                let mut back = self.route_out(index, out);
                back.extend(self.deliver_to(index, &json!({"type": "event", "name": "start", "payload": {"resumed": true}}), context));
                Some(back)
            }
            Err(e) => {
                self.errors.push(format!("script {name}: {e}"));
                None
            }
        }
    }

    /** Each script by name: whether it's running (not suspended) and its memory in bytes. */
    pub fn status(&self) -> Vec<(String, bool, usize, u64, f64, String)> {
        self.instances.iter().map(|i| (i.name.clone(), i.live.is_some(), i.live.as_ref().map(|l| l.memory.data_size(&l.store)).unwrap_or(0), i.delivered, i.busy.as_secs_f64() * 1000., i.last.clone())).collect()
    }

    fn instantiate(&self, name: &str, module: &wasmtime::Module, context: Ctx) -> Result<Live, String> {
        use wasmtime::{Caller, Extern, Linker, Store};
        let engine = engine();
        let mut linker: Linker<Host> = Linker::new(engine);
        fn memory(caller: &mut Caller<'_, Host>) -> Option<wasmtime::Memory> {
            match caller.get_export("memory") {
                Some(Extern::Memory(m)) => Some(m),
                _ => None,
            }
        }
        fn text(caller: &mut Caller<'_, Host>, ptr: u32, len: u32) -> String {
            let Some(mem) = memory(caller) else { return String::new() };
            let mut buf = vec![0u8; len as usize];
            let _ = mem.read(&*caller, ptr as usize, &mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        }
        linker
            .func_wrap("ab", "send", |mut caller: Caller<'_, Host>, ptr: u32, len: u32| {
                let t = text(&mut caller, ptr, len);
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    caller.data_mut().outbox.push(v);
                }
            })
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("ab", "sync", |mut caller: Caller<'_, Host>, np: u32, nl: u32, ap: u32, al: u32| -> u32 {
                let name = text(&mut caller, np, nl);
                let args: Value = serde_json::from_str(&text(&mut caller, ap, al)).unwrap_or(Value::Null);
                let answer = match name.as_str() {
                    "context" => caller.data().context.whole().to_string(),
                    "context_gen" => caller.data().context.gen.to_string(),
                    "ctx" => caller.data().context.at(args["path"].as_str().unwrap_or("")).to_string(),
                    "read" => std::fs::read_to_string(expand(args["path"].as_str().unwrap_or(""))).map(|t| Value::String(t).to_string()).unwrap_or_else(|_| "null".into()),
                    other => match pure_call(other, &args) {
                        Some(Ok(v)) => json!({"value": v}).to_string(),
                        Some(Err(e)) => json!({"error": e}).to_string(),
                        None => match crate::ext::sync_call(&caller.data().script, other, &args) {
                            Some(Ok(v)) => json!({"value": v}).to_string(),
                            Some(Err(e)) => json!({"error": e}).to_string(),
                            None => json!({"error": format!("{other} can't answer at once; use ab::call")}).to_string(),
                        },
                    },
                };
                caller.data_mut().answer = answer.into_bytes();
                caller.data().answer.len() as u32
            })
            .map_err(|e| e.to_string())?;
        linker
            .func_wrap("ab", "take", |mut caller: Caller<'_, Host>, ptr: u32| {
                let answer = std::mem::take(&mut caller.data_mut().answer);
                if let Some(mem) = memory(&mut caller) {
                    let _ = mem.write(&mut caller, ptr as usize, &answer);
                }
            })
            .map_err(|e| e.to_string())?;
        let mut store = Store::new(engine, Host { script: name.to_string(), context, ..Default::default() });
        store.set_epoch_deadline(self.ticks());
        let instance = linker.instantiate(&mut store, module).map_err(|e| e.to_string())?;
        let memory = instance.get_memory(&mut store, "memory").ok_or("the script exports no memory")?;
        let alloc = instance.get_typed_func::<u32, u32>(&mut store, "ab_alloc").map_err(|e| format!("{e} (is `fn init()` defined?)"))?;
        let deliver = instance.get_typed_func::<(u32, u32), ()>(&mut store, "ab_deliver").map_err(|e| e.to_string())?;
        let init = instance.get_typed_func::<(), ()>(&mut store, "ab_init").map_err(|e| e.to_string())?;
        store.set_epoch_deadline(self.ticks());
        init.call(&mut store, ()).map_err(|e| self.trap_text(&e))?;
        Ok(Live { store, alloc, deliver, memory })
    }

    fn ticks(&self) -> u64 {
        (self.options.time_limit_ms / TICK_MS).max(1)
    }

    fn trap_text(&self, e: &wasmtime::Error) -> String {
        if e.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::Interrupt) {
            format!("ran longer than {} ms (scripts_options.time_limit_ms) and was stopped", self.options.time_limit_ms)
        } else {
            format!("{e:#}")
        }
    }

    /** What a script sent, with its ids swapped for app-wide ones and its actions noted as its own. */
    fn route_out(&mut self, index: usize, out: Vec<Value>) -> Vec<Value> {
        let mut back = vec![];
        for mut m in out {
            if m["type"] == "listen" {
                if let Some(inst) = self.instances.get_mut(index) {
                    let l = inst.listens.get_or_insert_with(Default::default);
                    l.extend(m["events"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
                    // Turtwig's SDK before core sent one event as `name`.
                    l.extend(m["name"].as_str().map(str::to_string));
                }
                continue;
            }
            if m["type"] == "register" {
                if let Some(n) = m["name"].as_str() {
                    if !self.actions.iter().any(|a| a == n) {
                        self.actions.push(n.to_string());
                    }
                    self.action_owner.insert(n.to_string(), index);
                }
                continue;
            }
            // Which script ran an action is the app's to say, whatever the script wrote there.
            if m["type"] == "do" && !crate::ext::exts().is_empty() {
                m["script"] = json!(self.instances.get(index).map(|i| i.name.clone()).unwrap_or_default());
            }
            if m["type"] == "error" {
                let name = self.instances.get(index).map(|i| i.name.clone()).unwrap_or_default();
                if let Some(t) = m["text"].as_str() {
                    m["text"] = json!(format!("script {name}: {t}"));
                }
            }
            for field in ["id"] {
                if let Some(local) = m[field].as_u64() {
                    m[field] = json!(self.global(index, local));
                }
            }
            for field in ["proc", "watch"] {
                if let Some(local) = m["args"][field].as_u64() {
                    m["args"][field] = json!(self.global(index, local));
                }
            }
            back.push(m);
        }
        back
    }

    fn global(&mut self, index: usize, local: u64) -> u64 {
        if let Some(g) = self.instances.get(index).and_then(|i| i.ids.get(&local)) {
            return *g;
        }
        self.next_id += 1;
        let g = self.next_id;
        self.owners.insert(g, (index, local));
        if let Some(i) = self.instances.get_mut(index) {
            i.ids.insert(local, g);
        }
        g
    }

    /** Hands a message to the scripts it's for (an action to its owner, an event to all, a reply or timer
    or process line to the one that asked) with `context` visible to `ab::context()`; returns what they sent. */
    /** Whether any script is running (none: nothing to deliver to, no context to build). */
    pub fn any(&self) -> bool {
        !self.instances.is_empty()
    }

    pub fn deliver(&mut self, message: Value, context: Ctx) -> Vec<Value> {
        let targets: Vec<(usize, Value)> = match message["type"].as_str().unwrap_or("") {
            "action" => message["name"].as_str().and_then(|n| self.action_owner.get(n)).map(|i| vec![(*i, message.clone())]).unwrap_or_default(),
            "event" => {
                let name = message["name"].as_str().unwrap_or("");
                (0..self.instances.len())
                    .filter(|i| self.instances[*i].listens.as_ref().is_none_or(|l| l.contains(name)))
                    .map(|i| (i, message.clone()))
                    .collect()
            }
            kind => {
                let field = if kind == "proc" { "proc" } else { "id" };
                let Some((i, local)) = message[field].as_u64().and_then(|g| self.owners.get(&g).copied()) else { return vec![] };
                let mut m = message.clone();
                m[field] = json!(local);
                vec![(i, m)]
            }
        };
        let mut out = vec![];
        for (i, m) in targets {
            // An action wakes a suspended script; events, timers and replies don't.
            if m["type"] == "action" && self.instances.get(i).is_some_and(|inst| inst.live.is_none()) {
                let name = self.instances[i].name.clone();
                out.extend(self.resume(&name, context.clone()).unwrap_or_default());
            }
            out.extend(self.deliver_to(i, &m, context.clone()));
        }
        out
    }

    /** Delivers to the script named `name` only (its `start` after a late build). */
    pub fn deliver_named(&mut self, name: &str, message: Value, context: Ctx) -> Vec<Value> {
        match self.instances.iter().position(|i| i.name == name) {
            Some(i) => self.deliver_to(i, &message, context),
            None => vec![],
        }
    }

    fn deliver_to(&mut self, index: usize, message: &Value, context: Ctx) -> Vec<Value> {
        let ticks = self.ticks();
        let Some(inst) = self.instances.get_mut(index) else { return vec![] };
        let name = inst.name.clone();
        let Some(live) = inst.live.as_mut() else { return vec![] };
        let bytes = message.to_string().into_bytes();
        let started = std::time::Instant::now();
        live.store.data_mut().context = context;
        live.store.set_epoch_deadline(ticks);
        let result = (|| -> Result<(), wasmtime::Error> {
            let ptr = live.alloc.call(&mut live.store, bytes.len() as u32)?;
            live.memory.write(&mut live.store, ptr as usize, &bytes)?;
            live.deliver.call(&mut live.store, (ptr, bytes.len() as u32))
        })();
        let out = std::mem::take(&mut live.store.data_mut().outbox);
        inst.delivered += 1;
        inst.busy += started.elapsed();
        inst.last = format!("{} {}", message["type"].as_str().unwrap_or(""), message["name"].as_str().unwrap_or("")).trim().to_string();
        if let Err(e) = result {
            let text = self.trap_text(&e);
            self.errors.push(format!("script {name}: {text}"));
        }
        self.route_out(index, out)
    }

    pub fn has_action(&self, name: &str) -> bool {
        self.actions.iter().any(|a| a == name)
    }

    /** Keeps an action message for a script that is still building (at most 64; the oldest goes first). */
    pub fn hold(&mut self, message: Value) {
        if self.held.len() >= 64 {
            self.held.remove(0);
        }
        self.held.push(message);
    }

    /** Moves held actions to a new load (a reload while they waited). */
    pub fn take_held(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.held)
    }

    /** The held actions a script now owns, to deliver in order; and once nothing is building, the names of
    the rest, which no script took. */
    pub fn release_held(&mut self) -> (Vec<Value>, Vec<String>) {
        let (ready, wait): (Vec<Value>, Vec<Value>) = std::mem::take(&mut self.held).into_iter().partition(|m| m["name"].as_str().is_some_and(|n| self.has_action(n)));
        if self.building.is_empty() {
            (ready, wait.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect())
        } else {
            self.held = wait;
            (ready, vec![])
        }
    }
}

/** Compiles a script to WebAssembly (blocking; run it off the UI thread): a small crate per script in
`build_dir`, all sharing one target folder, so a rebuild after an edit takes seconds. */
pub fn build(b: &Build, o: &Options) -> Result<Vec<u8>, String> {
    let crate_name = format!("abx_{}", sanitize(&b.name));
    let dir = o.build_dir.join(sanitize(&b.name));
    std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
    let mut deps = format!("ab = {{ path = {:?} }}\n", o.sdk_dir.to_string_lossy());
    for (k, v) in &o.dependencies {
        let spec = match v {
            Value::String(s) => format!("{s:?}"),
            other => toml_inline(other),
        };
        deps.push_str(&format!("{k} = {spec}\n"));
    }
    let manifest = format!(
        "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\npath = \"src/lib.rs\"\n\n[dependencies]\n{deps}\n[profile.release]\nopt-level = 2\nincremental = true\ncodegen-units = 16\npanic = \"abort\"\ndebug = false\n\n[workspace]\n"
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("src/script.rs"), &b.source).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("src/lib.rs"), "#![allow(unused_imports, dead_code)]\nuse ab::{json, Value};\ninclude!(\"script.rs\");\nab::script!(init);\n").map_err(|e| e.to_string())?;
    let target = o.build_dir.join("target");
    let run = || {
        let mut cmd = std::process::Command::new("cargo");
        // Parallel wasm32 script builds use `incremental = true` (uncacheable by sccache)
        // and can hang in `sccache rustc -vV` when spawned concurrently from the app.
        cmd.args(["build", "--release", "--quiet", "--target", "wasm32-unknown-unknown", "--message-format", "short", "--manifest-path"])
            .arg(dir.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", &target)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_BUILD_RUSTC_WRAPPER", "")
            .env("PATH", &o.path);
        run_output(cmd, None, Some(Duration::from_secs(600)))
    };
    let mut out = run().map_err(|e| format!("couldn't run cargo: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() && (err.contains("may not be installed") || err.contains("can't find crate for `core`") || err.contains("can't find crate for `std`")) {
        let mut add = std::process::Command::new("rustup");
        add.args(["target", "add", "wasm32-unknown-unknown"]).env("PATH", &o.path);
        let _ = run_output(add, None, Some(Duration::from_secs(600)));
        out = run().map_err(|e| format!("couldn't run cargo: {e}"))?;
    }
    if !out.status.success() {
        let shown = format!("scripts/{}", b.name);
        let src_path = dir.join("src/script.rs").to_string_lossy().into_owned();
        let lines: Vec<String> = String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter(|l| l.contains("error") || l.contains("warning: unused"))
            .filter(|l| !l.starts_with("error: could not compile"))
            .map(|l| l.replace(&src_path, &shown).replace("src/script.rs", &shown))
            .take(12)
            .collect();
        return Err(if lines.is_empty() { String::from_utf8_lossy(&out.stderr).trim().to_string() } else { lines.join("\n") });
    }
    let wasm_path = target.join("wasm32-unknown-unknown/release").join(format!("{crate_name}.wasm"));
    let wasm = std::fs::read(&wasm_path).map_err(|e| format!("{}: {e}", wasm_path.display()))?;
    let cache = o.build_dir.join("cache");
    let _ = std::fs::create_dir_all(&cache);
    if let Ok(old) = std::fs::read_dir(&cache) {
        for f in old.flatten() {
            if f.file_name().to_string_lossy().starts_with(&format!("{}-", sanitize(&b.name))) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
    let _ = std::fs::write(cache.join(format!("{}-{}.wasm", sanitize(&b.name), b.hash)), &wasm);
    Ok(wasm)
}

/** A JSON object as a TOML inline table (for `scripts_options.dependencies` entries like `{"version": "1", "features": [...]}`). */
fn toml_inline(v: &Value) -> String {
    match v {
        Value::Object(o) => format!("{{ {} }}", o.iter().map(|(k, v)| format!("{k} = {}", toml_inline(v))).collect::<Vec<_>>().join(", ")),
        Value::Array(a) => format!("[{}]", a.iter().map(toml_inline).collect::<Vec<_>>().join(", ")),
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

pub fn expand(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None if p == "~" => std::env::var("HOME").unwrap_or_default(),
        None => p.to_string(),
    }
}

pub fn action_message(name: &str, args: &serde_json::Map<String, Value>) -> Value {
    json!({"type": "action", "name": name, "args": args})
}

/** The calls that need nothing but the filesystem and environment; None for any other name. */
pub fn pure_call(name: &str, args: &Value) -> Option<Result<Value, String>> {
    let path = || expand(args["path"].as_str().unwrap_or(""));
    let r = match name {
        "fs.list" => std::fs::read_dir(path()).map_err(|e| e.to_string()).map(|d| {
            let mut out: Vec<Value> = d
                .flatten()
                .map(|e| json!({"name": e.file_name().to_string_lossy(), "path": e.path().to_string_lossy(), "dir": e.path().is_dir()}))
                .collect();
            out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            Value::Array(out)
        }),
        "fs.exists" => Ok(Value::Bool(std::path::Path::new(&path()).exists())),
        "fs.stat" => Ok(std::fs::metadata(path()).map(|m| {
            let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
            json!({"size": m.len(), "dir": m.is_dir(), "modified": modified})
        }).unwrap_or(Value::Null)),
        "fs.mkdir" => std::fs::create_dir_all(path()).map(|_| Value::Bool(true)).map_err(|e| e.to_string()),
        "fs.remove" => {
            let p = path();
            let r = if std::path::Path::new(&p).is_dir() { std::fs::remove_dir(&p) } else { std::fs::remove_file(&p) };
            r.map(|_| Value::Bool(true)).map_err(|e| e.to_string())
        }
        "env" => Ok(args["name"].as_str().and_then(|n| std::env::var(n).ok()).map(Value::String).unwrap_or(Value::Null)),
        "utc_offset" => Ok(json!(args["at"].as_f64().and_then(|t| chrono::DateTime::from_timestamp(t as i64, 0)).map(|t| t.with_timezone(&chrono::Local).offset().local_minus_utc()))),
        _ => return None,
    };
    Some(r)
}

/** Runs a command to completion, feeding it `stdin`, killing it after `timeout`. */
pub fn run_output(mut cmd: std::process::Command, stdin: Option<String>, timeout: Option<Duration>) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let read_out = std::thread::spawn(move || {
        let mut b = vec![];
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let read_err = std::thread::spawn(move || {
        let mut b = vec![];
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_end(&mut b);
        }
        b
    });
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if timeout.is_some_and(|t| started.elapsed() > t) {
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    Ok(std::process::Output { status, stdout: read_out.join().unwrap_or_default(), stderr: read_err.join().unwrap_or_default() })
}

const STATUS_MARK: &str = "\n__ABX_HTTP_STATUS__";

/** curl's arguments for a request (no shell in between) and the body for its stdin. */
pub fn curl_args(req: &Value) -> Result<(Vec<String>, Option<String>), String> {
    let url = req["url"].as_str().filter(|u| !u.is_empty()).ok_or("http needs a url")?;
    let mut args: Vec<String> = vec!["-sS".into(), "-L".into(), "-D".into(), "-".into(), "-w".into(), format!("{STATUS_MARK}%{{http_code}}")];
    let method = req["method"].as_str().map(str::to_uppercase);
    let timeout = req["timeout_secs"].as_f64().unwrap_or(30.);
    args.extend(["-m".into(), format!("{timeout}")]);
    let mut has_type = false;
    if let Some(h) = req["headers"].as_object() {
        for (k, v) in h {
            has_type |= k.eq_ignore_ascii_case("content-type");
            args.extend(["-H".into(), format!("{k}: {}", crate::ui::render::value_text(v))]);
        }
    }
    let body = match &req["body"] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => {
            if !has_type {
                args.extend(["-H".into(), "Content-Type: application/json".into()]);
            }
            Some(other.to_string())
        }
    };
    if body.is_some() {
        args.extend(["--data-binary".into(), "@-".into()]);
    }
    if let Some(m) = method.or_else(|| body.as_ref().map(|_| "POST".into())) {
        args.extend(["-X".into(), m]);
    }
    match &req["args"] {
        Value::Array(a) => args.extend(a.iter().map(crate::ui::render::value_text)),
        Value::String(s) => args.extend(s.split_whitespace().map(str::to_string)),
        _ => {}
    }
    args.push("--".into());
    args.push(url.to_string());
    Ok((args, body))
}

/** Splits curl's output (header blocks, the body, then the status mark) into the result. */
pub fn parse_curl_output(stdout: &str, stderr: &str, code: Option<i32>) -> Value {
    let (rest, status) = match stdout.rfind(STATUS_MARK) {
        Some(i) => (&stdout[..i], stdout[i + STATUS_MARK.len()..].trim().parse::<u16>().unwrap_or(0)),
        None => (stdout, 0),
    };
    let mut rest = rest;
    let mut headers = Map::new();
    while rest.starts_with("HTTP/") {
        let Some(end) = rest.find("\r\n\r\n").map(|i| (i, 4)).or_else(|| rest.find("\n\n").map(|i| (i, 2))) else { break };
        headers.clear();
        for line in rest[..end.0].lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_lowercase(), Value::String(v.trim().to_string()));
            }
        }
        rest = &rest[end.0 + end.1..];
    }
    json!({
        "status": status, "ok": (200..300).contains(&status), "headers": headers, "body": rest,
        "code": code, "stdout": rest, "stderr": stderr,
    })
}

/** An HTTP request through curl (blocking; run it off the UI thread). */
pub fn http(req: &Value, path: &str) -> Value {
    let (args, body) = match curl_args(req) {
        Ok(x) => x,
        Err(e) => return json!({"status": 0, "ok": false, "error": e, "code": -1, "stdout": "", "stderr": e, "body": "", "headers": {}}),
    };
    let mut cmd = std::process::Command::new("curl");
    cmd.args(&args).env("PATH", path);
    match run_output(cmd, body, None) {
        Ok(o) => parse_curl_output(&String::from_utf8_lossy(&o.stdout), &String::from_utf8_lossy(&o.stderr), o.status.code()),
        Err(e) => json!({"status": 0, "ok": false, "error": e.to_string(), "code": -1, "stdout": "", "stderr": e.to_string(), "body": "", "headers": {}}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_context_takes_the_new_layout() {
        let v = |j: Value| crate::ui::expr::to_val(&j);
        let before = Ctx::new(v(json!({"app": {"mods": 1, "layout": {"a": {"y": 1}}}, "state": {"k": 2}})));
        let text = before.whole();
        let after = before.with_layout(v(json!({"a": {"y": 1}, "field": {"y": 5}})));
        assert_eq!((before.at("app.layout.field"), after.at("app.layout.field.y")), (Value::Null, json!(5)));
        assert_eq!((after.at("app.mods"), after.at("state.k")), (json!(1), json!(2)));
        assert!(Rc::ptr_eq(&text, &after.whole()), "its text isn't made again");
    }

    #[test]
    fn curl_gets_arguments_not_a_shell_line() {
        let (args, body) = curl_args(&json!({"url": "https://x.test/a?b=1;rm -rf", "method": "put", "headers": {"X-A": "1"}, "body": {"k": 1}})).unwrap();
        assert_eq!(args.last().map(String::as_str), Some("https://x.test/a?b=1;rm -rf"));
        assert!(args.windows(2).any(|w| w[0] == "-X" && w[1] == "PUT"));
        assert!(args.iter().any(|a| a == "Content-Type: application/json"));
        assert_eq!(body.as_deref(), Some(r#"{"k":1}"#));
        let (args, body) = curl_args(&json!({"url": "https://x.test", "body": "raw"})).unwrap();
        assert!(args.windows(2).any(|w| w[0] == "-X" && w[1] == "POST"));
        assert_eq!(body.as_deref(), Some("raw"));
        assert!(curl_args(&json!({})).is_err());
    }

    #[test]
    fn curl_output_splits_into_status_headers_and_body() {
        let out = "HTTP/1.1 301 Moved\r\nLocation: /b\r\n\r\nHTTP/2 200\r\nContent-Type: text/plain\r\n\r\nhello\r\n\r\nworld\n__ABX_HTTP_STATUS__200";
        let r = parse_curl_output(out, "", Some(0));
        assert_eq!(r["status"], 200);
        assert_eq!(r["ok"], true);
        assert_eq!(r["headers"]["content-type"], "text/plain");
        assert!(r["headers"].get("location").is_none());
        assert_eq!(r["body"], "hello\r\n\r\nworld");
    }

    #[test]
    fn pure_calls_reach_the_filesystem() {
        let dir = std::env::temp_dir().join(format!("abx-pure-{}", std::process::id()));
        let d = dir.to_string_lossy().to_string();
        assert_eq!(pure_call("fs.mkdir", &json!({"path": d})).unwrap().unwrap(), json!(true));
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        let list = pure_call("fs.list", &json!({"path": d})).unwrap().unwrap();
        assert_eq!(list[0]["name"], "f.txt");
        assert_eq!(pure_call("fs.exists", &json!({"path": format!("{d}/nope")})).unwrap().unwrap(), json!(false));
        assert!(pure_call("clipboard.read", &json!({})).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /** A hand-assembled script module whose `ab_init` sends each of `messages` through `ab.send`, so a test can
    start a script without cargo or the wasm32 target. */
    fn init_sender_wasm(messages: &[Value]) -> Vec<u8> {
        fn leb(mut n: usize, out: &mut Vec<u8>) {
            loop {
                let byte = (n & 0x7f) as u8;
                n >>= 7;
                out.push(if n == 0 { byte } else { byte | 0x80 });
                if n == 0 { break }
            }
        }
        /** `i32.const` takes a signed LEB128. */
        fn i32_const(n: usize, out: &mut Vec<u8>) {
            out.push(0x41);
            let mut n = n as i64;
            loop {
                let byte = (n & 0x7f) as u8;
                n >>= 7;
                let done = (n == 0 && byte & 0x40 == 0) || (n == -1 && byte & 0x40 != 0);
                out.push(if done { byte } else { byte | 0x80 });
                if done { break }
            }
        }
        fn name(s: &str, out: &mut Vec<u8>) {
            leb(s.len(), out);
            out.extend(s.as_bytes());
        }
        fn section(id: u8, content: Vec<u8>, out: &mut Vec<u8>) {
            out.push(id);
            leb(content.len(), out);
            out.extend(content);
        }
        let mut data: Vec<u8> = vec![];
        let mut init = vec![0x00]; // no locals
        for m in messages {
            let text = m.to_string();
            i32_const(data.len(), &mut init);
            i32_const(text.len(), &mut init);
            init.extend([0x10, 0x00]); // call ab.send
            data.extend(text.as_bytes());
        }
        init.push(0x0b);
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        // Types: 0 (i32, i32) -> (), 1 (i32) -> i32, 2 () -> ().
        section(1, vec![3, 0x60, 2, 0x7f, 0x7f, 0, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 0], &mut m);
        let mut imports = vec![1];
        name("ab", &mut imports);
        name("send", &mut imports);
        imports.extend([0x00, 0]);
        section(2, imports, &mut m);
        section(3, vec![3, 1, 0, 2], &mut m); // ab_alloc, ab_deliver, ab_init
        section(5, vec![1, 0x00, 1], &mut m); // one page of memory
        let mut exports = vec![4];
        for (n, kind, index) in [("memory", 0x02, 0), ("ab_alloc", 0x00, 1), ("ab_deliver", 0x00, 2), ("ab_init", 0x00, 3)] {
            name(n, &mut exports);
            exports.extend([kind, index]);
        }
        section(7, exports, &mut m);
        let mut code = vec![3];
        let mut alloc = vec![0x00];
        i32_const(16384, &mut alloc); // past the data
        alloc.push(0x0b);
        for body in [alloc, vec![0x00, 0x0b], init] {
            leb(body.len(), &mut code);
            code.extend(body);
        }
        section(10, code, &mut m);
        let mut segment = vec![1, 0x00, 0x41, 0x00, 0x0b];
        leb(data.len(), &mut segment);
        segment.extend(data);
        section(11, segment, &mut m);
        m
    }

    /** A script already in the build cache starts inside `load`; what its `init` sent besides actions (keys,
    palette commands, patches) must reach the app through `take_started`, as a fresh build's does through `built`. */
    #[test]
    fn a_cached_script_keeps_what_init_sent() {
        let dir = std::env::temp_dir().join(format!("abx-cached-init-{}", std::process::id()));
        let options = Options {
            build_dir: dir.clone(),
            sdk_dir: dir.join("no-sdk"),
            dependencies: Map::new(),
            time_limit_ms: 200,
            path: String::new(),
        };
        let source = "fn init() { /* stands in for the hand-assembled module */ }";
        let mut inline = Map::new();
        inline.insert("cached_init.rs".into(), json!(source));

        let cold = Scripts::load(&inline, options.clone(), 1).unwrap();
        assert!(cold.building.iter().any(|n| n == "cached_init.rs"), "nothing cached yet: it waits for a build");

        let key = json!({"type": "key", "key": {"key": "cmd-shift-o", "do": {"do": "chat.new"}}});
        let command = json!({"type": "command", "command": {"label": "T3: New thread", "do": {"do": "chat.new"}}});
        let patch = json!({"type": "patch", "ops": [{"id": "t3-sidebar", "set": {"w": 260}}]});
        let register = json!({"type": "register", "name": "t3.toggle_sidebar"});
        let wasm = init_sender_wasm(&[register, key.clone(), command.clone(), patch.clone()]);
        let hash = hash_of(&[source, "", &Value::Object(Map::new()).to_string()]);
        let path = cold.cached("cached_init.rs", &hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, wasm).unwrap();

        let mut warm = Scripts::load(&inline, options, 2).unwrap();
        assert!(!warm.building.iter().any(|n| n == "cached_init.rs"), "the cached build starts at once");
        assert!(warm.errors.is_empty(), "{:?}", warm.errors);
        assert!(warm.has_action("t3.toggle_sidebar"), "actions register as before");
        assert_eq!(warm.take_started(), vec![key, command, patch], "init's keys, commands and patches survive the load");
        assert!(warm.take_started().is_empty(), "handed over once");
        let _ = std::fs::remove_dir_all(dir);
    }

    /** An action sent while its script builds waits for it instead of being lost; one no script registers is
    given up once every build has landed. */
    #[test]
    fn actions_sent_during_a_build_reach_the_script() {
        let dir = std::env::temp_dir().join(format!("abx-held-{}", std::process::id()));
        let options = Options { build_dir: dir.clone(), sdk_dir: dir.join("no-sdk"), dependencies: Map::new(), time_limit_ms: 200, path: String::new() };
        let mut inline = Map::new();
        inline.insert("todo.rs".into(), json!("fn init() {}"));
        let mut s = Scripts::load(&inline, options, 1).unwrap();
        assert!(!s.building.is_empty());
        let add = action_message("todo.add", &Map::new());
        s.hold(add.clone());
        s.hold(action_message("nobody.x", &Map::new()));
        assert_eq!(s.release_held(), (vec![], vec![]), "still building: both wait");
        let wasm = init_sender_wasm(&[json!({"type": "register", "name": "todo.add"})]);
        s.built("todo.rs", Ok(wasm), Ctx::text("{}"));
        // Scripts in the settings folder's scripts/ load too: let their builds land (as failures) first.
        let others: Vec<String> = s.building.clone();
        let (mut ready, mut unowned) = s.release_held();
        for n in others {
            s.built(&n, Err("skipped".into()), Ctx::text("{}"));
        }
        let (more, none_has) = s.release_held();
        ready.extend(more);
        unowned.extend(none_has);
        assert_eq!((ready, unowned), (vec![add], vec!["nobody.x".to_string()]));
        assert_eq!(s.release_held(), (vec![], vec![]), "handed over once");
        let _ = std::fs::remove_dir_all(dir);
    }

    /** Compiles and runs a real script (needs cargo and the wasm32 target): `cargo test -- --ignored`. */
    #[test]
    #[ignore]
    fn a_rust_script_builds_registers_and_answers() {
        let dir = std::env::temp_dir().join(format!("abx-script-{}", std::process::id()));
        let home = std::env::var("HOME").unwrap_or_default();
        let options = Options {
            build_dir: dir.clone(),
            sdk_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../script-sdk"),
            dependencies: Map::new(),
            time_limit_ms: 200,
            path: format!("{home}/.cargo/bin:/usr/bin:/bin"),
        };
        let source = r#"
fn init() {
    ab::action("greet", |args, ctx| {
        ab::set("greeting", format!("hi {} from {}", args["who"].as_str().unwrap_or("?"), ctx["host"].as_str().unwrap_or("?")));
        ab::shell("echo hi", json!({}), |r, _| ab::data("echo", r["stdout"].clone()));
    });
    ab::action("spin", |_, _| loop {});
    ab::on("start", |_, _| ab::log("started"));
    ab::key("cmd-shift-g", json!({"do": "greet"}), json!({}));
}
"#;
        let mut inline = Map::new();
        inline.insert("hello.rs".into(), json!(source));
        let mut s = Scripts::load(&inline, options.clone(), 1).unwrap();
        // This machine's own scripts folder is loaded too.
        let (b, o) = s.take_builds().into_iter().find(|(b, _)| b.name == "hello.rs").expect("a build");
        let wasm = build(&b, &o).expect("it compiles");
        let out = s.built("hello.rs", Ok(wasm), Ctx::text("{}"));
        let key = json!({"type": "key", "key": {"key": "cmd-shift-g", "do": {"do": "greet"}}});
        assert_eq!(out, vec![key.clone()], "{:?}", s.errors);
        assert!(s.has_action("greet"));
        let out = s.deliver(json!({"type": "action", "name": "greet", "args": {"who": "tj"}}), Ctx::text(r#"{"host":"mac"}"#));
        assert_eq!(out[0]["action"], json!({"do": "state.set", "key": "greeting", "value": "hi tj from mac"}));
        let id = out[1]["id"].as_u64().unwrap();
        let out = s.deliver(json!({"type": "reply", "id": id, "result": {"stdout": "hi\n"}}), Ctx::text("{}"));
        assert_eq!(out[0], json!({"type": "data", "name": "echo", "value": "hi\n"}));
        let out = s.deliver(json!({"type": "event", "name": "start"}), Ctx::text("{}"));
        assert_eq!(out[0]["text"], "started");
        s.deliver(json!({"type": "action", "name": "spin"}), Ctx::text("{}"));
        assert!(s.errors.last().is_some_and(|e| e.contains("ran longer than 200 ms")), "{:?}", s.errors);
        let mut again = Scripts::load(&inline, options, 2).unwrap();
        assert!(!again.building.iter().any(|n| n == "hello.rs"), "the second load uses the cached build");
        assert!(again.has_action("greet"));
        assert_eq!(again.take_started(), vec![key], "the cached start keeps init's key");
        let _ = std::fs::remove_dir_all(dir);
    }

    /** One of the app's own scripts, compiled to Wasm and loaded. */
    fn load_bundled(name: &str, source: &str, ctx: &Ctx) -> (Scripts, std::path::PathBuf) {
        static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("abx-{name}-{}-{n}", std::process::id()));
        let home = std::env::var("HOME").unwrap_or_default();
        let options = Options {
            build_dir: dir.clone(),
            sdk_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../script-sdk"),
            dependencies: Map::new(),
            time_limit_ms: 500,
            path: format!("{home}/.cargo/bin:/usr/bin:/bin"),
        };
        let mut s = Scripts::load(&[(name.to_string(), json!(source))].into_iter().collect(), options, 1).unwrap();
        let (b, o) = s.take_builds().into_iter().find(|(b, _)| b.name == name).expect("a build");
        let wasm = build(&b, &o).expect("compiles to wasm");
        let _ = s.built(name, Ok(wasm), ctx.clone());
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        (s, dir)
    }

    /** Compiles the built-in `scripts/store_orders.rs` to Wasm. */
    #[test]
    #[ignore]
    fn store_orders_script_builds() {
        let (s, dir) = load_bundled("store_orders.rs", include_str!("../../../scripts/store_orders.rs"), &Ctx::text("{}"));
        assert!(s.has_action("store.poll"));
        assert!(s.has_action("store.undo"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /** Compiles store-tools' `scripts/store_publish.rs` to Wasm. */
    #[test]
    #[ignore]
    fn store_publish_script_builds() {
        let (s, dir) = load_bundled("store_publish.rs", include_str!("../../../packages/store-tools/scripts/store_publish.rs"), &Ctx::text("{}"));
        assert!(s.has_action("store.publish"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /** The store's view through the real script: what it asks for, what it keeps, and what a late answer may not do. */
    #[test]
    #[ignore]
    fn store_screen_script_keeps_the_way_back_and_what_was_typed() {
        let ctx = |w: f64| Ctx::text(&json!({"now": 1000.0, "app": {"window": {"width": w, "height": 800.0}, "appearance": "dark"}}).to_string());
        let wide = ctx(1200.);
        let (mut s, dir) = load_bundled("store_screen.rs", include_str!("../../../scripts/store_screen.rs"), &wide);
        let data = |out: &[Value], name: &str| out.iter().rev().find(|m| m["type"] == "data" && m["name"] == name).map(|m| m["value"].clone());
        let did = |out: &[Value], what: &str| out.iter().filter(|m| m["type"] == "do").map(|m| m["action"].clone()).find(|a| a["do"] == what);
        let asked = |out: &[Value]| -> Vec<Value> {
            out.iter().filter(|m| m["name"] == "proc.write").map(|m| serde_json::from_str(m["args"]["data"].as_str().unwrap()).unwrap()).collect()
        };
        let act = |name: &str, args: Value| json!({"type": "action", "name": name, "args": args});
        // Closed, it's let go; `suspend` and the fresh start are the app's own.
        assert!(did(&s.deliver(json!({"type": "event", "name": "start"}), wide.clone()), "script.suspend").is_some());
        let out = s.deliver(act("store.open", json!({})), wide.clone());
        let proc_id = out.iter().find(|m| m["name"] == "proc.spawn").expect("its helper")["args"]["proc"].clone();
        let ask = &asked(&out)[0];
        assert_eq!((&ask["screen"], &ask["size"]["w"], &ask["dark"]), (&json!(""), &json!(1200.0), &json!(true)));
        let says = |v: Value| json!({"type": "proc", "proc": proc_id, "stream": "stdout", "data": v.to_string()});
        let page = |seq: &Value, screen: &str, rows: &str| {
            says(json!({"seq": seq, "ok": true, "screen": screen, "params": {}, "title": screen, "key": format!("k{screen}"), "etag": "e1", "rows": [rows], "pics": {},
                "acts": {"next": {"open": {"screen": "next", "params": {}}}, "get": {"send": {"event": "get", "data": {"n": 1}}}, "find": {"send": {"event": "find", "data": {}}}},
                "fields": {"f": {"id": "q", "value": "", "act": "find", "live": true}}}))
        };
        let out = s.deliver(page(&ask["seq"], "", "first"), wide.clone());
        assert_eq!(data(&out, "store_screen"), Some(json!(["first"])));
        let first_list = data(&out, "store_view").unwrap()["list"].clone();

        // Typing asks at once, and only the newest answer is drawn.
        let one = asked(&s.deliver(act("store.screen.type", json!({"id": "f", "text": "a"})), wide.clone()))[0].clone();
        let two = asked(&s.deliver(act("store.screen.type", json!({"id": "f", "text": "ab"})), wide.clone()))[0].clone();
        assert_eq!((&two["fields"], &two["press"]), (&json!({"q": "ab"}), &json!(false)));
        let out = s.deliver(page(&two["seq"], "", "for ab"), wide.clone());
        assert_eq!((data(&out, "store_screen"), &data(&out, "store_now").unwrap()["fields"]["f"]), (Some(json!(["for ab"])), &json!("ab")));
        assert_eq!(data(&out, "store_view").unwrap()["list"], first_list, "the same page keeps its scroll");
        assert_eq!(data(&s.deliver(page(&one["seq"], "", "for a"), wide.clone()), "store_screen"), None, "overtaken");

        // A button is off until its answer; a second press meanwhile does nothing. A button's event gets an id (`press`), what's typed doesn't.
        let out = s.deliver(act("store.screen.do", json!({"act": "get"})), wide.clone());
        let get = asked(&out)[0].clone();
        assert_eq!((&get["event"], &get["press"], &data(&out, "store_now").unwrap()["sending"]), (&json!("get"), &json!(true), &json!("get")));
        assert!(asked(&s.deliver(act("store.screen.do", json!({"act": "get"})), wide.clone())).is_empty());
        let out = s.deliver(says(json!({"seq": get["seq"], "ok": false, "why": "said", "text": "You have this one already."})), wide.clone());
        assert_eq!((&data(&out, "store_now").unwrap()["sending"], &data(&out, "store_view").unwrap()["note"]), (&json!(null), &json!("You have this one already.")));

        // Another page goes on top, and Back finds the first as it was left.
        let next = asked(&s.deliver(act("store.screen.do", json!({"act": "next"})), wide.clone()))[0].clone();
        let out = s.deliver(page(&next["seq"], "next", "second"), wide.clone());
        let v = data(&out, "store_view").unwrap();
        assert_eq!((&v["back"], v["list"] == first_list), (&json!(true), false));
        let back = asked(&s.deliver(act("store.back", json!({})), wide.clone()))[0].clone();
        let out = s.deliver(page(&back["seq"], "", "first again"), wide.clone());
        let v = data(&out, "store_view").unwrap();
        assert_eq!((&v["back"], &v["list"], &data(&out, "store_now").unwrap()["fields"]["f"]), (&json!(false), &first_list, &json!("ab")));

        // Asked again only when something changed, or the width crosses 640.
        assert!(asked(&s.deliver(json!({"type": "event", "name": "window.resized"}), ctx(900.))).is_empty());
        let again = asked(&s.deliver(json!({"type": "event", "name": "window.resized"}), ctx(500.)))[0].clone();
        assert_eq!(again["have"], Value::Null, "another width is another page");
        // A change while that is on its way is asked about once it's there.
        assert!(asked(&s.deliver(says(json!({"stale": true})), ctx(500.))).is_empty());
        let stale = asked(&s.deliver(page(&again["seq"], "", "narrow"), ctx(500.)))[0].clone();
        assert_eq!(stale["have"], "e1");
        let out = s.deliver(says(json!({"seq": stale["seq"], "ok": true, "same": true})), ctx(500.));
        assert_eq!((asked(&out).len(), data(&out, "store_screen")), (0, None));

        // Closed: nothing is left on `.data`, and what the helper still says goes nowhere.
        let out = s.deliver(act("store.close", json!({})), wide.clone());
        assert!(did(&out, "script.suspend").is_some());
        for name in ["store_view", "store_screen", "store_pics", "store_now"] {
            assert_eq!(data(&out, name), Some(Value::Null));
        }
        let out = s.deliver(page(&json!(99), "", "late"), wide.clone());
        assert!(!out.iter().any(|m| m["type"] == "data"), "{out:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /** Compiles abox-classic's `scripts/quest_rail.rs` to Wasm and verifies live start/select/resolve/refresh delivery. */
    #[test]
    #[ignore]
    fn quest_rail_script_builds_and_publishes_live_data() {
        let (mut s, dir) = load_bundled("quest_rail.rs", include_str!("../../../packages/abox-classic/scripts/quest_rail.rs"), &Ctx::text("{}"));
        assert!(s.has_action("quest.resolve_need"));
        assert!(s.has_action("quest.refresh"));
        assert!(s.has_action("quest.discuss_need"));
        let sample_ctx = json!({
            "now": 1000.0,
            "selected": { "worktree": { "path": "/wt/a", "branch": "me/leg-1" }, "chat": { "id": "c1", "scope": "feature:F-1" } },
            "factory": {
                "pending_reload": true,
                "pending_reload_note": "Fix ready",
                "last_sync_at": 980.0,
                "features": [{
                    "id": "F-1", "name": "Ask Redo", "status": "Needs decision (1)", "tone": "needs", "icon": "bell",
                    "ready_count": 0, "active_count": 0, "needs_count": 1, "total_count": 1, "status_since": 940.0,
                    "orch_state": "dormant", "orch_log": ["pass 1"], "leg_nodes": []
                }],
                "legs": [{
                    "id": "L-1", "feature_id": "F-1", "title": "Add filter", "worktree_path": "/wt/a", "branch": "me/leg-1",
                    "phase": "needs_you", "phase_label": "Needs you", "icon": "bell", "tone": "needs", "step": 5,
                    "phase_since": 940.0, "created_at": 700.0, "round": 1, "mr_number": 101,
                    "scenarios_done": 2, "scenarios_total": 3, "detail": "Waiting on option"
                }],
                "needs": [{
                    "id": "N-1", "leg_id": "L-1", "feature_id": "F-1", "title": "Allow wildcard?",
                    "options": [{"key": "yes", "label": "Yes"}, {"key": "no", "label": "No"}]
                }]
            }
        });
        let ctx_str = Ctx::text(&sample_ctx.to_string());
        let out = s.deliver(json!({"type": "event", "name": "start"}), ctx_str.clone());
        let data_msg = out.iter().find(|m| m["type"] == "data" && m["name"] == "quest").expect("publishes quest data");
        assert_eq!(data_msg["value"]["has_data"], json!(true));
        assert_eq!(data_msg["value"]["level"], json!("feature"));
        assert_eq!(data_msg["value"]["feature_legs"][0]["elapsed"], json!("1:00"));
        assert_eq!(data_msg["value"]["feature_legs"][0]["has_need"], json!(true));
        assert_eq!(data_msg["value"]["feature_legs"][0]["has_needs_b"], json!(true));
        let res_out = s.deliver(
            json!({"type": "action", "name": "quest.resolve_need", "args": {"need_id": "N-1", "leg_id": "L-1", "choice": "yes"}}),
            ctx_str,
        );
        assert!(res_out.iter().any(|m| m["action"]["do"] == "factory.resolve_need"), "{res_out:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /** New quest and Add a sub-quest through the real script: what they ask the app to do, and what carries over. */
    #[test]
    #[ignore]
    fn quest_log_script_adds_quests_and_sub_quests() {
        let base = json!({
            "now": 1797318000.0,
            "settings": { "quest_journal": { "theme": {}, "branch_prefix": "me/" }, "worktree": { "default_repo": "app" } },
            "app": { "default_host": "box" },
            "state": {},
            "chats": [
                { "id": "loose", "name": "Ideas", "dir": "/r/app", "repo": "app", "status": "running", "last_activity": 5.0 },
                { "id": "w1", "name": "Fix-it", "dir": "/wt/a", "repo": "site", "status": "running", "last_activity": 4.0 },
            ],
            "worktrees": [{ "id": "a", "path": "/wt/a", "branch": "me/a", "repo": "site" }],
            "sections": [],
            "factory": { "features": [
                { "id": "F-1", "name": "Past answers", "quest": { "at": 1.0, "status": "You need to pick one.", "yours": true, "next": "Pick one." } },
                { "id": "F-2", "name": "Later" },
            ], "legs": [{ "id": "L-1", "feature_id": "F-1", "title": "Search", "phase": "building", "phase_since": 1.0, "worktree_path": "/wt/l1", "repo": "app" }], "needs": [] },
        });
        let ctx = |v: &Value| Ctx::text(&v.to_string());
        let (mut s, dir) = load_bundled("quest_log.rs", include_str!("../../../packages/abox-classic/scripts/quest_log.rs"), &ctx(&base));
        let actions = |out: &[Value]| -> Vec<Value> { out.iter().filter(|m| m["type"] == "do").flat_map(|m| m["action"].as_array().cloned().unwrap_or_else(|| vec![m["action"].clone()])).collect() };
        let did = |out: &[Value], what: &str| actions(out).into_iter().find(|a| a["do"] == what);
        let state_of = |out: &[Value], key: &str| actions(out).into_iter().rev().find(|a| a["do"] == "state.set" && a["key"] == key).map(|a| a["value"].clone());
        let log = |out: &[Value]| out.iter().rev().find(|m| m["type"] == "data" && m["name"] == "questlog").expect("publishes").clone()["value"].clone();
        let action = |name: &str, args: Value| json!({"type": "action", "name": name, "args": args});
        let model = || json!({"type": "event", "name": "model"});

        let out = s.deliver(json!({"type": "event", "name": "start"}), ctx(&base));
        let v = log(&out);
        assert_eq!(v["tab"], "untracked", "nothing is tracked yet, so the first look isn't an empty list");
        assert_eq!(v["mains"][0]["status"], "You need to pick one.");
        assert_eq!(v["mains"][0]["next_list"], json!(["Pick one."]));
        assert_eq!(v["sides"], json!([]), "loose chats and worktrees are not quests");

        // New quest: a hyphenated name is still the one that gets tracked.
        let out = s.deliver(action("questlog.new", json!({"name": "Re-do the app", "repo": ""})), ctx(&base));
        let new = did(&out, "worktree.new").expect("a worktree");
        assert_eq!((new["repo"].clone(), new["host"].clone(), new["branch"].clone()), (json!("app"), json!("box"), json!("me/re-do-the-app")));
        let mut later = base.clone();
        later["state"]["quest_pending_track"] = state_of(&out, "quest_pending_track").unwrap();
        later["sections"] = json!([{ "id": "S1", "name": "Re-do the app", "items": [{ "id": "n", "path": "/wt/n", "branch": "me/re-do-the-app", "repo": "app" }] }]);
        let out = s.deliver(model(), ctx(&later));
        assert_eq!(state_of(&out, "quest_tracked"), Some(json!(["section:S1"])));

        // A sub-quest on a quest that has a section starts right away, in that section.
        let out = s.deliver(action("questlog.add_sub", json!({"id": "section:S1", "name": "Part two"})), ctx(&later));
        assert_eq!(did(&out, "worktree.new").expect("a worktree")["then"][0]["section"], "S1");

        // On a loose worktree it makes the section first; tracking and the main chat carry over to it.
        let mut loose = base.clone();
        loose["state"]["quest_tracked"] = json!(["a"]);
        let out = s.deliver(action("questlog.add_sub", json!({"id": "a", "name": "Tests"})), ctx(&loose));
        let sec = did(&out, "section.new").expect("a section");
        assert_eq!((sec["name"].clone(), sec["assign"].clone()), (json!("Fix it"), json!("/wt/a")));
        loose["state"]["quest_pending_sub"] = state_of(&out, "quest_pending_sub").unwrap();
        loose["sections"] = json!([{ "id": "S2", "name": "Fix it", "items": [base["worktrees"][0].clone()] }]);
        let out = s.deliver(model(), ctx(&loose));
        let wt = did(&out, "worktree.new").expect("a worktree");
        assert_eq!((wt["repo"].clone(), wt["then"][0]["section"].clone()), (json!("site"), json!("S2")));
        assert_eq!(state_of(&out, "quest_tracked"), Some(json!(["section:S2"])));
        assert_eq!(state_of(&out, "quest_main").unwrap()["section:S2"], "w1");

        // On a feature without a section, the section shows up as part of the feature and the sub-quest still starts.
        let mut feature = base.clone();
        let out = s.deliver(action("questlog.add_sub", json!({"id": "F-2", "name": "First part"})), ctx(&feature));
        assert_eq!(did(&out, "section.new").expect("a section")["name"], "Later");
        feature["state"]["quest_pending_sub"] = state_of(&out, "quest_pending_sub").unwrap();
        feature["sections"] = json!([{ "id": "S3", "name": "Later", "items": [] }]);
        let out = s.deliver(model(), ctx(&feature));
        assert_eq!(did(&out, "worktree.new").expect("a worktree")["then"][0]["section"], "S3");

        // Move up passes the row above in its own list; marking a sidequest flips it the first time.
        s.deliver(model(), ctx(&base));
        let out = s.deliver(action("questlog.move", json!({"id": "F-2", "delta": -1})), ctx(&base));
        assert_eq!(state_of(&out, "quest_order").unwrap()[0], "F-2");
        let out = s.deliver(action("questlog.kind", json!({"id": "a"})), ctx(&base));
        assert_eq!(state_of(&out, "quest_kind"), Some(json!({"a": "main"})));
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        let _ = std::fs::remove_dir_all(dir);
    }

    /** A ticket filed as ready to merge is "Your call" only while it can be merged, unless it has a question. */
    #[test]
    #[ignore]
    fn quest_log_script_asks_only_for_what_can_be_done_now() {
        let leg = |id: &str, ci: Value, draft: bool| json!({ "id": id, "feature_id": id, "title": "Cart", "phase": "ready_to_merge", "phase_since": 1.0, "ci": ci, "mr_draft": draft, "mr_number": 7 });
        let cases = [("green", json!("success"), false), ("draft", json!("success"), true), ("red", json!("failed"), false), ("running", json!("running"), false), ("none", Value::Null, false), ("asks", json!("failed"), true)];
        let ctx = json!({
            "now": 1797318000.0, "settings": { "quest_journal": { "theme": {} } }, "state": {}, "chats": [], "worktrees": [], "sections": [],
            "factory": {
                "features": cases.iter().map(|c| json!({ "id": c.0, "name": c.0, "quest": { "at": 9.0, "yours": true, "status": "You need to merge it." } })).collect::<Vec<_>>(),
                "legs": cases.iter().map(|c| leg(c.0, c.1.clone(), c.2)).collect::<Vec<_>>(),
                "needs": [{ "id": "n", "leg_id": "asks", "feature_id": "asks" }] },
        });
        let ctx = Ctx::text(&ctx.to_string());
        let (mut s, dir) = load_bundled("quest_log.rs", include_str!("../../../packages/abox-classic/scripts/quest_log.rs"), &ctx);
        let out = s.deliver(json!({"type": "event", "name": "start"}), ctx);
        let log = out.iter().rev().find(|m| m["type"] == "data" && m["name"] == "questlog").expect("publishes")["value"].clone();
        let said: HashMap<String, (bool, String)> = ["mains", "sides"].iter().flat_map(|k| log[*k].as_array().into_iter().flatten())
            .map(|q| (q["id"].as_str().unwrap().to_string(), (q["status_you"] == true, q["objectives"][0]["line"].as_str().unwrap().to_string()))).collect();
        let is = |id: &str, yours: bool, line: &str| assert_eq!(said[id], (yours, line.to_string()), "{id}");
        is("green", true, "Ready to ship.");
        is("draft", false, "Tests pass. Its code is still a draft.");
        is("red", false, "Waiting on tests. Some are failing.");
        is("running", false, "Waiting on tests.");
        is("none", false, "Waiting on tests.");
        is("asks", true, "It has a question for you.");
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        let _ = std::fs::remove_dir_all(dir);
    }

    /** A loose worktree goes in the quest its links point at; a word of its branch only chooses between several. */
    #[test]
    #[ignore]
    fn quest_log_script_places_loose_worktrees_by_their_links() {
        let wt = |id: &str, branch: &str, root: Value| json!({ "id": id, "path": format!("/wt/{id}"), "branch": branch, "repo": "site", "root": root });
        let ctx = json!({
            "now": 1797318000.0,
            "settings": { "quest_journal": { "theme": {}, "branch_prefix": "me/", "known": [
                { "quest": "F-1", "repo": "site", "words": ["shop"] }, { "quest": "Engine", "repo": "site", "words": ["engine"] } ] } },
            "state": {},
            "chats": [{ "id": "c", "name": "Pay", "dir": "/wt/by-chat", "status": "running", "scope": "leg:L-1" }],
            "worktrees": [
                wt("l1", "me/cart", json!("r1")), wt("e1", "me/engine", json!("r1")), wt("e2", "me/fonts", json!("r2")),
                wt("by-root", "me/shop-fonts", json!("r2")), wt("by-chat", "me/pay", json!("")),
                wt("tie", "me/engine-cart", json!("r1")), wt("no-word", "me/cart-two", json!("r1")),
                wt("word-only", "me/shop-hours", json!("")), wt("older", "me/shop-old", Value::Null) ],
            "sections": [{ "id": "S", "name": "Engine", "items": [
                { "id": "e1", "path": "/wt/e1", "branch": "me/engine", "repo": "site" }, { "id": "e2", "path": "/wt/e2", "branch": "me/fonts", "repo": "site" } ] }],
            "factory": { "features": [{ "id": "F-1", "name": "Shop" }], "needs": [],
                "legs": [{ "id": "L-1", "feature_id": "F-1", "title": "Cart", "phase": "building", "phase_since": 1.0, "worktree_path": "/wt/l1", "branch": "me/cart", "repo": "site" }] },
        });
        let ctx = Ctx::text(&ctx.to_string());
        let (mut s, dir) = load_bundled("quest_log.rs", include_str!("../../../packages/abox-classic/scripts/quest_log.rs"), &ctx);
        let out = s.deliver(json!({"type": "event", "name": "start"}), ctx);
        let log = out.iter().rev().find(|m| m["type"] == "data" && m["name"] == "questlog").expect("publishes")["value"].clone();
        let quests: Vec<&Value> = ["mains", "sides"].iter().flat_map(|k| log[*k].as_array().into_iter().flatten()).collect();
        let at = |path: &str| quests.iter().find(|q| q["objectives"].as_array().into_iter().flatten().any(|o| o["path"] == path)).and_then(|q| q["id"].as_str()).unwrap_or("").to_string();
        assert_eq!((at("/wt/by-root"), at("/wt/by-chat"), at("/wt/tie")), ("section:S".into(), "F-1".into(), "section:S".into()), "{log}");
        assert_eq!((at("/wt/no-word"), at("/wt/word-only"), at("/wt/older")), (String::new(), String::new(), "F-1".into()));
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        let _ = std::fs::remove_dir_all(dir);
    }
}
