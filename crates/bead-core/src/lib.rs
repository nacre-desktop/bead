// SPDX-License-Identifier: MIT
//! Durable, typed state keyed independently from any view generation.
pub mod animation;
pub mod cache;
pub mod capabilities;
pub mod edge_hover;
pub mod graph;
pub mod pearl;
pub mod profile;
pub mod recovery;
pub mod source;
pub mod thread;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// A surface's owning edge; inward vectors also place popouts away from bars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}
impl Edge {
    pub fn inward(self) -> (f32, f32) {
        match self {
            Self::Top => (0., 1.),
            Self::Bottom => (0., -1.),
            Self::Left => (1., 0.),
            Self::Right => (-1., 0.),
        }
    }
    pub fn closed_offset(self, width: f32, height: f32, progress: f32) -> (f32, f32) {
        let (x, y) = self.inward();
        let distance = if x == 0. { height } else { width };
        (
            -x * distance * (1. - progress),
            -y * distance * (1. - progress),
        )
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Number(f64),
    Text(String),
    List(std::sync::Arc<Vec<serde_json::Value>>),
}
/// Whether `items` serialises to at most `cap` bytes: counted through a sink that stops at the cap.
fn json_len_within(items: &[serde_json::Value], cap: usize) -> bool {
    #[cfg(test)]
    SIZED.with(|n| n.set(n.get() + 1));
    struct Count(usize, usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            if self.0 > self.1 {
                return Err(std::io::ErrorKind::OutOfMemory.into());
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Count(0, cap), items).is_ok()
}
#[cfg(test)]
thread_local!(static SIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
impl Value {
    /// Immutable list payloads are shared across candidate/store snapshots.
    pub fn list(items: Vec<serde_json::Value>) -> Self {
        Self::List(std::sync::Arc::new(items))
    }

    fn same_type(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
    fn valid(&self) -> bool {
        match self {
            Self::Number(n) => n.is_finite(),
            Self::Text(s) => s.len() <= 65536,
            Self::List(items) => {
                items.len() <= 2048
                    && items.iter().all(|item| item.is_object())
                    && json_len_within(items, 1024 * 1024)
            }
            _ => true,
        }
    }
}
/// Copy-on-write: a staged copy shares the committed maps until it commits a change.
#[derive(Clone, Default, Debug)]
pub struct Stores {
    values: std::sync::Arc<BTreeMap<String, Value>>,
    versions: std::sync::Arc<BTreeMap<String, u64>>,
    revision: u64,
}
/// Identity of the committed maps, equal only until a commit replaces them. Weak, so holding one
/// never forces a deep clone: `make_mut` moves the maps out from under it instead.
#[derive(Clone, Debug)]
pub struct Snapshot(
    std::sync::Weak<BTreeMap<String, Value>>,
    std::sync::Weak<BTreeMap<String, u64>>,
);
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Weak::ptr_eq(&self.0, &other.0) && std::sync::Weak::ptr_eq(&self.1, &other.1)
    }
}
impl Stores {
    pub fn snapshot(&self) -> Snapshot {
        Snapshot(
            std::sync::Arc::downgrade(&self.values),
            std::sync::Arc::downgrade(&self.versions),
        )
    }
    pub fn values(&self) -> &BTreeMap<String, Value> {
        &self.values
    }
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.values.get(id)
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn version(&self, id: &str) -> Option<u64> {
        self.versions.get(id).copied()
    }
    /// Stage schema reconciliation without mutating the live stores. Existing values win.
    pub fn reconcile(&self, schema: &BTreeMap<String, Value>) -> Result<Self, String> {
        let mut next = self.clone();
        let (values, versions) = (
            std::sync::Arc::make_mut(&mut next.values),
            std::sync::Arc::make_mut(&mut next.versions),
        );
        for (id, default) in schema {
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                || !default.valid()
            {
                return Err(format!("invalid state definition {id}"));
            }
            if let Some(current) = values.get(id) {
                if !current.same_type(default) {
                    return Err(format!(
                        "state {id} changes type; supply an explicit migration later"
                    ));
                }
            } else {
                values.insert(id.clone(), default.clone());
                versions.insert(id.clone(), 0);
            }
        }
        if values.len() > 4096 {
            return Err("state retention exceeds 4096 stable IDs".into());
        }
        Ok(next)
    }
    /// A batch either succeeds in full or leaves all values/revisions unchanged.
    pub fn commit(&mut self, changes: BTreeMap<String, Value>) -> Result<bool, String> {
        // Unchanged values are already valid: drop them first so a big list is never re-sized.
        let mut changed = Vec::new();
        for (id, value) in changes {
            let current = self
                .values
                .get(id.as_str())
                .ok_or_else(|| format!("unknown state {id}"))?;
            if current == &value {
                continue;
            }
            if !current.same_type(&value) || !value.valid() {
                return Err(format!("invalid value/type for {id}"));
            }
            changed.push((id, value));
        }
        if changed.is_empty() {
            return Ok(false);
        }
        self.revision += 1;
        let (values, versions) = (
            std::sync::Arc::make_mut(&mut self.values),
            std::sync::Arc::make_mut(&mut self.versions),
        );
        for (id, value) in changed {
            values.insert(id.clone(), value);
            versions.insert(id, self.revision);
        }
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_snapshot_is_weak_and_changes_only_with_a_real_commit() {
        let mut stores = Stores::default()
            .reconcile(&BTreeMap::from([("a".into(), Value::Number(0.))]))
            .unwrap();
        let held = stores.snapshot();
        assert_eq!(std::sync::Arc::strong_count(&stores.values), 1);
        let mut staged = stores.clone();
        assert!(
            !staged
                .commit(BTreeMap::from([("a".into(), Value::Number(0.))]))
                .unwrap()
        );
        assert_eq!(staged.snapshot(), held, "a no-op commit keeps the snapshot");
        // Sole strong owner with a weak held: no deep clone, yet the identity moves.
        assert!(
            stores
                .commit(BTreeMap::from([("a".into(), Value::Number(1.))]))
                .unwrap()
        );
        assert_eq!(std::sync::Arc::strong_count(&stores.values), 1);
        assert_ne!(stores.snapshot(), held);
        assert_eq!(staged.snapshot(), held, "the other copy keeps its own");
    }
    #[test]
    fn immutable_models_share_snapshots_and_replacement_stays_transactional() {
        let original = Stores::default()
            .reconcile(&BTreeMap::from([(
                "rows".into(),
                Value::list(vec![serde_json::json!({"id":"a","name":"Old"})]),
            )]))
            .unwrap();
        let mut candidate = original.clone();
        let (Some(Value::List(a)), Some(Value::List(b))) =
            (original.get("rows"), candidate.get("rows"))
        else {
            panic!("list snapshot")
        };
        assert!(std::sync::Arc::ptr_eq(a, b));
        candidate
            .commit(BTreeMap::from([(
                "rows".into(),
                Value::list(vec![serde_json::json!({"id":"a","name":"New"})]),
            )]))
            .unwrap();
        assert_eq!(
            serde_json::to_value(original.get("rows").unwrap()).unwrap(),
            serde_json::json!([{"id":"a","name":"Old"}])
        );
        assert_eq!(
            serde_json::to_value(candidate.get("rows").unwrap()).unwrap(),
            serde_json::json!([{"id":"a","name":"New"}])
        );
    }
    #[test]
    fn commit_sizes_only_changed_lists_and_still_rejects_oversize() {
        let rows = |n: usize, pad: usize| {
            Value::list(
                (0..n)
                    .map(|i| serde_json::json!({"id": i, "p": "x".repeat(pad)}))
                    .collect(),
            )
        };
        let mut stores = Stores::default()
            .reconcile(&BTreeMap::from([
                ("rows".into(), rows(1000, 1)),
                ("n".into(), Value::Number(0.)),
            ]))
            .unwrap();
        SIZED.with(|c| c.set(0));
        let same = BTreeMap::from([
            ("rows".into(), rows(1000, 1)),
            ("n".into(), Value::Number(1.)),
        ]);
        assert!(stores.commit(same).unwrap());
        assert_eq!(
            SIZED.with(|c| c.get()),
            0,
            "an unchanged list is never serialised"
        );
        let before = stores.revision();
        let big = BTreeMap::from([("rows".into(), rows(2000, 600))]);
        assert_eq!(
            stores.commit(big),
            Err("invalid value/type for rows".into())
        );
        assert_eq!(SIZED.with(|c| c.get()), 1);
        assert_eq!(stores.revision(), before);
        assert!(
            stores
                .commit(BTreeMap::from([("rows".into(), rows(1000, 2))]))
                .unwrap()
        );
    }
    #[test]
    fn failed_batch_is_atomic_and_equal_values_do_not_notify() {
        let mut stores = Stores::default()
            .reconcile(&BTreeMap::from([
                ("input.text".into(), Value::Text("saved".into())),
                ("panel.open".into(), Value::Bool(true)),
            ]))
            .unwrap();
        let revision = stores.revision();
        assert!(
            stores
                .commit(BTreeMap::from([
                    ("input.text".into(), Value::Text("lost".into())),
                    ("panel.open".into(), Value::Number(0.))
                ]))
                .is_err()
        );
        assert_eq!(stores.get("input.text"), Some(&Value::Text("saved".into())));
        assert_eq!(stores.revision(), revision);
        assert!(!stores.commit(stores.values().clone()).unwrap());
        assert!(
            stores
                .commit(BTreeMap::from([("panel.open".into(), Value::Bool(false))]))
                .unwrap()
        );
        assert_eq!(stores.version("input.text"), Some(0));
        assert_eq!(stores.version("panel.open"), Some(1));
    }
    #[test]
    fn state_outlives_removed_views_and_schema_rejects_type_changes() {
        let stores = Stores::default()
            .reconcile(&BTreeMap::from([(
                "input.text".into(),
                Value::Text("typed".into()),
            )]))
            .unwrap();
        let absent = stores.reconcile(&BTreeMap::new()).unwrap();
        let back = absent
            .reconcile(&BTreeMap::from([(
                "input.text".into(),
                Value::Text("new default".into()),
            )]))
            .unwrap();
        assert_eq!(back.get("input.text"), stores.get("input.text"));
        assert!(
            back.reconcile(&BTreeMap::from([("input.text".into(), Value::Bool(true))]))
                .is_err()
        );
    }
}
