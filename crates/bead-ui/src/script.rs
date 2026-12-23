// SPDX-License-Identifier: MIT
use crate::Diagnostic;
use bead_core::{Stores, Value};
use mlua::{Function, Lua, LuaSerdeExt, Table, VmState};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
// Spec 0186: scheduler pauses and sleep must not count against the allowance.
const BUDGET_CLOCK: fn() -> u64 = bead_core::profile::thread_cpu_ns;
const BUDGET_NS: u64 = 50_000_000;
const WALL_BACKSTOP: Duration = Duration::from_secs(1);
// Luau numbers are doubles. Opaque JSON integers outside their exact range stay
// serializable scalars; authored arithmetic still receives ordinary safe numbers.
#[derive(serde::Serialize)]
#[serde(transparent)]
struct OpaqueInteger(serde_json::Number);
impl mlua::UserData for OpaqueInteger {}
fn needs_exact_integer(json: &serde_json::Value) -> bool {
    match json {
        serde_json::Value::Number(number) => {
            number.as_u64().is_some_and(|n| n > 9_007_199_254_740_991)
                || number.as_i64().is_some_and(|n| n < -9_007_199_254_740_991)
        }
        serde_json::Value::Array(items) => items.iter().any(needs_exact_integer),
        serde_json::Value::Object(items) => items.values().any(needs_exact_integer),
        _ => false,
    }
}
fn json_array(lua: &Lua, items: &[serde_json::Value]) -> mlua::Result<mlua::Value> {
    // mlua's bulk serializer holds the VM lock once. Keep ordinary hot lists
    // on that path; only opaque wide integers need per-value userdata.
    if !items.iter().any(needs_exact_integer) {
        return lua.to_value(items);
    }
    let table = lua.create_table_with_capacity(items.len(), 0)?;
    table.set_metatable(Some(lua.array_metatable()))?;
    for (index, item) in items.iter().enumerate() {
        table.raw_set(index + 1, json_value(lua, item)?)?;
    }
    Ok(mlua::Value::Table(table))
}
/// Whether an action's decoded store equals the one it was given. Luau has one number type,
/// so a list's 1.0 comes back as 1 (B0393); integers (wide ones stay exact) compare exactly.
fn same_after_lua(before: Option<&Value>, after: &Value) -> bool {
    fn json(a: &serde_json::Value, b: &serde_json::Value) -> bool {
        use serde_json::Value as J;
        match (a, b) {
            (J::Number(x), J::Number(y)) => {
                x == y || ((x.is_f64() || y.is_f64()) && x.as_f64() == y.as_f64())
            }
            (J::Array(x), J::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| json(x, y))
            }
            (J::Object(x), J::Object(y)) => {
                x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json(v, w)))
            }
            _ => a == b,
        }
    }
    match (before, after) {
        (Some(Value::List(x)), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(x, y)| json(x, y))
        }
        _ => before == Some(after),
    }
}
pub(crate) fn json_value(lua: &Lua, json: &serde_json::Value) -> mlua::Result<mlua::Value> {
    if !needs_exact_integer(json) {
        return lua.to_value(json);
    }
    match json {
        serde_json::Value::Array(items) => json_array(lua, items),
        serde_json::Value::Object(items) => {
            let table = lua.create_table_with_capacity(0, items.len())?;
            for (key, item) in items {
                table.raw_set(key.as_str(), json_value(lua, item)?)?;
            }
            Ok(mlua::Value::Table(table))
        }
        serde_json::Value::Number(number)
            if number.as_u64().is_some_and(|n| n > 9_007_199_254_740_991)
                || number.as_i64().is_some_and(|n| n < -9_007_199_254_740_991) =>
        {
            Ok(mlua::Value::UserData(
                lua.create_ser_userdata(OpaqueInteger(number.clone()))?,
            ))
        }
        _ => lua.to_value(json),
    }
}
pub(crate) fn value_to_lua(lua: &Lua, value: &Value) -> mlua::Result<mlua::Value> {
    match value {
        Value::List(items) => json_array(lua, items),
        _ => lua.to_value(value),
    }
}
type BoundEntry = (std::sync::Arc<Vec<serde_json::Value>>, Table, u64);
/// Frozen Lua tables for bound lists, per VM. Entries hold the `Arc` so a freed
/// address can't alias; those unused for a whole build are dropped, which bounds
/// the cache to the lists the last two builds read.
#[derive(Default)]
pub(crate) struct BoundCache {
    build: std::cell::Cell<u64>,
    entries: RefCell<Vec<BoundEntry>>,
}
fn freeze(table: &Table) -> mlua::Result<()> {
    table.set_readonly(true);
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        if let (_, mlua::Value::Table(inner)) = pair? {
            freeze(&inner)?;
        }
    }
    Ok(())
}
impl BoundCache {
    pub(crate) fn begin_build(&self) {
        self.build.set(self.build.get() + 1);
    }
    pub(crate) fn value(&self, lua: &Lua, value: &Value) -> mlua::Result<mlua::Value> {
        let Value::List(items) = value else {
            return lua.to_value(value);
        };
        let build = self.build.get();
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries
            .iter_mut()
            .find(|e| std::sync::Arc::ptr_eq(&e.0, items))
        {
            entry.2 = build;
            return Ok(mlua::Value::Table(entry.1.clone()));
        }
        let mlua::Value::Table(table) = json_array(lua, items)? else {
            unreachable!("lists convert to tables");
        };
        freeze(&table)?;
        entries.retain(|e| e.2 + 1 >= build);
        entries.push((items.clone(), table.clone(), build));
        Ok(mlua::Value::Table(table))
    }
}
struct Cached {
    value: Value,
    reads: BTreeMap<String, (u64, Value)>,
}
pub struct Script {
    source: Vec<u8>,
    lua: Lua,
    exports: Table,
    path: PathBuf,
    deadline: Rc<Cell<u64>>,
    backstop: Rc<Cell<Instant>>,
    remaining: Cell<Duration>,
    builtin_require: Function,
    builtin_math: Table,
    builtin_random: Function,
    builtin_randomseed: Function,
    action_taint: Option<Rc<Cell<bool>>>,
    action_vm: RefCell<Option<Box<Script>>>,
    cache: RefCell<bead_core::cache::Lru<String, Cached>>,
}

fn behavior_exports(
    lua: &Lua,
    bytes: &[u8],
    name: &str,
    tainted: Option<Rc<Cell<bool>>>,
    builtin_require: &Function,
    builtin_math: &Table,
) -> mlua::Result<Table> {
    let globals = lua.globals();
    globals.set("tr", crate::i18n::lua_function(lua)?)?;
    let modules = lua.create_table()?;
    let builtin_require = builtin_require.clone();
    let require_taint = tainted.clone();
    globals.set(
        "require",
        lua.create_function(move |lua, module_name: String| {
            let Some(module) = module_name.strip_prefix("bead.widgets.") else {
                if let Some(tainted) = &require_taint {
                    tainted.set(true);
                }
                return builtin_require.call::<mlua::Value>(module_name);
            };
            let cached: mlua::Value = modules.get(module_name.as_str())?;
            if !cached.is_nil() {
                return Ok(cached);
            }
            let source = bead_widgets::behavior_source(module).ok_or_else(|| {
                mlua::Error::runtime(format!("{module_name} is not a behavior module"))
            })?;
            let code = crate::frontend::bytecode(source.as_bytes())?;
            let value: mlua::Value = lua
                .load(&*code)
                .set_name(format!("@{module_name}"))
                .eval()?;
            modules.set(module_name, value.clone())?;
            Ok(value)
        })?,
    )?;
    globals.set(
        "copy_value",
        lua.create_function(|lua, value: mlua::Value| {
            let json: serde_json::Value = lua.from_value_with(
                value,
                mlua::serde::DeserializeOptions::new().encode_empty_tables_as_array(false),
            )?;
            json_value(lua, &json)
        })?,
    )?;
    if let Some(tainted) = tainted {
        for key in ["random", "randomseed"] {
            let original: Function = builtin_math.get(key)?;
            let tainted = tainted.clone();
            builtin_math.set(
                key,
                lua.create_function(move |_, args: mlua::MultiValue| {
                    tainted.set(true);
                    original.call::<mlua::MultiValue>(args)
                })?,
            )?;
        }
    }
    lua.sandbox(true)?;
    match crate::frontend::bytecode(bytes) {
        Ok(code) => lua.load(&*code).set_name(format!("@{name}")).eval(),
        Err(_) => lua.load(bytes).set_name(format!("@{name}")).eval(),
    }
}
impl Script {
    pub fn validate_source(bytes: &[u8], path: &Path) -> Result<(), Diagnostic> {
        // B0202: valid source compiles; cached bytecode skips a VM per file. Errors keep the
        // loader's message (chunk name and line).
        if crate::frontend::bytecode(bytes).is_ok() {
            return Ok(());
        }
        let lua = Lua::new();
        lua.set_memory_limit(8 * 1024 * 1024)
            .map_err(|e| lua_error(path, e))?;
        lua.load(bytes)
            .set_name(format!("@{}", path.display()))
            .into_function()
            .map(|_| ())
            .map_err(|e| lua_error(path, e))
    }

    pub fn load(bytes: &[u8], path: &Path) -> Result<Self, Diagnostic> {
        Self::load_inner(bytes, path, false)
    }

    fn load_action(bytes: &[u8], path: &Path) -> Result<Self, Diagnostic> {
        Self::load_inner(bytes, path, true)
    }

    fn load_inner(bytes: &[u8], path: &Path, action: bool) -> Result<Self, Diagnostic> {
        let lua = Lua::new();
        let deadline = Rc::new(Cell::new(BUDGET_CLOCK() + BUDGET_NS));
        let backstop = Rc::new(Cell::new(Instant::now() + WALL_BACKSTOP));
        let (limit, wall) = (deadline.clone(), backstop.clone());
        let ticks = Cell::new(0u32);
        lua.set_interrupt(move |_| {
            // The clock is a syscall: sample it every 64th interrupt.
            ticks.set(ticks.get().wrapping_add(1));
            if ticks.get().is_multiple_of(64)
                && (BUDGET_CLOCK() > limit.get() || Instant::now() > wall.get())
            {
                // Same text as the CPU limit: callers match "exceeded 50 ms".
                Err(mlua::Error::runtime(
                    "script exceeded 50 ms execution limit",
                ))
            } else {
                Ok(VmState::Continue)
            }
        });
        lua.set_memory_limit(8 * 1024 * 1024)
            .map_err(|e| lua_error(path, e))?;
        let builtin_require: Function = lua
            .globals()
            .get("require")
            .map_err(|e| lua_error(path, e))?;
        let builtin_math: Table = lua.globals().get("math").map_err(|e| lua_error(path, e))?;
        let builtin_random: Function =
            builtin_math.get("random").map_err(|e| lua_error(path, e))?;
        let builtin_randomseed: Function = builtin_math
            .get("randomseed")
            .map_err(|e| lua_error(path, e))?;
        let tainted = action.then(|| Rc::new(Cell::new(false)));
        let name = path.to_string_lossy();
        let exports = behavior_exports(
            &lua,
            bytes,
            &name,
            tainted.clone(),
            &builtin_require,
            &builtin_math,
        )
        .map_err(|e| lua_error(path, e))?;
        bead_core::profile::mark("vm_ready");
        #[cfg(test)]
        let budget = COMPUTED_BUDGET.get();
        #[cfg(not(test))]
        let budget = 8 * bead_core::cache::MIB;
        Ok(Self {
            source: bytes.to_vec(),
            lua,
            exports,
            path: path.to_path_buf(),
            deadline,
            backstop,
            remaining: Cell::new(Duration::from_millis(50)),
            builtin_require,
            builtin_math,
            builtin_random,
            builtin_randomseed,
            action_taint: tainted,
            action_vm: RefCell::new(None),
            cache: RefCell::new(bead_core::cache::Lru::new("computed-values", budget)),
        })
    }
    pub fn begin(&self) {
        self.remaining.set(Duration::from_millis(50));
        self.arm(BUDGET_CLOCK(), self.remaining.get());
    }
    fn arm(&self, now: u64, remaining: Duration) {
        self.deadline.set(now + remaining.as_nanos() as u64);
        self.backstop.set(Instant::now() + WALL_BACKSTOP);
    }
    /// One cumulative behaviour-VM allowance per transaction. Native layout and
    /// the separate markup VM cannot spend this VM's allowance while it is idle.
    fn bounded<T>(&self, call: impl FnOnce() -> mlua::Result<T>) -> mlua::Result<T> {
        let remaining = self.remaining.get();
        if remaining.is_zero() {
            return Err(mlua::Error::runtime(
                "script exceeded 50 ms execution limit",
            ));
        }
        let began = BUDGET_CLOCK();
        self.arm(began, remaining);
        let result = call();
        let spent = Duration::from_nanos(BUDGET_CLOCK().saturating_sub(began));
        self.remaining.set(remaining.saturating_sub(spent));
        if result.is_ok() && spent >= remaining {
            Err(mlua::Error::runtime(
                "script exceeded 50 ms execution limit",
            ))
        } else {
            result
        }
    }
    /// B0577: a full collection of the behaviour VM; the bytes both VMs hold after it. The action
    /// VM needs none: a successful action ends with two (`reset_action`), a failed one drops it.
    pub fn collect_garbage(&self) -> usize {
        let _ = self.lua.gc_collect();
        self.memory_bytes()
    }
    pub fn memory_bytes(&self) -> usize {
        self.lua.used_memory()
            + self
                .action_vm
                .borrow()
                .as_ref()
                .map_or(0, |action| action.lua.used_memory())
    }
    pub fn binding_count(&self) -> usize {
        self.cache.borrow().len()
    }
    pub fn error(&self, message: impl ToString) -> Diagnostic {
        Diagnostic::new(&self.path, 1, 1, message)
    }
    pub fn schema(&self) -> Result<BTreeMap<String, Value>, Diagnostic> {
        self.lua
            .from_value_with(
                self.exports
                    .get("stores")
                    .map_err(|e| lua_error(&self.path, e))?,
                mlua::serde::DeserializeOptions::new().encode_empty_tables_as_array(true),
            )
            .map_err(|e| lua_error(&self.path, e))
    }
    pub fn validate_action(&self, name: &str) -> Result<(), Diagnostic> {
        if [
            "notifications.details",
            "notifications.card",
            "notifications.dismiss",
            "notifications.forget",
            "notifications.action",
            "notifications.dnd",
            "notifications.clear",
            "notifications.clear_popups",
            "notifications.osd",
            // Host-handled dashboard control (any page may bind it once the daemon advertises it).
            "dashboard.do",
            "services.audio",
            "services.audio.volume",
            "services.tray",
            "services.menu",
            "services.menu.open",
            "services.menu.back",
            "services.tray.secondary",
            "bar.title",
            "view.open",
            "status.pill.open",
            "backend.workspace.switch",
            "backend.window.focus",
            "backend.window.close",
            "backend.windowTrash",
            "backend.scratchpad",
            "backend.windowCapture",
            "backend.monitorMirroring",
        ]
        .contains(&name)
        {
            return Ok(());
        }

        let actions: Table = self
            .exports
            .get("actions")
            .map_err(|e| lua_error(&self.path, e))?;
        self.bounded(|| actions.get::<Function>(name))
            .map(|_| ())
            .map_err(|e| lua_error(&self.path, e))
    }
    pub fn action(&self, name: &str, stores: &Stores, arg: Value) -> Result<Stores, Diagnostic> {
        // Failed actions discard their candidate VM so hidden state rolls back.
        let pooled = self.action_vm.borrow_mut().take();
        let reused = pooled.is_some();
        let mut candidate = match pooled {
            Some(candidate) => *candidate,
            None => Self::load_action(&self.source, &self.path)?,
        };
        if reused {
            candidate.prepare_action(&self.source)?;
        }
        let result = candidate.execute_action(name, stores, arg);
        let reusable = result.is_ok()
            && !candidate
                .action_taint
                .as_ref()
                .is_some_and(|tainted| tainted.get());
        if reusable && candidate.reset_action().is_ok() {
            candidate.source = Vec::new();
            *self.action_vm.borrow_mut() = Some(Box::new(candidate));
        }
        bead_core::profile::mark("luau_handler_ready");
        result
    }
    fn prepare_action(&mut self, source: &[u8]) -> Result<(), Diagnostic> {
        self.arm(BUDGET_CLOCK(), Duration::from_millis(50));
        let tainted = Rc::new(Cell::new(false));
        let name = self.path.to_string_lossy();
        let exports = behavior_exports(
            &self.lua,
            source,
            &name,
            Some(tainted.clone()),
            &self.builtin_require,
            &self.builtin_math,
        )
        .map_err(|e| lua_error(&self.path, e))?;
        self.exports = exports;
        self.action_taint = Some(tainted);
        Ok(())
    }
    fn reset_action(&mut self) -> mlua::Result<()> {
        self.exports = self.lua.create_table()?;
        self.action_taint = None;
        self.lua.sandbox(false)?;
        let globals = self.lua.globals();
        globals.set("require", self.builtin_require.clone())?;
        self.builtin_math
            .set("random", self.builtin_random.clone())?;
        self.builtin_math
            .set("randomseed", self.builtin_randomseed.clone())?;
        globals.set("tr", mlua::Value::Nil)?;
        globals.set("copy_value", mlua::Value::Nil)?;
        // A second full cycle also frees objects released by callback finalizers.
        self.lua.gc_collect()?;
        self.lua.gc_collect()
    }
    fn execute_action(
        &self,
        name: &str,
        stores: &Stores,
        arg: Value,
    ) -> Result<Stores, Diagnostic> {
        self.begin();
        let actions: Table = self
            .exports
            .get("actions")
            .map_err(|e| lua_error(&self.path, e))?;
        let action: Function = actions.get(name).map_err(|e| lua_error(&self.path, e))?;
        let table = self
            .lua
            .create_table()
            .map_err(|e| lua_error(&self.path, e))?;
        // B0566: a store converts into `table` on its first read or write, so only the stores an
        // action touches go to Luau and back. `for k, v in stores` converts them all; `pairs`,
        // `next` and `rawget` ignore metatables in Luau and see only touched stores.
        let touched = RefCell::new(std::collections::BTreeSet::new());
        let load = |lua: &Lua, t: &Table, id: &str| -> mlua::Result<mlua::Value> {
            match stores.values().get_key_value(id) {
                Some((id, value)) if touched.borrow_mut().insert(id.as_str()) => {
                    let value = value_to_lua(lua, value)?;
                    t.raw_set(id.as_str(), &value)?;
                    Ok(value)
                }
                _ => Ok(mlua::Value::Nil),
            }
        };
        let called = self.lua.scope(|scope| {
            let index = scope.create_function(|lua, (t, key): (Table, mlua::Value)| {
                let id = key.as_string().and_then(|id| id.to_str().ok());
                id.map_or(Ok(mlua::Value::Nil), |id| load(lua, &t, &id))
            })?;
            let write = scope.create_function(
                |_, (t, key, value): (Table, mlua::Value, mlua::Value)| {
                    if let Some(id) = key.as_string().and_then(|id| id.to_str().ok())
                        && let Some((id, _)) = stores.values().get_key_value(&*id)
                    {
                        touched.borrow_mut().insert(id.as_str());
                    }
                    t.raw_set(key, value)
                },
            )?;
            let iter = scope.create_function(|lua, t: Table| {
                for id in stores.values().keys() {
                    load(lua, &t, id)?;
                }
                Ok((lua.globals().get::<Function>("next")?, t))
            })?;
            let meta = self.lua.create_table()?;
            meta.raw_set("__index", index)?;
            meta.raw_set("__newindex", write)?;
            meta.raw_set("__iter", iter)?;
            table.set_metatable(Some(meta))?;
            self.bounded(|| action.call::<()>((table.clone(), value_to_lua(&self.lua, &arg)?)))
        });
        called.map_err(|e| lua_error(&self.path, e))?;
        // Decode the outer list using its durable schema. Inferring the entire
        // untagged Value tree as JSON would turn opaque empty objects into arrays.
        let mut changes = BTreeMap::new();
        for pair in table.pairs::<String, mlua::Value>() {
            let (id, value) = pair.map_err(|e| lua_error(&self.path, e))?;
            #[cfg(test)]
            ACTION_DECODES.set(ACTION_DECODES.get() + 1);
            let parsed = if matches!(stores.get(&id), Some(Value::List(_))) {
                let items = self
                    .lua
                    .from_value_with::<Vec<serde_json::Value>>(
                        value,
                        mlua::serde::DeserializeOptions::new().encode_empty_tables_as_array(false),
                    )
                    .map_err(|e| lua_error(&self.path, e))?;
                Value::list(items)
            } else {
                self.lua
                    .from_value(value)
                    .map_err(|e| lua_error(&self.path, e))?
            };
            changes.insert(id, parsed);
        }
        // Untouched stores are as given; a touched one missing from `table` was removed.
        let touched = touched.into_inner();
        if changes.keys().any(|id| stores.get(id).is_none())
            || touched.iter().any(|id| !changes.contains_key(*id))
        {
            return Err(self.error("actions cannot create or remove durable stores"));
        }
        for (id, value) in &changes {
            // B0572: `bead.reveal` is the one `bead.` store an action may write.
            if id.starts_with("bead.")
                && id != "bead.reveal"
                && !same_after_lua(stores.get(id), value)
            {
                return Err(self.error(format!("{id} is Rust-owned and read-only to actions")));
            }
        }
        // Unchanged values are already validated durable state; they keep their own numbers.
        changes.retain(|id, value| !same_after_lua(stores.get(id), value));
        let mut next = stores.clone();
        next.commit(changes).map_err(|e| self.error(e))?;
        Ok(next)
    }
    pub fn validate_computed(&self, stores: &Stores) -> Result<(), Diagnostic> {
        self.begin();
        let computed: Table = self
            .exports
            .get("computed")
            .map_err(|e| lua_error(&self.path, e))?;
        for pair in computed.pairs::<String, Function>() {
            let (name, _) = pair.map_err(|e| lua_error(&self.path, e))?;
            self.resolve(&name, stores)?;
        }
        Ok(())
    }
    /// Visit the stores `name` reads: itself, or the inputs of its cached computed value. False
    /// when they are unknown: a computed value too big for its cache keeps no reads (B0583).
    pub(super) fn store_reads(
        &self,
        name: &str,
        stores: &Stores,
        mut read: impl FnMut(&str),
    ) -> bool {
        if stores.get(name).is_some() {
            read(name);
            return true;
        }
        if let Some(cached) = self.cache.borrow().get(name) {
            cached.reads.keys().for_each(|id| read(id));
            return true;
        }
        false
    }
    pub fn resolve(&self, name: &str, stores: &Stores) -> Result<Value, Diagnostic> {
        if let Some(value) = stores.get(name) {
            return Ok(value.clone());
        }
        if let Some(cached) = self.cache.borrow().get(name)
            && cached.reads.iter().all(|(id, version)| {
                stores.version(id) == Some(version.0) && stores.get(id) == Some(&version.1)
            })
        {
            return Ok(cached.value.clone());
        }
        // Neither a store nor a computed value: fail as `evaluate` would, without a span or Lua.
        // Raw lookups on a plain table: a metatable could run Luau outside `bounded`.
        if let Ok(computed) = self.exports.raw_get::<Table>("computed")
            && computed.metatable().is_none()
            && computed.raw_get::<Function>(name).is_err()
        {
            return Err(lua_error(
                &self.path,
                mlua::Error::runtime(format!("unknown binding {name}")),
            ));
        }
        #[cfg(test)]
        COMPUTED_SLOW.set(COMPUTED_SLOW.get() + 1);
        let _profile = bead_core::profile::Span::new("computed");
        let reads = Rc::new(RefCell::new(BTreeMap::new()));
        let value = self
            .bounded(|| {
                evaluate(
                    &self.lua,
                    &self.exports,
                    stores,
                    name,
                    Rc::new(RefCell::new(Vec::new())),
                    reads.clone(),
                )
            })
            .map_err(|e| lua_error(&self.path, e))?;
        let bytes = name.len()
            + 128
            + bead_core::cache::value_bytes(&value)
            + reads
                .borrow()
                .iter()
                .map(|(k, (_, v))| k.capacity() + 64 + bead_core::cache::value_bytes(v))
                .sum::<usize>();
        let _ = self.cache.borrow_mut().insert(
            name.into(),
            Cached {
                value: value.clone(),
                reads: reads.take(),
            },
            bytes,
        );
        Ok(value)
    }
}
fn evaluate(
    lua: &Lua,
    exports: &Table,
    stores: &Stores,
    name: &str,
    stack: Rc<RefCell<Vec<String>>>,
    reads: Rc<RefCell<BTreeMap<String, (u64, Value)>>>,
) -> mlua::Result<Value> {
    if let Some(value) = stores.get(name) {
        let mut reads = reads.borrow_mut();
        if !reads.contains_key(name) {
            reads.insert(
                name.into(),
                (stores.version(name).unwrap_or(0), value.clone()),
            );
        }
        return Ok(value.clone());
    }
    if stack.borrow().len() >= 32 || stack.borrow().iter().any(|id| id == name) {
        return Err(mlua::Error::runtime(format!(
            "binding cycle/depth at {name}"
        )));
    }
    let computed: Table = exports.get("computed")?;
    let function: Function = computed
        .get(name)
        .map_err(|_| mlua::Error::runtime(format!("unknown binding {name}")))?;
    stack.borrow_mut().push(name.into());
    let proxy = lua.create_table()?;
    let meta = lua.create_table()?;
    let (exports, stores, child_stack, child_reads) = (
        exports.clone(),
        stores.clone(),
        stack.clone(),
        reads.clone(),
    );
    meta.set(
        "__index",
        lua.create_function(move |lua, (_, key): (Table, String)| {
            let value = evaluate(
                lua,
                &exports,
                &stores,
                &key,
                child_stack.clone(),
                child_reads.clone(),
            )?;
            value_to_lua(lua, &value)
        })?,
    )?;
    meta.set(
        "__newindex",
        lua.create_function(
            |_, (_, _, _): (Table, mlua::Value, mlua::Value)| -> mlua::Result<()> {
                Err(mlua::Error::runtime("bindings cannot mutate state"))
            },
        )?,
    )?;
    proxy.set_metatable(Some(meta))?;
    let result = function.call::<mlua::Value>(proxy).and_then(|value| {
        lua.from_value_with(
            value,
            mlua::serde::DeserializeOptions::new().encode_empty_tables_as_array(true),
        )
    });
    stack.borrow_mut().pop();
    result
}
#[cfg(test)]
thread_local! {
    static COMPUTED_SLOW: Cell<usize> = const { Cell::new(0) };
    static ACTION_DECODES: Cell<usize> = const { Cell::new(0) };
    /// The computed-value cache budget of scripts this thread loads (B0583).
    pub(super) static COMPUTED_BUDGET: Cell<usize> = const { Cell::new(8 * bead_core::cache::MIB) };
}
fn lua_error(path: &Path, error: mlua::Error) -> Diagnostic {
    let message = error.to_string();
    let marker = format!("{}:", path.to_string_lossy());
    let line = message
        .split(&marker)
        .nth(1)
        .and_then(|rest| rest.split(':').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    Diagnostic::new(path, line, 1, message)
}

#[cfg(test)]
mod budget_tests {
    use super::*;
    #[test]
    fn an_undefined_binding_fails_fast_without_a_computed_evaluation() {
        let script = Script::load(
            b"return {stores={s=1},actions={},computed={answer=function(_) return 42 end}}",
            Path::new("fast.luau"),
        )
        .unwrap();
        let stores = script.schema().unwrap();
        let mut live = Stores::default();
        live = live.reconcile(&stores).unwrap();
        script.begin();
        COMPUTED_SLOW.set(0);
        let first = script.resolve("missing", &live).unwrap_err();
        assert_eq!(first.message, "runtime error: unknown binding missing");
        for _ in 0..5 {
            let again = script.resolve("missing", &live).unwrap_err();
            assert_eq!(format!("{again:?}"), format!("{first:?}"));
        }
        println!("SLOW_UNKNOWN {}", COMPUTED_SLOW.get());
        assert_eq!(COMPUTED_SLOW.get(), 0);
        assert_eq!(script.resolve("s", &live).unwrap(), Value::Number(1.));
        assert_eq!(COMPUTED_SLOW.get(), 0);
        for _ in 0..3 {
            assert_eq!(script.resolve("answer", &live).unwrap(), Value::Number(42.));
        }
        assert_eq!(COMPUTED_SLOW.get(), 1);
        // A metatable on `computed` may define names lazily: that stays on the slow path.
        let lazy = Script::load(
            b"return {stores={},actions={},computed=setmetatable({}, {__index=function(_, k) if k=='dyn' then return function(_) return 7 end end end})}",
            Path::new("lazy.luau"),
        )
        .unwrap();
        lazy.begin();
        COMPUTED_SLOW.set(0);
        assert_eq!(
            lazy.resolve("dyn", &Stores::default()).unwrap(),
            Value::Number(7.)
        );
        assert_eq!(COMPUTED_SLOW.get(), 1);
    }
    #[test]
    fn native_work_between_bindings_does_not_consume_luau_allowance() {
        let script = Script::load(
            b"return {stores={},actions={},computed={answer=function(_) return 42 end}}",
            Path::new("budget.luau"),
        )
        .unwrap();
        script.begin();
        std::thread::sleep(Duration::from_millis(70));
        assert_eq!(
            script.resolve("answer", &Stores::default()).unwrap(),
            Value::Number(42.)
        );
    }
    #[test]
    fn behavior_imports_share_pure_widget_modules_without_exposing_view_modules() {
        let script = Script::load(
            br#"local geometry=require("bead.widgets.drag-geometry")
assert(geometry==require("bead.widgets.drag-geometry"))
local slot=geometry.desktop_landing({},2,3,4,5,100,100,8)
return {stores={x=slot.x,y=slot.y},actions={},computed={}}"#,
            Path::new("behavior.luau"),
        )
        .unwrap();
        assert_eq!(script.schema().unwrap().get("x"), Some(&Value::Number(2.)));
        assert_eq!(script.schema().unwrap().get("y"), Some(&Value::Number(3.)));
        assert!(
            Script::load(
                br#"require("bead.widgets.measure"); return {stores={},actions={},computed={}}"#,
                Path::new("behavior.luau"),
            )
            .is_err()
        );
    }

    #[test]
    fn calendar_module_builds_month_grids_in_behavior_scripts() {
        let script = Script::load(
            br#"local c=require("bead.widgets.calendar")
local function eq(a,b,what) assert(a==b,what..": "..tostring(a).." vs "..tostring(b)) end
-- weekday: 0 is Sunday
eq(c.weekday(2000,1,1),6,"2000-01-01") eq(c.weekday(2026,12,22),2,"2026-12-22")
eq(c.weekday(1900,3,1),4,"1900-03-01") eq(c.weekday(2100,2,28),0,"2100-02-28")
-- step
local function st(y,m,d) local a,b=c.step(y,m,d) return a*100+b end
eq(st(2026,12,1),202701,"+1 from Dec") eq(st(2026,1,-1),202512,"-1 from Jan")
eq(st(2026,12,25),202901,"+25") eq(st(2026,3,-13),202502,"-13") eq(st(2026,5,0),202605,"0")
-- every month starts on every weekday under both first weekdays; always 42 cells, in-month days are 1..n in order
local seen={}
for y=2026,2028 do for m=1,12 do for first=0,1 do
    local g=c.grid(y,m,first,"")
    eq(#g,42,"cells") eq((c.weekday(y,m,1)-first)%7,(function() for i,x in g do if x.in_month then return i-1 end end end)(),"lead")
    local n=0 for _,x in g do if x.in_month then n+=1 eq(x.day,n,"order") end eq(x.is_today,false,"no today") end
    seen[first.."/"..c.weekday(y,m,1)]=true
    local days={31,28,31,30,31,30,31,31,30,31,30,31} days[2]=(y==2028) and 29 or 28
    eq(n,days[m],"days in month")
end end end
local n=0 for _ in seen do n+=1 end eq(n,14,"each start weekday under both first weekdays")
-- leap February 2028 (Tuesday 1st): Sunday-first leads 2, Monday-first leads 1; 29th is in month, 30th is not
local g=c.grid(2028,2,0,"") eq(g[3].day,1,"leap start") eq(g[31].day,29,"29th") eq(g[31].in_month,true,"29 in") eq(g[32].day,1,"March 1") eq(g[32].in_month,false,"March out")
eq(g[1].day,30,"Jan 30") eq(g[1].in_month,false,"Jan out") eq(g[1].month,1,"Jan month")
eq(c.grid(2028,2,1,"")[2].day,1,"monday-first leap start")
-- a 6-row month: May 2026 starts Friday, so Sunday-first it spans six rows
local six=c.grid(2026,5,0,"") eq(six[1].day,26,"May 2026 starts Friday: leads Apr 26") eq(six[36].day,31,"May 31 in row 6") eq(six[36].in_month,true,"row 6")
-- today marks only its own in-month cell
local t=c.grid(2026,12,1,"2026-12-22") local marked=0
for i,x in t do if x.is_today then marked+=1 eq(x.day,22,"today day") eq(x.in_month,true,"today in") end end eq(marked,1,"one today")
-- the same date text on an out-of-month cell (Nov 30 shown in December) is never today
for _,x in c.grid(2026,12,1,"2026-11-30") do eq(x.is_today,false,"adjacent month today") end
return {stores={ok=true},actions={},computed={}}"#,
            Path::new("behavior.luau"),
        )
        .unwrap();
        assert_eq!(script.schema().unwrap().get("ok"), Some(&Value::Bool(true)));
    }

    fn napping(src: &str) -> Script {
        let script = Script::load(src.as_bytes(), Path::new("nap.luau")).unwrap();
        let nap = script
            .lua
            .create_function(|_, ms: u64| {
                std::thread::sleep(Duration::from_millis(ms));
                Ok(())
            })
            .unwrap();
        script.lua.globals().set("nap", nap).unwrap();
        script
    }
    const NAPS: &str = "return {stores={},actions={},computed={z=function(s) for i=1,s.k do nap(s.ms) end return 1 end}}";
    fn nap_run(k: f64, ms: f64) -> Result<Value, crate::Diagnostic> {
        let script = napping(NAPS);
        let stores = Stores::default()
            .reconcile(&BTreeMap::from([
                ("k".into(), Value::Number(k)),
                ("ms".into(), Value::Number(ms)),
            ]))
            .unwrap();
        script.begin();
        script.resolve("z", &stores)
    }

    #[test]
    fn cpu_budget_sleeping_does_not_spend_the_allowance() {
        nap_run(4., 20.).unwrap();
        let script = napping(NAPS);
        script.begin();
        let r = script.bounded(|| {
            std::thread::sleep(Duration::from_millis(60));
            Ok(())
        });
        assert!(r.is_ok());
    }

    #[test]
    fn cpu_budget_still_stops_a_cpu_burn() {
        let script = Script::load(
            b"return {stores={},actions={},computed={z=function(s) while true do end end}}",
            Path::new("burn.luau"),
        )
        .unwrap();
        let stores = Stores::default().reconcile(&BTreeMap::new()).unwrap();
        script.begin();
        let e = script.resolve("z", &stores).unwrap_err();
        assert!(e.message.contains("script exceeded 50 ms execution limit"));
    }

    #[test]
    fn cpu_budget_wall_backstop_stops_a_hang() {
        let began = Instant::now();
        let e = nap_run(2000., 1.).unwrap_err();
        assert!(e.message.contains("script exceeded 50 ms execution limit"));
        assert!(began.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn separate_small_evaluations_share_the_same_fifty_millisecond_allowance() {
        let script=Script::load(b"return {stores={},actions={},computed={answer=function(s) local n=s.n; for i=1,10000 do n+=i end; return n end}}",Path::new("budget.luau")).unwrap();
        let mut stores = Stores::default()
            .reconcile(&BTreeMap::from([("n".into(), Value::Number(0.))]))
            .unwrap();
        script.begin();
        let mut exhausted = false;
        for i in 1..10000 {
            stores
                .commit(BTreeMap::from([("n".into(), Value::Number(f64::from(i)))]))
                .unwrap();
            if let Err(e) = script.resolve("answer", &stores) {
                assert!(e.message.contains("50 ms"));
                exhausted = true;
                break;
            }
        }
        assert!(
            exhausted,
            "per-call deadline resets must not evade the cumulative budget"
        );
    }
}

#[cfg(test)]
mod action_isolation_tests {
    use super::*;

    #[test]
    fn actions_start_with_fresh_module_and_sandbox_globals_after_success_or_failure() {
        let script = Script::load(
            br#"
                local hidden = 0
                return {
                    stores = { value = 0 },
                    actions = {
                        mutate = function(stores)
                            hidden += 1
                            leaked = (leaked or 0) + 1
                            stores.value = hidden + leaked
                        end,
                        fail = function(stores)
                            hidden += 1
                            leaked = (leaked or 0) + 1
                            stores.value = 99
                            error("discard this action VM")
                        end,
                    },
                    computed = {},
                }
            "#,
            Path::new("action-isolation.luau"),
        )
        .unwrap();
        let stores = Stores::default()
            .reconcile(&script.schema().unwrap())
            .unwrap();

        assert_eq!(
            script
                .action("mutate", &stores, Value::Bool(true))
                .unwrap()
                .get("value"),
            Some(&Value::Number(2.))
        );
        assert!(script.action("fail", &stores, Value::Bool(true)).is_err());
        assert!(script.action_vm.borrow().is_none());
        assert_eq!(
            script
                .action("mutate", &stores, Value::Bool(true))
                .unwrap()
                .get("value"),
            Some(&Value::Number(2.))
        );
        assert!(script.action_vm.borrow().is_some());
        std::thread::sleep(Duration::from_millis(70));
        assert_eq!(
            script
                .action("mutate", &stores, Value::Bool(true))
                .unwrap()
                .get("value"),
            Some(&Value::Number(2.))
        );
    }

    #[test]
    fn whole_floats_in_a_rust_owned_list_survive_an_action_that_does_not_touch_it() {
        let script = Script::load(
            br#"
                return {
                    stores = { value = 0 },
                    actions = {
                        touch = function(stores) stores.value = 1 end,
                        poke = function(stores) stores["bead.host.cells"] = {} end,
                    },
                    computed = {},
                }
            "#,
            Path::new("whole-floats.luau"),
        )
        .unwrap();
        let mut schema = script.schema().unwrap();
        schema.insert("bead.host.cells".into(), Value::list(Vec::new()));
        let mut stores = Stores::default().reconcile(&schema).unwrap();
        // Luau hands 0.0 and 1.0 back as 0 and 1 (B0393: the luma grid's black and white cells).
        let cells = Value::list(vec![
            serde_json::json!({"luma": 0.0, "scale": 1.0, "count": 2}),
            serde_json::json!({"luma": 0.5, "wide": 9_007_199_254_740_993_u64}),
        ]);
        stores
            .commit(BTreeMap::from([("bead.host.cells".into(), cells.clone())]))
            .unwrap();
        let next = script.action("touch", &stores, Value::Bool(true)).unwrap();
        assert_eq!(next.get("value"), Some(&Value::Number(1.)));
        // Untouched, the host list keeps its own numbers, floats included.
        assert_eq!(next.get("bead.host.cells"), Some(&cells));
        assert_eq!(
            next.version("bead.host.cells"),
            stores.version("bead.host.cells")
        );
        // A real write to it is still refused.
        let refused = script
            .action("poke", &stores, Value::Bool(true))
            .unwrap_err();
        assert!(refused.message.contains("bead.host.cells is Rust-owned"));
    }

    #[test]
    fn separately_loaded_plugins_do_not_share_action_globals() {
        let source = br#"local hidden=0; return {stores={value=0},actions={mutate=function(s) hidden+=1; leaked=(leaked or 0)+1; s.value=hidden+leaked end},computed={}}"#;
        let first = Script::load(source, Path::new("first.luau")).unwrap();
        let second = Script::load(source, Path::new("second.luau")).unwrap();
        let stores = Stores::default()
            .reconcile(&first.schema().unwrap())
            .unwrap();

        assert_eq!(
            first
                .action("mutate", &stores, Value::Bool(true))
                .unwrap()
                .get("value"),
            Some(&Value::Number(2.))
        );
        assert_eq!(
            second
                .action("mutate", &stores, Value::Bool(true))
                .unwrap()
                .get("value"),
            Some(&Value::Number(2.))
        );
    }

    #[test]
    fn successful_actions_do_not_retain_embedded_module_tables() {
        let script = Script::load(
            br#"local module=require("bead.widgets.drag-geometry"); return {
                stores={value=0}, actions={mutate=function(s)
                    module.counter=(module.counter or 0)+1
                    module.payload=string.rep("x",5*1024*1024)
                    s.value=module.counter
                end}, computed={}
            }"#,
            Path::new("module-isolation.luau"),
        )
        .unwrap();
        let stores = Stores::default()
            .reconcile(&script.schema().unwrap())
            .unwrap();

        let initial_memory = script.memory_bytes();
        for _ in 0..2 {
            assert_eq!(
                script
                    .action("mutate", &stores, Value::Bool(true))
                    .unwrap()
                    .get("value"),
                Some(&Value::Number(1.))
            );
            assert!(script.memory_bytes() < initial_memory + bead_core::cache::MIB);
        }
    }

    #[test]
    fn fallback_require_and_caught_rng_calls_discard_the_action_vm() {
        let script = Script::load(
            br#"return {stores={value=0},actions={
                fallback=function(s) pcall(require,"b0254_missing_module") end,
                random=function(s) math.randomseed(123); math.random() end,
                random_caught=function(s) pcall(math.randomseed,123); pcall(math.random) end
            },computed={}}"#,
            Path::new("tainted-action.luau"),
        )
        .unwrap();
        let stores = Stores::default()
            .reconcile(&script.schema().unwrap())
            .unwrap();

        script
            .action("fallback", &stores, Value::Bool(true))
            .unwrap();
        assert!(script.action_vm.borrow().is_none());
        script.action("random", &stores, Value::Bool(true)).unwrap();
        assert!(script.action_vm.borrow().is_none());
        script
            .action("random_caught", &stores, Value::Bool(true))
            .unwrap();
        assert!(script.action_vm.borrow().is_none());
    }

    #[test]
    fn action_time_and_memory_failures_discard_a_warmed_vm() {
        let script = Script::load(
            br#"return {stores={value=0},actions={
                noop=function(s) end,
                memory=function(s) s.value=string.rep("x",16777216) end,
                timeout=function(s) while true do end end
            },computed={}}"#,
            Path::new("action-limits.luau"),
        )
        .unwrap();
        let stores = Stores::default()
            .reconcile(&script.schema().unwrap())
            .unwrap();

        script.action("noop", &stores, Value::Bool(true)).unwrap();
        assert!(script.action_vm.borrow().is_some());
        let memory_error = script
            .action("memory", &stores, Value::Bool(true))
            .unwrap_err();
        assert!(memory_error.message.to_lowercase().contains("memory"));
        assert!(script.action_vm.borrow().is_none());
        script.action("noop", &stores, Value::Bool(true)).unwrap();
        assert!(script.action_vm.borrow().is_some());
        let timeout_error = script
            .action("timeout", &stores, Value::Bool(true))
            .unwrap_err();
        assert!(timeout_error.message.contains("50 ms"));
        assert!(script.action_vm.borrow().is_none());
        script.action("noop", &stores, Value::Bool(true)).unwrap();
        assert!(script.action_vm.borrow().is_some());
        let warmed = script.memory_bytes();
        for _ in 0..100 {
            script.action("noop", &stores, Value::Bool(true)).unwrap();
        }
        assert!(script.memory_bytes() <= warmed + 4096);
        assert!(script.memory_bytes() <= 16 * bead_core::cache::MIB);
    }

    // B0566: three scalar stores and two lists, one of them Rust-owned.
    fn lazy() -> (Script, Stores) {
        use serde_json::json;
        let script = Script::load(
            br##"return {stores={a=0, c="x", out=""}, computed={}, actions={
                bump=function(s) s.a = s.a + 1 end,
                poke=function(s) s.list[1].x = 5 end,
                scan=function(s)
                    s.a = 7
                    local seen = {}
                    for k, v in s do
                        table.insert(seen, k .. "=" .. (type(v) == "table" and "#" .. #v or tostring(v)))
                    end
                    table.sort(seen)
                    s.out = table.concat(seen, ",")
                end,
                create=function(s) s.extra = 1 end,
                remove=function(s) s.c = nil end,
                remove_read=function(s) local _ = s.c; s.c = nil end,
                churn=function(s) s.extra = 1; s.extra = nil; s.c = nil; s.c = "y" end,
                host=function(s) s["bead.host.cells"][1].x = 9 end,
                host_same=function(s) s["bead.host.cells"] = s["bead.host.cells"] end,
            }}"##,
            Path::new("lazy.luau"),
        )
        .unwrap();
        let cells = Value::list(vec![json!({"x": 1}), json!({"x": 2})]);
        let mut schema = script.schema().unwrap();
        schema.insert("list".into(), cells.clone());
        schema.insert("bead.host.cells".into(), cells);
        (script, Stores::default().reconcile(&schema).unwrap())
    }

    fn run(script: &Script, stores: &Stores, name: &str) -> Result<Stores, crate::Diagnostic> {
        script.action(name, stores, Value::Bool(true))
    }

    #[test]
    fn lazy_action_decodes_only_the_store_it_touches() {
        let (script, stores) = lazy();
        ACTION_DECODES.set(0);
        let next = run(&script, &stores, "bump").unwrap();
        assert_eq!(ACTION_DECODES.get(), 1, "only `a` was decoded");
        assert_eq!(next.get("a"), Some(&Value::Number(1.)));
        for id in ["c", "out", "list", "bead.host.cells"] {
            assert_eq!(next.version(id), stores.version(id), "{id}");
        }
    }

    #[test]
    fn lazy_action_commits_in_place_mutation_of_a_read_list() {
        use serde_json::json;
        let (script, stores) = lazy();
        let next = run(&script, &stores, "poke").unwrap();
        let poked = Value::list(vec![json!({"x": 5}), json!({"x": 2})]);
        assert_eq!(next.get("list"), Some(&poked));
        assert_ne!(next.version("list"), stores.version("list"));
    }

    #[test]
    fn lazy_action_iteration_sees_every_store_with_its_value() {
        let (script, stores) = lazy();
        let next = run(&script, &stores, "scan").unwrap();
        let seen = "a=7,bead.host.cells=#2,c=x,list=#2,out=";
        assert_eq!(next.get("out"), Some(&Value::Text(seen.into())));
        for id in ["c", "list", "bead.host.cells"] {
            assert_eq!(next.version(id), stores.version(id), "{id}");
        }
    }

    #[test]
    fn lazy_action_creating_or_removing_a_store_errors_as_before() {
        let (script, stores) = lazy();
        let want = "lazy.luau:1:1: actions cannot create or remove durable stores";
        for name in ["create", "remove", "remove_read"] {
            let error = run(&script, &stores, name).unwrap_err();
            assert_eq!(error.to_string(), want, "{name}");
        }
        // Gone again, or back, before the action returns: nothing was created or removed.
        let next = run(&script, &stores, "churn").unwrap();
        assert_eq!(next.get("c"), Some(&Value::Text("y".into())));
    }

    #[test]
    fn lazy_action_writing_a_rust_owned_store_errors_as_before() {
        let (script, stores) = lazy();
        let want = "lazy.luau:1:1: bead.host.cells is Rust-owned and read-only to actions";
        let error = run(&script, &stores, "host").unwrap_err();
        assert_eq!(error.to_string(), want);
        // Written back unchanged, it is not a write.
        let next = run(&script, &stores, "host_same").unwrap();
        let id = "bead.host.cells";
        assert_eq!(next.version(id), stores.version(id));
    }
}

#[cfg(test)]
mod bound_cache_tests {
    use super::*;
    fn list(n: usize) -> Value {
        Value::list(
            (0..n)
                .map(|i| serde_json::json!({"id": i, "tags": ["a"]}))
                .collect(),
        )
    }
    #[test]
    fn same_list_shares_one_frozen_table_and_cache_stays_bounded() {
        let (lua, cache) = (Lua::new(), BoundCache::default());
        cache.begin_build();
        let value = list(3);
        let (a, b) = (
            cache.value(&lua, &value).unwrap(),
            cache.value(&lua, &value.clone()).unwrap(),
        );
        assert_eq!(a.to_pointer(), b.to_pointer());
        assert_ne!(
            a.to_pointer(),
            cache.value(&lua, &list(3)).unwrap().to_pointer()
        );
        lua.globals().set("t", a).unwrap();
        for write in ["t[1].id = 9", "t[1].tags[1] = 'x'", "table.insert(t, 1)"] {
            let error = lua.load(write).exec().unwrap_err().to_string();
            assert!(error.contains("readonly"), "{write}: {error}");
        }
        for n in 0..200 {
            cache.begin_build();
            cache.value(&lua, &list(n % 7 + 1)).unwrap();
        }
        assert!(cache.entries.borrow().len() <= 2);
    }
}
