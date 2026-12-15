//! Optional workspace-local rules. Resolve display paths once, against the
//! same local namespace snapshot used to open the drive, before startup trim.
//! No download, namespace mutation, or path-derived filesystem access.
use super::{entry_name, prefetch, ShardCache};
use crate::mount::namespace::{valid_path, Namespace};
use crate::mount::shared_model::Content;
use crate::prelude::*;
use std::collections::HashMap;

#[cfg(test)]
mod tests;

/// Bound the optional local input, including a file growing during the read.
const MAX_BYTES: u64 = 1024 * 1024;

/// Versioned JSON document. A list lets us reject repeated paths explicitly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    /// Only version 1 is supported.
    version: u32,
    /// Each path names a file or a subtree.
    rules: Vec<Rule>,
}

/// One exact, portable namespace path; never joined to the workspace root.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    /// Slash-separated display name.
    path: String,
    /// Overrides any less specific rule.
    mode: Mode,
}

/// Local cache preferences, not durability or availability guarantees.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum Mode {
    /// Legacy LRU and readahead.
    Auto,
    /// No speculative reads.
    Online,
    /// Evict after ordinary entries, with a small readahead window.
    Working,
    /// Exclude acquired entries from eviction. Do not speculate to fill them.
    Keep,
}

/// Strongest protection wins for a physical entry shared by multiple files.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Protection {
    /// Lower eviction priority than ordinary data.
    Working,
    /// Not an eviction candidate, even for demand space or disk relief.
    Keep,
}

/// Most restrictive speculative read policy wins within one archive/pack.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Debug)]
pub(super) enum Ahead {
    /// Default shard window and ranged chunk readahead.
    #[default]
    Normal,
    /// At most one following shard on sequential reads; no extra chunks.
    One,
    /// Only demand reads (including full shards and aligned chunks).
    Off,
}

/// Immutable for this workspace session; no state is serialized to the pool.
#[derive(Default)]
pub(super) struct Plan {
    /// Data shard entry name -> eviction protection, even before acquisition.
    pub(super) protection: HashMap<String, Protection>,
    /// Archive stream key -> non-default interactive readahead behavior.
    pub(super) ahead: HashMap<String, Ahead>,
}

/// Validated paths. No case folding, globbing or prefix-string matching.
#[derive(Default)]
struct Rules(BTreeMap<String, Mode>);

impl Rules {
    /// Missing is opt-out. Do not silently discard malformed protection rules.
    fn load(root: &Path) -> Result<Self> {
        let path = root.join("cache-policy.json");
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        check_file(&meta)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let file = options.open(path)?;
        check_file(&file.metadata()?)?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            bail!("policy exceeds 1 MiB");
        }
        let doc: Document = serde_json::from_slice(&bytes)?;
        if doc.version != 1 {
            bail!("unsupported cache policy version");
        }
        let mut rules = Self::default();
        for rule in doc.rules {
            valid_path(&rule.path)?;
            if rules.0.insert(rule.path, rule.mode).is_some() {
                bail!("duplicate cache policy path");
            }
        }
        Ok(rules)
    }

    /// Check the path itself, then complete ancestors from nearest to farthest.
    fn resolve(&self, mut path: &str) -> Mode {
        loop {
            if let Some(&mode) = self.0.get(path) {
                return mode;
            }
            let Some((parent, _)) = path.rsplit_once('/') else {
                return Mode::Auto;
            };
            path = parent;
        }
    }

    /// Use projected conflict aliases and exclude paths hidden by local saves
    /// or deletions. History and pending spool images are not cache entries.
    fn plan(&self, state: &Namespace) -> Result<Plan> {
        let mut plan = Plan::default();
        if self.0.is_empty() {
            return Ok(plan);
        }
        let projected = state.projected()?;
        let pending = state.display_pending(&projected)?;
        for (path, resolved) in projected.iter() {
            if !pending.contains_key(path) {
                if let Some(content) = &resolved.event.content {
                    plan.include(self.resolve(path), content);
                }
            }
        }
        Ok(plan)
    }
}

/// Reject links, devices and pipes before opening and recheck the handle.
fn check_file(meta: &fs::Metadata) -> Result<()> {
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_BYTES {
        bail!("expected a regular policy file of at most 1 MiB");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            bail!("policy file must not be hard linked");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            bail!("policy file must not be a reparse point");
        }
    }
    Ok(())
}

impl Plan {
    /// Packs share an interactive stream, but retention only covers data
    /// shards intersecting this member's half-open byte range.
    fn include(&mut self, mode: Mode, content: &Content) {
        let (ahead, protection) = match mode {
            Mode::Auto => return,
            Mode::Online => (Ahead::Off, None),
            Mode::Working => (Ahead::One, Some(Protection::Working)),
            Mode::Keep => (Ahead::Off, Some(Protection::Keep)),
        };
        let stream = self
            .ahead
            .entry(prefetch::stream_key(&content.manifest))
            .or_default();
        *stream = (*stream).max(ahead);
        let Some(protection) = protection else { return };
        let start = content.offset();
        let end = start.saturating_add(content.size);
        for shard in &content.manifest.shards {
            if shard.kind == ShardKind::Data
                && start < end
                && shard.offset < end
                && start < shard.offset.saturating_add(shard.size)
            {
                self.protection
                    .entry(entry_name(shard))
                    .and_modify(|old| *old = (*old).max(protection))
                    .or_insert(protection);
            }
        }
    }
}

impl ShardCache {
    /// Called with the already locked and validated existing workspace only.
    pub(in crate::mount) fn for_workspace(
        root: &Path,
        limit: u64,
        state: &Namespace,
    ) -> Result<Self> {
        let rules = Rules::load(root).context("invalid workspace cache-policy.json")?;
        Self::with_plan(root.join("clean-cache"), limit, rules.plan(state)?)
    }
}
