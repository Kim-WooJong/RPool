//! Ancestry for the native filesystem core in pool-sync workspaces. A native
//! frontend knows what an editor opened and read, so an edit descends from
//! the revision whose bytes it was built on, not from whatever is visible at
//! write time. A peer's concurrent edit therefore becomes a preserved
//! conflict instead of being overwritten.
use super::namespace::{Intent, Namespace};
use super::virtual_drive::{Revision, VirtualDrive};
use crate::prelude::*;

/// Which revision a native-frontend edit descends from; chosen by
/// `fs_core` from what the editor read and applied by `apply_ancestry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ancestry {
    /// Continues this workspace's pending or already committed intent.
    Continue(String),
    /// Descends from these namespace events.
    Parents(Vec<String>),
    /// The drive's conservative default (last persisted read, else visible).
    Default,
}
impl Ancestry {
    /// The ancestry of an edit whose bytes start from `revision`.
    pub(crate) fn of(revision: &Revision) -> Self {
        match revision {
            Revision::Local { id, .. } => Self::Continue(id.clone()),
            Revision::Cloud { id, .. } => Self::Parents(vec![id.clone()]),
        }
    }

    /// Checks a previously observed revision without cloning ids on reads.
    pub(super) fn records(&self, revision: &Revision) -> bool {
        match (self, revision) {
            (Self::Continue(seen), Revision::Local { id, .. }) => seen == id,
            (Self::Parents(ids), Revision::Cloud { id, .. }) => {
                ids.as_slice() == std::slice::from_ref(id)
            }
            _ => false,
        }
    }
}

impl VirtualDrive {
    /// Protects a served revision from retention for this session. Unlike
    /// `pin_read`, it adds no DAV range fence and records no ancestry.
    pub(crate) fn observe_open(&self, path: &str, revision: &Revision) {
        if let Ok(mut pins) = self.pins.lock() {
            pins.entry(path.into()).or_insert_with(|| revision.clone());
        }
    }

    /// Persists the cloud event an editor actually read as the path's base,
    /// so an edit after a remount still descends from it.
    pub(crate) fn observe_read(&self, path: &str, event: &str) -> Result<()> {
        let mut s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        let known = s.events.contains_key(event);
        let current = s
            .bases
            .get(path)
            .is_some_and(|b| b.len() == 1 && b[0] == event);
        if !known || (current && s.base_is_durable(&self.root, path)) {
            return Ok(());
        }
        let mut next = s.clone();
        next.bases.insert(path.into(), vec![event.into()]);
        next.save(&self.root)?;
        *s = next;
        Ok(())
    }

    /// A peer path is only a lookup key. An unread operation follows the
    /// selected revision, or the exact deletion that made the slot vacant.
    /// An older read base remains valid only within that live lineage.
    pub(crate) fn unread_ancestry(
        &self,
        path: &str,
        visible: Option<&Revision>,
    ) -> Result<Ancestry> {
        let s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        if s.version == 6 {
            if let Some(revision @ Revision::Cloud { .. }) = visible {
                if let Some(ids) = s.bases.get(path) {
                    if matches!(ids.as_slice(), [id] if s.events.get(id).is_some_and(|e| e.content.is_some()))
                    {
                        let base = Ancestry::Parents(ids.clone());
                        if Self::revision_continues_in(&s, revision, &base) {
                            return Ok(base);
                        }
                    }
                }
            }
            return Self::selected_ancestry(&s, path, visible);
        }
        if let Some(latest) = s.pending.iter().rev().find(|i| i.path == path) {
            return Ok(Ancestry::Continue(latest.id.clone()));
        }
        if visible.is_none() {
            let heads = s.heads_at(path)?;
            if !heads.is_empty() {
                return Ok(Ancestry::Parents(heads));
            }
        }
        Ok(Ancestry::Default)
    }

    /// Explicit MOVE never inherits an editor's cached read base. Native
    /// creates also use this for missing slots so a hidden write is not followed.
    pub(super) fn selected_ancestry(
        state: &Namespace,
        path: &str,
        visible: Option<&Revision>,
    ) -> Result<Ancestry> {
        if let Some(revision) = visible {
            return Ok(Ancestry::of(revision));
        }
        if !state.pending.is_empty() {
            let displayed = state.display_pending(&state.projected()?)?;
            if let Some(tombstone) = displayed.get(path).map(|i| &state.pending[*i]) {
                if tombstone.spool.is_none() {
                    return Ok(Ancestry::Continue(tombstone.id.clone()));
                }
            }
        }
        let mut heads = state.heads_at(path)?;
        heads.retain(|id| state.events[id].content.is_none());
        Ok(Ancestry::Parents(heads))
    }

    /// Rewrites a fresh `intent`'s `depends_on`, `parents` and `event_path` to
    /// follow `ancestry`; unknown ids leave the drive's default ancestry in place.
    pub(super) fn apply_ancestry(&self, intent: &mut Intent, ancestry: &Ancestry) -> Result<()> {
        let s = self
            .state
            .lock()
            .map_err(|_| anyhow!("namespace lock poisoned"))?;
        match ancestry {
            Ancestry::Default => {}
            Ancestry::Continue(id) => {
                if let Some(previous) = s.pending.iter().find(|i| &i.id == id) {
                    intent.depends_on = Some(id.clone());
                    intent.event_path = previous.event_path.clone();
                    intent.parents.clear();
                } else if let Some(event) = s.committed_intents.get(id) {
                    intent.depends_on = None;
                    intent.parents = vec![event.clone()];
                    if let Some(parent) = s.events.get(event) {
                        intent.event_path = parent.path.clone();
                    }
                } else if s.version == 6 {
                    bail!("selected local ancestry is no longer known");
                }
            }
            Ancestry::Parents(ids) => {
                if ids.is_empty() {
                    intent.depends_on = None;
                    intent.parents.clear();
                    intent.event_path.clone_from(&intent.path);
                    return Ok(());
                }
                if let Some(first) = ids.first().and_then(|id| s.events.get(id)) {
                    if ids.iter().all(|id| s.events.contains_key(id)) {
                        intent.depends_on = None;
                        intent.parents = ids.clone();
                        intent.event_path = first.path.clone();
                        return Ok(());
                    }
                }
                if s.version == 6 {
                    bail!("selected cloud ancestry is no longer known");
                }
            }
        }
        Ok(())
    }

    /// Begins an edit of `path` with explicit ancestry.
    pub(crate) fn begin_based(
        &self,
        path: &str,
        visible: Option<&Revision>,
        ancestry: &Ancestry,
    ) -> Result<Intent> {
        if !self.pool_sync_roots.is_empty() && *ancestry != Ancestry::Default {
            // An exact edit does not seed a persistent "observed" base on open.
            let mut intent = Self::draft_intent(path)?;
            self.apply_ancestry(&mut intent, ancestry)?;
            return self.create_intent_spool(intent);
        }
        let mut intent = self.begin_intent(path, visible)?;
        self.apply_ancestry(&mut intent, ancestry)?;
        Ok(intent)
    }

    /// Deletes `path` as a successor of `ancestry` (what the caller last saw).
    pub(crate) fn delete_based(
        &self,
        path: &str,
        revision: &Revision,
        ancestry: &Ancestry,
    ) -> Result<()> {
        let mut intent = self.deletion_for(path, revision)?;
        intent.spool = None;
        self.apply_ancestry(&mut intent, ancestry)?;
        self.record_deletion(path, intent)
    }
}
