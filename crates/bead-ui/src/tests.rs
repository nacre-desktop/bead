// SPDX-License-Identifier: MIT
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT: AtomicU64 = AtomicU64::new(0);
pub(super) struct Fixture(pub(super) PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "bead-reload-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("palette.json"),
            r#"{"formatVersion":1,"colours":{"surface":"101010"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("main.json"),
            r#"{
 "version":1,"script":"behavior.luau","width":100,
 "bounds":{"x":0,"y":0,"w":100,"h":100},
 "includes":["content.json"],"nodes":[]
}"#,
        )
        .unwrap();
        fs::write(root.join("content.json"),r#"{"nodes":[
 {"id":"search","input":"search.text","scroll":"scroll","bind":{"text":"label"},"draw":{"type":"text","rect":{"x":0,"y":0,"w":100,"h":20},"text":"placeholder","family":"sans-serif","size":12,"color":[255,255,255,255]}},
 {"id":"toggle","action":"toggle","draw":{"type":"rounded","rect":{"x":0,"y":25,"w":50,"h":20},"radius":5,"fill":[30,30,30,255],"border":null}}
]}"#).unwrap();
        let fixture = Self(root);
        fixture.behavior("default");
        fixture
    }
    fn behavior(&self, default: &str) {
        fs::write(
            self.0.join("behavior.luau"),
            format!(
                r#"return {{
 stores={{["search.text"]="{default}",["panel.open"]=true,["scroll.y"]=0}},
 actions={{toggle=function(s) s["panel.open"]=not s["panel.open"] end,
 scroll=function(s,d) s["scroll.y"]+=d end,
 fail=function(s) s["search.text"]="lost"; error("deliberate action failure") end}},
 computed={{label=function(s) return s["search.text"] end}}
}}"#
            ),
        )
        .unwrap();
    }
    pub(super) fn session(&self) -> Session {
        let fallback = Scene::empty(100., 100.);
        let mut session = Session::new(
            self.0.clone(),
            "main.json".into(),
            self.0.join("palette.json"),
            Palette::read(&self.0.join("palette.json")).unwrap(),
            fallback,
        );
        let scene = session.reload().unwrap();
        session.commit(scene);
        session
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
// B0579: this test binary's allocator counts each thread's allocations (a test runs on its own).
use std::alloc::{GlobalAlloc, Layout, System};
thread_local! {
    static ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
struct Counting;
// SAFETY: every call goes to the system allocator unchanged; this only counts them.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.realloc(ptr, layout, size) }
    }
}
#[global_allocator]
static COUNTING: Counting = Counting;
/// What `f` returns, and the allocations and reallocations it made on this thread.
pub(super) fn allocations<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = ALLOCATIONS.get();
    let value = f();
    (value, ALLOCATIONS.get() - before)
}
#[test]
fn external_projector_refreshes_without_local_edits_and_keeps_atomic_failure() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let external = std::rc::Rc::new(std::cell::RefCell::new("default".to_owned()));
    let current = external.clone();
    session.set_projector(Box::new(move |_| {
        let value = current.borrow().clone();
        if value == "broken" {
            return Err(Diagnostic::new(
                Path::new("external"),
                1,
                1,
                "service failure",
            ));
        }
        Ok(BTreeMap::from([("search.text".into(), Value::Text(value))]))
    }));
    assert!(session.update(BTreeMap::new()).unwrap().is_none());
    *external.borrow_mut() = "fresh".into();
    let scene = session.update(BTreeMap::new()).unwrap().unwrap();
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("default".into()))
    );
    assert!(
        scene
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Text { text, .. } if text == "fresh"))
    );
    session.commit(scene);
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("fresh".into()))
    );
    assert!(session.update(BTreeMap::new()).unwrap().is_none());
    *external.borrow_mut() = "broken".into();
    assert!(session.update(BTreeMap::new()).is_err());
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("fresh".into()))
    );
    assert!(session.pending.is_none());
}

#[test]
fn writing_a_bound_list_is_a_view_error_not_a_panic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::create_dir_all(fixture.0.join("ui")).unwrap();
    fs::write(
        fixture.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nlocal rows=ui.resolve_for_check(ui.bind('rows'))\nrows[1].id=2\nreturn ui.Box{id='panel',width=100,height=40}",
    )
    .unwrap();
    fs::write(
        fixture.0.join("ui/behavior.luau"),
        "return {stores={rows={{id=1}}},actions={},computed={}}",
    )
    .unwrap();
    session.entry = "ui/main.luau".into();
    let error = session.reload().err().expect("write must fail").to_string();
    assert!(error.contains("readonly"), "{error}");
}
#[test]
fn forty_unchanged_projection_wakeups_do_not_materialize_or_build_luau() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::create_dir_all(fixture.0.join("ui")).unwrap();
    fs::write(
        fixture.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nreturn ui.Box{id='panel',width=100,height=40,ui.Text{id='label',text='fixed'}}",
    )
    .unwrap();
    fs::write(
        fixture.0.join("ui/behavior.luau"),
        "return {stores={},actions={},computed={}}",
    )
    .unwrap();
    session.entry = "ui/main.luau".into();
    generation::reset_materialize_calls();
    frontend::reset_build_calls();
    let first = session.reload().unwrap();
    session.commit(first);
    assert_eq!(
        generation::materialize_calls(),
        1,
        "first frame materializes once"
    );
    assert_eq!(frontend::build_calls(), 1, "first frame builds Luau once");
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let projected = calls.clone();
    session.set_projector(Box::new(move |_| {
        projected.set(projected.get() + 1);
        Ok(BTreeMap::new())
    }));
    for _ in 0..40 {
        assert!(session.update(BTreeMap::new()).unwrap().is_none());
    }

    assert_eq!(calls.get(), 40);
    assert_eq!(generation::materialize_calls(), 1);
    assert_eq!(frontend::build_calls(), 1);
}
#[test]
fn coalesced_projection_is_bounded_and_rejects_a_failed_final_reply_atomically() {
    for fail in [false, true] {
        let fixture = Fixture::new();
        let mut session = fixture.session();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = calls.clone();
        session.set_projector(Box::new(move |_| {
            let n = count.get() + 1;
            count.set(n);
            if n == 2 && fail {
                return Err(Diagnostic::new(Path::new("external"), 1, 1, "late failure"));
            }
            Ok(BTreeMap::from([(
                "search.text".into(),
                Value::Text(if n == 1 { "pending" } else { "ready" }.into()),
            )]))
        }));
        session.set_projection_coalescing(true);
        let result = session.update(BTreeMap::new());
        assert_eq!(
            calls.get(),
            2,
            "one recheck, with no waiting or unbounded loop"
        );
        assert_eq!(
            session.stores.get("search.text"),
            Some(&Value::Text("default".into()))
        );
        if fail {
            assert!(result.is_err());
            assert!(session.pending.is_none());
        } else {
            let scene = result.unwrap().unwrap();
            assert!(
                scene
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Text { text, .. } if text == "ready"))
            );
            session.commit(scene);
            assert_eq!(
                session.stores.get("search.text"),
                Some(&Value::Text("ready".into()))
            );
        }
    }
}
#[test]
fn normalized_entry_and_final_palette_and_watch_race_checks() {
    let fixture = Fixture::new();
    let (generation, stores) =
        Generation::load(&fixture.0, Path::new("./main.json"), &Stores::default(), 1).unwrap();
    assert!(
        !generation
            .scene(
                &stores,
                &Palette::read(&fixture.0.join("palette.json")).unwrap(),
                true
            )
            .unwrap()
            .primitives
            .is_empty()
    );
    let mut session = fixture.session();
    session.reload().unwrap();
    session.watch_revision.fetch_add(1, Ordering::SeqCst);
    assert!(
        session
            .check_sources()
            .unwrap_err()
            .message
            .contains("superseded")
    );
    session.reload().unwrap();
    fs::write(
        fixture.0.join("palette.json"),
        r#"{"formatVersion":1,"colours":{"surface":"202020"}}"#,
    )
    .unwrap();
    assert!(
        session
            .check_sources()
            .unwrap_err()
            .message
            .contains("palette changed")
    );
}
#[test]
fn external_palette_watch_survives_atomic_replacements() {
    let fixture = Fixture::new();
    let palette = fixture.0.with_extension("palette.json");
    let temporary = fixture.0.with_extension("palette.tmp");
    fs::copy(fixture.0.join("palette.json"), &palette).unwrap();
    let mut session = fixture.session();
    session.palette_path = palette.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    session
        .watch(Box::new(move |event| {
            let _ = sender.send(event);
        }))
        .unwrap();
    for color in ["202020", "303030"] {
        while receiver.try_recv().is_ok() {}
        fs::write(
            &temporary,
            format!(r#"{{"formatVersion":1,"colours":{{"surface":"{color}"}}}}"#),
        )
        .unwrap();
        fs::rename(&temporary, &palette).unwrap();
        receiver
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        // A rename can produce several events; simulate the runtime's debounce.
        while receiver
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_ok()
        {}
        let scene = session.reload().unwrap();
        session.check_sources().unwrap();
        session.commit(scene);
    }
    drop(session);
    fs::remove_file(palette).unwrap();
}

#[test]
fn runtime_palette_before_a_generation_commits_in_memory_without_writing_palette_file() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    session.generation = None;
    let path = fixture.0.join("palette.json");
    let original = fs::read(&path).unwrap();
    let overlay =
        Palette(std::collections::HashMap::from([("primary".into(), [20, 40, 60, 255])]).into());
    assert!(
        session
            .set_runtime_palette(overlay.clone())
            .unwrap()
            .is_none()
    );
    assert_eq!(session.palette.get("primary").unwrap(), [20, 40, 60, 255]);
    assert_eq!(
        session.runtime_palette.unwrap().get("primary").unwrap(),
        [20, 40, 60, 255]
    );
    assert_eq!(fs::read(path).unwrap(), original);
}
#[test]
fn focused_input_open_panel_and_scroll_survive_recreated_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let scene = session.click(5., 5.).unwrap().unwrap();
    session.commit(scene);
    let scene = session.key("saved 😀", false).unwrap().unwrap();
    session.commit(scene);
    let scene = session.scroll(5., 5., 42., false).unwrap().unwrap();
    session.commit(scene);
    let focused = session.stores.get("bead.focused").cloned();
    fixture.behavior("new default must not reset the input");
    let scene = session.reload().unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("defaultsaved 😀".into()))
    );
    assert_eq!(session.stores.get("scroll.y"), Some(&Value::Number(42.)));
    assert_eq!(session.stores.get("panel.open"), Some(&Value::Bool(true)));
    assert_eq!(session.stores.get("bead.focused"), focused.as_ref());
    let scene = session.key("!", false).unwrap().unwrap();
    session.commit(scene);
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("defaultsaved 😀!".into()))
    );
    let scene = session.click(5., 30.).unwrap().unwrap();
    session.commit(scene);
    let scene = session.reload().unwrap();
    session.commit(scene);
    assert_eq!(session.stores.get("panel.open"), Some(&Value::Bool(false)));
}
#[test]
fn a_broken_dependency_keeps_the_entire_old_generation_and_fix_clears_error() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let old = fs::read(fixture.0.join("content.json")).unwrap();
    let revision = session.generation.as_ref().unwrap().revision;
    fixture.behavior("should remain default");
    fs::write(fixture.0.join("content.json"), "{\n broken").unwrap();
    let error = session.reload().err().unwrap();
    assert_eq!(error.file, "content.json");
    assert_eq!(error.line, 2);
    let overlay = session.reject(error.to_string());
    assert!(overlay.primitives.len() > session.current.primitives.len());
    assert_eq!(session.generation.as_ref().unwrap().revision, revision);
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("default".into()))
    );
    fs::write(fixture.0.join("content.json"), old).unwrap();
    let scene = session.reload().unwrap();
    session.commit(scene);
    assert!(session.error.is_none());
    assert_eq!(session.current.primitives.len(), 2);
    assert_eq!(
        session.stores.get("search.text"),
        Some(&Value::Text("default".into()))
    );
}
#[test]
fn failed_actions_and_schema_migrations_roll_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let before = session.stores.values().clone();
    assert!(
        session
            .generation
            .as_ref()
            .unwrap()
            .script
            .action("fail", &session.stores, Value::Bool(true))
            .is_err()
    );
    assert_eq!(session.stores.values(), &before);
    let source = fs::read_to_string(fixture.0.join("behavior.luau"))
        .unwrap()
        .replace(r#"["search.text"]="default""#, r#"["search.text"]=1"#);
    fs::write(fixture.0.join("behavior.luau"), source).unwrap();
    assert!(
        session
            .reload()
            .err()
            .unwrap()
            .message
            .contains("changes type")
    );
    assert_eq!(session.stores.values(), &before);
}
#[test]
fn a_failed_action_keeps_a_bar_height_view_while_a_failed_reload_keeps_its_banner() {
    let fixture = Fixture::new();
    // A bar-height root (under 100 px), whose second control runs the failing action.
    let main = fs::read_to_string(fixture.0.join("main.json"))
        .unwrap()
        .replace(r#""h":100"#, r#""h":40"#);
    fs::write(fixture.0.join("main.json"), main).unwrap();
    let content = fs::read_to_string(fixture.0.join("content.json"))
        .unwrap()
        .replace(r#""action":"toggle""#, r#""action":"fail""#);
    fs::write(fixture.0.join("content.json"), content).unwrap();
    let mut session = fixture.session();
    let ids = |session: &Session| {
        session
            .current_nodes
            .iter()
            .map(|node| node.id.clone())
            .collect::<Vec<_>>()
    };
    let (nodes, primitives, stores) = (
        ids(&session),
        session.current.primitives.len(),
        session.stores.values().clone(),
    );
    let error = session.click(5., 30.).err().unwrap();
    assert!(error.message.contains("deliberate action failure"));
    // B0394: the host rejects the stage; the view stays as it was, with no banner.
    let kept = session.reject(error.to_string());
    assert!(session.error.is_none());
    assert_eq!(kept.primitives.len(), primitives);
    assert_eq!(ids(&session), nodes);
    assert_eq!(session.stores.values(), &stores);
    // A broken reload of the same view still shows its banner.
    fs::write(fixture.0.join("content.json"), "{\n broken").unwrap();
    let error = session.reload().err().unwrap();
    let overlay = session.reject(error.to_string());
    assert!(session.error.is_some());
    assert!(overlay.primitives.len() > session.current.primitives.len());
}
#[test]
fn a_runtime_budget_overrun_keeps_the_view_without_the_banner() {
    let fixture = Fixture::new();
    fixture.behavior("default");
    fs::write(
        fixture.0.join("behavior.luau"),
        r#"return {
 stores={["search.text"]="a",["panel.open"]=true,["scroll.y"]=0,burn=false},
 actions={toggle=function(s) s["panel.open"]=not s["panel.open"] end,scroll=function(s,d) s["scroll.y"]+=d end,fail=function(s) end},
 computed={label=function(s) if s.burn then local n=0 while true do n+=1 end end return s["search.text"] end}
}"#,
    )
    .unwrap();
    let mut session = fixture.session();
    let (primitives, offset) = (session.current.primitives.len(), session.current.offset);
    let error = session
        .update(BTreeMap::from([("burn".into(), Value::Bool(true))]))
        .err()
        .unwrap();
    assert!(error.message.contains("exceeded 50 ms"), "{error}");
    let kept = session.reject(error.to_string());
    assert!(session.error.is_none());
    assert_eq!(kept.offset, offset);
    assert_eq!(kept.primitives.len(), primitives);
    // A source fault still shows the banner.
    fs::write(fixture.0.join("content.json"), "{\n broken").unwrap();
    let error = session.reload().err().unwrap();
    session.reject(error.to_string());
    assert!(session.error.is_some());
}
#[test]
fn a_budget_overrun_is_retried_and_its_notice_clears() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fixture.behavior("default");
    let good = fs::read(fixture.0.join("behavior.luau")).unwrap();
    fs::write(
        fixture.0.join("behavior.luau"),
        "local n = 0\nwhile true do n += 1 end\nreturn {stores={},actions={},computed={}}",
    )
    .unwrap();
    let error = session.reload().err().unwrap();
    assert!(error.message.contains("exceeded 50 ms"), "{error}");
    session.reject(error.to_string());
    assert!(session.error.is_some());
    // The overrun was transient: the next change retries the reload and clears the notice.
    fs::write(fixture.0.join("behavior.luau"), good).unwrap();
    let scene = session.update(BTreeMap::new()).unwrap().unwrap();
    session.commit(scene);
    assert!(session.error.is_none());
    assert!(!session.retry_reload && !session.source_fault);
}
#[test]
fn a_failed_render_notice_clears_after_a_later_render_but_a_broken_source_keeps_it() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    session.reject("transient render overrun".into());
    let scene = session
        .update(BTreeMap::from([("scroll.y".into(), Value::Number(1.))]))
        .ok()
        .flatten();
    if let Some(scene) = scene {
        session.commit(scene);
        assert!(session.error.is_none());
    }
    fs::write(fixture.0.join("content.json"), "{\n broken").unwrap();
    let error = session.reload().err().unwrap();
    session.reject(error.to_string());
    assert!(session.source_fault && session.error.is_some());
}
#[test]
fn cycles_script_errors_and_changes_during_staging_are_rejected() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let script=script::Script::load(b"return { stores={},actions={},computed={a=function(s) return s.b end,b=function(s) return s.a end}}",Path::new("cycle.luau")).unwrap();
    assert!(
        script
            .validate_computed(&Stores::default())
            .unwrap_err()
            .message
            .contains("cycle")
    );
    let old = session.stores.values().clone();
    let _scene = session.reload().unwrap();
    fs::write(fixture.0.join("content.json"), "{}").unwrap();
    assert!(session.check_sources().is_err());
    session.reject("changed during staging".into());
    assert_eq!(session.stores.values(), &old);
    let error = script::Script::load(b"return {\n stores = ???\n}", Path::new("syntax.luau"))
        .err()
        .unwrap();
    assert_eq!(error.file, "syntax.luau");
    assert_eq!(error.line, 2);
}
#[test]
fn mounted_module_syntax_errors_report_their_file_and_line() {
    let path = Path::new("plugins/greeting/widget.luau");
    let sources = frontend::Sources::from([(
        path.to_path_buf(),
        b"return {\n  id = 1,\n  render = function()\n    return 1\n  end,\n  x = = 2,\n}".to_vec(),
    )]);
    let error = frontend::LuauFrontEnd::new(Path::new("view/main.luau"), &sources)
        .err()
        .unwrap();
    assert_eq!(
        (error.file.as_str(), error.line),
        (path.to_str().unwrap(), 6)
    );
}
#[test]
fn dirty_bindings_ignore_unrelated_state_and_speculative_cache_values_do_not_leak() {
    let script=script::Script::load(br#"local calls=0; return {stores={a=1,b=2},actions={},computed={label=function(s) calls+=1; return tostring(s.a)..":"..tostring(calls) end}}"#,Path::new("binding.luau")).unwrap();
    let stores = Stores::default()
        .reconcile(&script.schema().unwrap())
        .unwrap();
    assert_eq!(
        script.resolve("label", &stores).unwrap(),
        Value::Text("1:1".into())
    );
    let mut unrelated = stores.clone();
    unrelated
        .commit(BTreeMap::from([("b".into(), Value::Number(3.))]))
        .unwrap();
    assert_eq!(
        script.resolve("label", &unrelated).unwrap(),
        Value::Text("1:1".into())
    );
    let mut abandoned = stores.clone();
    abandoned
        .commit(BTreeMap::from([("a".into(), Value::Number(4.))]))
        .unwrap();
    assert_eq!(
        script.resolve("label", &abandoned).unwrap(),
        Value::Text("4:2".into())
    );
    let mut valid = stores.clone();
    valid
        .commit(BTreeMap::from([("a".into(), Value::Number(5.))]))
        .unwrap();
    assert_eq!(
        script.resolve("label", &valid).unwrap(),
        Value::Text("5:3".into())
    );
}

#[test]
fn bad_asset_and_unused_broken_ui_files_do_not_replace_good_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::write(fixture.0.join("unused.json"), "{\n broken").unwrap();
    let error = session.reload().err().unwrap();
    assert_eq!(error.file, "unused.json");
    assert_eq!(error.line, 2);
    fs::remove_file(fixture.0.join("unused.json")).unwrap();
    let old = session.current.primitives.len();
    fs::write(fixture.0.join("picture.svg"), "<svg broken").unwrap();
    fs::write(fixture.0.join("content.json"),r#"{"nodes":[{"id":"image","draw":{"type":"image","rect":{"x":0,"y":0,"w":20,"h":20},"path":"picture.svg"}}]}"#).unwrap();
    let error = session.reload().err().unwrap();
    assert_eq!(error.file, "picture.svg");
    session.reject(error.to_string());
    assert_eq!(session.current.primitives.len(), old);
}

#[test]
fn shared_markup_modules_are_snapshotted_and_reload_is_atomic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::create_dir(fixture.0.join("view")).unwrap();
    fs::write(
        fixture.0.join("view/behavior.luau"),
        "return {stores={},actions={},computed={}}",
    )
    .unwrap();
    fs::write(
        fixture.0.join("view/main.luau"),
        "return require(\"../shared\")()",
    )
    .unwrap();
    fs::write(fixture.0.join("shared.luau"), "local ui=require(\"bead.ui\"); return function() return ui.Box{width=20,height=20,fill=\"surface\"} end").unwrap();
    fs::write(
        fixture.0.join("view/bundle.json"),
        r#"{"modules":["shared.luau"]}"#,
    )
    .unwrap();
    session.entry = "view/main.luau".into();
    let scene = session.reload().unwrap();
    session.commit(scene);
    let old = session.current.primitives.len();
    assert!(old > 0);
    fs::write(fixture.0.join("shared.luau"), "return { broken").unwrap();
    let error = session.reload().err().unwrap();
    assert_eq!(error.file, "shared.luau");
    assert_eq!(session.current.primitives.len(), old);
    fs::write(
        fixture.0.join("view/bundle.json"),
        r#"{"modules":["../outside.luau"]}"#,
    )
    .unwrap();
    let error = session.reload().err().unwrap();
    assert_eq!(error.file, "view/bundle.json");
    assert!(error.message.contains("root-relative"));
}
#[test]
fn state_revision_holds_exactly_while_accessibility_and_summary_cannot_change() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::create_dir_all(fixture.0.join("ui")).unwrap();
    fs::write(
        fixture.0.join("ui/main.luau"),
        "local ui=require('bead.ui')\nreturn ui.Column{id='root',width=100,height=60,ui.Button{id='a',text=ui.bind('shown'),hover_fill='surface',on_activate=ui.action('noop'),width=100,height=20},ui.Button{id='b',text='b',on_activate=ui.action('noop'),width=100,height=20}}",
    )
    .unwrap();
    fs::write(
        fixture.0.join("ui/behavior.luau"),
        "return {stores={shown='x',unread=1},actions={noop=function(s) end},computed={}}",
    )
    .unwrap();
    session.entry = "ui/main.luau".into();
    let first = session.reload().unwrap();
    session.commit(first);
    let observe = |s: &Session| {
        (
            s.state_revision(),
            s.state_summary(),
            s.accessibility_tree(),
        )
    };
    let mut last = observe(&session);
    let mut step = |s: &mut Session, changed: bool, what: &str| {
        let next = observe(s);
        if next.0 == last.0 {
            assert!(!changed, "{what}: revision must change");
            assert_eq!(next.1, last.1, "{what}: summary changed under one revision");
            assert!(next.2 == last.2, "{what}: tree changed under one revision");
        } else {
            assert!(changed, "{what}: revision changed without a state change");
        }
        last = next;
    };
    let (x, y) = {
        let r = rect(
            &session
                .view_nodes()
                .iter()
                .find(|n| n.id.rsplit('.').next() == Some("b"))
                .unwrap()
                .draw,
        );
        (r.x + 1., r.y + 1.)
    };
    let hovered = session
        .hover(x, y)
        .unwrap()
        .expect("hover onto b stages a scene");
    step(&mut session, false, "staged hover is not committed");
    session.commit(hovered);
    step(&mut session, true, "committed hover");
    assert!(session.hover(x + 1., y).unwrap().is_none());
    step(&mut session, false, "pointer move within b");
    assert!(session.update(BTreeMap::new()).unwrap().is_none());
    step(&mut session, false, "empty update");
    assert!(
        session
            .update_model(BTreeMap::from([("unread".into(), Value::Number(2.))]))
            .unwrap()
            .is_none()
    );
    step(
        &mut session,
        true,
        "unread model store committed without a scene",
    );
    session.set_accessibility_label("App");
    step(&mut session, true, "window label");
    session.stores = session
        .stores
        .reconcile(&BTreeMap::from([("host.extra".into(), Value::Bool(true))]))
        .unwrap();
    step(&mut session, true, "host reconciled a new store directly");
    let scene = session.relayout().unwrap().unwrap();
    step(&mut session, false, "staged relayout");
    session.commit(scene);
    step(&mut session, true, "committed relayout");
}
#[test]
fn feedback_frames_keep_the_committed_nodes_and_repaint_only_the_thumb() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    fs::create_dir_all(fixture.0.join("ui")).unwrap();
    let rows: String = (0..10)
        .map(|i| format!("ui.Text{{id='r{i}',text='Row {i}',width=100,height=20}},"))
        .collect();
    fs::write(
        fixture.0.join("ui/main.luau"),
        format!("local ui=require('bead.ui')\nreturn ui.Scroll{{id='list',scroll=ui.bind('scroll'),width=100,height=40,ui.Column{{id='rows',width=100,{rows}}}}}"),
    )
    .unwrap();
    fs::write(
        fixture.0.join("ui/behavior.luau"),
        "return {stores={scroll=0},actions={},computed={}}",
    )
    .unwrap();
    session.entry = "ui/main.luau".into();
    let first = session.reload().unwrap();
    session.commit(first);
    let scrolled = session.scroll(50., 20., 12., false).unwrap().unwrap();
    session.commit(scrolled);
    let boxes = |s: &Session| {
        s.view_nodes()
            .iter()
            .map(|n| (n.id.clone(), rect(&n.draw)))
            .collect::<Vec<_>>()
    };
    let content = |scene: &Scene| {
        let end = scene
            .layers
            .iter()
            .find(|l| l.id.starts_with("@scrollbar:"))
            .map_or(scene.primitives.len(), |l| l.own.start);
        serde_json::to_value(&scene.primitives[..end]).unwrap()
    };
    let committed = boxes(&session);
    let mut frames = 0;
    while frames < 3
        && let Some(deadline) = session.preview_deadline()
    {
        std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
        let Some(scene) = session.update(BTreeMap::new()).unwrap() else {
            break;
        };
        assert!(
            session.pending.as_ref().unwrap().nodes.is_none(),
            "a feedback frame shares the committed nodes"
        );
        assert_eq!(content(&scene), content(&session.current));
        assert!(scene.layers.iter().any(|l| l.id.starts_with("@scrollbar:")));
        session.commit(scene);
        assert_eq!(boxes(&session), committed);
        frames += 1;
    }
    assert_eq!(frames, 3, "the thumb fades in over several frames");
}
