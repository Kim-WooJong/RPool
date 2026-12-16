//! Read observations and optional candidate ranking for one open drive.
//! Backup, verification, CLI restore and repair do not install this observer.
use super::StorageReader;
use crate::models::{Manifest, Shard, ShardKind};
use crate::monitor::performance::Meter;
use crate::storage::rclone::remote_name;
use std::sync::Arc;

impl StorageReader {
    /// Attach session metrics without changing injected test bindings.
    #[cfg(test)]
    pub(crate) fn with_test_meter(mut self, remotes: &[String], smart: bool) -> Self {
        assert!(self.mount.is_none());
        self.mount = Some(Arc::new(Meter::new(remotes, smart, false)));
        self
    }

    /// Only the mount data plane owns a long-lived reader.
    pub(crate) fn for_mount(exe: &str, remotes: &[String], smart: bool) -> anyhow::Result<Self> {
        anyhow::ensure!(!remotes.is_empty(), "mount has no storage roots");
        let mut reader = Self::rclone(exe);
        reader.mount = Some(Arc::new(Meter::new(remotes, smart, false)));
        Ok(reader)
    }

    pub(crate) fn performance(&self) -> Option<&Meter> {
        self.mount.as_deref()
    }
    pub(crate) fn observer(&self) -> Option<Arc<Meter>> {
        self.mount.clone()
    }
    pub(crate) fn comparable(&self, s: &Shard) -> bool {
        self.performance().is_some_and(|m| m.smart() && m.knows(s))
            && remote_name(&s.object).is_ok_and(|alias| !self.excluded_remotes.contains(alias))
    }

    /// V1 does not seal remote/object addresses in its content root. Do not
    /// search across manifests, synthesize addresses or treat parity as data.
    fn equivalent<'a>(
        &'a self,
        m: &'a Manifest,
        s: &'a Shard,
    ) -> impl Iterator<Item = &'a Shard> + 'a {
        let enabled = matches!(m.version, 2 | 3) && s.kind == ShardKind::Data && self.comparable(s);
        m.shards
            .iter()
            .take(if enabled { m.shards.len() } else { 0 })
            .filter(move |other| {
                other.kind == ShardKind::Data
                    && other.size == s.size
                    && other.blake3 == s.blake3
                    && other.object != s.object
                    && other.remote != s.remote
                    && self.comparable(other)
            })
    }
    pub(crate) fn smart_equivalents(&self, m: &Manifest, s: &Shard) -> bool {
        self.equivalent(m, s).next().is_some()
    }
    /// Keep at most one representative on each of seven other locations.
    pub(crate) fn alternatives(&self, m: &Manifest, s: &Shard) -> Vec<Shard> {
        let mut others = Vec::new();
        for candidate in self.equivalent(m, s) {
            if others
                .iter()
                .any(|seen: &Shard| seen.remote == candidate.remote)
            {
                continue;
            }
            others.push(candidate.clone());
            if others.len() == 7 {
                break;
            }
        }
        others
    }
}
