// SPDX-License-Identifier: MIT
//! Syntax boundary. Other frontends return the same format-independent view IR.
use crate::{
    Diagnostic,
    layout::{RawNode, Widget},
};
use bead_core::Value;
use mlua::{Function, IntoLuaMulti, Lua, LuaSerdeExt, Table, VmState};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
#[cfg(test)]
thread_local! {
    static BUILD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EVAL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_build_calls() {
    BUILD_CALLS.set(0);
}

#[cfg(test)]
pub(super) fn build_calls() -> usize {
    BUILD_CALLS.get()
}
#[cfg(test)]
pub(super) fn reset_eval_calls() {
    EVAL_CALLS.set(0);
}
#[cfg(test)]
pub(super) fn eval_calls() -> usize {
    EVAL_CALLS.get()
}
pub type Sources = BTreeMap<PathBuf, Vec<u8>>;
pub type Resolve<'a> = dyn Fn(&str) -> Result<Value, Diagnostic> + 'a;

/// B0202: Luau bytecode keyed by the source text, shared by every generation, session and
/// script in the process. Reopening a panel builds a new `Session` (a new generation), which
/// used to compile every module of its bundle again, twice (validation and markup). The key is
/// two independent 64-bit SipHash digests plus the length; compiler options are fixed.
type BytecodeKey = (u64, u64, usize);
static BYTECODE: Mutex<Option<bead_core::cache::Lru<BytecodeKey, Arc<[u8]>>>> = Mutex::new(None);
#[cfg(test)]
thread_local! {
    static COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn compiles() -> usize {
    COMPILES.get()
}

/// Bytecode for `source`, compiled once per distinct source text (default compiler options,
/// the same as `Lua::load` of text).
pub(crate) fn bytecode(source: &[u8]) -> mlua::Result<Arc<[u8]>> {
    use std::hash::{Hash, Hasher};
    let digest = |salt: u64| {
        let mut hasher = std::hash::DefaultHasher::new();
        salt.hash(&mut hasher);
        source.hash(&mut hasher);
        hasher.finish()
    };
    let key = (digest(0), digest(0x9e37_79b9_7f4a_7c15), source.len());
    let mut slot = BYTECODE.lock().unwrap_or_else(|p| p.into_inner());
    let cache = slot.get_or_insert_with(|| {
        bead_core::cache::Lru::new("markup-bytecode", 4 * bead_core::cache::MIB)
    });
    if let Some(code) = cache.get(&key) {
        return Ok(code.clone());
    }
    #[cfg(test)]
    COMPILES.set(COMPILES.get() + 1);
    let code: Arc<[u8]> = mlua::chunk::Compiler::new().compile(source)?.into();
    // Over budget, the bytecode is still returned, just not kept.
    let _ = cache.insert(key, code.clone(), code.len() + 64);
    Ok(code)
}

/// B0561: the scope prefix of a `Repeat` row, `<id>.k<hex of the key bytes>.`, built in one String.
fn repeat_prefix(id: &str, key: &str) -> String {
    use std::fmt::Write;
    let mut prefix = String::with_capacity(id.len() + 3 + key.len() * 2);
    let _ = write!(prefix, "{id}.k");
    for b in key.bytes() {
        let _ = write!(prefix, "{b:02x}");
    }
    prefix.push('.');
    prefix
}

/// B0561: the first recorded read whose value now differs (named only, never the value).
fn first_changed_read<'a>(
    reads: &'a BTreeMap<String, Value>,
    resolve: &Resolve<'_>,
) -> Option<&'a str> {
    reads
        .iter()
        .find(|(name, value)| !resolve(name).is_ok_and(|next| next == **value))
        .map(|(name, _)| name.as_str())
}

/// Fixed embedded compiler inputs shared while at least one frontend is alive.
struct CompiledPrelude {
    kit: Vec<u8>,
    install: Vec<u8>,
    host: Vec<u8>,
    bridge: Vec<u8>,
    _charge: bead_core::cache::Charge,
}
static COMPILED_PRELUDE: Mutex<Weak<CompiledPrelude>> = Mutex::new(Weak::new());

fn compiled_prelude(
    compiler: &mlua::chunk::Compiler,
    entry: &Path,
) -> Result<Arc<CompiledPrelude>, Diagnostic> {
    let mut slot = COMPILED_PRELUDE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(prelude) = slot.upgrade() {
        return Ok(prelude);
    }
    let kit = compiler
        .compile(bead_kit::source())
        .map_err(|e| diagnostic(entry, e))?;
    let install = compiler
        .compile(allowed_chunk() + INSTALL)
        .map_err(|e| diagnostic(entry, e))?;
    let host = compiler
        .compile(include_str!("../assets/host.luau"))
        .map_err(|e| diagnostic(entry, e))?;
    let bridge = compiler.compile(BRIDGE).map_err(|e| diagnostic(entry, e))?;
    let bytes = kit.capacity() + install.capacity() + host.capacity() + bridge.capacity();
    let budget =
        bead_core::cache::Budget::new("compiled-markup-prelude", 8 * bead_core::cache::MIB);
    let charge = budget
        .reserve(bytes)
        .map_err(|e| Diagnostic::new(entry, 1, 1, e))?;
    let prelude = Arc::new(CompiledPrelude {
        kit,
        install,
        host,
        bridge,
        _charge: charge,
    });
    *slot = Arc::downgrade(&prelude);
    Ok(prelude)
}

/// B0629: INSTALL's first line builds the constructors' `allowed` table from
/// [`crate::layout::PROPERTIES`] in the compiled chunk, one table constructor instead of a Rust
/// call per name; the line numbers after it stay the same.
fn allowed_chunk() -> String {
    let mut chunk = String::from("local allowed = {");
    for name in crate::layout::PROPERTIES {
        chunk += &format!("[{name:?}]=true,");
    }
    chunk + "}"
}
/// B0629: a view tree straight into a [`RawNode`], read as `lua.from_value` reads it: pairs in the
/// same `lua_next` order, integral numbers as integers, a table with a length or the array marker
/// as an array, mlua's depth limit. Whatever the constructors never make (another field, a
/// non-UTF-8 string, a hole, a function, a table nested to the limit) gets serde's own reading.
fn raw_node(lua: &Lua, node: mlua::Value) -> mlua::Result<RawNode> {
    let direct = direct::node(lua, &node, 0);
    #[cfg(test)]
    direct::check(lua, &node, direct.as_ref());
    match direct {
        Some(raw) => Ok(raw),
        None => lua.from_value(node),
    }
}
mod direct {
    use super::{Lua, RawNode, Table, Widget};
    use crate::layout::Source;
    use mlua::{LuaSerdeExt, Value as V};
    use serde::Deserialize;
    use serde_json::Value as Json;

    /// mlua's serde recursion limit: a table with this many tables above it is an error.
    const DEPTH: usize = 128;

    fn table(value: &V, depth: usize) -> Option<&Table> {
        match value {
            V::Table(table) if depth < DEPTH => Some(table),
            _ => None,
        }
    }
    /// Every pair in `lua_next` order, the order serde reads; `None` once `f` refuses one.
    fn pairs(table: &Table, mut f: impl FnMut(V, V) -> Option<()>) -> Option<()> {
        let refused = || mlua::Error::runtime("");
        table
            .for_each(|key: V, value: V| f(key, value).ok_or_else(refused))
            .ok()
    }
    fn text(value: &V) -> Option<String> {
        match value {
            V::String(s) => Some(String::from(&*s.to_str().ok()?)),
            _ => None,
        }
    }
    pub(super) fn node(lua: &Lua, value: &V, depth: usize) -> Option<RawNode> {
        let (mut kind, mut props, mut children, mut source, mut scope) =
            (None, None, None, None, None);
        pairs(table(value, depth)?, |key, value| {
            let V::String(key) = key else { return None };
            match &*key.as_bytes() {
                b"kind" => kind = Some(widget(&value)?),
                b"props" => props = Some(map(lua, &value, depth + 1)?),
                b"children" => children = Some(nodes(lua, &value, depth + 1)?),
                b"source" => source = Some(source_of(&value, depth + 1)?),
                b"scope" => scope = Some(text(&value)?),
                _ => return None, // deny_unknown_fields
            }
            Some(())
        })?;
        Some(RawNode {
            kind: kind?,
            props: props?,
            children: children?,
            source: source?,
            scope,
        })
    }
    fn widget(value: &V) -> Option<Widget> {
        let V::String(name) = value else { return None };
        let name = name.to_str().ok()?;
        let name = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(&name);
        Widget::deserialize(name).ok()
    }
    fn map(lua: &Lua, value: &V, depth: usize) -> Option<rustc_hash::FxHashMap<String, Json>> {
        let mut props = rustc_hash::FxHashMap::default();
        pairs(table(value, depth)?, |key, value| {
            props.insert(text(&key)?, json(lua, value, depth + 1)?);
            Some(())
        })?;
        Some(props)
    }
    /// `t[1]`, `t[2]`, ... to the first nil: serde's sequence when no hole sits below `#t`.
    fn items<T>(table: &Table, mut item: impl FnMut(V) -> Option<T>) -> Option<Vec<T>> {
        let mut items = Vec::new();
        for value in table.sequence_values::<V>() {
            items.push(item(value.ok()?)?);
        }
        (items.len() >= table.raw_len()).then_some(items)
    }
    fn nodes(lua: &Lua, value: &V, depth: usize) -> Option<Vec<RawNode>> {
        items(table(value, depth)?, |child| node(lua, &child, depth + 1))
    }
    fn source_of(value: &V, depth: usize) -> Option<Source> {
        let (mut file, mut line) = (None, None);
        pairs(table(value, depth)?, |key, value| {
            let V::String(key) = key else { return None };
            match (&*key.as_bytes(), value) {
                (b"file", value) => file = Some(text(&value)?),
                (b"line", V::Integer(n)) => line = Some(usize::try_from(n).ok()?),
                _ => return None,
            }
            Some(())
        })?;
        Some(Source {
            file: file?,
            line: line?,
        })
    }
    fn json(lua: &Lua, value: V, depth: usize) -> Option<Json> {
        Some(match value {
            V::Nil => Json::Null,
            V::Boolean(on) => Json::Bool(on),
            V::Integer(n) => Json::Number(n.into()),
            V::Number(n) => serde_json::Number::from_f64(n).map_or(Json::Null, Json::Number),
            V::String(_) => Json::String(text(&value)?),
            V::Table(ref t) if depth < DEPTH => {
                let marked = || t.metatable().is_some_and(|m| m == lua.array_metatable());
                if t.raw_len() > 0 || marked() {
                    Json::Array(items(t, |item| json(lua, item, depth + 1))?)
                } else {
                    let mut object = serde_json::Map::new();
                    pairs(t, |key, value| {
                        object.insert(text(&key)?, json(lua, value, depth + 1)?);
                        Some(())
                    })?;
                    Json::Object(object)
                }
            }
            V::Table(_) => return None,
            // Userdata, vectors, buffers, functions: serde reads these leaves alone.
            other => lua.from_value(other).ok()?,
        })
    }
    #[cfg(test)]
    thread_local! {
        /// t3, when on: trees converted, trees serde reads that took its path, disagreements.
        pub(super) static CHECK: std::cell::RefCell<Option<(usize, usize, Vec<String>)>> =
            const { std::cell::RefCell::new(None) };
    }
    /// t3: `Ok(true)` when the direct tree was read and equals serde's (fields, map order and
    /// capacities), `Ok(false)` when serde's reading is used, `Err` when they differ.
    #[cfg(test)]
    pub(super) fn agrees(lua: &Lua, value: &V, direct: Option<&RawNode>) -> Result<bool, String> {
        let serde = lua.from_value::<RawNode>(value.clone());
        let bytes = crate::layout::raw_bytes;
        match (direct, &serde) {
            (None, _) => Ok(false),
            (Some(direct), Ok(serde))
                if format!("{direct:?}") == format!("{serde:?}")
                    && bytes(direct) == bytes(serde) =>
            {
                Ok(true)
            }
            (Some(direct), _) => Err(format!("direct {direct:?}\nserde {serde:?}")),
        }
    }
    #[cfg(test)]
    pub(super) fn check(lua: &Lua, value: &V, direct: Option<&RawNode>) {
        CHECK.with_borrow_mut(|check| {
            let Some((count, fallbacks, failures)) = check else {
                return;
            };
            *count += 1;
            match agrees(lua, value, direct) {
                Ok(false) if lua.from_value::<RawNode>(value.clone()).is_ok() => *fallbacks += 1,
                Ok(_) => {}
                Err(failure) => failures.push(failure),
            }
        });
    }
}
/// `ui.track`'s keys and values as (key, value) pairs; `Err` carries the Luau error message.
fn track_points(
    keys: &mlua::Value,
    values: &mlua::Value,
    spent: usize,
) -> Result<Vec<[f64; 2]>, String> {
    let numbers = |list: &mlua::Value, label: &str| {
        let table = match list {
            mlua::Value::Table(table) if (2..=128).contains(&table.raw_len()) => table,
            _ => return Err(format!("{label} must be an array of 2 to 128 numbers")),
        };
        (1..=table.raw_len())
            .map(|i| match table.raw_get::<mlua::Value>(i) {
                Ok(mlua::Value::Integer(n)) => Ok(n as f64),
                Ok(mlua::Value::Number(n)) if n.is_finite() => Ok(n),
                _ => Err(format!("{label} must be finite numbers")),
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let (keys, values) = (
        numbers(keys, "track keys")?,
        numbers(values, "track values")?,
    );
    if keys.len() != values.len() {
        return Err("track keys and values need the same length".into());
    }
    if keys.windows(2).any(|w| w[0] >= w[1]) {
        return Err("track keys must be strictly increasing".into());
    }
    if spent + keys.len() > crate::layout::TRACK_POINTS {
        return Err(format!(
            "a view's animation tracks carry more than {} points",
            crate::layout::TRACK_POINTS
        ));
    }
    Ok(keys.into_iter().zip(values).map(|(k, v)| [k, v]).collect())
}

/// What a cached build was proved against besides the stores' own values: the stores' snapshot,
/// the viewport and reduced motion (a bound motion snaps when it changes).
pub(super) type Stamp = (bead_core::Snapshot, (f32, f32), bool);
pub trait FrontEnd {
    fn build(
        &self,
        entry: &Path,
        resolve: &Resolve<'_>,
    ) -> Result<std::rc::Rc<RawNode>, Diagnostic>;
}
/// Long-lived callers (kit, modules, `require`) reach the current build's scoped
/// host callbacks through these stable functions. Exactly one Luau frame sits
/// between the caller and the callback; see [`source`].
const BRIDGE: &str = r#"
local host = ...
return function(name)
    return function(...) return host[name](...) end
end
"#;
/// Host callbacks that read the current build (stores, measurements, fragments).
const BRIDGED: [&str; 12] = [
    "__track",
    "pick",
    "text_width",
    "text_lines",
    "text_line_height",
    "preview_value",
    "resolve_for_check",
    "window_index",
    "memo",
    "model_count",
    "Repeat",
    "require",
];
const INSTALL: &str = r#"
return function(ui, constructors, arrayMarker)
    -- Nodes built so far; a module that builds nodes while loading is re-run per build.
    local built = 0
    ui.__built = function() return built end
    local function string_arg(value, label)
        if type(value) == "number" then return tostring(value) end
        if type(value) ~= "string" or utf8.len(value) == nil then error(label .. " must be a UTF-8 string", 3) end
        return value
    end
    local function number_arg(value, label)
        if type(value) == "number" then return value end
        local result = type(value) == "string" and tonumber(value) or nil
        if result == nil then error(label .. " must be a number", 3) end
        return result
    end
    local function amount(value, label)
        if type(value) == "table" and (value.__bind or value.__animate) then return value end
        return number_arg(value, label)
    end
    ui.alpha = function(role, alpha)
        -- A colour expression (a tint) keeps its own alpha under this one.
        return {role=type(role)=="table" and (role.base ~= nil or role.role ~= nil) and role or string_arg(role, "alpha role"), alpha=amount(alpha, "alpha")}
    end
    ui.tint = function(base, over, alpha)
        return {base=type(base)=="table" and base or string_arg(base,"tint base"),
            over=type(over)=="table" and over or string_arg(over,"tint over"), alpha=amount(alpha, "tint alpha")}
    end
    -- B0479: whichever ink, dark or light, has the higher WCAG contrast on the resolved fill.
    ui.ink_on = function(fill, dark, light)
        return {ink_on=type(fill)=="table" and fill or string_arg(fill,"ink_on fill"),
            dark=type(dark)=="table" and dark or string_arg(dark,"ink_on dark"),
            light=type(light)=="table" and light or string_arg(light,"ink_on light")}
    end
    ui.bind = function(name)
        return {__bind=string_arg(name, "bind name")}
    end
    -- The colour between two roles; the amount may be a ui.animated/ui.pulse marker.
    ui.mix = function(from, to, amount) return ui.tint(from, to, amount) end
    ui.animate = function(key, target, duration, transition)
        return ui.__animate(string_arg(key, "animation key"), number_arg(target, "animation target"),
            number_arg(duration, "animation duration"), string_arg(transition, "animation transition"))
    end
    -- Opt-in sampled animation: a marker the layout/paint stage evaluates every frame.
    -- The target may be ui.pick(ui.bind(name), on, off): a store-picked target that follows the
    -- store without rerunning this view (the marker carries `bound`, see Bound).
    ui.animated = function(key, target, duration, transition, from)
        local pick = type(target) == "table" and target.__pick or nil
        local marker = ui.__animated(string_arg(key, "animation key"), number_arg(pick and pick.value or target, "animation target"),
            number_arg(duration, "animation duration"), string_arg(transition, "animation transition"),
            from ~= nil and number_arg(from, "animation start value") or nil)
        if pick then marker.bound = {key=key, name=pick.name, on=pick.on, off=pick.off} end
        return {__animate=marker}
    end
    -- Attention loop lo -> hi -> lo every period, sampled like ui.animated.
    ui.pulse = function(key, period, lo, hi)
        return {__animate=ui.__pulse(string_arg(key, "pulse key"), number_arg(period, "pulse period"),
            number_arg(lo, "pulse low"), number_arg(hi, "pulse high"))}
    end
    local function driver_of(value, label)
        local marker = type(value) == "table" and value.__animate
        if type(marker) ~= "table" or type(marker.from) ~= "number" then error(label .. " needs a ui.animated or ui.pulse marker", 3) end
        return marker
    end
    local function track_numbers(list, label)
        local n = type(list) == "table" and #list or 0
        if n < 2 or n > 128 then error(label .. " must be an array of 2 to 128 numbers", 3) end
        for i = 1, n do
            local v = list[i]
            if type(v) ~= "number" or v ~= v or math.abs(v) == math.huge then error(label .. " must be finite numbers", 3) end
        end
        return table.clone(list)
    end
    -- Piecewise-linear keyframes over the driver's value; the sampler reads keys and values off the marker.
    ui.track = function(driver, keys, values)
        local marker = driver_of(driver, "ui.track")
        if marker.keys ~= nil or marker.track ~= nil then error("ui.track needs a driver that is not already a track", 2) end
        local out = table.clone(marker)
        -- Rust owns the points and hands back a token; inside ui.memo it returns nothing and the
        -- arrays stay in the JSON, so a cached fragment never depends on a token.
        local handle, message = ui.__track(keys, values)
        if message then error(message, 2) end
        if handle then
            out.track = handle
            return {__animate=out}
        end
        out.keys, out.values = track_numbers(keys, "track keys"), track_numbers(values, "track values")
        if #out.keys ~= #out.values then error("track keys and values need the same length", 2) end
        for i = 2, #out.keys do
            if out.keys[i] <= out.keys[i - 1] then error("track keys must be strictly increasing", 2) end
        end
        return {__animate=out}
    end
    -- A ui.animated driver's from, to (ui.pulse: lo, hi): the span its tracks' keys should cover.
    ui.range = function(driver)
        local marker = driver_of(driver, "ui.range")
        return marker.from, marker.to
    end
    table.freeze(ui.motion.duration); table.freeze(ui.motion.panel); table.freeze(ui.motion.curve); table.freeze(ui.motion)
    ui.action = function(name, argument)
        return {name=string_arg(name, "action name"), argument=argument}
    end
    local inspect = debug.info
    local names = {}
    for name, kind in constructors do
        ui[name] = function(props)
            built += 1
            if type(props) ~= "table" then error("node properties need a table", 2) end
            local plain = getmetatable(props) == nil
            local named = plain and table.clone(props) or {}
            local last, count = 0, 0
            for key, value in next, props do
                if type(key) == "string" then
                    if not allowed[key] then error("unknown " .. name .. " property " .. key, 2) end
                    if not plain then named[key] = value end
                elseif type(key) == "number" and key > 0 and key % 1 == 0 then
                    if plain then named[key] = nil end
                    last, count = math.max(last, key), count + 1
                else
                    error("node properties need names or ordered children", 2)
                end
            end
            if name == "Text" and named.width == "content" then
                local label = named.text or ""
                if type(label) ~= "string" and not (type(label) == "table" and label.__bind) then
                    error("content-sized Text needs text or a text binding", 2)
                end
                local family = named.family or ui.default_font_family
                local size = named.font_size or 16
                -- B0541: a side's own padding replaces `padding` there, as layout does.
                local padding = type(named.padding) == "number" and named.padding or 0
                local horizontal = (named.padding_left or padding) + (named.padding_right or padding)
                named.width = ui.text_width(label, family, size, named.font_weight, named.font_features) + horizontal
            end
            if name == "Polyline" and type(named.points) == "table" and next(named.points) == nil then
                named.points = setmetatable({}, arrayMarker)
            end
            -- B0541: a nil child (`cond and x or nil`) is skipped; the children after it stay, in key
            -- order. Only a list with holes pays for a sort, never for its largest key.
            local children = setmetatable({}, arrayMarker)
            if count == last then
                for index = 1, last do children[index] = rawget(props, index) end
            else
                local keys = {}
                for key in next, props do if type(key) == "number" then table.insert(keys, key) end end
                table.sort(keys)
                for index, key in keys do children[index] = rawget(props, key) end
            end
            local file, line = inspect(2, "sl")
            file = file or ""
            local name = names[file]
            if name == nil then
                name = file:gsub("^@+", "")
                if name == "" then name = "ui/main.luau" end
                names[file] = name
            end
            return {kind=kind, props=named, children=children, source={file=name, line=line or 1}}
        end
    end
    local function check(value, schema)
        -- Ordinary row scalars/records need no Rust callback. Bind markers keep
        -- the same resolution and every property still receives its type check.
        if type(value) == "table" and value.__bind ~= nil then
            value = ui.resolve_for_check(value)
        elseif type(value) == "table" and value.__animate ~= nil then
            value = value.__animate.to
        end
        if type(schema) == "string" then
            if type(value) ~= schema then return " must be " .. schema end
        else
            if type(value) ~= "table" then return " must be a record" end
            for key, expected in schema do
                local suffix = check(value[key], expected)
                if suffix then return "." .. key .. suffix end
            end
        end
        return nil
    end
    ui.component = function(name, schema, render)
        return function(props)
            for key in props do if schema[key] == nil then error(name .. ": unknown property " .. key, 2) end end
            for key, expected in schema do
                local suffix = check(props[key], expected)
                if suffix then error(name .. "." .. key .. suffix, 2) end
            end
            return render(props)
        end
    end
end
"#;
/// `ui.text_width(input, family, size[, weight[, features]])`.
type TextMeasureArgs = (mlua::Value, String, f32, Option<f64>, Option<String>);
struct WidthDependency {
    binding: String,
    family: String,
    size: f32,
    weight: u16,
    features: bead_render::FontFeatures,
    width: f32,
}
struct WindowDependency {
    binding: String,
    pitch: f64,
    prefix: f64,
    max_offset: f64,
    index: u64,
}
struct Materialized {
    raw: std::rc::Rc<RawNode>,
    reads: BTreeMap<String, Value>,
    widths: Vec<WidthDependency>,
    windows: Vec<WindowDependency>,
    /// Store-picked `ui.animated` targets of the final tree (B0439), re-resolved on a cache hit.
    bound: Vec<crate::layout::Bound>,
    /// The stamp the last build or hit proved; the same stamp again needs no re-check.
    stamp: RefCell<Option<Stamp>>,
    _charge: bead_core::cache::Charge,
}
/// The raw tree's `ui.animated` marker objects, wherever a property nests them.
fn markers(raw: &mut RawNode, f: &mut dyn FnMut(&mut serde_json::Value)) {
    fn json(value: &mut serde_json::Value, f: &mut dyn FnMut(&mut serde_json::Value)) {
        match value {
            serde_json::Value::Object(object) => match object.get_mut("__animate") {
                Some(marker) => f(marker),
                None => object.values_mut().for_each(|value| json(value, f)),
            },
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| json(item, f)),
            _ => {}
        }
    }
    raw.props.values_mut().for_each(|value| json(value, f));
    raw.children.iter_mut().for_each(|child| markers(child, f));
}
fn window_index(offset: f64, pitch: f64, prefix: f64, max_offset: f64) -> u64 {
    (((offset.clamp(0., max_offset) - prefix).max(0.) / pitch).floor() as u64).saturating_sub(1)
}
struct Fragment {
    bytes: usize,
    raw: RawNode,
    reads: BTreeMap<String, Value>,
    /// The `ui.animate`/`ui.animated`/`ui.pulse` keys its render touched: a hit keeps their motions.
    animations: BTreeSet<String>,
    _charge: Option<bead_core::cache::Charge>,
}
fn expand_fragments(
    raw: &mut RawNode,
    fragments: &[std::rc::Rc<Fragment>],
    remaining: &mut usize,
) -> mlua::Result<()> {
    if let Some(index) = raw.props.get("__memo").and_then(serde_json::Value::as_u64) {
        let fragment = fragments
            .get(index as usize)
            .ok_or_else(|| mlua::Error::runtime("invalid memo fragment"))?;
        let bytes = crate::layout::raw_bytes(&fragment.raw);
        *remaining = remaining
            .checked_sub(bytes)
            .ok_or_else(|| mlua::Error::runtime("expanded markup exceeds 8 MiB"))?;
        let scope = raw.scope.take();
        *raw = fragment.raw.clone();
        if scope.is_some() {
            raw.scope = scope;
        }
    } else {
        for child in &mut raw.children {
            expand_fragments(child, fragments, remaining)?;
        }
    }
    Ok(())
}
pub struct LuauFrontEnd {
    text_meters: RefCell<BTreeMap<String, crate::transcript::Meter>>,
    /// Generation-owned selector, so sessions never depend on process-global init order.
    font_picker: Option<crate::transcript::Picker>,
    compiled: BTreeMap<PathBuf, Arc<[u8]>>,
    fragments: RefCell<bead_core::cache::Lru<(String, String), std::rc::Rc<Fragment>>>,
    fragment_budget: bead_core::cache::Budget,
    materialized: RefCell<Option<Materialized>>,
    /// The tracks the last built tree names by token: they live exactly as long as that tree.
    tracks: RefCell<Vec<crate::layout::Track>>,
    prelude: Arc<CompiledPrelude>,
    _compiled_charge: bead_core::cache::Charge,
    values_budget: bead_core::cache::Budget,
    vm_build_bytes: std::cell::Cell<usize>,
    vm: RefCell<Option<Vm>>,
    /// Why the next (or last) markup build made a fresh `Vm` instead of reusing one.
    vm_reason: std::cell::Cell<&'static str>,
    animations: std::rc::Rc<RefCell<Animations>>,
    /// Active plugins' grants and the UI root their faults are recorded against (spec 0203).
    plugins: Option<(PathBuf, Arc<BTreeMap<String, crate::plugins::Grants>>)>,
}
use bead_core::animation::Curve;
#[derive(Clone, Copy)]
struct ScalarMotion {
    from: f64,
    to: f64,
    started: Instant,
    duration: Duration,
    curve: Curve,
    /// `ui.animated`: the view holds a marker that layout and paint sample per frame, so the
    /// raw tree stays time-independent and animation frames need no Luau run.
    sampled: bool,
    /// `ui.pulse`: from -> to -> from every `duration`, until the key leaves the view.
    looping: bool,
}
#[derive(Clone, Default)]
struct Animations {
    states: BTreeMap<String, ScalarMotion>,
    seen: BTreeSet<String>,
    /// B0541: the keys each `ui.memo` render in progress touched (innermost last), kept on its fragment.
    memo_keys: Vec<BTreeSet<String>>,
    frame_interval: Duration,
    /// When the last build sampled the motions: the next deadline is the frame after it.
    armed: Option<Instant>,
}
#[derive(Clone)]
pub(super) struct AnimationSnapshot(Animations);
fn animation_frame_deadline(
    now: Instant,
    started: Instant,
    interval: Duration,
    end: Instant,
) -> Instant {
    let interval_ns = interval.as_nanos();
    if interval_ns == 0 {
        return end;
    }
    let elapsed_ns = now.saturating_duration_since(started).as_nanos();
    let Some(offset_ns) = (elapsed_ns / interval_ns + 1).checked_mul(interval_ns) else {
        return end;
    };
    if offset_ns >= end.saturating_duration_since(started).as_nanos() {
        return end;
    }
    let Ok(seconds) = u64::try_from(offset_ns / 1_000_000_000) else {
        return end;
    };
    let offset = Duration::new(seconds, (offset_ns % 1_000_000_000) as u32);
    started.checked_add(offset).unwrap_or(end).min(end)
}
impl Animations {
    /// A store-picked marker's motion, retargeted when its store flipped (B0439).
    fn follow(
        &mut self,
        bound: &crate::layout::Bound,
        now: Instant,
        resolve: &Resolve<'_>,
    ) -> Result<ScalarMotion, &'static str> {
        let (key, target) = (bound.key.clone(), bound.target(resolve));
        let reduced = bead_core::animation::reduced_motion();
        self.motion_as(
            key,
            target,
            bound.duration,
            &bound.curve,
            now,
            reduced,
            true,
            None,
        )
    }
    fn frame_interval(&self) -> Duration {
        if self.frame_interval.is_zero() {
            Duration::from_millis(16)
        } else {
            self.frame_interval
        }
    }
    fn set_frame_interval(&mut self, interval: Duration) {
        let interval = if interval.is_zero() {
            Duration::from_millis(16)
        } else {
            interval
        };
        self.frame_interval = interval;
    }
    fn active(motion: &ScalarMotion, now: Instant) -> bool {
        motion.from != motion.to && (motion.looping || now < motion.started + motion.duration)
    }
    /// The next display frame any running motion needs; computed from the motions, so a build
    /// served from the raw cache keeps its frame pacing.
    fn next_frame(&self, now: Instant) -> Option<Instant> {
        let interval = self.frame_interval();
        self.states
            .values()
            .filter(|motion| Self::active(motion, now))
            .map(|motion| {
                animation_frame_deadline(
                    now,
                    motion.started,
                    interval,
                    motion.started + motion.duration,
                )
            })
            .min()
    }
    /// A running `ui.animate` value: its number is baked into the raw tree, which must rebuild.
    fn eager_active(&self, now: Instant) -> bool {
        self.states
            .values()
            .any(|motion| !motion.sampled && Self::active(motion, now))
    }
    /// B0541: one of a memo fragment's `keys` is a running `ui.animate`, whose number the fragment
    /// baked in: it is stale next frame, so it is neither reused nor cached.
    fn eager_in(&self, keys: &BTreeSet<String>, now: Instant) -> bool {
        keys.iter()
            .filter_map(|key| self.states.get(key))
            .any(|m| !m.sampled && Self::active(m, now))
    }
    fn restore(&mut self, snapshot: AnimationSnapshot) {
        let frame_interval = self.frame_interval();
        let mut restored = snapshot.0;
        restored.set_frame_interval(frame_interval);
        *self = restored;
    }
    fn begin_build(&mut self) {
        self.seen.clear();
    }
    /// The key is in this build (and in every open memo render, which a later hit re-marks).
    fn mark(&mut self, key: &str) {
        self.seen.insert(key.to_owned());
        for keys in &mut self.memo_keys {
            keys.insert(key.to_owned());
        }
    }
    fn animate_as(
        &mut self,
        key: String,
        target: f64,
        duration: f64,
        transition: &str,
        now: Instant,
        reduced: bool,
    ) -> Result<f64, &'static str> {
        self.motion_as(key, target, duration, transition, now, reduced, false, None)
            .map(|motion| if reduced { target } else { motion.value(now) })
    }
    /// `ui.pulse`: a loop between `lo` and `hi`; reduced motion holds at `hi`.
    fn pulse_as(
        &mut self,
        key: String,
        period: f64,
        lo: f64,
        hi: f64,
        now: Instant,
        reduced: bool,
    ) -> Result<ScalarMotion, &'static str> {
        if key.is_empty() || key.len() > 256 || !lo.is_finite() || !hi.is_finite() {
            return Err("animation key or target is invalid");
        }
        if !period.is_finite() || !(0.001..=60.).contains(&period) {
            return Err("pulse period must be between 0.001 and 60 seconds");
        }
        if !self.states.contains_key(&key) && self.states.len() >= 1024 {
            return Err("a view may animate at most 1024 scalar values");
        }
        self.mark(&key);
        let motion = self.states.entry(key).or_insert(ScalarMotion {
            from: if reduced { hi } else { lo },
            to: hi,
            started: now,
            duration: Duration::from_secs_f64(period),
            curve: Curve::EaseInOut,
            sampled: true,
            looping: !reduced,
        });
        Ok(*motion)
    }
    #[allow(clippy::too_many_arguments)]
    fn motion_as(
        &mut self,
        key: String,
        target: f64,
        duration: f64,
        transition: &str,
        now: Instant,
        reduced: bool,
        sampled: bool,
        initial: Option<f64>,
    ) -> Result<ScalarMotion, &'static str> {
        if key.is_empty()
            || key.len() > 256
            || !target.is_finite()
            || initial.is_some_and(|v| !v.is_finite())
        {
            return Err("animation key or target is invalid");
        }
        if !duration.is_finite() || !(0. ..=60.).contains(&duration) {
            return Err("animation duration must be between 0 and 60 seconds");
        }
        let curve = Curve::parse(transition).ok_or(
            "animation transition must be linear, out-cubic, in-cubic, out-quint, in-out-cubic, out-back, in-quart, spring or standard",
        )?;
        if !self.states.contains_key(&key) && self.states.len() >= 1024 {
            return Err("a view may animate at most 1024 scalar values");
        }
        self.mark(&key);
        let current = self.states.get(&key).map(|motion| motion.value(now));
        if reduced
            || duration == 0.
            || self
                .states
                .get(&key)
                .is_none_or(|motion| motion.to != target)
        {
            let from = if reduced || duration == 0. {
                target
            } else {
                current.unwrap_or(initial.unwrap_or(target))
            };
            self.states.insert(
                key.clone(),
                ScalarMotion {
                    from,
                    to: target,
                    started: now,
                    duration: Duration::from_secs_f64(duration.max(0.001)),
                    curve,
                    sampled,
                    looping: false,
                },
            );
        }
        let motion = self.states.get_mut(&key).expect("inserted animation");
        motion.sampled = sampled;
        motion.looping = false;
        Ok(*motion)
    }
    fn finish_build(&mut self) {
        self.states.retain(|key, _| self.seen.contains(key));
    }
}
/// The instant the current build started: every motion it starts or samples shares it.
fn build_instant(animations: &RefCell<Animations>) -> Instant {
    animations.borrow().armed.unwrap_or_else(Instant::now)
}
impl ScalarMotion {
    fn value(self, now: Instant) -> f64 {
        let mut t =
            now.saturating_duration_since(self.started).as_secs_f64() / self.duration.as_secs_f64();
        if self.looping {
            t = t.rem_euclid(2.);
            t = if t > 1. { 2. - t } else { t };
        }
        self.from + (self.to - self.from) * f64::from(self.curve.ease(t.clamp(0., 1.) as f32))
    }
    /// The marker `ui.animated` hands the view: enough to sample the motion without this state.
    /// `now` is the build instant, so the marker's clock agrees with the build's sampling clock.
    fn marker(self, now: Instant) -> serde_json::Value {
        let start = bead_core::animation::build_clock()
            .saturating_sub(now.saturating_duration_since(self.started).as_nanos() as u64);
        serde_json::json!({
            "from": self.from, "to": self.to, "start": start,
            "duration": self.duration.as_secs_f64(), "curve": self.curve.name(),
            "loop": self.looping,
        })
    }
}
impl LuauFrontEnd {
    /// Whether the last build kept `raw` for patching (not while animating or over budget).
    pub(super) fn keeps(&self, raw: &std::rc::Rc<RawNode>) -> bool {
        self.materialized
            .borrow()
            .as_ref()
            .is_some_and(|kept| std::rc::Rc::ptr_eq(&kept.raw, raw))
    }
    pub fn new(entry: &Path, sources: &Sources) -> Result<Self, Diagnostic> {
        Self::new_with_picker(entry, sources, None, None)
    }
    pub(super) fn new_with_picker(
        entry: &Path,
        sources: &Sources,
        font_picker: Option<crate::transcript::Picker>,
        plugins: Option<(PathBuf, crate::plugins::Mount)>,
    ) -> Result<Self, Diagnostic> {
        let compiler = mlua::chunk::Compiler::new();
        let mut compiled = BTreeMap::new();
        let mut size = 0;
        let mounted = plugins.as_ref().map(|(_, mount)| &mount.sources);
        for (path, bytes) in sources.iter().chain(mounted.into_iter().flatten()) {
            if path.extension().is_some_and(|ext| ext == "luau") {
                let code = bytecode(bytes).map_err(|e| diagnostic(path, e))?;
                size += code.len();
                if size > 8 * 1024 * 1024 {
                    return Err(Diagnostic::new(
                        path,
                        1,
                        1,
                        "compiled markup exceeds 8 MiB cache budget",
                    ));
                }
                compiled.insert(path.clone(), code);
            }
        }
        let prelude = compiled_prelude(&compiler, entry)?;
        let source_bytes = compiled
            .iter()
            .map(|(p, b)| p.as_os_str().len() + b.len() + 96)
            .sum::<usize>();
        if source_bytes.saturating_add(prelude._charge.bytes()) > 8 * 1024 * 1024 {
            return Err(Diagnostic::new(
                entry,
                1,
                1,
                "compiled markup exceeds 8 MiB cache budget",
            ));
        }
        let budget = bead_core::cache::Budget::new("compiled-markup", 8 * bead_core::cache::MIB);
        let charge = budget
            .reserve(source_bytes)
            .map_err(|e| Diagnostic::new(entry, 1, 1, e))?;
        Ok(Self {
            text_meters: Default::default(),
            font_picker,
            _compiled_charge: charge,
            values_budget: bead_core::cache::Budget::new(
                "markup-values",
                8 * bead_core::cache::MIB,
            ),
            fragments: RefCell::new(bead_core::cache::Lru::new(
                "markup-fragment-index",
                32 * 1024,
            )),
            fragment_budget: bead_core::cache::Budget::new("markup-fragments", 128 * 1024),
            compiled,
            vm_build_bytes: std::cell::Cell::new(0),
            vm: RefCell::new(None),
            vm_reason: std::cell::Cell::new("first_build"),
            materialized: RefCell::new(None),
            tracks: RefCell::default(),
            prelude,
            animations: Default::default(),
            plugins: plugins.map(|(root, mount)| (root, mount.grants)),
        })
    }
    /// The per-family text meter (created on first use; at most 8 families are kept).
    fn meter(&self, family: &str) -> std::cell::RefMut<'_, crate::transcript::Meter> {
        let mut meters = self.text_meters.borrow_mut();
        if meters.len() >= 8 && !meters.contains_key(family) {
            meters.clear();
        }
        if !meters.contains_key(family) {
            meters.insert(
                family.to_owned(),
                self.font_picker.as_ref().map_or_else(
                    || crate::transcript::Meter::fixed(vec![]),
                    |picker| crate::transcript::Meter::new(picker.clone()),
                ),
            );
        }
        std::cell::RefMut::map(meters, |meters| {
            meters.get_mut(family).expect("inserted meter")
        })
    }
    fn measured_width(
        &self,
        text: &str,
        family: &str,
        size: f32,
        weight: u16,
        features: &[([u8; 4], u16)],
    ) -> f32 {
        // Whole pixels: layout rounds boxes to the pixel grid, and a fractional box at a
        // fractional x can round narrower than the text, wrapping its last glyph.
        self.meter(family)
            .width(text, family, size, weight, features)
            .ceil()
    }
    pub(super) fn resource_bytes(&self) -> (usize, usize, usize) {
        (
            self._compiled_charge.bytes() + self.prelude._charge.bytes(),
            self.values_budget.used()
                + self.fragment_budget.used()
                + self.fragments.borrow().bytes(),
            self.vm_build_bytes.get(),
        )
    }
    #[cfg(test)]
    pub(super) fn shares_compiled_prelude_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.prelude, &other.prelude)
    }
    pub(super) fn release_vm(&self) {
        *self.vm.borrow_mut() = None;
        self.vm_reason.set("idle_release");
    }
    /// B0577: a full collection of the markup VM between builds; the bytes it holds after it.
    pub(super) fn collect_garbage(&self) -> usize {
        self.vm.borrow().as_ref().map_or(0, |vm| {
            let _ = vm.lua.gc_collect();
            vm.lua.used_memory()
        })
    }
    pub(super) fn animation_deadline(&self) -> Option<Instant> {
        let animations = self.animations.borrow();
        animations.next_frame(animations.armed?)
    }
    /// One display frame after the last build: the pace of motions sampled outside Luau.
    pub(super) fn next_build_frame(&self) -> Option<Instant> {
        let animations = self.animations.borrow();
        Some(animations.armed? + animations.frame_interval())
    }
    pub(super) fn set_frame_interval(&self, interval: Duration) {
        self.animations.borrow_mut().set_frame_interval(interval);
    }
    pub(super) fn animation_snapshot(&self) -> AnimationSnapshot {
        AnimationSnapshot(self.animations.borrow().clone())
    }
    pub(super) fn restore_animations(&self, snapshot: AnimationSnapshot) {
        self.animations.borrow_mut().restore(snapshot);
        // A rejected candidate may have populated the raw-view cache with its
        // interpolated pose. Rebuild it against the restored animation state.
        *self.materialized.borrow_mut() = None;
    }
}
/// The generation's Luau VM. The prelude, kit and modules whose loading reads no
/// build input load once; each build re-runs the entry (and input-reading
/// modules) with that build's host callbacks behind the stable bridge.
struct Vm {
    lua: Lua,
    sdk: Table,
    kit: Table,
    /// Current build's scoped callbacks, reached through [`BRIDGE`] functions.
    host: Table,
    built: Function,
    /// Loaded chunks: re-running one gives fresh module locals without re-reading bytecode.
    chunks: RefCell<BTreeMap<PathBuf, Function>>,
    /// Modules whose load made no host call and built no node.
    modules: RefCell<BTreeMap<PathBuf, mlua::Value>>,
    /// Modules that read build input while loading: re-run in every build.
    dynamic: RefCell<BTreeSet<PathBuf>>,
    /// Host calls in this VM; a module load that moves it depends on the build.
    calls: std::rc::Rc<std::cell::Cell<u64>>,
    /// Thread CPU deadline of the current build and its excluded native time.
    deadline: std::rc::Rc<std::cell::Cell<u64>>,
    native_time: std::rc::Rc<std::cell::Cell<u64>>,
    /// Catalog/text-style epoch the kit tokens and translations were read at.
    epoch: u64,
    bound: crate::script::BoundCache,
}
impl Vm {
    fn new(frontend: &LuauFrontEnd) -> mlua::Result<Self> {
        let epoch = crate::i18n::epoch();
        let lua = Lua::new();
        let deadline = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let native_time = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let (limit, spent) = (deadline.clone(), native_time.clone());
        let ticks = std::cell::Cell::new(0u32);
        lua.set_interrupt(move |_| {
            // The clock is a syscall: sample it every 64th interrupt.
            ticks.set(ticks.get().wrapping_add(1));
            if ticks.get().is_multiple_of(64)
                && bead_core::profile::thread_cpu_ns() > limit.get() + spent.get()
            {
                Err(mlua::Error::runtime(format!(
                    "{}: markup exceeded 50 ms limit",
                    crate::plugins::MARKUP_BUDGET_ERROR_CODE
                )))
            } else {
                Ok(VmState::Continue)
            }
        });
        lua.set_memory_limit(8 * 1024 * 1024)?;
        lua.sandbox(true)?;
        let sdk = lua.create_table()?;
        let default_font_family = crate::theme::with_sans_family(str::to_owned);
        sdk.set("default_font_family", default_font_family)?;
        let host = lua.create_table()?;
        let bridge: Function = lua
            .load(frontend.prelude.bridge.as_slice())
            .set_name("=bead.bridge")
            .call(host.clone())?;
        for name in BRIDGED {
            sdk.set(name, bridge.call::<Function>(name)?)?;
        }
        let constructors = lua.create_table()?;
        for (name, kind) in Widget::constructors() {
            constructors.set(name, lua.to_value(&kind)?)?;
        }
        let animations = frontend.animations.clone();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let animated = calls.clone();
        sdk.set(
            "__animate",
            lua.create_function(
                move |_, (key, target, duration, transition): (String, f64, f64, String)| {
                    // An animated value depends on time and the build: count it.
                    animated.set(animated.get() + 1);
                    let now = build_instant(&animations);
                    animations
                        .borrow_mut()
                        .animate_as(
                            key,
                            target,
                            duration,
                            &transition,
                            now,
                            bead_core::animation::reduced_motion(),
                        )
                        .map_err(mlua::Error::runtime)
                },
            )?,
        )?;
        let animations = frontend.animations.clone();
        sdk.set(
            "__animated",
            lua.create_function(
                move |lua,
                      (key, target, duration, transition, from): (
                    String,
                    f64,
                    f64,
                    String,
                    Option<f64>,
                )| {
                    let now = build_instant(&animations);
                    let motion = animations
                        .borrow_mut()
                        .motion_as(
                            key,
                            target,
                            duration,
                            &transition,
                            now,
                            bead_core::animation::reduced_motion(),
                            true,
                            from,
                        )
                        .map_err(mlua::Error::runtime)?;
                    lua.to_value(&motion.marker(now))
                },
            )?,
        )?;
        let animations = frontend.animations.clone();
        sdk.set(
            "__pulse",
            lua.create_function(move |lua, (key, period, lo, hi): (String, f64, f64, f64)| {
                let now = build_instant(&animations);
                let motion = animations
                    .borrow_mut()
                    .pulse_as(
                        key,
                        period,
                        lo,
                        hi,
                        now,
                        bead_core::animation::reduced_motion(),
                    )
                    .map_err(mlua::Error::runtime)?;
                lua.to_value(&motion.marker(now))
            })?,
        )?;
        let motion = lua.to_value(&serde_json::json!({
            "duration": bead_core::animation::DURATIONS
                .iter()
                .map(|(name, seconds)| (*name, *seconds))
                .collect::<BTreeMap<_, _>>(),
            "panel": {
                "speed": bead_core::animation::PANEL.speed,
                "open_min": bead_core::animation::PANEL.open_min,
                "open_max": bead_core::animation::PANEL.open_max,
                "close": bead_core::animation::PANEL.close,
                "leave_ms": bead_core::animation::PANEL.leave_ms,
            },
            "curve": Curve::NAMES
                .iter()
                .map(|(name, _)| (name.replace('-', "_"), *name))
                .collect::<BTreeMap<_, _>>(),
        }))?;
        sdk.set("motion", motion)?;
        sdk.set("tr", crate::i18n::lua_function(&lua)?)?;
        let handed_over = native_time.clone();
        sdk.set(
            "graph",
            lua.create_function(move |lua, (nodes, edges): (Table, Table)| {
                // Native ingest, excluded from the 50 ms markup budget like text measurement.
                let started = bead_core::profile::thread_cpu_ns();
                let handle = crate::graph_data::hand_over(lua, &nodes, &edges);
                handed_over.set(
                    handed_over.get() + bead_core::profile::thread_cpu_ns().saturating_sub(started),
                );
                handle
            })?,
        )?;
        if let Some((root, grants)) = &frontend.plugins {
            let checked = grants.clone();
            sdk.set(
                "plugin_gate",
                lua.create_function(move |_, (id, node): (String, mlua::Value)| {
                    let grants = checked.get(&id).ok_or_else(|| {
                        mlua::Error::runtime(format!("plugin {id} is not loaded"))
                    })?;
                    gate(&id, grants, &node, 0)
                })?,
            )?;
            let root = root.clone();
            sdk.set(
                "plugin_fault",
                lua.create_function(move |_, (id, message): (String, String)| {
                    if crate::plugins::fault(&root, &id, &message) {
                        Err(mlua::Error::runtime(message))
                    } else {
                        Ok(())
                    }
                })?,
            )?;
        }
        let install: Function = lua
            .load(frontend.prelude.install.as_slice())
            .set_name("@bead.ui")
            .eval()?;
        install.call::<()>((sdk.clone(), constructors, lua.array_metatable()))?;
        let host_factory: Function = lua
            .load(frontend.prelude.host.as_slice())
            .set_name("@bead.host")
            .eval()?;
        sdk.set("Host", host_factory.call::<Function>(sdk.clone())?)?;
        let kit_factory: Function = lua
            .load(frontend.prelude.kit.as_slice())
            .set_name("@bead.kit")
            .eval()?;
        let mut tokens = crate::theme::current();
        // Explicit host tokens can disable gradients; retain the existing
        // text-style switch as an additional compatibility opt-out.
        tokens["gradients"] = (tokens["gradients"].as_bool().unwrap_or(true)
            && crate::text_style::gradients())
        .into();
        let kit: Table = kit_factory.call((sdk.clone(), lua.to_value(&tokens)?))?;
        lua.globals()
            .set("require", sdk.get::<Function>("require")?)?;
        let built = sdk.get("__built")?;
        Ok(Self {
            lua,
            sdk,
            kit,
            host,
            built,
            chunks: Default::default(),
            modules: Default::default(),
            dynamic: Default::default(),
            calls,
            deadline,
            native_time,
            epoch,
            bound: Default::default(),
        })
    }
    fn chunk(&self, path: &Path, bytes: &[u8]) -> mlua::Result<Function> {
        if let Some(chunk) = self.chunks.borrow().get(path) {
            return Ok(chunk.clone());
        }
        let chunk = self
            .lua
            .load(bytes)
            .set_name(format!("@{}", path.display()))
            .into_function()?;
        self.chunks
            .borrow_mut()
            .insert(path.to_path_buf(), chunk.clone());
        Ok(chunk)
    }
    fn bump(&self) {
        self.calls.set(self.calls.get() + 1);
    }
    /// Scripts that wrote globals keep their per-build isolation: drop the VM.
    fn globals_clean(&self) -> bool {
        self.lua
            .globals()
            .pairs::<mlua::Value, mlua::Value>()
            .all(|pair| matches!(pair, Ok((mlua::Value::String(key), _)) if key == "require"))
    }
}
impl FrontEnd for LuauFrontEnd {
    fn build(
        &self,
        entry: &Path,
        resolve: &Resolve<'_>,
    ) -> Result<std::rc::Rc<RawNode>, Diagnostic> {
        self.build_stamped(entry, resolve, None)
    }
}
impl LuauFrontEnd {
    pub(super) fn build_stamped(
        &self,
        entry: &Path,
        resolve: &Resolve<'_>,
        stamp: Option<Stamp>,
    ) -> Result<std::rc::Rc<RawNode>, Diagnostic> {
        #[cfg(test)]
        BUILD_CALLS.set(BUILD_CALLS.get() + 1);
        crate::graph_data::begin_build();
        // Served from the cache or rebuilt, this build is a frame: pace the next one from here.
        self.animations.borrow_mut().armed = Some(Instant::now());
        bead_core::animation::begin_build_clock();
        // Same snapshot, viewport and motion setting: the reads, windows and bound targets cannot
        // have changed. Widths stay checked: they also read font state, which is not a store.
        let same = stamp.is_some()
            && self
                .materialized
                .borrow()
                .as_ref()
                .is_some_and(|cached| *cached.stamp.borrow() == stamp);
        if !self.animations.borrow().eager_active(Instant::now())
            && let Some(cached) = &*self.materialized.borrow()
            && (same || first_changed_read(&cached.reads, resolve).is_none())
            && cached.widths.iter().all(|dependency| {
                matches!(resolve(&dependency.binding), Ok(Value::Text(text))
                    if text.len() <= 16 * 1024
                        && dependency.binding.len() <= 2048
                        && dependency.family.len() <= 128
                        && (1. ..=256.).contains(&dependency.size)
                        && self
                            .measured_width(
                                &text,
                                &dependency.family,
                                dependency.size,
                                dependency.weight,
                                &dependency.features,
                            )
                            .to_bits()
                            == dependency.width.to_bits())
            })
            && (same
                || cached.windows.iter().all(|dependency| {
                matches!(resolve(&dependency.binding), Ok(Value::Number(offset))
                    if offset.is_finite()
                        && window_index(offset, dependency.pitch, dependency.prefix, dependency.max_offset)
                        == dependency.index)
            }))
        {
            // A flipped store retargets its motions here, so the patch continues them.
            let now = build_instant(&self.animations);
            for bound in cached.bound.iter().filter(|_| !same) {
                let _ = self.animations.borrow_mut().follow(bound, now, resolve);
            }
            *cached.stamp.borrow_mut() = stamp;
            return Ok(cached.raw.clone());
        }
        if bead_core::profile::enabled() {
            let cached = self.materialized.borrow();
            match cached
                .as_ref()
                .and_then(|c| first_changed_read(&c.reads, resolve))
            {
                Some(name) => println!("MARKUP_REBUILD read={name}"),
                None => println!("MARKUP_REBUILD read=none"),
            }
        }
        let reads = RefCell::new(BTreeMap::new());
        let widths = RefCell::new(Vec::<WidthDependency>::new());
        let windows = RefCell::new(Vec::<WindowDependency>::new());
        let dependency_overflow = std::cell::Cell::new(false);
        let scopes = RefCell::new(Vec::<BTreeMap<String, Value>>::new());
        let fragments = RefCell::new(Vec::<std::rc::Rc<Fragment>>::new());
        // Tracks handed to Rust in this build, kept alive until the result is stored.
        let fresh = RefCell::new(Vec::<crate::layout::Track>::new());
        let track_points_spent = std::cell::Cell::new(0usize);
        let fragment_remaining = std::cell::Cell::new(8 * bead_core::cache::MIB);
        let upstream = resolve;
        let record = |name: &str| {
            let value = upstream(name)?;
            // A build reads one value per name: record each name once per set.
            let mut reads = reads.borrow_mut();
            if !reads.contains_key(name) {
                reads.insert(name.to_owned(), value.clone());
            }
            for scope in scopes.borrow_mut().iter_mut() {
                if !scope.contains_key(name) {
                    scope.insert(name.to_owned(), value.clone());
                }
            }
            Ok(value)
        };
        let resolve: &Resolve<'_> = &record;
        let setup_profile = bead_core::profile::Span::new("markup_setup");
        let sources = &self.compiled;
        // The budget is thread CPU time, not wall time: a suspend/resume, CPU
        // starvation or a descheduled thread must not fail a healthy markup.
        let deadline = bead_core::profile::thread_cpu_ns() + 50_000_000;
        let kept = self.vm.borrow_mut().take();
        if kept
            .as_ref()
            .is_some_and(|vm| vm.epoch != crate::i18n::epoch())
        {
            self.vm_reason.set("i18n_epoch");
        }
        let vm = match kept.filter(|vm| vm.epoch == crate::i18n::epoch()) {
            Some(vm) => Ok(vm),
            None => {
                if bead_core::profile::enabled() {
                    println!("MARKUP_VM_NEW reason={}", self.vm_reason.get());
                }
                Vm::new(self)
            }
        }
        .map_err(|error| diagnostic(entry, error))?;
        vm.deadline.set(deadline);
        vm.native_time.set(0);
        vm.bound.begin_build();
        let owned = vm;
        let vm = &owned;
        let lua = &vm.lua;
        self.animations.borrow_mut().begin_build();
        let topic = |lua: &Lua, name: &str| {
            if let Some((_, grants)) = &self.plugins
                && let Some(id) = crate::plugins::owner(&source(lua, entry).file)
                && !grants.get(id).is_some_and(|g| g.topic(name))
            {
                return Err(mlua::Error::runtime(format!(
                    "plugin {id} lacks capability topic:{name}"
                )));
            }
            Ok(())
        };
        let result = lua.scope(|scope| {
            let host = &vm.host;
            host.set(
                "text_width",
                scope.create_function(|_, args: TextMeasureArgs| {
                    let (input, family, size, weight, features) = args;
                    vm.bump();
                    let weight = weight.unwrap_or(400.);
                    if family.len() > 128
                        || !(1. ..=256.).contains(&size)
                        || !(1. ..=1000.).contains(&weight)
                        || weight.fract() != 0.
                    {
                        return Err(mlua::Error::runtime("invalid text measurement"));
                    }
                    let weight = weight as u16;
                    let features =
                        crate::layout::font_features(features.as_deref().unwrap_or_default())
                            .map_err(|reason| {
                                mlua::Error::runtime(format!("font_features {reason}"))
                            })?;
                    let (text, binding) = match input {
                        mlua::Value::String(text) => (text.to_str()?.to_owned(), None),
                        mlua::Value::Table(table) => {
                            let binding = table.get::<String>("__bind")?;
                            if binding.is_empty() || binding.len() > 2048 {
                                return Err(mlua::Error::runtime("invalid text measurement"));
                            }
                            // Memo fragments cache their own read set. Record a bound
                            // measurement there so title-driven geometry invalidates
                            // the fragment; outside memo it stays a width-only dependency.
                            let in_memo = !scopes.borrow().is_empty();
                            let measured = if in_memo {
                                resolve(&binding)
                            } else {
                                upstream(&binding)
                            };
                            let Value::Text(text) = measured.map_err(mlua::Error::external)? else {
                                return Err(mlua::Error::runtime(
                                    "bound text measurement needs a text store",
                                ));
                            };
                            (text, Some(binding))
                        }
                        _ => return Err(mlua::Error::runtime("invalid text measurement")),
                    };
                    if text.len() > 16 * 1024 {
                        return Err(mlua::Error::runtime("invalid text measurement"));
                    }
                    let started = bead_core::profile::thread_cpu_ns();
                    let width = self.measured_width(&text, &family, size, weight, &features);
                    vm.native_time.set(
                        vm.native_time.get()
                            + bead_core::profile::thread_cpu_ns().saturating_sub(started),
                    );
                    if let Some(binding) = binding {
                        let mut dependencies = widths.borrow_mut();
                        if !dependencies.iter().any(|dependency| {
                            dependency.binding == binding
                                && dependency.family == family
                                && dependency.size == size
                                && dependency.weight == weight
                                && dependency.features == features
                        }) {
                            if dependencies.len() == 4096 {
                                dependency_overflow.set(true);
                            } else {
                                dependencies.push(WidthDependency {
                                    binding,
                                    family,
                                    size,
                                    weight,
                                    features,
                                    width,
                                });
                            }
                        }
                    }
                    Ok(width)
                })?,
            )?;
            host.set(
                "__track",
                scope.create_function(|lua, (keys, values): (mlua::Value, mlua::Value)| {
                    // Inside ui.memo the prelude keeps the arrays in the JSON instead.
                    if !scopes.borrow().is_empty() {
                        return Ok(mlua::MultiValue::new());
                    }
                    match track_points(&keys, &values, track_points_spent.get()) {
                        Ok(points) => {
                            track_points_spent.set(track_points_spent.get() + points.len());
                            let handle = crate::layout::hand_over_track(points);
                            fresh.borrow_mut().push(handle.data());
                            lua.create_ser_userdata(handle)?.into_lua_multi(lua)
                        }
                        Err(message) => (mlua::Value::Nil, message).into_lua_multi(lua),
                    }
                })?,
            )?;
            host.set(
                "text_lines",
                scope.create_function(
                    |_, (text, family, size, width): (String, String, f32, f32)| {
                        vm.bump();
                        if family.len() > 128
                            || !(1. ..=256.).contains(&size)
                            || text.len() > 16 * 1024
                            || !width.is_finite()
                            || width <= 0.
                        {
                            return Err(mlua::Error::runtime("invalid text measurement"));
                        }
                        let started = bead_core::profile::thread_cpu_ns();
                        let lines = self.meter(&family).lines(&text, &family, size, width);
                        vm.native_time.set(
                            vm.native_time.get()
                                + bead_core::profile::thread_cpu_ns().saturating_sub(started),
                        );
                        Ok(lines as f64)
                    },
                )?,
            )?;
            host.set(
                "text_line_height",
                scope.create_function(|_, (family, size): (String, f32)| {
                    vm.bump();
                    if family.len() > 128 || !(1. ..=256.).contains(&size) {
                        return Err(mlua::Error::runtime("invalid text measurement"));
                    }
                    let family = crate::text_style::family(&family);
                    Ok(crate::text_style::size(size, &family) * 1.4)
                })?,
            )?;
            host.set(
                "preview_value",
                scope.create_function(|_, (key, value): (String, f64)| {
                    vm.bump();
                    if resolve("bead.preview.key").map_err(mlua::Error::external)?
                        == Value::Text(key)
                        && let Value::Number(preview) =
                            resolve("bead.preview.value").map_err(mlua::Error::external)?
                    {
                        return Ok(preview);
                    }
                    Ok(value)
                })?,
            )?;
            host.set(
                "pick",
                scope.create_function(|lua, (bind, on, off): (Table, f64, f64)| {
                    vm.bump();
                    let name: String = bind.get("__bind")?;
                    topic(lua, &name)?;
                    // Untracked: the store never enters `reads`, so a flip does not rerun the view.
                    let value = crate::layout::Bound::pick(upstream, &name, on, off);
                    lua.to_value(&serde_json::json!({"__pick": {
                        "name": name, "on": on, "off": off, "value": value}}))
                })?,
            )?;
            host.set(
                "resolve_for_check",
                scope.create_function(|lua, value: mlua::Value| {
                    vm.bump();
                    if let mlua::Value::Table(table) = &value
                        && let Ok(name) = table.get::<String>("__bind")
                    {
                        topic(lua, &name)?;
                        return vm
                            .bound
                            .value(lua, &resolve(&name).map_err(mlua::Error::external)?);
                    }
                    Ok(value)
                })?,
            )?;
            host.set(
                "window_index",
                scope.create_function(
                    |lua, (input, pitch, prefix, max_offset): (mlua::Value, f64, f64, f64)| {
                        vm.bump();
                        if !pitch.is_finite()
                            || pitch <= 0.
                            || !prefix.is_finite()
                            || !max_offset.is_finite()
                            || max_offset < 0.
                        {
                            return Err(mlua::Error::runtime("invalid virtual-list window"));
                        }
                        let (offset, binding) = match input {
                            mlua::Value::Table(table) => {
                                let binding = table.get::<String>("__bind")?;
                                if binding.is_empty() || binding.len() > 2048 {
                                    return Err(mlua::Error::runtime("invalid scroll binding"));
                                }
                                if let Some((_, grants)) = &self.plugins
                                    && let Some(id) =
                                        crate::plugins::owner(&source(lua, entry).file)
                                    && !grants.get(id).is_some_and(|g| g.topic(&binding))
                                {
                                    return Err(mlua::Error::runtime(format!(
                                        "plugin {id} lacks capability topic:{binding}"
                                    )));
                                }
                                let in_memo = !scopes.borrow().is_empty();
                                let resolved = if in_memo {
                                    resolve(&binding)
                                } else {
                                    upstream(&binding)
                                };
                                let Value::Number(offset) =
                                    resolved.map_err(mlua::Error::external)?
                                else {
                                    return Err(mlua::Error::runtime(
                                        "virtual-list scroll must be numeric",
                                    ));
                                };
                                if !offset.is_finite() {
                                    return Err(mlua::Error::runtime(
                                        "virtual-list scroll must be finite",
                                    ));
                                }
                                (offset, Some(binding))
                            }
                            mlua::Value::Number(offset) if offset.is_finite() => (offset, None),
                            mlua::Value::Integer(offset) => (offset as f64, None),
                            _ => {
                                return Err(mlua::Error::runtime(
                                    "virtual-list scroll must be numeric or bound",
                                ));
                            }
                        };
                        let index = window_index(offset, pitch, prefix, max_offset);
                        if let Some(binding) = binding {
                            let mut dependencies = windows.borrow_mut();
                            if !dependencies.iter().any(|dependency| {
                                dependency.binding == binding
                                    && dependency.pitch == pitch
                                    && dependency.prefix == prefix
                                    && dependency.max_offset == max_offset
                            }) {
                                if dependencies.len() == 4096 {
                                    dependency_overflow.set(true);
                                } else {
                                    dependencies.push(WindowDependency {
                                        binding,
                                        pitch,
                                        prefix,
                                        max_offset,
                                        index,
                                    });
                                }
                            }
                        }
                        Ok(index as f64)
                    },
                )?,
            )?;
            host.set(
                "memo",
                scope.create_function(
                    |lua, (name, inputs, render): (String, mlua::Value, Function)| {
                        vm.bump();
                        if name.is_empty() || name.len() > 256 {
                            return Err(mlua::Error::runtime("memo name exceeds bound"));
                        }
                        let json: serde_json::Value = lua.from_value(inputs.clone())?;
                        let inputs_key =
                            serde_json::to_string(&json).map_err(mlua::Error::external)?;
                        if inputs_key.len() > 16 * 1024 {
                            return render.call::<mlua::Value>(inputs);
                        }
                        let key = (name, inputs_key);
                        let now = build_instant(&self.animations);
                        let fresh =
                            |f: &Fragment| !self.animations.borrow().eager_in(&f.animations, now);
                        // A fragment holding a running `ui.animate` value is a miss.
                        let cached = self
                            .fragments
                            .borrow()
                            .get(&key)
                            .cloned()
                            .filter(|cached| fresh(cached));
                        let fragment = if let Some(cached) = cached.filter(|cached| {
                            cached
                                .reads
                                .iter()
                                .all(|(name, value)| resolve(name).is_ok_and(|next| next == *value))
                        }) {
                            for key in &cached.animations {
                                self.animations.borrow_mut().mark(key);
                            }
                            cached
                        } else {
                            scopes.borrow_mut().push(BTreeMap::new());
                            self.animations.borrow_mut().memo_keys.push(BTreeSet::new());
                            let result = render.call::<mlua::Value>(inputs);
                            let observed = scopes.borrow_mut().pop().expect("memo read scope");
                            let animations = self
                                .animations
                                .borrow_mut()
                                .memo_keys
                                .pop()
                                .expect("memo animation scope");
                            let mut raw = raw_node(lua, result?)?;
                            let mut remaining = 8 * bead_core::cache::MIB;
                            expand_fragments(&mut raw, &fragments.borrow(), &mut remaining)?;
                            // Include the Fragment/Rc header as well as owned data.
                            let bytes = 128
                                + crate::layout::raw_bytes(&raw)
                                + observed
                                    .iter()
                                    .map(|(k, v)| {
                                        k.capacity() + 64 + bead_core::cache::value_bytes(v)
                                    })
                                    .sum::<usize>()
                                + animations.iter().map(|k| k.capacity() + 64).sum::<usize>();
                            self.fragments.borrow_mut().remove(&key);
                            let charge = loop {
                                match self.fragment_budget.reserve(bytes) {
                                    Ok(charge) => break Some(charge),
                                    Err(_) => {
                                        if self.fragments.borrow_mut().pop_lru().is_none() {
                                            break None;
                                        }
                                    }
                                }
                            };
                            let fragment = std::rc::Rc::new(Fragment {
                                bytes,
                                raw,
                                reads: observed,
                                animations,
                                _charge: charge,
                            });
                            if fragment._charge.is_some() && fresh(&fragment) {
                                let metadata = key.0.capacity() + key.1.capacity() + 128;
                                let _ = self.fragments.borrow_mut().insert(
                                    key,
                                    fragment.clone(),
                                    metadata,
                                );
                            }
                            fragment
                        };
                        fragment_remaining.set(
                            fragment_remaining
                                .get()
                                .checked_sub(fragment.bytes)
                                .ok_or_else(|| mlua::Error::runtime("memo work exceeds 8 MiB"))?,
                        );
                        let index = fragments.borrow().len();
                        fragments.borrow_mut().push(fragment);
                        let marker = lua.create_table()?;
                        marker.set("kind", "group")?;
                        let props = lua.create_table()?;
                        props.set("__memo", index)?;
                        marker.set("props", props)?;
                        let children = lua.create_table()?;
                        children.set_metatable(Some(lua.array_metatable()))?;
                        marker.set("children", children)?;
                        marker.set("source", lua.to_value(&source(lua, entry))?)?;
                        Ok(mlua::Value::Table(marker))
                    },
                )?,
            )?;
            host.set(
                "model_count",
                scope.create_function(|_, model: Table| {
                    vm.bump();
                    let name: String = model.get("__bind")?;
                    match resolve(&name).map_err(mlua::Error::external)? {
                        Value::List(rows) => Ok(rows.len()),
                        _ => Err(mlua::Error::runtime(format!("model {name} must be a list"))),
                    }
                })?,
            )?;
            let group: Function = vm.sdk.get("Group")?;
            host.set(
                "Repeat",
                scope.create_function(move |lua, props: Table| {
                    vm.bump();
                    let first = props.get::<Option<usize>>("first")?.unwrap_or(0);
                    let count = props.get::<Option<usize>>("count")?.unwrap_or(2048);
                    let id: String = props.get("id")?;
                    let key: String = props.get("key")?;
                    let model: Table = props.get("model")?;
                    let name: String = model.get("__bind")?;
                    let Value::List(rows) = resolve(&name).map_err(mlua::Error::external)? else {
                        return Err(mlua::Error::runtime(format!("model {name} must be a list")));
                    };
                    let render: Function = props.get("render")?;
                    let children = lua.create_table()?;
                    let mut seen = BTreeSet::new();
                    for (i, item) in rows.iter().enumerate() {
                        let key = item
                            .get(&key)
                            .and_then(|v| v.as_str())
                            .filter(|key| !key.is_empty() && key.len() <= 256)
                            .ok_or_else(|| {
                                mlua::Error::runtime(format!(
                                    "{name}: missing string key {} at item {i}",
                                    key
                                ))
                            })?;
                        if !seen.insert(key) {
                            return Err(mlua::Error::runtime(format!(
                                "{name}: duplicate key {key}"
                            )));
                        }
                        if i < first || i >= first.saturating_add(count) {
                            continue;
                        }
                        let row: Table = render.call(crate::script::json_value(lua, item)?)?;
                        let prefix = repeat_prefix(&id, key);
                        row.set("scope", prefix)?;
                        children.set(children.raw_len() + 1, row)?;
                    }
                    let clean = lua.create_table()?;
                    clean.set("id", id)?;
                    let origin = source(lua, entry);
                    let node: Table = group.call(clean)?;
                    node.set("source", lua.to_value(&origin)?)?;
                    node.set("children", children)?;
                    Ok(node)
                })?,
            )?;
            // Input-reading modules load once per build; the rest stay in `vm.modules`.
            let modules = RefCell::new(BTreeMap::<PathBuf, mlua::Value>::new());
            let loading = RefCell::new(BTreeSet::<PathBuf>::new());
            let entry_parent = entry.parent().unwrap_or(Path::new("")).to_path_buf();
            host.set(
                "require",
                scope.create_function(move |lua, name: String| {
                    if name == "bead.kit" {
                        return Ok(mlua::Value::Table(vm.kit.clone()));
                    }
                    if name == "bead.ui" {
                        return Ok(mlua::Value::Table(vm.sdk.clone()));
                    }
                    let caller = source(lua, entry);
                    let embedded = name
                        .strip_prefix("bead.widgets.")
                        .and_then(bead_widgets::source);
                    let path = if embedded.is_some() {
                        PathBuf::from(format!("@bead.widgets/{name}.luau"))
                    } else {
                        let base = Path::new(&caller.file).parent().unwrap_or(&entry_parent);
                        let mut path = base.join(&name);
                        if path.extension().is_none() {
                            path.set_extension("luau");
                        }
                        normalize(&path).map_err(mlua::Error::runtime)?
                    };
                    // A plugin reaches the host API and its own files, never shell internals.
                    if let Some(id) = crate::plugins::owner(&caller.file)
                        && !path.starts_with(Path::new(crate::plugins::MOUNT).join(id))
                    {
                        return Err(mlua::Error::runtime(format!(
                            "plugin {id} may not require {name}"
                        )));
                    }
                    if let Some(value) = vm.modules.borrow().get(&path) {
                        return Ok(value.clone());
                    }
                    if let Some(value) = modules.borrow().get(&path) {
                        // The caller now depends on this build's input too.
                        vm.bump();
                        return Ok(value.clone());
                    }
                    let owned;
                    let bytes = if let Some(source) = embedded {
                        source.as_bytes()
                    } else {
                        owned = sources.get(&path).ok_or_else(|| {
                            mlua::Error::runtime(format!(
                                "import {} is outside the tracked UI bundle",
                                path.display()
                            ))
                        })?;
                        &owned[..]
                    };
                    let before = (vm.calls.get(), vm.built.call::<u64>(())?);
                    if !loading.borrow_mut().insert(path.clone()) {
                        return Err(mlua::Error::runtime(format!(
                            "import cycle at {}",
                            path.display()
                        )));
                    }
                    // B0541: a failed load is no longer loading, so a retry reports its own error, not a cycle.
                    let value = vm
                        .chunk(&path, bytes)
                        .and_then(|chunk| chunk.call::<mlua::Value>(()));
                    loading.borrow_mut().remove(&path);
                    let value = value?;
                    let pure = before == (vm.calls.get(), vm.built.call::<u64>(())?)
                        && !vm.dynamic.borrow().contains(&path);
                    if pure {
                        vm.modules.borrow_mut().insert(path, value.clone());
                    } else {
                        vm.bump();
                        vm.dynamic.borrow_mut().insert(path.clone());
                        modules.borrow_mut().insert(path, value.clone());
                    }
                    Ok(value)
                })?,
            )?;
            let bytes = sources
                .get(entry)
                .ok_or_else(|| mlua::Error::runtime("missing entry source"))?;
            drop(setup_profile);
            let eval_profile = bead_core::profile::Span::new("markup_eval");
            #[cfg(test)]
            EVAL_CALLS.set(EVAL_CALLS.get() + 1);
            crate::layout::tracks_begin_build();
            let node: mlua::Value = vm.chunk(entry, bytes)?.call(())?;
            drop(eval_profile);
            let _serde_profile = bead_core::profile::Span::new("markup_serde");
            let mut raw = raw_node(lua, node)?;
            let mut remaining = (8 * bead_core::cache::MIB)
                .checked_sub(crate::layout::raw_bytes(&raw))
                .ok_or_else(|| mlua::Error::runtime("markup exceeds 8 MiB"))?;
            expand_fragments(&mut raw, &fragments.borrow(), &mut remaining)?;
            // The expanded size, without a second walk (memo markers count twice).
            Ok((raw, 8 * bead_core::cache::MIB - remaining))
        });
        // A graph hand-over leaves its Luau tables as garbage and the VM may idle from now on:
        // collect them and return the freed pages (several MiB for a 2k/10k graph).
        if crate::graph_data::handed_over() {
            let _ = lua.gc_collect();
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            {
                unsafe extern "C" {
                    fn malloc_trim(pad: usize) -> i32;
                }
                // SAFETY: glibc allocator trim only.
                unsafe { malloc_trim(0) };
            }
        }
        // Live VM allocation after this build (retained module state plus
        // not-yet-collected garbage), not an allocator high-water estimate.
        self.vm_build_bytes.set(lua.used_memory());
        let animating = self.animations.borrow().eager_active(Instant::now());
        let (now, mut bound) = (build_instant(&self.animations), vec![]);
        let result = result
            .map(|(mut raw, raw_bytes)| {
                // A reused memo fragment holds a stale bound marker: rewrite it from its motion.
                markers(&mut raw, &mut |marker| {
                    let Some(picked) = crate::layout::Bound::parse(marker) else {
                        return;
                    };
                    if let Ok(motion) = self.animations.borrow_mut().follow(&picked, now, upstream)
                    {
                        let fresh = motion.marker(now);
                        for field in ["from", "to", "start"] {
                            marker[field] = fresh[field].clone();
                        }
                    }
                    bound.push(picked);
                });
                // Windowed lists read the offset to choose rows. Between row
                // boundaries the authored tree is identical: keep its identity
                // so the materialized cache can update the scroll pose alone.
                // An animation frame changed a value by construction: skip the compare.
                let raw = self
                    .materialized
                    .borrow()
                    .as_ref()
                    .filter(|cached| !animating && *cached.raw == raw)
                    .map_or_else(|| std::rc::Rc::new(raw), |cached| cached.raw.clone());
                (raw, raw_bytes)
            })
            .map_err(|error| diagnostic(entry, error));
        // A failed build may have left modules half-loaded: start the next one fresh.
        if result.is_ok() && vm.globals_clean() {
            *self.vm.borrow_mut() = Some(owned);
        } else {
            let why = if result.is_ok() {
                "globals_not_clean"
            } else {
                "failed_build"
            };
            self.vm_reason.set(why);
        }
        self.animations.borrow_mut().finish_build();
        if let Ok((raw, raw_bytes)) = &result {
            let reads = reads.into_inner();
            let widths = widths.into_inner();
            let windows = windows.into_inner();
            // The tree names these tracks by token, so its charge counts their points.
            let tracks = fresh.into_inner();
            let bytes = raw_bytes
                + tracks.iter().map(|track| track.len() * 16).sum::<usize>()
                + reads
                    .iter()
                    .map(|(k, v)| k.capacity() + 64 + bead_core::cache::value_bytes(v))
                    .sum::<usize>()
                + windows
                    .iter()
                    .map(|dependency| {
                        dependency.binding.capacity() + std::mem::size_of::<WindowDependency>() + 64
                    })
                    .sum::<usize>()
                + widths
                    .iter()
                    .map(|dependency| {
                        dependency.binding.capacity()
                            + dependency.family.capacity()
                            + std::mem::size_of::<WidthDependency>()
                            + 64
                    })
                    .sum::<usize>();
            *self.tracks.borrow_mut() = tracks;
            *self.materialized.borrow_mut() = None;
            // A tree built mid-motion holds interpolated `ui.animate` numbers: never serve it again.
            if !dependency_overflow.get()
                && !animating
                && let Ok(charge) = self.values_budget.reserve(bytes)
            {
                *self.materialized.borrow_mut() = Some(Materialized {
                    raw: raw.clone(),
                    reads,
                    widths,
                    windows,
                    bound,
                    stamp: RefCell::new(stamp),
                    _charge: charge,
                });
            }
        }
        result.map(|(raw, _)| raw)
    }
}
/// Every store binding and action a plugin's rendered subtree carries must be declared.
fn gate(
    id: &str,
    grants: &crate::plugins::Grants,
    value: &mlua::Value,
    depth: usize,
) -> mlua::Result<mlua::Value> {
    let mlua::Value::Table(table) = value else {
        return Ok(value.clone());
    };
    if depth > 64 {
        return Err(mlua::Error::runtime(format!(
            "plugin {id} output nests too deeply"
        )));
    }
    if let Ok(name) = table.raw_get::<String>("__bind")
        && !grants.topic(&name)
    {
        return Err(mlua::Error::runtime(format!(
            "plugin {id} lacks capability topic:{name}"
        )));
    }
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, item) = pair?;
        if let mlua::Value::String(key) = &key
            && key.to_str()?.starts_with("on_")
        {
            let action = match &item {
                mlua::Value::String(name) => Some(name.to_str()?.to_owned()),
                mlua::Value::Table(action) => action.raw_get::<Option<String>>("name")?,
                _ => None,
            };
            if let Some(action) = action
                && !grants.action(&action)
            {
                return Err(mlua::Error::runtime(format!(
                    "plugin {id} lacks capability action:{action}"
                )));
            }
        }
        if matches!(item, mlua::Value::Table(_)) {
            gate(id, grants, &item, depth + 1)?;
        }
    }
    Ok(value.clone())
}
fn normalize(path: &Path) -> Result<PathBuf, String> {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::Normal(s) => result.push(s),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if result.pop() => {}
            _ => return Err("import escapes the UI bundle".into()),
        }
    }
    Ok(result)
}
/// The Luau caller of a bridged host callback: level 1 is the bridge function.
fn source(lua: &Lua, fallback: &Path) -> crate::layout::Source {
    lua.inspect_stack(2, |debug| {
        let source = debug.source();
        crate::layout::Source {
            file: source
                .source
                .as_deref()
                .unwrap_or("")
                .trim_start_matches('@')
                .to_owned(),
            line: debug.current_line().unwrap_or(1),
        }
    })
    .filter(|s| !s.file.is_empty())
    .unwrap_or(crate::layout::Source {
        file: fallback.display().to_string(),
        line: 1,
    })
}

fn diagnostic(entry: &Path, error: mlua::Error) -> Diagnostic {
    let message = error.to_string();
    for line in message.lines() {
        for candidate in line.split_whitespace() {
            if let Some((path, rest)) = candidate.split_once(".luau:")
                && let Some(number) = rest.split(':').next().and_then(|s| s.parse::<usize>().ok())
            {
                return Diagnostic::new(
                    Path::new(&format!("{}.luau", path.trim_matches(['[', '\"', '@']))),
                    number,
                    1,
                    &message,
                );
            }
        }
    }
    // Cached bytecode compiles without a chunk name: "syntax error: LINE: ...".
    let line = message
        .strip_prefix("syntax error: ")
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(line, _)| line.parse().ok())
        .unwrap_or(1);
    Diagnostic::new(entry, line, 1, message)
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    #[test]
    fn scalar_animation_curves_reach_the_target_with_expected_easing() {
        let start = Instant::now();
        let out = ScalarMotion {
            from: 0.,
            to: 1.,
            started: start,
            duration: Duration::from_secs(1),
            curve: Curve::EaseOut,
            sampled: false,
            looping: false,
        };
        assert_eq!(out.value(start), 0.);
        assert!((out.value(start + Duration::from_millis(250)) - 0.578125).abs() < 1e-9);
        assert_eq!(out.value(start + Duration::from_secs(1)), 1.);

        let in_out = ScalarMotion {
            curve: Curve::EaseInOut,
            ..out
        };
        assert!((in_out.value(start + Duration::from_millis(250)) - 0.0625).abs() < 1e-9);
        assert_eq!(in_out.value(start + Duration::from_millis(500)), 0.5);

        let out_back = ScalarMotion {
            curve: Curve::OutBack,
            ..out
        };
        let settle = out_back.value(start + Duration::from_millis(600));
        assert!(settle > 1.09 && settle < 1.11, "soft overshoot is {settle}");
        assert_eq!(out_back.value(start + Duration::from_secs(1)), 1.);
    }

    #[test]
    fn animation_retargets_continuously_and_retires_missing_keys() {
        let start = Instant::now();
        let mut animations = Animations::default();
        animations.begin_build();
        assert_eq!(
            animations.animate_as("x".into(), 0., 0.3, "out-cubic", start, false),
            Ok(0.)
        );
        animations.finish_build();

        animations.begin_build();
        assert_eq!(
            animations.animate_as("x".into(), 100., 0.3, "out-cubic", start, false),
            Ok(0.)
        );
        animations.finish_build();
        let midpoint = start + Duration::from_millis(150);
        animations.begin_build();
        let before_retarget = animations
            .animate_as("x".into(), 100., 0.3, "out-cubic", midpoint, false)
            .unwrap();
        animations.finish_build();
        assert!((before_retarget - 87.5).abs() < 1e-9);

        animations.begin_build();
        let after_retarget = animations
            .animate_as("x".into(), 200., 0.3, "out-cubic", midpoint, false)
            .unwrap();
        animations.finish_build();
        assert_eq!(after_retarget, before_retarget);
        assert!(animations.next_frame(midpoint).is_some());
        assert!(animations.eager_active(midpoint));

        animations.begin_build();
        animations.finish_build();
        assert!(animations.states.is_empty());
        assert!(animations.next_frame(midpoint).is_none());
    }

    #[test]
    fn sampled_markers_keep_frame_pacing_without_blocking_the_raw_cache() {
        let start = Instant::now();
        let mut animations = Animations::default();
        animations.set_frame_interval(Duration::from_millis(8));
        animations.begin_build();
        let motion = animations
            .motion_as(
                "w".into(),
                300.,
                0.2,
                "out-quint",
                start,
                false,
                true,
                Some(120.),
            )
            .unwrap();
        animations.finish_build();
        assert_eq!(
            (motion.from, motion.to),
            (120., 300.),
            "a fresh key starts at `from`"
        );
        let mid = start + Duration::from_millis(100);
        animations.begin_build();
        let motion = animations
            .motion_as("w".into(), 424., 0.2, "out-quint", mid, false, true, None)
            .unwrap();
        animations.finish_build();
        let marker = motion.marker(mid);
        assert!(marker["from"].as_f64().unwrap() > 120. && marker["from"].as_f64().unwrap() < 300.);
        assert_eq!(marker["to"], 424.);
        assert_eq!(marker["curve"], "out-quint");
        assert_eq!(marker["duration"], 0.2);
        // Paced like an eager motion, but the raw tree may be served from the cache.
        assert_eq!(
            animations.next_frame(mid),
            Some(mid + Duration::from_millis(8))
        );
        assert!(!animations.eager_active(mid));
        // Retargeting mid-flight continues from the sampled value.
        let later = mid + Duration::from_millis(100);
        let sampled = motion.value(later);
        animations.begin_build();
        let retarget = animations
            .motion_as("w".into(), 300., 0.2, "out-cubic", later, false, true, None)
            .unwrap();
        animations.finish_build();
        assert_eq!(retarget.from, sampled);
        assert_eq!(retarget.value(later), sampled);
        assert!(
            animations
                .next_frame(later + Duration::from_millis(250))
                .is_none()
        );
        assert!(
            animations
                .motion_as("w".into(), 1., 0.2, "bounce", later, false, true, None)
                .is_err()
        );
        // A pulse loops lo -> hi -> lo and keeps asking for frames; reduced motion holds at hi.
        animations.begin_build();
        let pulse = animations
            .pulse_as("p".into(), 1., 0.5, 1., start, false)
            .unwrap();
        animations.finish_build();
        assert!(pulse.marker(start)["loop"].as_bool().unwrap());
        assert_eq!(pulse.value(start), 0.5);
        assert_eq!(pulse.value(start + Duration::from_secs(1)), 1.);
        assert_eq!(pulse.value(start + Duration::from_secs(2)), 0.5);
        assert!(
            animations
                .next_frame(start + Duration::from_secs(30))
                .is_some()
        );
        assert!(!animations.eager_active(start));
        let held = Animations::default()
            .pulse_as("p".into(), 1., 0.5, 1., start, true)
            .unwrap();
        assert_eq!((held.from, held.to, held.looping), (1., 1., false));
    }

    #[test]
    fn reduced_motion_snaps_and_does_not_arm_a_frame() {
        let mut animations = Animations::default();
        animations.begin_build();
        assert_eq!(
            animations.animate_as("x".into(), 42., 0.3, "out-cubic", Instant::now(), true),
            Ok(42.)
        );
        animations.finish_build();
        assert!(animations.next_frame(Instant::now()).is_none());
        animations.begin_build();
        assert_eq!(
            animations.animate_as("x".into(), 42., 0.3, "out-cubic", Instant::now(), false),
            Ok(42.)
        );
        animations.finish_build();
        assert!(animations.next_frame(Instant::now()).is_none());
    }

    #[test]
    fn animation_deadlines_keep_motion_phase_and_skip_missed_slots() {
        let start = Instant::now();
        let end = start + Duration::from_secs(1);
        let interval = Duration::from_nanos(16_667_000);
        for (elapsed, expected) in [
            (Duration::ZERO, Duration::from_nanos(16_667_000)),
            (
                Duration::from_micros(1_500),
                Duration::from_nanos(16_667_000),
            ),
            (Duration::from_millis(35), Duration::from_nanos(50_001_000)),
        ] {
            assert_eq!(
                animation_frame_deadline(start + elapsed, start, interval, end),
                start + expected
            );
        }

        let refreshed = animation_frame_deadline(
            start + Duration::from_millis(35),
            start,
            Duration::from_millis(20),
            end,
        );
        assert_eq!(refreshed, start + Duration::from_millis(40));

        let motion_end = start + Duration::from_millis(55);
        assert_eq!(
            animation_frame_deadline(
                start + Duration::from_nanos(50_001_000),
                start,
                interval,
                motion_end,
            ),
            motion_end,
            "the final animation frame is scheduled exactly at its end"
        );
        assert_eq!(
            animation_frame_deadline(start, start, interval, start + Duration::from_millis(10),),
            start + Duration::from_millis(10),
            "a short motion ends before its first frame slot"
        );
    }

    #[test]
    fn animation_deadlines_follow_independent_display_intervals() {
        let start = Instant::now();
        let intervals = [
            Duration::from_nanos(1_000_000_000_000 / 60_000),
            Duration::from_nanos(1_000_000_000_000 / 120_000),
        ];
        let mut deadlines = Vec::new();
        for interval in intervals {
            let mut animations = Animations::default();
            animations.set_frame_interval(interval);
            animations.states.insert(
                "x".into(),
                ScalarMotion {
                    from: 0.,
                    to: 0.,
                    started: start,
                    duration: Duration::from_secs(1),
                    curve: Curve::Linear,
                    sampled: false,
                    looping: false,
                },
            );
            animations.begin_build();
            animations
                .animate_as("x".into(), 1., 0.3, "linear", start, false)
                .unwrap();
            deadlines.push(animations.next_frame(start).unwrap());
        }
        assert_eq!(deadlines[0] - start, intervals[0]);
        assert_eq!(deadlines[1] - start, intervals[1]);
        assert!(deadlines[1] < deadlines[0]);
    }

    #[test]
    fn rejected_animation_candidate_restores_motion_and_current_interval() {
        let start = Instant::now();
        let interval = Duration::from_nanos(1_000_000_000_000 / 120_000);
        let mut animations = Animations::default();
        animations.set_frame_interval(interval);
        animations.states.insert(
            "x".into(),
            ScalarMotion {
                from: 0.,
                to: 0.,
                started: start,
                duration: Duration::from_secs(1),
                curve: Curve::Linear,
                sampled: false,
                looping: false,
            },
        );
        animations.begin_build();
        animations
            .animate_as("x".into(), 1., 0.3, "linear", start, false)
            .unwrap();
        let snapshot = AnimationSnapshot(animations.clone());
        let snapshot_deadline = snapshot.0.next_frame(start).unwrap();
        let rejected = start + Duration::from_millis(5);
        animations.set_frame_interval(Duration::from_millis(16));
        animations.begin_build();
        animations
            .animate_as("x".into(), 9., 0.3, "linear", rejected, false)
            .unwrap();

        animations.restore(snapshot);
        assert_eq!(animations.frame_interval(), Duration::from_millis(16));
        assert_eq!(animations.states["x"].to, 1.);
        assert!(animations.next_frame(start).unwrap() > snapshot_deadline);
    }
}

#[cfg(test)]
mod window_dependency_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn same_virtual_list_window_skips_actual_markup_evaluation() {
        let entry = PathBuf::from("ui/main.luau");
        let mut sources = Sources::new();
        sources.insert(
            entry.clone(),
            br#"local ui=require("bead.ui")
return ui.Box{id="root",text=tostring(ui.window_index(ui.bind("scroll"),10,0,200))}"#
                .to_vec(),
        );
        let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
        let offset = Cell::new(2.);
        let resolve = |name: &str| {
            if name == "scroll" {
                Ok(Value::Number(offset.get()))
            } else {
                Err(Diagnostic::new(Path::new("test"), 1, 1, "unknown store"))
            }
        };
        reset_eval_calls();
        frontend.build(&entry, &resolve).unwrap();
        assert_eq!(eval_calls(), 1);
        offset.set(8.);
        frontend.build(&entry, &resolve).unwrap();
        assert_eq!(eval_calls(), 1, "same row window should reuse the raw tree");
        offset.set(25.);
        frontend.build(&entry, &resolve).unwrap();
        assert_eq!(
            eval_calls(),
            2,
            "crossing a row boundary should re-evaluate Luau"
        );
    }

    fn counter_entry() -> (PathBuf, Sources) {
        let entry = PathBuf::from("ui/main.luau");
        let mut sources = Sources::new();
        sources.insert(
            entry.clone(),
            br#"local ui=require("bead.ui")
return ui.Box{id="root",text=tostring(ui.resolve_for_check(ui.bind("n")))}"#
                .to_vec(),
        );
        (entry, sources)
    }

    #[test]
    fn b0561_a_changed_read_is_named_and_a_fresh_vm_names_its_reason() {
        let (entry, sources) = counter_entry();
        let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
        assert_eq!(frontend.vm_reason.get(), "first_build");
        let n = Cell::new(1.);
        let resolve = |name: &str| match name {
            "n" => Ok(Value::Number(n.get())),
            _ => Err(Diagnostic::new(Path::new("test"), 1, 1, "unknown store")),
        };
        frontend.build(&entry, &resolve).unwrap();
        assert!(frontend.vm.borrow().is_some());
        let reads = frontend
            .materialized
            .borrow()
            .as_ref()
            .unwrap()
            .reads
            .clone();
        assert!(
            reads.contains_key("n"),
            "the build must record its read of n"
        );
        assert_eq!(first_changed_read(&reads, &resolve), None);
        n.set(2.);
        assert_eq!(first_changed_read(&reads, &resolve), Some("n"));
        frontend.release_vm();
        assert_eq!(frontend.vm_reason.get(), "idle_release");
    }

    #[test]
    fn b0561_repeat_prefix_matches_the_per_byte_format() {
        let old = |id: &str, key: &str| {
            format!(
                "{id}.k{}.",
                key.bytes().map(|b| format!("{b:02x}")).collect::<String>()
            )
        };
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for round in 0..200 {
            let key: String = (0..1 + round % 40)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    char::from_u32((seed % 0x3000) as u32 + 1).unwrap_or('x')
                })
                .collect();
            assert_eq!(repeat_prefix("bar.list", &key), old("bar.list", &key));
        }
        assert_eq!(
            repeat_prefix("a", "k\u{e5}\u{1f600}"),
            old("a", "k\u{e5}\u{1f600}")
        );
    }

    #[test]
    fn b0561_the_frontend_shares_the_cached_bytecode() {
        let (entry, sources) = counter_entry();
        let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
        let shared = bytecode(&sources[&entry]).unwrap();
        assert!(Arc::ptr_eq(&frontend.compiled[&entry], &shared));
    }
}
/// B0629: the corpus every Lua -> RawNode -> ViewSpec change is checked on.
#[cfg(test)]
mod b0629_tests {
    use super::*;
    use crate::layout::{PROPERTIES, REFERENCE, ViewSpec, b0629_tests::dump};

    /// The compiled `allowed` table holds exactly the properties, and the installed constructors
    /// take every one of them and still reject an unknown name.
    #[test]
    fn b0629_allowed_chunk_holds_exactly_the_properties() {
        let lua = Lua::new();
        let chunk = allowed_chunk() + "\nreturn allowed";
        let allowed: Table = lua.load(chunk).eval().unwrap();
        let mut names: Vec<String> = allowed
            .pairs::<String, bool>()
            .map(|pair| pair.map(|(name, on)| if on { name } else { String::new() }))
            .collect::<mlua::Result<_>>()
            .unwrap();
        names.sort();
        let mut expected: Vec<String> = PROPERTIES.iter().map(|name| name.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
        let list: Vec<String> = PROPERTIES.iter().map(|name| format!("{name:?}")).collect();
        let entry = PathBuf::from("ui/main.luau");
        let mut sources = Sources::new();
        let script = format!(
            r#"local ui=require("bead.ui")
for _, name in {{{}}} do
    local ok, message = pcall(ui.Box, {{[name] = 0}})
    if not ok then error("rejected " .. name .. ": " .. tostring(message)) end
end
local ok, message = pcall(ui.Box, {{bogus = 0}})
assert(not ok and string.find(message, "unknown Box property bogus", 1, true), "bogus passed")
return ui.Box{{id="root"}}"#,
            list.join(",")
        );
        sources.insert(entry.clone(), script.into_bytes());
        let frontend = LuauFrontEnd::new(&entry, &sources).unwrap();
        let raw = frontend.build(&entry, &|_| Ok(Value::Number(0.)));
        assert!(raw.is_ok(), "{:?}", raw.err());
    }

    /// B0614's generated kit page: `n` cards, each a title and a switch.
    fn page(n: usize) -> String {
        let mut s = String::from("local ui=require('bead.ui')\nlocal kit=require('bead.kit')\n");
        s += "return ui.Column{id='page',width=600,gap=8,\n";
        for i in 0..n {
            s += &format!(
                " kit.Card{{id='c{i}',width=560,height=48,ui.Row{{id='r{i}',height=32,gap=8,\
                 align='center',ui.Text{{id='t{i}',text='Row {i} title',height=20,font_size=14,\
                 color='onSurface',grow=1}},kit.Switch{{id='s{i}',checked={},\
                 aria_label='S{i}'}}}}}},\n",
                i % 2 == 0
            );
        }
        s + "}\n"
    }

    /// Builds every entry of the corpus once and hands `each` its tree and resolver: kit-gallery's
    /// main with B0614's p1/p2/p3 beside it, then every view of every example that builds.
    fn corpus(mut each: impl FnMut(&Path, &RawNode, &Resolve<'_>)) -> usize {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let fonts = manifest.join("../bead-test/fonts");
        let files = vec![
            fonts.join("IBMPlexSans.ttf"),
            fonts.join("FixtureSymbols.ttf"),
        ];
        let picker: crate::transcript::Picker = Arc::new(move |_| files.clone());
        let examples = manifest.join("../../examples");
        let gallery = std::env::temp_dir().join(format!("b0629-{}", std::process::id()));
        std::fs::create_dir_all(gallery.join("view")).unwrap();
        let source = examples.join("kit-gallery");
        std::fs::copy(source.join("palette.json"), gallery.join("palette.json")).unwrap();
        for file in ["art.svg", "behavior.luau", "bundle.json", "main.luau"] {
            let view = Path::new("view").join(file);
            std::fs::copy(source.join(&view), gallery.join(&view)).unwrap();
        }
        for (name, cards) in [("p1", 2), ("p2", 5), ("p3", 20)] {
            std::fs::write(gallery.join(format!("view/{name}.luau")), page(cards)).unwrap();
        }
        let mut roots: Vec<PathBuf> = std::fs::read_dir(&examples)
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|root| root.join("view").is_dir() && !root.ends_with("kit-gallery"))
            .collect();
        roots.sort();
        roots.insert(0, gallery.clone());
        let mut built = 0;
        for root in &roots {
            let mut views: Vec<PathBuf> = std::fs::read_dir(root.join("view"))
                .unwrap()
                .map(|item| Path::new("view").join(item.unwrap().file_name()))
                .filter(|view| view.extension().is_some_and(|e| e == "luau"))
                .filter(|view| !view.ends_with("behavior.luau"))
                .collect();
            views.sort();
            for entry in views {
                let Ok((generation, stores)) = crate::generation::Generation::load_with_picker(
                    crate::generation::Origin::Dir(root),
                    &entry,
                    &Default::default(),
                    0,
                    Some(picker.clone()),
                    &Default::default(),
                    &Default::default(),
                ) else {
                    continue;
                };
                let resolve: &Resolve<'_> = &|name| match name {
                    "bead.viewport.width" => Ok(Value::Number(1200.)),
                    "bead.viewport.height" => Ok(Value::Number(800.)),
                    _ => generation.script.resolve(name, &stores),
                };
                let sources = &generation.sources;
                let Ok(frontend) =
                    LuauFrontEnd::new_with_picker(&entry, sources, Some(picker.clone()), None)
                else {
                    continue;
                };
                if let Ok(raw) = frontend.build(&entry, resolve) {
                    each(root.join(&entry).as_path(), raw.as_ref(), resolve);
                    built += 1;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&gallery);
        built
    }

    /// t3 on the corpus: every tree its builds converted reads the same directly as through serde,
    /// and none of them needed serde's path.
    #[test]
    fn b0629_direct_reading_equals_from_value_on_the_corpus() {
        direct::CHECK.set(Some(Default::default()));
        let built = corpus(|_, _, _| {});
        let (count, fallbacks, failures) = direct::CHECK.take().unwrap();
        println!("B0629 t3: {built} entries, {count} trees, {fallbacks} on serde's path");
        let first = failures
            .first()
            .map(|f| f.chars().take(4000).collect::<String>());
        let differ = failures.len();
        assert!(
            differ == 0 && fallbacks == 0 && count >= built,
            "direct != from_value on {differ} of {count} trees, {fallbacks} fell back: {first:?}"
        );
    }

    /// t3 on edge tables: whether the direct reading is used (`true`) or serde's (an error, or a
    /// shape left to serde), and in both cases `raw_node` returns exactly what serde returns.
    #[test]
    fn b0629_direct_reading_equals_from_value_on_edge_tables() {
        let lua = Lua::new();
        lua.globals()
            .set("arrayMarker", lua.array_metatable())
            .unwrap();
        let node = |props: &str| {
            format!(
                "return {{kind='box', props={props}, children=setmetatable({{}}, arrayMarker), \
                 source={{file='f.luau', line=3}}}}"
            )
        };
        let nest = |n: usize| format!("{}{{}}{}", "{x=".repeat(n), "}".repeat(n));
        let chain = |levels: usize| {
            format!(
                "local n = {{kind='text', props={{text='leaf'}}, children={{}}, \
                 source={{file='f', line=0}}}}\nfor i = 1, {levels} do n = {{kind='box', \
                 props={{}}, children=setmetatable({{n}}, arrayMarker), source={{file='f', \
                 line=i}}}} end\nreturn n"
            )
        };
        let bare = "kind='box', props={}, children={}";
        let cases = [
            (
                "plain",
                node("{id='a', width=10, opacity=0.5, text='hi', on=true}"),
                true,
            ),
            ("empty props", node("{}"), true),
            (
                "empty table and array marker",
                node("{a={}, b=setmetatable({}, arrayMarker)}"),
                true,
            ),
            (
                "plain empty children",
                format!("return {{{bare}, source={{file='f', line=1}}}}"),
                true,
            ),
            (
                "integers and floats",
                node("{a=1, b=1.5, c=-0.0, d=2^53, e=2^63, f=-7}"),
                true,
            ),
            (
                "nan and inf",
                node("{a=0/0, b=math.huge, c=-math.huge}"),
                true,
            ),
            ("mixed array and map", node("{a={1, 2, x=3}}"), true),
            ("integer-keyed array", node("{a={[1]='x', [2]='y'}}"), true),
            (
                "shared table",
                format!("local c = {{r=1}}\n{}", node("{a=c, b=c}")),
                true,
            ),
            (
                "scope",
                format!("return {{{bare}, source={{file='f', line=2}}, scope='s.'}}"),
                true,
            ),
            (
                "nested to the limit",
                node(&format!("{{a={}}}", nest(125))),
                true,
            ),
            (
                "nested past the limit",
                node(&format!("{{a={}}}", nest(126))),
                false,
            ),
            ("children nested to the limit", chain(63), true),
            ("children nested past the limit", chain(64), false),
            (
                "unknown field",
                format!("return {{{bare}, source={{file='f', line=1}}, extra=1}}"),
                false,
            ),
            ("missing field", format!("return {{{bare}}}"), false),
            ("integer key", node("{a={[2]=5, y=1}}"), false),
            ("float key", node("{a={[1.5]='x'}}"), false),
            ("nil hole", node("{a={1, nil, 3}}"), false),
            ("non-UTF-8 text", node("{text='\\xff'}"), false),
            ("function", node("{f=print}"), false),
            (
                "recursive props",
                format!("local p = {{}}\np.me = p\n{}", node("p")),
                false,
            ),
            ("unknown kind", node("{}").replace("'box'", "'nope'"), false),
            (
                "source with another key",
                format!("return {{{bare}, source={{file='f', line=1, column=2}}}}"),
                false,
            ),
            (
                "negative line",
                format!("return {{{bare}, source={{file='f', line=-1}}}}"),
                false,
            ),
        ];
        let mut failures = Vec::new();
        for (name, source, fast) in &cases {
            let value: mlua::Value = lua.load(source.as_str()).eval().unwrap();
            let direct = direct::node(&lua, &value, 0);
            let used = direct::agrees(&lua, &value, direct.as_ref());
            let text = |raw: RawNode| format!("{raw:?}");
            let serde = lua.from_value::<RawNode>(value.clone());
            let serde = serde.map(text).map_err(|e| e.to_string());
            let read = raw_node(&lua, value).map(text).map_err(|e| e.to_string());
            if used != Ok(*fast) || read != serde {
                failures.push(format!(
                    "{name}: direct {used:?} (want {fast}), {read:?} vs {serde:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "direct != from_value: {failures:#?}");
        let unknown = cases.iter().find(|case| case.0 == "unknown field").unwrap();
        let unknown = lua.load(unknown.1.as_str()).eval::<mlua::Value>().unwrap();
        let error = raw_node(&lua, unknown).err().map(|e| e.to_string());
        let expected = "unknown field `extra`, expected one of `kind`, `props`, `children`, \
                        `source`, `scope`";
        assert!(
            error.is_some_and(|e| e.contains(expected)),
            "deny_unknown_fields text"
        );
    }

    /// t1: every node of the corpus is the same view whether `from_raw` reads its properties by
    /// slot or, as before, by name.
    #[test]
    fn b0629_slots_and_name_lookups_build_the_same_views() {
        crate::layout::PINNED_CLOCK.set(Some(1_000_000_000));
        let mut nodes = 0;
        let built = corpus(|path, raw, resolve| {
            let view = |reference: bool| {
                REFERENCE.set(reference);
                let view = ViewSpec::from_raw(raw, resolve);
                REFERENCE.set(false);
                view.map_or_else(|error| format!("{error:?}\n"), |view| dump(&view))
            };
            let (old, new) = (view(true), view(false));
            nodes += old.lines().count();
            let first = old.lines().zip(new.lines()).find(|(old, new)| old != new);
            assert!(
                old == new,
                "{}: slot != name lookup: {first:?}",
                path.display()
            );
        });
        crate::layout::PINNED_CLOCK.set(None);
        println!("B0629 t1: {built} entries, {nodes} nodes");
        assert!(
            built >= 8 && nodes >= 400,
            "corpus: {built} entries, {nodes} nodes"
        );
    }
}
