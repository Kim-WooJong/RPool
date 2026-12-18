//! Portable placement without changing any immutable event or payload.
use super::shared_model::peer_path;
use crate::prelude::*;

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

/// The same path claims always yield the same placement. A directory normally
/// owns its name; conflicting files get separate stable slots. Existing local
/// write slots can be protected when building a transient overlay.
pub(super) fn place<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    preferred: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>> {
    let all: BTreeSet<&str> = paths.into_iter().collect();
    let ordered: Vec<_> = preferred
        .intersection(&all)
        .copied()
        .chain(all.difference(preferred).copied())
        .collect();
    let mut directories: BTreeMap<String, String> = BTreeMap::new();
    for path in &ordered {
        let mut key = String::new();
        let mut visible = String::new();
        for part in parent(path).split('/').filter(|part| !part.is_empty()) {
            if !key.is_empty() {
                key.push('/');
            }
            key.push_str(&part.to_lowercase());
            let spelling = if visible.is_empty() {
                part.to_owned()
            } else {
                format!("{visible}/{part}")
            };
            visible = directories.entry(key.clone()).or_insert(spelling).clone();
        }
    }
    let primary = |path: &str| {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if dir.is_empty() {
            name.into()
        } else {
            format!("{}/{name}", directories[&dir.to_lowercase()])
        }
    };
    let reserved: BTreeSet<String> = all
        .iter()
        .map(|path| primary(path).to_lowercase())
        .collect();
    let mut taken: BTreeSet<String> = directories.keys().cloned().collect();
    let mut display = BTreeMap::new();
    for path in ordered {
        let original = primary(path);
        let target = if taken.insert(original.to_lowercase()) {
            original
        } else {
            let key = blake3::hash(path.as_bytes()).to_hex().to_string();
            let mut free = None;
            for n in 0..=taken.len() + reserved.len() {
                let alias = peer_path(&original, "path", &key, n)?;
                let folded = alias.to_lowercase();
                if !reserved.contains(&folded) && taken.insert(folded) {
                    free = Some(alias);
                    break;
                }
            }
            free.context("cannot allocate portable path conflict name")?
        };
        display.insert(path.into(), target);
    }
    Ok(display)
}

/// Changes to the committed display map: None hides only a revision that a
/// local deletion actually observed. A write keeps its original spool index.
pub(super) fn pending(
    state: &super::namespace::Namespace,
    committed: &BTreeMap<String, super::shared_model::Resolved>,
) -> Result<BTreeMap<String, usize>> {
    let mut out = BTreeMap::new();
    if state.version != 6 {
        for (i, intent) in state.pending.iter().enumerate() {
            out.insert(intent.path.clone(), i);
        }
        return Ok(out);
    }
    if state.pending.is_empty() {
        return Ok(out);
    }
    let by_event: BTreeMap<_, _> = committed
        .iter()
        .map(|(path, rev)| (rev.event_id.as_str(), path.as_str()))
        .collect();
    let mut linked = BTreeMap::<&str, String>::new();
    let mut names = LocalSlots::new(committed.keys().map(String::as_str));
    if !state.folder_records.is_empty() {
        let files = committed.keys().cloned().collect();
        for dir in super::folders::projected(&state.folder_records, &files) {
            names.directory(&dir);
        }
    }
    for (index, intent) in state.pending.iter().enumerate() {
        let previous = intent.depends_on.as_deref();
        let known = previous
            .and_then(|id| linked.get(id))
            .filter(|path| {
                out.get(*path).is_some_and(|i| {
                    let latest = &state.pending[*i];
                    Some(latest.id.as_str()) == previous
                        && (latest.spool.is_some() || !names.taken.contains(&path.to_lowercase()))
                })
            })
            .map(String::as_str);
        let followed = previous.and_then(|id| state.committed_intents.get(id));
        let mut observed = intent
            .parents
            .iter()
            .chain(followed)
            .filter_map(|id| by_event.get(id.as_str()).copied())
            .filter(|path| !out.contains_key(*path));
        let first = observed.next();
        let selected =
            known.or_else(|| first.filter(|p| *p == intent.path || observed.next().is_none()));
        let path = if intent.spool.is_some() {
            let path = match selected {
                Some(path) => path.to_owned(),
                None if names.admits(&intent.path) => intent.path.clone(),
                None => {
                    let leaf = intent.path.rsplit('/').next().unwrap_or(&intent.path);
                    let start = if names.admits_parent(&intent.path) {
                        intent.path.as_str()
                    } else {
                        leaf
                    };
                    let mut result = None;
                    for n in 0..=names.taken.len() + names.directories.len() {
                        let alias = peer_path(start, "local", &intent.id, n)?;
                        if names.admits(&alias) {
                            result = Some(alias);
                            break;
                        }
                    }
                    result.context("cannot allocate local write conflict name")?
                }
            };
            names.file(&path);
            out.insert(path.clone(), index);
            path
        } else if let Some(path) = selected {
            names.remove_file(path);
            out.insert(path.to_owned(), index);
            path.to_owned()
        } else {
            continue;
        };
        linked.insert(&intent.id, path);
    }
    Ok(out)
}

struct LocalSlots {
    taken: BTreeSet<String>,
    directories: BTreeMap<String, (String, usize)>,
}
impl LocalSlots {
    fn new<'a>(files: impl Iterator<Item = &'a str>) -> Self {
        let mut names = Self {
            taken: BTreeSet::new(),
            directories: BTreeMap::new(),
        };
        for path in files {
            names.file(path);
        }
        names
    }
    fn directory(&mut self, path: &str) {
        self.directories
            .entry(path.to_lowercase())
            .or_insert_with(|| (path.into(), 0))
            .1 += 1;
    }
    fn file(&mut self, path: &str) {
        if self.taken.insert(path.to_lowercase()) {
            for (index, _) in path.match_indices('/') {
                self.directory(&path[..index]);
            }
        }
    }
    fn remove_file(&mut self, path: &str) {
        if self.taken.remove(&path.to_lowercase()) {
            for (index, _) in path.match_indices('/') {
                let folded = path[..index].to_lowercase();
                if let Some((_, count)) = self.directories.get_mut(&folded) {
                    *count -= 1;
                    if *count == 0 {
                        self.directories.remove(&folded);
                    }
                }
            }
        }
    }
    fn admits(&self, path: &str) -> bool {
        let folded = path.to_lowercase();
        !self.taken.contains(&folded)
            && !self.directories.contains_key(&folded)
            && self.admits_parent(path)
    }
    fn admits_parent(&self, path: &str) -> bool {
        path.match_indices('/').all(|(index, _)| {
            let p = &path[..index];
            let folded = p.to_lowercase();
            !self.taken.contains(&folded)
                && self
                    .directories
                    .get(&folded)
                    .is_none_or(|(dir, _)| dir == p)
        })
    }
}
