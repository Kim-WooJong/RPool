//! Which pending intent may upload next while others are still running.
//!
//! `Namespace::pending` is in acknowledgement order. An intent may start only
//! when no EARLIER, still pending intent:
//! - touches an overlapping path (same path or an ancestor/descendant,
//!   case-folded like `shared_model::overlaps`, on `path` or `event_path`):
//!   per-path order and the namespace's case/file-directory collision checks
//!   then see the same sequence as a strictly serial upload;
//! - is its `depends_on` target (commit requires that receipt);
//! - exists at all when the candidate is a deletion (no spool). Deletions
//!   upload nothing; keeping them behind earlier writes preserves the MOVE
//!   order "destination before source deletion" across different paths.
//!
//! Intents that are running, waiting for a retry or failed in this round are
//! skipped but still block what comes after them.
//!
//! One scan folds every path once (borrowing paths that are already ASCII
//! lowercase) and may admit several intents ([`for_each_ready`]): an
//! admitted intent is recorded as earlier exactly like a skipped one, so a
//! single pass picks the same set as repeating [`next_ready`] with every
//! earlier pick added to `skip`, on the same snapshot of `pending`.

use super::Intent;
use std::borrow::Cow;
use std::collections::HashSet;

/// Case-folded `path` and, when it differs, `event_path` of one intent.
type Keys<'a> = (Cow<'a, str>, Option<Cow<'a, str>>);

/// `str::to_lowercase`, without a copy for ASCII text with no upper case.
fn fold(text: &str) -> Cow<'_, str> {
    if text.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.to_lowercase())
    }
}

/// What the earlier pending intents of one scan occupy.
#[derive(Default)]
struct Earlier<'a> {
    /// Their intent ids (for `depends_on`).
    ids: HashSet<&'a str>,
    /// Folded paths of earlier pending intents.
    exact: HashSet<Cow<'a, str>>,
    /// Folded proper ancestors of those paths.
    ancestors: HashSet<Cow<'a, str>>,
    /// Whether any earlier intent exists (blocks every deletion).
    any: bool,
}
impl<'a> Earlier<'a> {
    /// Case-folded `path` and `event_path` of an intent (one key when they
    /// are the same text, which folds to the same key).
    fn keys(intent: &'a Intent) -> Keys<'a> {
        let event = (intent.event_path != intent.path).then(|| fold(&intent.event_path));
        (fold(&intent.path), event)
    }
    /// Every proper ancestor (`a`, `a/b` for `a/b/c`) of `path`.
    fn proper_ancestors(path: &str) -> impl Iterator<Item = &str> {
        path.match_indices('/').map(move |(at, _)| &path[..at])
    }
    /// Whether `intent` (with its `keys`) must wait for an earlier pending intent.
    fn blocks(&self, intent: &Intent, keys: &Keys<'a>) -> bool {
        if !self.any {
            return false;
        }
        if intent.spool.is_none() {
            return true;
        }
        if intent
            .depends_on
            .as_deref()
            .is_some_and(|dep| self.ids.contains(dep))
        {
            return true;
        }
        std::iter::once(&keys.0).chain(&keys.1).any(|key| {
            let key: &str = key;
            self.exact.contains(key)
                || self.ancestors.contains(key)
                || Self::proper_ancestors(key).any(|a| self.exact.contains(a))
        })
    }
    /// Records `intent` (with its `keys`) as earlier for the intents after it.
    fn add(&mut self, intent: &'a Intent, keys: Keys<'a>) {
        self.any = true;
        self.ids.insert(intent.id.as_str());
        for key in std::iter::once(keys.0).chain(keys.1) {
            match key {
                Cow::Borrowed(key) => {
                    for ancestor in Self::proper_ancestors(key) {
                        self.ancestors.insert(Cow::Borrowed(ancestor));
                    }
                    self.exact.insert(Cow::Borrowed(key));
                }
                Cow::Owned(key) => {
                    for ancestor in Self::proper_ancestors(&key) {
                        // Sibling files share folders: copy each one once.
                        if !self.ancestors.contains(ancestor) {
                            self.ancestors.insert(Cow::Owned(ancestor.to_owned()));
                        }
                    }
                    self.exact.insert(Cow::Owned(key));
                }
            }
        }
    }
}

/// Calls `visit` with the index of every pending intent that no earlier
/// pending intent blocks, in order, until it returns `false`. Every intent
/// (visited or not, taken by the caller or not) then blocks later ones as an
/// earlier intent, so the caller may start any number of the visited ones
/// together: each is legal next to all earlier ones, including those picked.
pub(super) fn for_each_ready(pending: &[Intent], mut visit: impl FnMut(usize) -> bool) {
    let mut earlier = Earlier::default();
    for (index, intent) in pending.iter().enumerate() {
        let keys = Earlier::keys(intent);
        if !earlier.blocks(intent, &keys) && !visit(index) {
            return;
        }
        earlier.add(intent, keys);
    }
}

/// Index of the first pending intent that may start now; `skip` names intents
/// that must not start (running, backing off, failed this round).
pub(super) fn next_ready(pending: &[Intent], skip: impl Fn(&Intent) -> bool) -> Option<usize> {
    let mut found = None;
    for_each_ready(pending, |index| {
        if skip(&pending[index]) {
            return true;
        }
        found = Some(index);
        false
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(id: &str, path: &str) -> Intent {
        Intent {
            id: id.into(),
            path: path.into(),
            event_path: path.into(),
            parents: vec![],
            spool: Some(id.into()),
            size: 1,
            hash: String::new(),
            depends_on: None,
        }
    }
    fn ready(pending: &[Intent], skip: &[&str]) -> Option<String> {
        next_ready(pending, |i| skip.contains(&i.id.as_str())).map(|i| pending[i].id.clone())
    }

    #[test]
    fn unrelated_paths_run_concurrently_and_one_path_stays_in_order() {
        let pending = [
            write("a1", "dir/a"),
            write("b1", "dir/b"),
            write("a2", "dir/a"),
            write("c1", "c"),
        ];
        assert_eq!(ready(&pending, &[]).as_deref(), Some("a1"));
        assert_eq!(ready(&pending, &["a1"]).as_deref(), Some("b1"));
        // a2 waits for a1 even while a1 is running or failing.
        assert_eq!(ready(&pending, &["a1", "b1"]).as_deref(), Some("c1"));
        assert_eq!(ready(&pending, &["a1", "b1", "c1"]), None);
        // Once a1 committed (left `pending`), a2 may start.
        assert_eq!(ready(&pending[1..], &["b1"]).as_deref(), Some("a2"));
    }

    #[test]
    fn case_folded_and_ancestor_paths_conflict() {
        let pending = [
            write("x", "Doc"),
            write("y", "doc"),
            write("z", "DOC/inner"),
        ];
        assert_eq!(ready(&pending, &["x"]), None);
        let pending = [write("x", "a/b/c"), write("y", "A/B")];
        assert_eq!(ready(&pending, &["x"]), None);
        let mut moved = write("m", "new");
        moved.event_path = "old".into();
        let pending = [write("o", "old"), moved];
        assert_eq!(ready(&pending, &["o"]), None, "event path conflicts too");
    }

    #[test]
    fn dependencies_and_deletions_wait_for_earlier_intents() {
        let mut dependent = write("d", "elsewhere");
        dependent.depends_on = Some("w".into());
        assert_eq!(ready(&[write("w", "a"), dependent], &["w"]), None);
        let mut deletion = write("del", "source");
        deletion.spool = None;
        // MOVE: the destination copy uploads before the source deletion.
        let pending = [write("dest", "destination"), deletion.clone()];
        assert_eq!(ready(&pending, &["dest"]), None);
        assert_eq!(ready(&[deletion], &[]).as_deref(), Some("del"));
    }
}

#[cfg(test)]
mod qualification;
