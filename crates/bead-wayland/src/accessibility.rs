// SPDX-License-Identifier: MIT
use crate::UiEvent;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
/// B0571: an assistive client is active. Until one is, worker mirrors build no tree.
static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
/// B0571: the activation's wakeup (an action no client can send): every view reads itself again.
pub(crate) fn refresh_request(event: &UiEvent) -> bool {
    matches!(event, UiEvent::Accessibility { action, .. } if action.is_empty())
}
type Tree = Arc<Mutex<Option<accesskit::TreeUpdate>>>;
/// B0571: a tree read without a commit is shown only while the bridge has had none since the
/// client turned on; commits replace it as before.
fn shows_first(tree: &Tree) -> bool {
    active() && tree.lock().is_ok_and(|tree| tree.is_none())
}
pub struct Bridge {
    pub adapter: accesskit_unix::Adapter,
    pub tree: Arc<Mutex<Option<accesskit::TreeUpdate>>>,
}
struct Activation(Tree, calloop::channel::Sender<UiEvent>);
impl accesskit::ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        ACTIVE.store(true, Ordering::Release);
        let _ = self.1.send(UiEvent::Accessibility {
            target: 0,
            action: String::new(),
            value: None,
        });
        // The last tree at once, as before (None leaves accesskit pending); taken, so the
        // refresh's first tree, a full one, replaces it.
        self.0.lock().ok()?.take()
    }
}
struct Actions(calloop::channel::Sender<UiEvent>);
impl accesskit::ActionHandler for Actions {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        let action = match request.action {
            accesskit::Action::Focus => "focus",
            accesskit::Action::Click => "click",
            accesskit::Action::SetValue => "set-value",
            _ => "unsupported",
        };
        let value = match request.data {
            Some(accesskit::ActionData::Value(value)) => Some(value.to_string()),
            _ => None,
        };
        let _ = self.0.send(UiEvent::Accessibility {
            target: request.target_node.0,
            action: action.into(),
            value,
        });
    }
}
struct Deactivation;
impl accesskit::DeactivationHandler for Deactivation {
    fn deactivate_accessibility(&mut self) {
        ACTIVE.store(false, Ordering::Release);
    }
}
impl Bridge {
    pub fn new(sender: calloop::channel::Sender<UiEvent>) -> Self {
        let tree = Arc::new(Mutex::new(None));
        let adapter = accesskit_unix::Adapter::new(
            Activation(tree.clone(), sender.clone()),
            Actions(sender),
            Deactivation,
        );
        Self { adapter, tree }
    }
    pub fn update(&mut self, tree: accesskit::TreeUpdate) {
        *self.tree.lock().unwrap() = Some(tree.clone());
        self.adapter.update_if_active(|| tree);
    }
    /// B0571: a view's tree from a read without a commit (the activation refresh).
    pub fn first(&mut self, tree: impl FnOnce() -> Option<accesskit::TreeUpdate>) {
        if let Some(tree) = shows_first(&self.tree).then(tree).flatten() {
            self.update(tree);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SceneSource;
    use accesskit::{ActivationHandler, DeactivationHandler};
    use bead_render::Scene;
    use std::{error::Error, sync::atomic::AtomicUsize, time::Duration};
    fn window() -> accesskit::TreeUpdate {
        let root = accesskit::NodeId(1);
        accesskit::TreeUpdate {
            nodes: vec![(root, accesskit::Node::new(accesskit::Role::Window))],
            tree: Some(accesskit::TreeInfo::new(root)),
            tree_id: accesskit::TreeId::ROOT,
            focus: root,
        }
    }
    /// A quiet view (a bar with no updates): its state revision never changes.
    struct Quiet(Arc<AtomicUsize>);
    impl SceneSource for Quiet {
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            Ok(None)
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn state_revision(&self) -> Option<u64> {
            Some(1)
        }
        fn accessibility_tree(&self) -> Option<accesskit::TreeUpdate> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(window())
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            Scene::empty(16., 16.)
        }
    }
    /// B0571: a worker builds the tree only while an assistive client is active. Activation asks
    /// the host for a refresh, and the next read of a quiet view builds the tree the always-on
    /// path built, which reaches the bridge without a commit; deactivation stops building.
    #[test]
    fn b0571_trees_are_built_only_while_an_assistive_client_is_active() {
        let builds = Arc::new(AtomicUsize::new(0));
        let quiet = builds.clone();
        let mut source = crate::worker::Source::new(
            Box::new(move || Ok(Box::new(Quiet(quiet)))),
            Scene::empty(16., 16.),
        );
        let (sender, packets) = std::sync::mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        // A host wakeup (what the refresh stages) and the Settled packet it reads back.
        let read = |source: &mut crate::worker::Source| {
            source.stage(UiEvent::Model(Default::default())).unwrap();
            let packet = packets.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(source.stage(packet).unwrap().is_none(), "no commit");
            source.accessibility_tree()
        };
        let built = || builds.load(Ordering::SeqCst);
        assert_eq!(read(&mut source), None);
        assert_eq!(built(), 0, "no client, no tree");
        let bridge = Arc::new(Mutex::new(Some(window()))); // the last tree a commit stored
        let (wake, wakeups) = calloop::channel::channel();
        let initial = Activation(bridge.clone(), wake).request_initial_tree();
        assert_eq!(initial, Some(window()), "the last tree at once");
        let refresh = wakeups.try_recv().expect("activation wakes the host");
        assert!(refresh_request(&refresh));
        assert_eq!(read(&mut source), Some(window()), "refresh read");
        assert_eq!(built(), 1);
        assert!(shows_first(&bridge), "no commit needed");
        *bridge.lock().unwrap() = Some(window()); // `Bridge::first` stores it
        assert!(!shows_first(&bridge), "then only commits, as before");
        assert_eq!(read(&mut source), Some(window()));
        assert_eq!(built(), 1, "unchanged revision, shared tree");
        Deactivation.deactivate_accessibility();
        assert_eq!(read(&mut source), None);
        assert_eq!(built(), 1, "building stops");
        *bridge.lock().unwrap() = None;
        assert!(!shows_first(&bridge), "inactive");
    }
}
