// SPDX-License-Identifier: MIT
//! Durable stores, editor/focus state and validate-then-commit reload transactions.
use super::*;
use crate::materialized::Nodes;
#[cfg(test)]
pub(crate) static RECOVERY_SERIALIZE_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
fn recovery_fingerprint(bundle: &bead_core::recovery::Bundle) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
    bundle.version.hash(&mut fingerprint);
    bundle.entry.hash(&mut fingerprint);
    bundle.palette.hash(&mut fingerprint);
    for (name, bytes) in &bundle.files {
        name.hash(&mut fingerprint);
        bytes.hash(&mut fingerprint);
    }
    fingerprint.finish()
}
pub(super) struct Pending {
    entry: PathBuf,
    pub(super) generation: Option<Generation>,
    animation_checkpoint: Option<frontend::AnimationSnapshot>,
    pub(super) stores: Stores,
    pub(super) palette: Palette,
    pub(super) base_palette: Palette,
    pub(super) runtime_palette: Option<Palette>,
    pub(super) palette_bytes: Option<Vec<u8>>,
    source_root: PathBuf,
    palette_source: PathBuf,
    pub(super) watch_revision: u64,
    /// None: a feedback-only frame keeps the committed nodes.
    pub(super) nodes: Option<Nodes>,
}
pub type Projector = Box<dyn Fn(&Stores) -> Result<BTreeMap<String, Value>, Diagnostic>>;
/// Scope host-intercepted pointer actions so programmatic focus uses pointer styling.
pub struct PointerInput {
    state: std::rc::Rc<std::cell::Cell<bool>>,
    previous: bool,
}
impl Drop for PointerInput {
    fn drop(&mut self) {
        self.state.set(self.previous);
    }
}
/// The state owner survives every view/script replacement.
pub struct Session {
    pub(super) scroll_feedback: crate::scroll_feedback::Feedback,
    pub(super) scrollbar_config: crate::scrollbar::Config,
    /// Eased scroll-store moves: one from a key or `scroll_to`, one per Scroll from `bead.reveal`.
    pub(super) keyboard_scroll: Vec<crate::scroll_feedback::KeyboardMotion>,
    /// B0419 U5a2: scroll stores `Session::scroll` moved since their viewport's last settle.
    pub(super) unsettled: std::collections::BTreeSet<String>,
    pub(super) host_actions: std::collections::BTreeSet<String>,
    /// The last Luau action of this view failed: `reject` keeps the scene (B0394).
    pub(super) action_failed: std::cell::Cell<bool>,
    pub(super) host_store_defaults: BTreeMap<String, Value>,
    pub(super) accessibility_label: String,
    font_picker: Option<crate::transcript::Picker>,
    projector: Option<Projector>,
    pointer_input: std::rc::Rc<std::cell::Cell<bool>>,
    pub(super) preview_deadline: Option<std::time::Instant>,
    pub(super) frame_interval: std::time::Duration,
    pointer_inside: bool,
    pointer_seen: bool,
    edge_hover: bead_core::edge_hover::EdgeHover,
    coalesce_projection: bool,
    projector_frames: bool,
    last_projection: Option<std::time::Instant>,
    recovery_path: Option<PathBuf>,
    recovered: Option<bead_core::recovery::Restored>,
    recorded_revision: Option<u64>,
    recovery_fingerprint: Option<u64>,
    recovery_pending: std::collections::VecDeque<(u64, bead_core::recovery::Bundle, u64)>,
    pub(crate) root: PathBuf,
    pub(crate) entry: PathBuf,
    /// Set for a session built by `from_package`: it reads no file after construction.
    package: Option<std::sync::Arc<crate::generation::UiPackage>>,
    pub(super) palette_path: PathBuf,
    pub(super) palette: Palette,
    pub(super) base_palette: Palette,
    pub(super) runtime_palette: Option<Palette>,
    pub stores: Stores,
    pub(super) generation: Option<Generation>,
    pub(super) pending: Option<Pending>,
    pub(super) watch_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    accepted_watch_revision: u64,
    pub(crate) current: Scene,
    pub(super) current_nodes: Nodes,
    /// Bumped when the accessibility inputs outside `stores` change (see `state_revision`).
    pub(super) state_epoch: u64,
    pub(super) editors: BTreeMap<String, input::Editor>,
    pub(super) committed_editors: BTreeMap<String, input::Editor>,
    pub(super) viewport: (f32, f32),
    /// The viewport when the shown scene committed (B0578).
    committed_viewport: (f32, f32),
    pub(super) error: Option<String>,
    /// The last reload failed on the source itself (keeps the notice until a reload succeeds).
    pub(super) source_fault: bool,
    /// The last reload only overran the CPU budget: retry it on the next change.
    pub(super) retry_reload: bool,
    pub(super) attempts: u64,
    pub(super) watcher: Option<super::watcher::Subscription>,
    pub(super) restore: Option<BTreeMap<String, Value>>,
    pub(super) deferred_action: Option<DeferredAction>,
    pub(super) deferred_gesture: bool,
    pub(super) range_grab: Option<String>,
    pub(super) transfer_capture: Option<TransferCapture>,
    /// GraphCanvas engines by view node id (spec 0232); dropping one joins its layout thread.
    pub(super) graphs: BTreeMap<String, crate::graph::Canvas>,
    pub(super) graph_wake: crate::graph::WakeSlot,
    /// Label primitives appended after the last graph placement: `(start, count)`.
    pub(super) graph_labels: Option<(usize, usize)>,
}
pub(super) struct TransferCapture {
    pub(super) source: String,
    pub(super) action: String,
    pub(super) payload: Value,
    pub(super) origin: (f32, f32),
    pub(super) source_rect: (f32, f32, f32, f32),
    pub(super) active: bool,
}
pub(super) struct DeferredAction {
    pub(super) id: String,
    pub(super) action: String,
    pub(super) argument: Value,
    pub(super) pointer: (f32, f32),
}
impl Session {
    /// Declare typed defaults for values the host may publish. Declarations are
    /// retained in session state across view reloads.
    pub fn declare_host_stores(&mut self, defaults: BTreeMap<String, Value>) -> Result<(), String> {
        let mut combined = self.host_store_defaults.clone();
        for (key, value) in defaults {
            if let Some(existing) = combined.get(&key)
                && std::mem::discriminant(existing) != std::mem::discriminant(&value)
            {
                return Err(format!(
                    "host store {key} was declared with conflicting types"
                ));
            }
            combined.insert(key, value);
        }
        let stores = self.stores.reconcile(&combined)?;
        self.host_store_defaults = combined;
        self.stores = stores;
        Ok(())
    }
    /// Declare host-handled action names or prefixes (a trailing `*` matches a prefix).
    pub fn set_host_actions(&mut self, names: impl IntoIterator<Item = String>) {
        self.host_actions = names.into_iter().collect();
    }
    /// Add host-handled action names to the declared set.
    pub fn add_host_actions(&mut self, names: impl IntoIterator<Item = String>) {
        self.host_actions.extend(names);
    }
    /// Whether the host, not `behavior.luau`, owns this action.
    pub fn is_host_action(&self, name: &str) -> bool {
        generation::host_action_declared(&self.host_actions, name)
    }
    /// Set the application label exposed for this session's accessible window root.
    pub fn set_accessibility_label(&mut self, label: impl Into<String>) {
        self.accessibility_label = label.into();
        self.state_epoch += 1;
    }
    /// Keep the returned guard alive while routing an intercepted pointer action.
    pub fn pointer_input(&self) -> PointerInput {
        PointerInput {
            previous: self.pointer_input.replace(true),
            state: self.pointer_input.clone(),
        }
    }
    pub fn set_projector(&mut self, projector: Projector) {
        self.projector = Some(projector);
    }
    /// Set this session's intrinsic text measurement policy if none was supplied.
    /// Text is MEASURED with the picker's files while the scene's `font_files`
    /// decide DRAWING: a host that sets `font_files` must give a picker returning
    /// the same files, or widths come from another face and text clips (B0344).
    /// Hosts call this before the first load; explicit test policies remain intact.
    pub fn set_font_picker_if_missing(&mut self, picker: crate::transcript::Picker) {
        if self.font_picker.is_none() {
            self.font_picker = Some(picker);
        }
    }
    /// Resolve host policy from the staged transaction, including computed values.
    pub fn resolve(&self, name: &str) -> Result<Value, Diagnostic> {
        let (generation, stores) = if let Some(pending) = &self.pending {
            (
                pending.generation.as_ref().or(self.generation.as_ref()),
                &pending.stores,
            )
        } else {
            (self.generation.as_ref(), &self.stores)
        };
        generation
            .ok_or_else(|| Diagnostic::new(&self.entry, 1, 1, "view is not loaded"))?
            .script
            .resolve(name, stores)
    }

    /// Run host-selected presentation feedback without consulting the external projector.
    ///
    /// The closure should change only pure local presentation input state, such as hover or
    /// pointer focus. Normal actions and model updates must keep the projector enabled. This
    /// opt-in scope lets a host avoid service work for transient local feedback.
    pub fn with_local_feedback(
        &mut self,
        feedback: impl FnOnce(&mut Session) -> Result<Option<Scene>, Diagnostic>,
    ) -> Result<Option<Scene>, Diagnostic> {
        let projector = self.projector.take();
        let result = feedback(self);
        self.projector = projector;
        result
    }
    /// Recheck an asynchronous projection once after markup, without waiting.
    /// A reply already ready replaces the intermediate scene before raster work.
    pub fn set_projection_coalescing(&mut self, enabled: bool) {
        self.coalesce_projection = enabled;
    }
    /// Opt out of the host projector on animation-only stagings (a looping
    /// `ui.pulse` stages every display frame). Hosts whose projector reads the
    /// clock should leave this on.
    pub fn set_projector_frames(&mut self, on: bool) {
        self.projector_frames = on;
    }
    pub fn new(
        root: PathBuf,
        entry: PathBuf,
        palette_path: PathBuf,
        palette: Palette,
        fallback: Scene,
    ) -> Self {
        // B0568: `bead.reveal` is the one store Bead declares for the host to write.
        let reveal = BTreeMap::from([("bead.reveal".to_owned(), Value::Text(String::new()))]);
        Self {
            scroll_feedback: Default::default(),
            scrollbar_config: crate::theme::scrollbar_config(),
            keyboard_scroll: Vec::new(),
            unsettled: Default::default(),
            host_actions: Default::default(),
            action_failed: Default::default(),
            host_store_defaults: BTreeMap::new(),
            accessibility_label: "Bead".into(),
            font_picker: None,
            projector: None,
            pointer_input: Default::default(),
            preview_deadline: None,
            frame_interval: std::time::Duration::from_millis(16),
            pointer_inside: false,
            pointer_seen: false,
            edge_hover: Default::default(),
            coalesce_projection: false,
            projector_frames: true,
            last_projection: None,
            recovery_path: None,
            recovered: None,
            recorded_revision: None,
            recovery_fingerprint: None,
            recovery_pending: Default::default(),
            root,
            package: None,
            entry: entry
                .components()
                .filter(|c| *c != std::path::Component::CurDir)
                .collect(),
            palette_path,
            palette: palette.clone(),
            base_palette: palette,
            runtime_palette: None,
            stores: Stores::default().reconcile(&reveal).expect("a valid id"),
            generation: None,
            pending: None,
            watch_revision: Default::default(),
            accepted_watch_revision: 0,
            current: fallback,
            current_nodes: Nodes::default(),
            state_epoch: 0,
            viewport: (1200., 800.),
            committed_viewport: (0., 0.),
            editors: BTreeMap::new(),
            committed_editors: BTreeMap::new(),
            error: None,
            source_fault: false,
            retry_reload: false,
            attempts: 0,
            watcher: None,
            restore: None,
            deferred_action: None,
            deferred_gesture: false,
            range_grab: None,
            transfer_capture: None,
            graphs: BTreeMap::new(),
            graph_wake: Default::default(),
            graph_labels: None,
        }
    }
    /// A session over a read-once package (spec 0285): palette and sources come from memory,
    /// so a later change to the installed files cannot affect it. `watch` is a no-op and
    /// startup recovery is skipped; `enable_recovery` still opts in to writing the last-good
    /// bundle after a presented frame, and nothing is written otherwise.
    pub fn from_package(
        package: std::sync::Arc<crate::generation::UiPackage>,
        fallback: Scene,
    ) -> Result<Self, Diagnostic> {
        let palette = Palette::parse(&package.palette)
            .map_err(|e| Diagnostic::new(Path::new("palette.json"), 1, 1, e))?;
        let mut session = Self::new(
            package.root.clone(),
            package.entry.clone(),
            package.root.join("palette.json"),
            palette,
            fallback,
        );
        session.package = Some(package);
        Ok(session)
    }
    /// Install the host frame callback, including snapshots published before registration.
    pub fn set_wakeup(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        *self.graph_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake.clone());
        if !self.graphs.is_empty() {
            wake();
        }
    }
    /// Stage a scene patched from the committed one without a new materialization.
    pub(super) fn patched_pending(&self) -> Pending {
        Pending {
            entry: self.entry.clone(),
            generation: None,
            animation_checkpoint: None,
            stores: self.stores.clone(),
            palette: Palette(self.palette.0.clone()),
            base_palette: self.base_palette.clone(),
            runtime_palette: self.runtime_palette.clone(),
            palette_bytes: None,
            source_root: self.root.clone(),
            palette_source: self.palette_path.clone(),
            watch_revision: 0,
            nodes: None,
        }
    }
    /// The UI root this session loads from (plugin configuration is keyed by it).
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// The entry this session renders, as the host passed it (`./` dropped), so a host whose
    /// root moves per deploy can key recovery by entry instead of `recovery_key` (B0400).
    pub fn entry(&self) -> &Path {
        &self.entry
    }
    /// Whether the current view schema declares a stable store ID.
    pub fn has_store(&self, id: &str) -> bool {
        self.stores.get(id).is_some()
    }
    /// Whether the committed view may read store `id` (conservatively true for views that do not track reads).
    pub fn reads_store(&self, id: &str) -> bool {
        self.generation
            .as_ref()
            .is_some_and(|g| g.model_affects_view(std::iter::once(id)))
    }
    pub fn restore_on_start(&mut self, values: BTreeMap<String, Value>) {
        self.restore = Some(values);
    }
    pub fn watch(
        &mut self,
        wakeup: Box<dyn Fn(Result<(), String>) + Send>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.package.is_some() {
            return Ok(()); // nothing on disk to watch
        }
        let revision = self.watch_revision.clone();
        self.watcher = Some(super::watcher::subscribe(
            self.root.canonicalize()?,
            std::path::absolute(&self.palette_path)?,
            crate::plugins::config(&self.root).watched(),
            Box::new(move |event| {
                if event.is_ok() {
                    revision.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                wakeup(event);
            }),
        )?);
        Ok(())
    }
    pub fn recovery_key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone())
            .hash(&mut hash);
        self.entry.hash(&mut hash);
        format!("ui-{:016x}.json", hash.finish())
    }
    pub fn enable_recovery(&mut self, path: PathBuf) {
        self.recovery_path = Some(path);
    }
    pub fn recovered_on_start(&self) -> bool {
        self.recovered.is_some()
    }
    /// The host calls this only after a successful first-frame presentation.
    pub fn presented(&mut self, revision: u64) -> Result<(), Diagnostic> {
        let Some(path) = &self.recovery_path else {
            return Ok(());
        };
        if self
            .recorded_revision
            .is_some_and(|saved| saved >= revision)
        {
            return Ok(());
        }
        let Some((_, bundle, fingerprint)) = self
            .recovery_pending
            .iter()
            .find(|(id, _, _)| *id == revision)
        else {
            return Ok(());
        };
        if self.recovery_fingerprint != Some(*fingerprint) {
            #[cfg(test)]
            RECOVERY_SERIALIZE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bundle.save(path).map_err(|_| {
                Diagnostic::new(&self.entry, 1, 1, "last-good bundle could not be saved")
            })?;
            self.recovery_fingerprint = Some(*fingerprint);
        }
        self.recorded_revision = Some(revision);
        self.recovery_pending.retain(|(id, _, _)| *id > revision);
        eprintln!("RECOVERY_BUNDLE_RECORDED generation={revision}");
        Ok(())
    }
    fn capture_bundle(
        &self,
        generation: &Generation,
        palette: &[u8],
        entry: &Path,
    ) -> Result<bead_core::recovery::Bundle, Diagnostic> {
        let size = generation.sources.values().map(Vec::len).sum::<usize>()
            + generation.assets.values().map(|b| b.len()).sum::<usize>()
            + palette.len();
        let pending = self
            .recovery_pending
            .iter()
            .map(|(_, b, _)| b.palette.len() + b.files.values().map(Vec::len).sum::<usize>())
            .sum::<usize>();
        if size > 8 * 1024 * 1024
            || pending + size > 8 * 1024 * 1024
            || self.recovery_pending.len() >= 32
        {
            return Err(Diagnostic::new(
                &self.entry,
                1,
                1,
                "recovery budget awaiting presentation",
            ));
        }
        let mut files = generation.sources.clone();
        for (path, bytes) in &generation.assets {
            let name = path
                .strip_prefix(&generation.root)
                .map_err(|_| Diagnostic::new(&self.entry, 1, 1, "recovery asset outside bundle"))?;
            files.insert(name.into(), bytes.to_vec());
        }
        let bundle = bead_core::recovery::Bundle {
            version: 1,
            entry: entry.into(),
            palette: palette.to_vec(),
            files,
        };
        bundle
            .validate()
            .map_err(|_| Diagnostic::new(&self.entry, 1, 1, "invalid recovery snapshot"))?;
        Ok(bundle)
    }
    pub fn reload(&mut self) -> Result<Scene, Diagnostic> {
        self.action_failed.set(false);
        let result = self.reload_current();
        let overrun = result
            .as_ref()
            .err()
            .is_some_and(|e| e.message.contains("exceeded 50 ms"));
        self.source_fault = result.is_err() && !overrun;
        self.retry_reload = overrun;
        if result.is_ok() || self.generation.is_some() || self.recovered.is_some() {
            return result;
        }
        let Some(path) = self
            .recovery_path
            .as_ref()
            .filter(|_| self.package.is_none())
        else {
            return result;
        };
        let restore = (|| -> Result<_, Box<dyn std::error::Error>> {
            let bundle = bead_core::recovery::Bundle::load(path)?;
            if bundle.entry != self.entry {
                return Err("last-good entry mismatch".into());
            }
            bundle.restore(path.parent().ok_or("recovery parent missing")?)
        })();
        let Ok(restored) = restore else {
            return result;
        };
        let original_root = std::mem::replace(&mut self.root, restored.path.clone());
        let original_palette = std::mem::replace(
            &mut self.palette_path,
            restored.path.join(".bead-recovery-palette.json"),
        );
        let recovered = self.reload_current();
        self.root = original_root;
        self.palette_path = original_palette;
        if recovered.is_ok() {
            eprintln!("RECOVERY code=startup_bundle");
            self.recovered = Some(restored);
            recovered
        } else {
            result
        }
    }
    /// Stage another entry in the same session. Stores and the accepted entry stay
    /// unchanged until commit; a failed load keeps the previous generation usable.
    pub fn navigate(
        &mut self,
        entry: PathBuf,
        changes: BTreeMap<String, Value>,
    ) -> Result<Scene, Diagnostic> {
        let mut stores = self.stores.clone();
        stores
            .commit(changes)
            .map_err(|e| Diagnostic::new(&entry, 1, 1, e))?;
        let previous_entry = std::mem::replace(&mut self.entry, entry);
        let previous_stores = std::mem::replace(&mut self.stores, stores);
        let result = self.reload_current();
        self.entry = previous_entry;
        self.stores = previous_stores;
        result
    }
    fn reload_current(&mut self) -> Result<Scene, Diagnostic> {
        self.deferred_gesture = false;
        if self.deferred_action.take().is_some()
            && self.stores.get("bead.pressed") == Some(&Value::Bool(true))
        {
            self.stores
                .commit(BTreeMap::from([(
                    "bead.pressed".into(),
                    Value::Bool(false),
                )]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        self.attempts += 1;
        self.pending = None;
        let watch_revision = self
            .watch_revision
            .load(std::sync::atomic::Ordering::SeqCst);
        let palette_bytes = match &self.package {
            Some(package) => package.palette.clone(),
            None => fs::read(&self.palette_path)
                .map_err(|e| Diagnostic::new(Path::new("palette.json"), 1, 1, e))?,
        };
        let base_palette = Palette::parse(&palette_bytes)
            .map_err(|e| Diagnostic::new(Path::new("palette.json"), 1, 1, e))?;
        let palette = merged_palette(&base_palette, self.runtime_palette.as_ref());
        let session_phase = bead_core::profile::Phase::new("session");
        let (generation, mut stores) = Generation::load_with_picker(
            self.package.as_deref().map_or(
                crate::generation::Origin::Dir(&self.root),
                crate::generation::Origin::Package,
            ),
            &self.entry,
            &self.stores,
            self.attempts,
            self.font_picker.clone(),
            &self.host_actions,
            &self.host_store_defaults,
        )?;
        drop(session_phase);
        generation.set_frame_interval(self.frame_interval);
        bead_core::profile::mark("generation_ready");
        if self.generation.is_none()
            && let Some(saved) = &self.restore
        {
            let compatible: BTreeMap<_, _> = saved
                .iter()
                .filter(|(id, value)| {
                    stores.get(id).is_some_and(|current| {
                        std::mem::discriminant(current) == std::mem::discriminant(*value)
                    })
                })
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect();
            stores
                .commit(compatible)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        if let Some(projector) = &self.projector {
            let _projection_profile = bead_core::profile::Span::new("projection");
            stores
                .commit(projector(&stores)?)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        let (mut scene, mut nodes) =
            generation.materialize_shared(&stores, &palette, self.viewport)?;
        if let Some(id) = super::interaction::autofocus(&self.current_nodes, &nodes, &stores) {
            stores
                .commit(BTreeMap::from([("bead.focused".into(), Value::Text(id))]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            (scene, nodes) = generation.materialize_shared(&stores, &palette, self.viewport)?;
        }
        if let Some(Value::Text(focused)) = stores.get("bead.focused")
            && !focused.is_empty()
            && !nodes
                .iter()
                .any(|n| &n.id == focused && (n.focusable || n.input.is_some()))
        {
            let next = nodes
                .iter()
                .find(|n| n.focusable || n.input.is_some())
                .map_or(String::new(), |n| n.id.clone());
            stores
                .commit(BTreeMap::from([("bead.focused".into(), Value::Text(next))]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            (scene, nodes) = generation.materialize_shared(&stores, &palette, self.viewport)?;
        }

        self.scrollbar_config = crate::theme::scrollbar_config();
        self.scroll_feedback.paint(
            &mut scene,
            &nodes,
            &stores,
            &palette,
            &self.scrollbar_config,
            (std::time::Instant::now(), self.frame_interval),
        );
        self.attach_graphs(&mut scene, &nodes, &palette)?;
        bead_core::profile::mark("layout_ready");
        self.pending = Some(Pending {
            entry: self.entry.clone(),
            generation: Some(generation),
            animation_checkpoint: None,
            stores,
            palette,
            base_palette,
            runtime_palette: self.runtime_palette.clone(),
            palette_bytes: Some(palette_bytes),
            source_root: self.root.clone(),
            palette_source: self.palette_path.clone(),
            watch_revision,
            nodes: Some(nodes),
        });
        Ok(scene)
    }
    pub fn commit(&mut self, scene: Scene) {
        self.action_failed.set(false);
        if let Some(pending) = &self.pending {
            self.entry = pending.entry.clone();
        }
        let capture = self
            .pending
            .as_ref()
            .and_then(|p| p.generation.as_ref().map(|g| (p, g)))
            .filter(|(_, g)| {
                self.recovery_path.is_some()
                    && self.recovered.as_ref().is_none_or(|r| r.path != g.root)
            })
            .and_then(|(p, g)| {
                p.palette_bytes
                    .as_ref()
                    .and_then(|palette| self.capture_bundle(g, palette, &p.entry).ok())
                    .map(|bundle| {
                        let fingerprint = recovery_fingerprint(&bundle);
                        (g.revision, bundle, fingerprint)
                    })
            });
        if let Some(capture) = capture {
            self.recovery_pending.push_back(capture);
        }
        if let Some(Pending {
            generation,
            stores,
            palette,
            base_palette,
            runtime_palette,
            nodes,
            watch_revision,
            ..
        }) = self.pending.take()
        {
            if let Some(generation) = generation {
                if self
                    .recovered
                    .as_ref()
                    .is_some_and(|r| r.path != generation.root)
                {
                    self.recovered = None;
                }
                self.accepted_watch_revision = watch_revision;
                self.generation = Some(generation);
                self.error = None;
                self.source_fault = false;
                self.retry_reload = false;
            } else if !self.source_fault {
                // A later render succeeded: a transient failure's notice is stale.
                self.error = None;
            }
            self.stores = stores;
            self.palette = palette;
            self.base_palette = base_palette;
            self.runtime_palette = runtime_palette;
            self.current = scene;
            self.committed_viewport = self.viewport;
            if let Some(generation) = &self.generation {
                generation.rebuilt.set(false);
            }
            if let Some(nodes) = nodes {
                self.current_nodes = nodes;
            }
            self.state_epoch += 1;
            self.cancel_invalid_deferred();
            self.committed_editors = self.editors.clone();
        }
    }
    pub fn reject(&mut self, message: String) -> Scene {
        if let Some(Pending {
            generation: None,
            animation_checkpoint: Some(checkpoint),
            ..
        }) = self.pending.as_ref()
            && let Some(generation) = &self.generation
        {
            generation.restore_animations(checkpoint.clone());
        }
        self.pending = None;
        self.editors = self.committed_editors.clone();
        // A failed action is a refused input, not a broken view: the scene stays, without the
        // reload banner (on a bar that banner is the whole bar). UI_ERROR still logs it (B0394).
        if !self.action_failed.replace(false) {
            self.error = Some(message);
        }
        self.error_scene()
    }
    /// Run one of this view's Luau actions, remembering a failure for `reject` (B0394).
    pub(super) fn act(
        &self,
        name: &str,
        stores: &Stores,
        arg: Value,
    ) -> Result<Stores, Diagnostic> {
        let Some(generation) = &self.generation else {
            return Ok(stores.clone());
        };
        let result = generation.script.action(name, stores, arg);
        self.action_failed.set(result.is_err());
        result
    }
    pub fn error_scene(&self) -> Scene {
        let mut scene = self.current.clone();
        if let Some(error) = &self.error {
            scene.prepared.clear();
            if scene.motion.as_ref().is_some_and(|m| !m.open) {
                scene.primitives.clear();
                scene.layers.clear();
                scene.clips.clear();
            }
            scene.motion = None;
            scene.opacity = 1.;
            scene.offset.1 = 32.;
            let banner_y = (scene.bounds.h - 64. - 84.).max(16.);
            let banner_width = (scene.width - 32.).max(64.);
            let error = error.chars().take(500).collect::<String>();
            // Layout scenes pad their bounds by a shadow margin on each side.
            let root_height = scene.bounds.h + 2. * scene.bounds.y;
            // A root too short for the 68 px banner and its margins (a bar) gets one line
            // of the error inside its own height; UI_ERROR in the log has the full text.
            let (banner, text_rect, text) = if root_height < 100. {
                let height = (root_height - 4.).max(1.);
                let line = 14. * 1.4;
                (
                    Rect::new(16., 2., banner_width, height),
                    Rect::new(
                        28.,
                        2. + ((height - line) / 2.).max(0.),
                        (banner_width - 24.).max(1.),
                        line.min(height),
                    ),
                    format!(
                        "Reload failed — old UI kept: {}",
                        error.lines().next().unwrap_or_default()
                    ),
                )
            } else {
                (
                    Rect::new(16., banner_y, banner_width, 68.),
                    Rect::new(28., banner_y + 10., (banner_width - 24.).max(1.), 52.),
                    format!("Reload failed — old UI kept\n{error}"),
                )
            };
            scene.resource_revision = self.attempts;
            scene.primitives.push(Primitive::Rounded {
                rect: banner,
                radius: 8.,
                fill: [75, 20, 25, 250],
                border: Some(([255, 140, 150, 255], 1.)),
                radial: None,
            });
            scene.primitives.push(Primitive::Text {
                rect: text_rect,
                text,
                family: crate::theme::sans_family(),
                weight: 400,
                align: None,
                size: 14.,
                color: [255, 225, 225, 255],
                shadow: None,
                features: Vec::new(),
            });
        }
        scene
    }
    pub(super) fn frame_due(&self, deadline: std::time::Instant, now: std::time::Instant) -> bool {
        deadline.saturating_duration_since(now) <= self.frame_interval / 2
    }
    /// Earliest transient-feedback or Luau animation frame deadline.
    pub fn preview_deadline(&self) -> Option<std::time::Instant> {
        let preview = (self.stores.get("bead.pressed") != Some(&Value::Bool(true)))
            .then_some(self.preview_deadline)
            .flatten();
        let animation = self
            .generation
            .as_ref()
            .and_then(Generation::animation_deadline);
        [
            preview,
            animation,
            self.scroll_feedback.deadline,
            self.keyboard_scroll.iter().map(|m| m.next).min(),
            self.graph_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    /// Duration of the current panel pose transition, used by hosts to keep
    /// view-local scalar animation timers out of compositor-driven slide frames.
    pub fn motion_duration(&self, opening: bool) -> Option<std::time::Duration> {
        let motion = self.current.motion.as_ref()?;
        let seconds = if opening {
            motion.duration
        } else {
            motion.close_duration()
        };
        Some(std::time::Duration::from_secs_f64(seconds.max(0.)))
    }
    fn animation_checkpoint(&self) -> Option<frontend::AnimationSnapshot> {
        self.pending
            .as_ref()
            .filter(|pending| pending.generation.is_none())
            .and_then(|pending| pending.animation_checkpoint.clone())
            .or_else(|| {
                self.generation
                    .as_ref()
                    .and_then(Generation::animation_snapshot)
            })
    }
    /// Shared edge-panel hover controller. Authored `panel.close_on_leave` and
    /// `panel.leave_delay` select the policy; lip/body reentry or input focus holds it.
    pub fn pointer_region(&mut self, inside: bool) -> Result<Option<Scene>, Diagnostic> {
        if !inside
            && let Some((x, y)) = self.scroll_feedback.pointer.take()
            && let Some((id, _)) = self.scrollbar_hit(x, y)
        {
            self.scroll_feedback
                .leave(&id, std::time::Instant::now(), &self.scrollbar_config);
        }
        self.pointer_inside = inside;
        self.pointer_seen = true;
        self.update(BTreeMap::new())
    }
    pub fn hover_close_deadline(&self) -> Option<std::time::Instant> {
        self.edge_hover.deadline()
    }
    pub(super) fn preview_changes(&mut self, key: String, value: f32) -> BTreeMap<String, Value> {
        if key.is_empty() {
            return BTreeMap::new();
        }
        self.preview_deadline = if self
            .current_nodes
            .iter()
            .any(|node| node.preview_key == key && node.preview_source.is_some())
        {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_millis(750))
        };
        BTreeMap::from([
            ("bead.preview.key".into(), Value::Text(key)),
            ("bead.preview.value".into(), Value::Number(f64::from(value))),
        ])
    }
    pub(super) fn stage_state(&mut self, stores: Stores) -> Result<Option<Scene>, Diagnostic> {
        let base = self.stores.revision();
        self.stage_state_from(stores, base)
    }
    /// Stage `stores`; `base` is the revision they were derived from (nothing to paint when it is unchanged).
    fn stage_state_from(&mut self, stores: Stores, base: u64) -> Result<Option<Scene>, Diagnostic> {
        if self.retry_reload {
            self.retry_reload = false;
            return self.reload().map(Some);
        }
        let checkpoint = self.animation_checkpoint();
        let result = self.stage_state_from_inner(stores, base, checkpoint.clone());
        // A runtime budget overrun is a refused update like a failed action (B0464).
        if let Err(e) = &result
            && e.message.contains("exceeded 50 ms")
        {
            self.action_failed.set(true);
        }
        if result.is_err()
            && let (Some(generation), Some(checkpoint)) = (&self.generation, checkpoint)
        {
            generation.restore_animations(checkpoint);
        }
        result
    }
    fn stage_state_from_inner(
        &mut self,
        stores: Stores,
        base: u64,
        animation_checkpoint: Option<frontend::AnimationSnapshot>,
    ) -> Result<Option<Scene>, Diagnostic> {
        let mut stores = stores;
        let now = std::time::Instant::now();
        for motion in &mut self.keyboard_scroll {
            stores
                .commit(BTreeMap::from([(
                    motion.store.clone(),
                    Value::Number(motion.value(now).0),
                )]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            motion.next = now + self.frame_interval;
        }
        self.keyboard_scroll.retain(|motion| !motion.value(now).1);
        let Some(generation) = &self.generation else {
            return Ok(None);
        };
        if self.pointer_input.get() && stores.get("bead.focus_visible").is_some() {
            stores
                .commit(BTreeMap::from([(
                    "bead.focus_visible".into(),
                    Value::Bool(false),
                )]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        if stores.get("bead.pressed") != Some(&Value::Bool(true))
            && self
                .preview_deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            self.preview_deadline = None;
            stores
                .commit(BTreeMap::from([(
                    "bead.preview.key".into(),
                    Value::Text(String::new()),
                )]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        // shortcut: fixed 100 ms; make it a session option if a view needs a faster clock read
        let animation_only = !self.projector_frames
            && stores.revision() == base
            && generation
                .animation_deadline()
                .is_some_and(|deadline| self.frame_due(deadline, now))
            && self.last_projection.is_some_and(|at| {
                now.saturating_duration_since(at) < std::time::Duration::from_millis(100)
            });
        if let Some(projector) = &self.projector
            && !animation_only
        {
            let _projection_profile = bead_core::profile::Span::new("projection");
            self.last_projection = Some(now);
            stores
                .commit(projector(&stores)?)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        let hover_close = self.pointer_seen
            && generation
                .script
                .resolve("panel.close_on_leave", &stores)
                .ok()
                == Some(Value::Bool(true));
        let open = stores.get("panel.open") != Some(&Value::Bool(false));
        if !open {
            self.pointer_inside = false;
            self.pointer_seen = false;
        }
        // An authored `panel.leave_delay` wins; else the panel profile's.
        let delay = generation
            .script
            .resolve("panel.leave_delay", &stores)
            .ok()
            .and_then(|value| match value {
                Value::Number(delay) if delay.is_finite() && (0.0..=60.0).contains(&delay) => {
                    Some(std::time::Duration::from_secs_f64(delay))
                }
                _ => None,
            })
            .unwrap_or(std::time::Duration::from_millis(
                bead_core::animation::PANEL.leave_ms,
            ));
        let focused = matches!(stores.get("bead.focused"), Some(Value::Text(id))
            if self.current_nodes.iter().any(|node| &node.id == id && node.input.is_some()));
        if self.edge_hover.update(
            open && hover_close,
            (
                stores.get("panel.anchor_hovered") == Some(&Value::Bool(true)),
                self.pointer_inside,
            ),
            focused,
            std::time::Instant::now(),
            delay,
        ) {
            self.pointer_seen = false;
            stores
                .commit(BTreeMap::from([("panel.open".into(), Value::Bool(false))]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        }
        // A service notification may carry no local store edits. Consult the
        // external projector before deciding that its wakeup changed nothing.
        let animation = generation.animation_deadline();
        let animation_due = animation.is_some_and(|deadline| self.frame_due(deadline, now));
        // A callback can arrive just before the nominal deadline. Gating it a
        // second time by a full period would skip alternate display frames.
        let feedback_due = self.scroll_feedback.dirty
            || self
                .scroll_feedback
                .deadline
                .is_some_and(|deadline| self.frame_due(deadline, now));
        if stores.revision() == base && !animation_due && !feedback_due {
            return Ok(None);
        }
        let materialize = |stores: &Stores| {
            generation
                .materialize_shared(stores, &self.palette, self.viewport)
                .map(|(scene, nodes)| (scene, std::borrow::Cow::Owned(nodes)))
        };
        let (mut scene, mut nodes) = if stores.revision() == base && !animation_due {
            let mut scene = self.current.clone();
            self.strip_graph_labels(&mut scene);
            (scene, std::borrow::Cow::Borrowed(&self.current_nodes))
        } else {
            materialize(&stores)?
        };
        // The staging that ends a skipped animation projects once.
        let ended = animation_only && generation.animation_deadline().is_none();
        if (ended || self.coalesce_projection && !animation_only)
            && let Some(projector) = &self.projector
        {
            let revision = stores.revision();
            let _projection_profile = bead_core::profile::Span::new("projection");
            let changes = projector(&stores)?;
            stores
                .commit(changes)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            if stores.revision() != revision {
                (scene, nodes) = materialize(&stores)?;
            }
        }
        if self.preview_deadline.is_none()
            && stores.get("bead.pressed") != Some(&Value::Bool(true))
            && let Some(Value::Text(key)) = stores.get("bead.preview.key")
            && !key.is_empty()
            && let Some(Value::Number(target)) = stores.get("bead.preview.value")
        {
            let source = nodes.iter().find(|node| node.preview_key == *key);
            let acknowledged = source.is_none_or(|node| {
                node.preview_source.is_some_and(|value| {
                    let expected = node.preview_expected.map(f64::from).unwrap_or(*target);
                    (f64::from(value) - expected).abs() <= f64::from(node.preview_tolerance)
                })
            });
            if acknowledged {
                stores
                    .commit(BTreeMap::from([(
                        "bead.preview.key".into(),
                        Value::Text(String::new()),
                    )]))
                    .map_err(|e| generation.script.error(e))?;
                (scene, nodes) = materialize(&stores)?;
            }
        }
        if let Some(id) = super::interaction::autofocus(&self.current_nodes, &nodes, &stores) {
            stores
                .commit(BTreeMap::from([("bead.focused".into(), Value::Text(id))]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            (scene, nodes) = materialize(&stores)?;
        }
        if let Some(Value::Text(focused)) = stores.get("bead.focused")
            && !focused.is_empty()
            && !nodes
                .iter()
                .any(|n| &n.id == focused && (n.focusable || n.input.is_some()))
        {
            let next = nodes
                .iter()
                .find(|n| n.focusable || n.input.is_some())
                .map_or(String::new(), |n| n.id.clone());
            stores
                .commit(BTreeMap::from([("bead.focused".into(), Value::Text(next))]))
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            (scene, nodes) = materialize(&stores)?;
        }

        if self.deferred_action.as_ref().is_some_and(|pending| {
            stores.get("bead.pressed") != Some(&Value::Bool(true))
                || !super::interaction::deferred_matches(&nodes, pending)
        }) {
            self.deferred_action = None;
            if stores.get("bead.pressed") == Some(&Value::Bool(true)) {
                stores
                    .commit(BTreeMap::from([(
                        "bead.pressed".into(),
                        Value::Bool(false),
                    )]))
                    .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
                (scene, nodes) = materialize(&stores)?;
            }
        }
        // B0568: a node id in `bead.reveal` moves each Scroll that hides that node in this frame
        // the least that shows it (B0526), eased with the Scroll's `motion`; it reads "" after.
        if let Some(Value::Text(id)) = stores.get("bead.reveal").cloned()
            && !id.is_empty()
        {
            let mut moves = Self::reveal(&nodes, &scene, &stores, &id);
            if !bead_core::animation::reduced_motion() {
                for (store, target) in std::mem::take(&mut moves) {
                    let node = nodes
                        .iter()
                        .find(|n| n.scrollable && n.scroll_store.as_ref() == Some(&store));
                    let (Some(node), Some(Value::Number(from)), Value::Number(target)) =
                        (node, stores.get(&store), target)
                    else {
                        continue;
                    };
                    self.keyboard_scroll.retain(|m| m.store != store);
                    self.keyboard_scroll
                        .push(crate::scroll_feedback::KeyboardMotion {
                            from: from.clamp(0., node.scroll_limit.unwrap_or(0.)),
                            target,
                            started: now,
                            next: now,
                            ease: node.motion,
                            store,
                        });
                }
            }
            let instant = !moves.is_empty();
            moves.insert("bead.reveal".into(), Value::Text(String::new()));
            stores
                .commit(moves)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            if instant {
                (scene, nodes) = materialize(&stores)?;
            }
        }
        // B0578, B0583: a press, release or hover that moved only `bead.pressed` and
        // `bead.hovered`, shown by no binding, pose or hover style, paints what is shown: like an
        // unchanged hover it takes effect without a frame. Motion, feedback, graphs, an error
        // banner and a viewport the shown scene was not laid out at still paint.
        let shown = self.stores.revision();
        if stores.revision() > shown
            && stores.values().keys().all(|id| {
                stores.version(id) <= Some(shown) || id == "bead.pressed" || id == "bead.hovered"
            })
            && let Some(Value::Text(from)) = self.stores.get("bead.hovered")
            && let Some(Value::Text(to)) = stores.get("bead.hovered")
            && generation.hover_inert(from, to)
            && stores.get("bead.preview.key") == Some(&Value::Text(String::new()))
            && !generation.model_affects_view(std::iter::once("bead.pressed"))
            && animation.is_none()
            && generation.animation_deadline().is_none()
            && self.pending.is_none()
            && self.error.is_none()
            && self.graphs.is_empty()
            && self.scroll_feedback.deadline.is_none()
            && !self.scroll_feedback.dirty
            && self.committed_viewport == self.viewport
        {
            self.stores = stores;
            return Ok(None);
        }

        for node in self.current_nodes.iter().filter(|n| {
            n.scrollable && n.scrollbar && n.scroll_limit.is_some_and(|limit| limit > 0.)
        }) {
            if let Some(store) = &node.scroll_store
                && stores.get(store) != self.stores.get(store)
            {
                self.scroll_feedback
                    .reveal(&node.id, now, &self.scrollbar_config);
            }
        }
        self.scroll_feedback.paint(
            &mut scene,
            &nodes,
            &stores,
            &self.palette,
            &self.scrollbar_config,
            (std::time::Instant::now(), self.frame_interval),
        );
        let nodes = match nodes {
            std::borrow::Cow::Owned(nodes) => Some(nodes),
            std::borrow::Cow::Borrowed(_) => None,
        };
        // The graph hook borrows the session mutably: lend it the committed nodes by move.
        let committed = std::mem::take(&mut self.current_nodes);
        let attached = self.attach_graphs(
            &mut scene,
            nodes.as_deref().unwrap_or(&committed),
            &Palette(self.palette.0.clone()),
        );
        self.current_nodes = committed;
        attached?;
        scene.font_files = self.current.font_files.clone();
        if self.error.is_some() && self.source_fault {
            let old = self.current.clone();
            self.current = scene.clone();
            scene = self.error_scene();
            self.current = old;
        }
        self.pending = Some(Pending {
            entry: self.entry.clone(),
            generation: None,
            animation_checkpoint,
            stores,
            palette: Palette(self.palette.0.clone()),
            base_palette: self.base_palette.clone(),
            runtime_palette: self.runtime_palette.clone(),
            palette_bytes: None,
            source_root: self.root.clone(),
            palette_source: self.palette_path.clone(),
            watch_revision: 0,
            nodes,
        });
        Ok(Some(scene))
    }
    /// The stores a new change builds on: the staged ones while a scene is awaiting its commit.
    pub(super) fn staged_stores(&self) -> Stores {
        match &self.pending {
            Some(pending) if pending.generation.is_none() => pending.stores.clone(),
            _ => self.stores.clone(),
        }
    }
    /// External model updates use the same staged view transaction as input.
    pub fn update(
        &mut self,
        changes: BTreeMap<String, Value>,
    ) -> Result<Option<Scene>, Diagnostic> {
        if matches!(changes.get("panel.anchor_hovered"), Some(Value::Bool(_))) {
            self.pointer_seen = true;
        }
        // A change in the same event (a hover, then a service value) builds on the staged state, not on the
        // committed one, so the later scene still carries the earlier change.
        let mut stores = self.staged_stores();
        let base = stores.revision();
        stores
            .commit(changes)
            .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
        if self.generation.is_none() {
            self.stores = stores;
            return Ok(None);
        }
        self.stage_state_from(stores, base)
    }
    /// Host-owned models stay current without painting when no binding reads them.
    /// Behavior/input updates continue through the ordinary staged transaction.
    pub fn update_model(
        &mut self,
        changes: BTreeMap<String, Value>,
    ) -> Result<Option<Scene>, Diagnostic> {
        match self.update_model_inner(changes)? {
            Some(scene) => Ok(Some(scene)),
            // A wakeup may carry only a graph layout snapshot.
            None => self.graph_frame(false),
        }
    }
    fn update_model_inner(
        &mut self,
        mut changes: BTreeMap<String, Value>,
    ) -> Result<Option<Scene>, Diagnostic> {
        // B0526: a host that moves the focus shows it, as Tab does. B0572: through the reveal
        // step, so a page switched by the same write counts and the move eases like a reveal.
        if let Some(focused) = changes.get("bead.focused").cloned()
            && let Value::Text(id) = &focused
            && self.stores.get("bead.focused") != Some(&focused)
        {
            changes
                .entry("bead.reveal".into())
                .or_insert_with(|| Value::Text(id.clone()));
        }
        // An empty/unused model delta may be a wakeup for external data. Read
        // its projector before deciding there is no view change.
        if self.projector.is_none()
            && self.edge_hover.deadline().is_none()
            && self
                .preview_deadline()
                .is_none_or(|deadline| !self.frame_due(deadline, std::time::Instant::now()))
            && self.pending.is_none()
            && !changes.contains_key("bead.reveal")
            && let Some(generation) = &self.generation
            && !generation.model_affects_view(changes.iter().filter_map(|(id, value)| {
                (self.stores.get(id) != Some(value)).then_some(id.as_str())
            }))
        {
            self.stores
                .commit(changes)
                .map_err(|e| Diagnostic::new(&self.entry, 1, 1, e))?;
            return Ok(None);
        }
        self.update(changes)
    }
    pub fn set_viewport(&mut self, width: u32, height: u32) -> bool {
        let next = (width.max(1) as f32, height.max(1) as f32);
        let changed = self.viewport != next;
        self.viewport = next;
        changed
    }
    pub fn set_frame_interval(&mut self, interval: std::time::Duration) {
        let interval = if interval.is_zero() {
            std::time::Duration::from_millis(16)
        } else {
            interval
        };
        if self.frame_interval == interval {
            return;
        }
        self.frame_interval = interval;
        if let Some(generation) = &self.generation {
            generation.set_frame_interval(interval);
        }
        if let Some(generation) = self
            .pending
            .as_ref()
            .and_then(|pending| pending.generation.as_ref())
        {
            generation.set_frame_interval(interval);
        }
    }
    pub fn relayout(&mut self) -> Result<Option<Scene>, Diagnostic> {
        let Some(generation) = &self.generation else {
            return Ok(None);
        };
        let checkpoint = self.animation_checkpoint();
        let materialized =
            generation.materialize_shared(&self.stores, &self.palette, self.viewport);
        let (mut scene, nodes) = match materialized {
            Ok(result) => result,
            Err(error) => {
                if let Some(checkpoint) = checkpoint.clone() {
                    generation.restore_animations(checkpoint);
                }
                return Err(error);
            }
        };
        self.scroll_feedback.paint(
            &mut scene,
            &nodes,
            &self.stores,
            &self.palette,
            &self.scrollbar_config,
            (std::time::Instant::now(), self.frame_interval),
        );
        self.attach_graphs(&mut scene, &nodes, &Palette(self.palette.0.clone()))?;
        scene.font_files = self.current.font_files.clone();
        self.pending = Some(Pending {
            entry: self.entry.clone(),
            generation: None,
            animation_checkpoint: checkpoint,
            stores: self.stores.clone(),
            palette: Palette(self.palette.0.clone()),
            base_palette: self.base_palette.clone(),
            runtime_palette: self.runtime_palette.clone(),
            palette_bytes: None,
            source_root: self.root.clone(),
            palette_source: self.palette_path.clone(),
            watch_revision: 0,
            nodes: Some(nodes),
        });
        Ok(Some(scene))
    }
    /// Stage daemon-provided presentation colors without writing the palette file.
    pub fn set_runtime_palette(&mut self, overlay: Palette) -> Result<Option<Scene>, Diagnostic> {
        let palette = merged_palette(&self.base_palette, Some(&overlay));
        // B0410: the accepted palette again (a parked view's resume restages it) runs nothing; a
        // staged change still pending takes the full pass as before.
        let unchanged = self.pending.is_none() && palette.0 == self.palette.0;
        let Some(generation) = self.generation.as_ref().filter(|_| !unchanged) else {
            self.palette = palette;
            self.runtime_palette = Some(overlay);
            return Ok(None);
        };
        let checkpoint = self.animation_checkpoint();
        let materialized = generation.materialize_shared(&self.stores, &palette, self.viewport);
        let (mut scene, nodes) = match materialized {
            Ok(result) => result,
            Err(error) => {
                if let Some(checkpoint) = checkpoint.clone() {
                    generation.restore_animations(checkpoint);
                }
                return Err(error);
            }
        };
        self.scroll_feedback.paint(
            &mut scene,
            &nodes,
            &self.stores,
            &palette,
            &self.scrollbar_config,
            (std::time::Instant::now(), self.frame_interval),
        );
        self.attach_graphs(&mut scene, &nodes, &palette)?;
        scene.font_files = self.current.font_files.clone();
        self.pending = Some(Pending {
            entry: self.entry.clone(),
            generation: None,
            animation_checkpoint: checkpoint,
            stores: self.stores.clone(),
            palette,
            base_palette: self.base_palette.clone(),
            runtime_palette: Some(overlay),
            palette_bytes: None,
            source_root: self.root.clone(),
            palette_source: self.palette_path.clone(),
            watch_revision: 0,
            nodes: Some(nodes),
        });
        Ok(Some(scene))
    }
    /// Accepted layout bounds by stable authored ID, including noninteractive views.
    pub fn paint_bounds(&self, id: &str) -> Option<Rect> {
        self.current
            .layers
            .iter()
            .find(|layer| layer.id == id)
            .map(|layer| layer.bounds)
    }
    /// Resolve a view-authored paint expression against the accepted palette.
    pub fn paint_color(&self, value: &serde_json::Value) -> Option<[u8; 4]> {
        super::layout::color(
            Some(value),
            [0; 4],
            &self.palette,
            &super::layout::Source {
                file: self.entry.display().to_string(),
                line: 1,
            },
        )
        .ok()
    }
    /// Clone accepted content for a validated dormant resume without evaluation
    /// or layout. Call sources_current and refresh host models before reuse.
    pub fn current_scene(&self) -> Scene {
        self.current.clone()
    }
    pub fn view_nodes(&self) -> &[Node] {
        &self.current_nodes
    }
    /// Validate an accepted generation before resuming a dormant host view.
    /// This performs no Luau evaluation or layout. Hosts must also refresh their
    /// own models and relayout changed viewports before admitting the first frame.
    /// Also use this during validation of staged store/layout updates: those keep
    /// the accepted source generation. A staged reload instead uses check_sources.
    /// A false result requires the ordinary atomic reload transaction.
    pub fn sources_current(&self) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.generation.is_some())
            || self.recovered.is_some()
            || self.source_fault
            || self.retry_reload
        {
            return false;
        }
        let revision = self
            .watch_revision
            .load(std::sync::atomic::Ordering::SeqCst);
        self.accepted_watch_revision == revision
            && self.generation.as_ref().is_some_and(|generation| {
                self.package.is_some() || generation.check_sources(&self.root).is_ok()
            })
            && (self.package.is_some()
                || Palette::read(&self.palette_path)
                    .is_ok_and(|palette| palette.0 == self.base_palette.0))
            && self
                .watch_revision
                .load(std::sync::atomic::Ordering::SeqCst)
                == revision
    }
    pub fn check_sources(&self) -> Result<(), Diagnostic> {
        if let Some(pending) = &self.pending
            && let Some(generation) = &pending.generation
        {
            if self.recovery_path.is_some()
                && self
                    .recovered
                    .as_ref()
                    .is_none_or(|r| r.path != generation.root)
                && let Some(palette) = &pending.palette_bytes
            {
                self.capture_bundle(generation, palette, &pending.entry)?;
            }
            if self.package.is_none() {
                generation.check_sources(&pending.source_root)?;
            }
            if pending.watch_revision
                != self
                    .watch_revision
                    .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(Diagnostic::new(
                    &self.entry,
                    1,
                    1,
                    "newer file edit superseded this staged generation",
                ));
            }
            if let Some(bytes) = &pending.palette_bytes
                && self.package.is_none()
                && fs::read(&pending.palette_source).ok().as_ref() != Some(bytes)
            {
                return Err(Diagnostic::new(
                    Path::new("palette.json"),
                    1,
                    1,
                    "palette changed during staging",
                ));
            }
        }
        Ok(())
    }
    /// Free the generation's markup VM; the next build starts a fresh one.
    pub fn release_markup_vm(&self) {
        if let Some(generation) = &self.generation {
            generation.release_markup_vm();
        }
    }
    /// B0577: a full collection of the behaviour and markup VMs, so a trim after it can return the
    /// pages their garbage held; the bytes the VMs hold after it.
    pub fn collect_garbage(&self) -> usize {
        self.generation
            .as_ref()
            .map_or(0, Generation::collect_garbage)
    }
    pub fn resource_counts(&self) -> String {
        let (compiled, values, markup_vm) = self
            .generation
            .as_ref()
            .map_or((0, 0, 0), Generation::markup_resource_bytes);
        format!(
            "stores={} nodes={} watchers={} subscriptions={} bindings={} sources={} luau_bytes={} markup_compiled_bytes={compiled} markup_values_bytes={values} markup_vm_build_bytes={markup_vm} source_bytes={}",
            self.stores.values().len(),
            self.current_nodes.len(),
            usize::from(self.watcher.is_some()),
            usize::from(self.watcher.is_some()),
            self.generation
                .as_ref()
                .map_or(0, |g| g.script.binding_count()),
            self.generation.as_ref().map_or(0, |g| g.sources.len()),
            self.generation
                .as_ref()
                .map_or(0, |g| g.script.memory_bytes()),
            self.generation.as_ref().map_or(0, |g| g
                .sources
                .values()
                .map(Vec::capacity)
                .sum::<usize>())
        )
    }
    /// Changes whenever `accessibility_tree` or `state_summary` may: on a commit, a label
    /// change or any store change. In-place store commits advance the store revision, and
    /// a host's direct `stores` assignment reconciles in new ids, which changes the count.
    pub fn state_revision(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (
            self.state_epoch,
            self.stores.revision(),
            self.stores.values().len(),
        )
            .hash(&mut hash);
        hash.finish()
    }
    /// Store dump for traces. Stores named `*.secret` (password buffers) are never included.
    pub fn state_summary(&self) -> String {
        let shown: BTreeMap<_, _> = self
            .stores
            .values()
            .iter()
            .filter(|(id, _)| !id.ends_with(SECRET_SUFFIX))
            .collect();
        serde_json::to_string(&shown).unwrap_or_default()
    }
}

/// Store ids with this suffix hold secrets: never traced, logged or persisted.
pub const SECRET_SUFFIX: &str = ".secret";

fn merged_palette(base: &Palette, overlay: Option<&Palette>) -> Palette {
    let Some(overlay) = overlay else {
        return base.clone();
    };
    let mut colours = base.0.as_ref().clone();
    colours.extend(overlay.0.iter().map(|(key, value)| (key.clone(), *value)));
    Palette(colours.into())
}

#[cfg(test)]
mod warm_tests {
    use super::*;
    #[test]
    fn collect_garbage_frees_what_the_behaviour_load_and_the_markup_build_left() {
        // B0577: each leaves its junk (about 2.4 MB) allocated until a collection.
        let fixture = crate::tests::Fixture::new();
        let junk = "local junk = {} for i = 1, 30000 do junk[i] = {i} end\n";
        let behavior = format!("{junk}return {{stores = {{}}, actions = {{}}, computed = {{}}}}");
        let main = format!("{junk}return require('bead.ui').Panel{{id='p',width=100,height=40}}");
        fs::create_dir_all(fixture.0.join("ui")).unwrap();
        fs::write(fixture.0.join("ui/behavior.luau"), behavior).unwrap();
        fs::write(fixture.0.join("ui/main.luau"), main).unwrap();
        let mut session = fixture.session();
        session.entry = "ui/main.luau".into();
        let scene = session.reload().unwrap();
        session.check_sources().unwrap();
        session.commit(scene);
        let generation = session.generation.as_ref().unwrap();
        let script = generation.script.memory_bytes();
        let markup = generation.markup_resource_bytes().2;
        let after = session.collect_garbage();
        let script_after = generation.script.memory_bytes();
        let mib = bead_core::cache::MIB;
        assert!(script_after + mib < script, "{script_after} of {script}");
        assert!(after - script_after + mib < markup, "{after} of {markup}");
    }
    #[test]
    fn accepted_sources_and_palette_are_checked_without_a_pending_reload() {
        let fixture = crate::tests::Fixture::new();
        let mut session = fixture.session();
        assert!(session.sources_current());
        let revision = session.current.resource_revision;
        assert_eq!(session.current_scene().resource_revision, revision);
        session.relayout().unwrap();
        assert!(
            session.sources_current(),
            "staged stores/layout retain the accepted source snapshot"
        );
        let scene = session.reload().unwrap();
        assert!(
            !session.sources_current(),
            "staged reload uses check_sources instead"
        );
        session.commit(scene);
        assert!(session.sources_current());
        let source = fixture.0.join("behavior.luau");
        let original = fs::read(&source).unwrap();
        fs::write(&source, b"return {}").unwrap();
        assert!(
            !session.sources_current(),
            "accepted sources, not just pending sources"
        );
        fs::write(&source, original).unwrap();
        assert!(session.sources_current());
        fs::write(
            fixture.0.join("palette.json"),
            r#"{"formatVersion":1,"colours":{"surface":"ffffff"}}"#,
        )
        .unwrap();
        assert!(!session.sources_current());
        let scene = session.reload().unwrap();
        session.commit(scene);
        assert!(session.sources_current());
        session
            .watch_revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            !session.sources_current(),
            "watch-only dependencies also invalidate reuse"
        );
    }
}

#[cfg(test)]
mod press_tests {
    use super::*;
    /// A plain label, a button whose action writes its store's own value and a counting button,
    /// none with a press style (B0578).
    const COUNTER: &str = "local ui=require('bead.ui')
        return ui.Column{id='p',width=200,height=120,ui.Text{text='Plain',height=30},
         ui.Button{id='same',text='Same',height=30,on_activate=ui.action('same')},
         ui.Button{id='bump',text=ui.bind('shown'),height=30,on_activate=ui.action('bump')}}";
    /// B0583: two buttons whose hover changes no colour and one whose hover recolours its box.
    const HOVER: &str = "local ui=require('bead.ui')
        return ui.Column{id='p',width=200,height=120,
         ui.Button{id='a',text='A',height=30,fill='surface',color='onSurface',
          on_activate=ui.action('same')},
         ui.Button{id='b',text='B',height=30,fill='surface',color='onSurface',
          on_activate=ui.action('same')},
         ui.Button{id='lit',text='Lit',height=30,fill='surface',hover_fill='onSurface',
          color='onSurface',on_activate=ui.action('same')}}";
    /// B0583: a label whose computed text reads the hover and the press, by an unstyled button.
    const WHO: &str = "local ui=require('bead.ui')
        return ui.Column{id='p',width=200,height=120,ui.Text{text='Plain',height=30},
         ui.Button{id='a',text='A',height=30,fill='surface',color='onSurface',
          on_activate=ui.action('same')},
         ui.Text{id='who',text=ui.bind('who'),width=120,height=30}}";
    fn counter(count: u32, main: &str) -> (crate::tests::Fixture, Session) {
        let fixture = crate::tests::Fixture::new();
        fs::create_dir_all(fixture.0.join("ui")).unwrap();
        let palette = r#"{"formatVersion":1,"colours":{"surface":"101010","onSurface":"f0f0f0"}}"#;
        fs::write(fixture.0.join("palette.json"), palette).unwrap();
        let behavior = format!(
            "return {{stores={{count={count}}},
             actions={{same=function(s) s.count=s.count end,bump=function(s) s.count+=1 end}},
             computed={{shown=function(s) return 'Count '..s.count end,
              who=function(s)
               return (s['bead.pressed'] and 'down ' or 'up ')..s['bead.hovered'] end}}}}"
        );
        fs::write(fixture.0.join("ui/behavior.luau"), behavior).unwrap();
        fs::write(fixture.0.join("ui/main.luau"), main).unwrap();
        let mut session = fixture.session();
        session.entry = "ui/main.luau".into();
        let scene = session.reload().unwrap();
        session.check_sources().unwrap();
        session.commit(scene);
        (fixture, session)
    }
    fn center(session: &Session, id: &str) -> (f32, f32) {
        let node = session.current_nodes.iter().find(|n| n.id.ends_with(id));
        let r = rect(&node.unwrap().draw);
        (r.x + r.w / 2., r.y + r.h / 2.)
    }
    fn plain(session: &Session) -> (f32, f32) {
        let label = session.current.primitives.iter().find_map(|p| match p {
            Primitive::Text { text, rect, .. } if text == "Plain" => Some(*rect),
            _ => None,
        });
        let r = label.unwrap();
        (r.x + 2., r.y + 2.)
    }
    fn render(scene: &Scene) -> Vec<u8> {
        use bead_render::Renderer as _;
        let (width, height) = (scene.bounds.w.ceil() as u32, scene.bounds.h.ceil() as u32);
        let mut pixels = vec![0; (width * height * 4) as usize];
        let mut renderer = bead_render::CpuRenderer::default();
        renderer.prepare(scene, 1.).unwrap();
        let target = bead_render::ShmTarget {
            bytes: &mut pixels,
            width,
            height,
            scale: 1.,
            format: bead_render::PixelFormat::Rgba,
        };
        let damage = bead_render::Damage::full(width, height);
        renderer.render(scene, target, damage).unwrap();
        pixels
    }
    #[test]
    fn a_press_that_shows_nothing_stages_no_frame() {
        let (_fixture, mut s) = counter(0, COUNTER);
        let (x, y) = plain(&s);
        // The first pointer press turns the keyboard focus style off: that stages a frame.
        let scene = s.click(x, y).unwrap().unwrap();
        s.commit(scene);
        assert!(s.release().unwrap().is_none(), "plain release");
        assert!(s.click(x, y).unwrap().is_none(), "plain press");
        assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(true)));
        assert!(s.release().unwrap().is_none());
        assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(false)));
        // The press that focuses the button stages a frame; then its equal write shows nothing.
        let (same_x, same_y) = center(&s, "same");
        let scene = s.click(same_x, same_y).unwrap().unwrap();
        s.commit(scene);
        assert!(s.release().unwrap().is_none());
        assert!(s.click(same_x, same_y).unwrap().is_none(), "equal write");
        assert!(s.release().unwrap().is_none());
        assert_eq!(s.stores.get("count"), Some(&Value::Number(0.)));
        // Behaviour reads the kept stores, and a press that changes pixels paints them as a fresh
        // view at that value does.
        let (bump_x, bump_y) = center(&s, "bump");
        let scene = s.click(bump_x, bump_y).unwrap().expect("counting press");
        assert_eq!(s.staged_stores().get("count"), Some(&Value::Number(1.)));
        let pixels = render(&scene);
        s.commit(scene);
        let (_fresh_fixture, fresh) = counter(1, COUNTER);
        assert!(pixels == render(&fresh.current), "fresh pixels");
        // A viewport the shown scene was not laid out at paints even a release.
        let scene = s.click(x, y).unwrap().unwrap();
        s.commit(scene);
        assert!(s.set_viewport(300, 200));
        let scene = s.release().unwrap().expect("the new viewport paints");
        s.commit(scene);
        let (x, y) = plain(&s);
        assert!(s.click(x, y).unwrap().is_none());
    }
    #[test]
    fn a_hover_or_press_whose_restyle_shows_nothing_stages_no_frame() {
        let (_fixture, mut s) = counter(0, HOVER);
        let before = render(&s.current);
        let hovered = |s: &Session| s.stores.get("bead.hovered").cloned();
        // B0583: onto and across views whose hover changes no colour: no frame, the target kept.
        for id in ["a", "b"] {
            let (x, y) = center(&s, id);
            assert!(s.hover(x, y).unwrap().is_none(), "equal hover {id}");
            assert_eq!(hovered(&s), Some(Value::Text(format!("p.{id}"))));
        }
        // A hover that recolours a box still paints, as a fresh view hovered there does.
        let (x, y) = center(&s, "lit");
        let scene = s.hover(x, y).unwrap().expect("the hover recolours");
        let pixels = render(&scene);
        s.commit(scene);
        let (_fresh_fixture, mut fresh) = counter(0, HOVER);
        let lit = BTreeMap::from([("bead.hovered".into(), Value::Text("p.lit".into()))]);
        fresh.stores.commit(lit).unwrap();
        let scene = fresh.reload().unwrap();
        assert!(pixels != before && pixels == render(&scene), "fresh");
        let scene = s.hover(-5., -5.).unwrap().expect("the leave recolours");
        assert!(render(&scene) == before, "left pixels");
        s.commit(scene);
        // A press on a hovered control with no press style: the first focuses it, later ones and
        // every release show nothing.
        let (x, y) = center(&s, "a");
        assert!(s.hover(x, y).unwrap().is_none());
        let scene = s.click(x, y).unwrap().expect("the press focuses");
        s.commit(scene);
        assert!(s.release().unwrap().is_none(), "release");
        assert!(s.click(x, y).unwrap().is_none(), "hovered press");
        assert_eq!(s.stores.get("bead.pressed"), Some(&Value::Bool(true)));
        assert!(s.release().unwrap().is_none(), "hovered release");
    }
    #[test]
    fn a_hover_or_press_read_by_an_untracked_computed_value_still_paints() {
        // B0583: a computed value too big for its cache keeps no reads. This budget makes every
        // one that big, so the label's reads of the hover and the press are unknown.
        crate::script::COMPUTED_BUDGET.set(1);
        let (_fixture, mut s) = counter(0, WHO);
        crate::script::COMPUTED_BUDGET.set(8 * bead_core::cache::MIB);
        let shows = |scene: &Scene, label: &str| {
            scene
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Text { text, .. } if text == label))
        };
        let (x, y) = center(&s, "a");
        let scene = s.hover(x, y).unwrap().expect("the label shows the hover");
        assert!(shows(&scene, "up p.a"));
        s.commit(scene);
        let (x, y) = plain(&s);
        let scene = s.click(x, y).unwrap().expect("the label shows the press");
        assert!(shows(&scene, "down p.a"));
        s.commit(scene);
        let scene = s.release().unwrap().expect("the label shows the release");
        assert!(shows(&scene, "up p.a"));
        s.commit(scene);
        // A press that moves only `bead.pressed` (B0578) still paints the label.
        let scene = s.click(x, y).unwrap().expect("the second press");
        assert!(shows(&scene, "down p.a"));
    }
}
