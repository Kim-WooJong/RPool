//! Mount-free delivery of a caller-vetted, immutable encrypted generation.
//! `plan` durably freezes one run without dispatching; `publish` consumes only
//! that approval. `recover` needs only a trusted ticket and current strict routes.
//!
//! Always compiled: shared coordinators consult [`quiet`], and local checks
//! (parsing, scans, the capture barrier) are platform-neutral. Every operation
//! that connects, plans, dispatches or retires is refused unless [`ENABLED`].

/// Copy a verified inventory without linking back to the live generation.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod copy;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use copy::copy_verified;
/// Local capacity on an already opened destination, independent of remote quotas.
pub(crate) mod space;
/// Pure, synthetic tests of the approval boundary.
#[cfg(test)]
mod tests;
/// Portable commitments and validation, independent of transport and journals on disk.
mod ticket;

use super::{
    archive::Store,
    audit, check, load_snapshot, local, model, restore_entries, resume,
    run::{Delivery, Run, State},
    LocalRoot, STRICT_ROUTES,
};
use crate::drive_history::export_local::identity;
use anyhow::{ensure, Context, Result};
use std::{
    cell::Cell,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use ticket::{job_for, Ticket};

/// Compile-time capability. Never Windows, never without pinned strict routes,
/// and no runtime switch can enable it in a build without the operations gate.
pub(crate) const ENABLED: bool = cfg!(all(
    feature = "restic-operations",
    any(target_os = "macos", target_os = "linux")
)) && STRICT_ROUTES;

/// Full inventory, including directories (`None`) and empty files (`Some`).
pub(crate) type Tree = std::collections::BTreeMap<String, Option<(u64, String)>>;

/// Explicit connection inputs; never persisted in a transfer ticket.
pub(crate) struct Endpoint<'a> {
    /// Local rclone executable for strict configuration resolution, not object I/O.
    pub rclone: &'a str,
    /// Exact named pool, also required on an independent recovery host.
    pub pool: &'a str,
    /// Local pinned SFTP route document for this invocation.
    pub routes: &'a Path,
}

thread_local! {
    /// Scoped to the synchronous coordinator, not concurrent native CLI/GUI operations.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Shared command coordinators consult this before printing paths or progress.
pub(crate) fn quiet() -> bool {
    QUIET.get()
}

/// Restore the enclosing coordinator's output policy even during unwinding.
struct QuietScope(
    /// Previous coordinator setting.
    bool,
);

impl Drop for QuietScope {
    fn drop(&mut self) {
        QUIET.set(self.0);
    }
}

/// Bound cancellation latency for local reads; ongoing transport calls finish normally.
pub(super) fn checkpoint(cancel: Option<&AtomicBool>) -> Result<()> {
    ensure!(
        !cancel.is_some_and(|flag| flag.load(Ordering::Acquire)),
        "transfer cancelled"
    );
    Ok(())
}

/// Hold a machine-wide shared location fence through all I/O, including read-back.
/// `local` runs first (it opens and locks the dedicated transfer journal), then
/// `before_connect` compares that locked state with the freshly resolved strict
/// binding. Only then are pinned SSH routes opened.
fn connected<L, T>(
    target: &Endpoint<'_>,
    cancel: &AtomicBool,
    local: impl FnOnce() -> Result<L>,
    before_connect: impl FnOnce(&L, &Store<'_>) -> Result<()>,
    operation: impl FnOnce(Store<'_>, L) -> Result<T>,
) -> Result<T> {
    ensure!(
        ENABLED,
        "repository transfers are unavailable in this build; no fallback"
    );
    ensure!(
        !target.pool.trim().is_empty(),
        "a named transfer pool is required"
    );
    checkpoint(Some(cancel))?;
    let _quiet = QuietScope(QUIET.replace(true));
    let _lease = crate::config_sync::location_use::acquire(false)?;
    let held = local()?;
    checkpoint(Some(cancel))?;
    let store = Store::for_transfer(target.rclone, target.pool, target.routes, cancel, |store| {
        before_connect(&held, store)
    })?;
    checkpoint(store.cancel)?;
    operation(store, held)
}

/// Cancellable pinned walk shared by local approval, delivery and restored-byte checks.
pub(crate) fn scan(root: &LocalRoot, cancel: &AtomicBool) -> Result<Tree> {
    resume::inventory_with(root, Some(cancel), |_| Ok(()))
}

/// Reject protected subtrees before descent or hashing any of their contents.
pub(crate) fn scan_capture(root: &LocalRoot, cancel: &AtomicBool) -> Result<Tree> {
    local::outside_config(root.path(), root.path())?;
    resume::inventory_with(root, Some(cancel), |name| {
        let leaf = name.rsplit('/').next().context("missing source entry")?;
        ensure!(
            !matches!(
                leaf.to_ascii_lowercase().as_str(),
                ".openclaw"
                    | ".rpool"
                    | ".rpool-sync"
                    | ".ssh"
                    | ".gnupg"
                    | ".aws"
                    | ".kube"
                    | ".config"
                    | "rpool-offline-v1"
            ),
            "protected application or credential directory"
        );
        Ok(())
    })
}

/// Local capture and recovery may never write inside the app's own settings.
pub(crate) fn outside_config(path: &Path, existing: &Path) -> Result<()> {
    local::outside_config(path, existing)
}

/// Parse a trusted ticket locally; no pool, credentials, source or journal needed.
pub(crate) fn describe(ticket: &str) -> Result<(String, String)> {
    let parsed = Ticket::parse(ticket)?;
    Ok((parsed.id.to_owned(), parsed.binding.to_owned()))
}

/// Reject a valid ticket belonging to another pool before credential access.
pub(crate) fn describe_for_pool(ticket: &str, pool: &str) -> Result<(String, String)> {
    let parsed = Ticket::parse(ticket)?;
    parsed.check_pool(pool)?;
    Ok((parsed.id.to_owned(), parsed.binding.to_owned()))
}

/// Verify the reopened, fully checked repository, not just the first download.
pub(crate) fn verify_recovered(ticket: &str, tree: &Tree) -> Result<()> {
    Ticket::parse(ticket)?.check_tree(tree)
}

/// Recheck all local transfer pointers only under the repository's write lock.
/// Read-only and restrictive, so it is never gated: an unknown or unfinished
/// delivery of this source always blocks capture.
pub(crate) fn allow_capture(root: &LocalRoot) -> Result<()> {
    super::run::allow_capture(root, &crate::config::app_config_dir()?)
}

/// Deliberate local-only release of an undispatched plan. This never marks a
/// delivery complete, reads provider settings or sends a storage request.
pub(crate) fn retire(root: &LocalRoot, pool: &str, raw: &str) -> Result<()> {
    ensure!(ENABLED, "repository transfers are unavailable in this build");
    let ticket = Ticket::parse(raw)?;
    ticket.check_pool(pool)?;
    let run = Run::open_transfer(root, pool, ticket.job, false)?;
    let state = run.load()?.context("missing transfer plan")?;
    let payload = resume::index_payload(ticket.job, &state)?;
    ticket.check_state(&state, &check::entries_tree(&state.entries), &payload)?;
    drop(state);
    run.retire(raw)
}

/// Read and verify prior reusable blobs, then publish only a protected local plan.
/// Replanning an unfinished generation can return only its identical original ticket.
pub(crate) fn plan(
    target: &Endpoint<'_>,
    source: &Path,
    expected: &Tree,
    binding: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    checkpoint(Some(cancel))?;
    ensure!(check::is_hex64(binding), "invalid transfer binding");
    let job = job_for(expected)?;
    connected(
        target,
        cancel,
        || {
            let root = local::source_root(source)?;
            let run = Run::open_transfer(&root, target.pool, &job, true)?;
            let previous = run.load()?;
            Ok((root, run, previous))
        },
        |(root, _, previous): &(LocalRoot, Run, Option<State>), store| match previous {
            // A pending plan's routes, trust and policy must match before SSH.
            Some(state) => resume::check_binding(
                state,
                &job,
                identity(root.directory())?,
                store.journal_version(),
                |id| store.policy(id),
            ),
            None => Ok(()),
        },
        |store, (root, run, previous): (LocalRoot, Run, Option<State>)| {
            ensure!(scan(&root, cancel)? == *expected, "unapproved source tree");
            store.check_destinations()?;
            let pending = previous.is_some();
            let mut state = match previous {
                Some(state) => {
                    resume::check_binding(
                        &state,
                        &job,
                        identity(root.directory())?,
                        store.journal_version(),
                        |id| store.policy(id),
                    )?;
                    state
                }
                None => {
                    resume::plan(&store, &job, &root, expected, model::new_snapshot_id(&job)?)?
                        .0
                }
            };
            let payload = resume::index_payload(&job, &state)?;
            let token = ticket::issue(target.pool, binding, &state, &payload)?;
            if !pending {
                state.transfer = Some(Delivery {
                    ticket: token.clone(),
                    dispatched: false,
                });
            }
            Ticket::parse(&token)?.check_state(&state, expected, &payload)?;
            ensure!(
                scan(&root, cancel)? == *expected,
                "source changed during planning"
            );
            if !pending {
                run.save(&state)?;
            }
            Ok(token)
        },
    )
}

/// Execute only the approved ID. A possibly dispatched run requires explicit resume;
/// completed runs are still revalidated locally and read back from the remote store.
pub(crate) fn publish(
    target: &Endpoint<'_>,
    source: &Path,
    expected: &Tree,
    binding: &str,
    ticket: &str,
    resume: bool,
    cancel: &AtomicBool,
) -> Result<String> {
    checkpoint(Some(cancel))?;
    let ticket = Ticket::parse(ticket)?;
    ticket.check_pool(target.pool)?;
    ensure!(ticket.binding == binding, "different transfer binding");
    ticket.check_tree(expected)?;
    let approval = Approval {
        ticket,
        expected,
        resume,
    };
    let job = approval.ticket.job;
    connected(
        target,
        cancel,
        || {
            let root = local::source_root(source)?;
            let run = Run::open_transfer(&root, target.pool, job, false)?;
            let state = run.load()?.context("missing transfer plan")?;
            // The exact approval and dispatch mode are checked under the set lock.
            approval.precheck(&state)?;
            Ok((root, run, state))
        },
        |(root, _, state): &(LocalRoot, Run, State), store| {
            resume::check_binding(
                state,
                job,
                identity(root.directory())?,
                store.journal_version(),
                |id| store.policy(id),
            )
        },
        |store, (root, run, state): (LocalRoot, Run, State)| {
            drop(state);
            resume::execute_transfer(store, job, &root, run, &approval)?;
            Ok(approval.ticket.id.to_owned())
        },
    )
}

/// Exact authority passed into the shared uploader, never a request for a new plan.
pub(super) struct Approval<'a> {
    /// Externally held, validated token.
    ticket: Ticket<'a>,
    /// Caller-vetted inventory, checked against the live walk and frozen entries.
    expected: &'a Tree,
    /// Explicit consent to reconcile an already dispatched run.
    resume: bool,
}

impl Approval<'_> {
    /// Local-only comparison with the locked journal before any connection.
    fn precheck(&self, state: &State) -> Result<()> {
        let payload = resume::index_payload(self.ticket.job, state)?;
        self.ticket.check_state(state, self.expected, &payload)?;
        if !state.completed {
            let delivery = state.transfer.as_ref().context("missing transfer plan")?;
            ensure!(
                delivery.dispatched == self.resume,
                "initial publish and explicit resume are not interchangeable"
            );
        }
        Ok(())
    }

    /// Check even completed runs. The caller saves the dispatch bit before any write.
    pub(super) fn authorize(&self, state: &mut State, actual: &Tree, payload: &[u8]) -> Result<()> {
        ensure!(actual == self.expected, "unapproved source tree");
        self.ticket.check_state(state, actual, payload)?;
        if !state.completed {
            let delivery = state.transfer.as_mut().context("missing transfer plan")?;
            ensure!(
                delivery.dispatched == self.resume,
                "initial publish and explicit resume are not interchangeable"
            );
            delivery.dispatched = true;
        }
        Ok(())
    }

    /// Re-read the exact ID and all its unique payloads through the restore reader.
    pub(super) fn verify_delivery(&self, store: &Store<'_>, root: &LocalRoot) -> Result<()> {
        let scratch = local::scratch()?;
        let (snapshot, catalog) = load_snapshot(store, &scratch, self.ticket.job, self.ticket.id)?;
        let tree = self.ticket.check_snapshot(&snapshot)?;
        ensure!(tree == *self.expected, "remote tree differs from approval");
        audit::check_snapshot_payloads(store, &snapshot, &scratch, catalog)?;
        ensure!(
            resume::inventory_with(root, store.cancel, |_| Ok(()))? == tree,
            "source changed during delivery"
        );
        Ok(())
    }
}

/// Restore only after validating the exact remote index. Partial failures are left
/// in place and never reused. This deliberately does not consult publisher-local pins.
pub(crate) fn recover(
    target: &Endpoint<'_>,
    ticket: &str,
    to: &Path,
    cancel: &AtomicBool,
    check_inventory: impl FnOnce(&Tree, &LocalRoot) -> Result<()>,
) -> Result<String> {
    let ticket = Ticket::parse(ticket)?;
    ticket.check_pool(target.pool)?;
    connected(
        target,
        cancel,
        || Ok(()),
        |_, _| Ok(()),
        |store, ()| {
            let scratch = local::scratch()?;
            let (snapshot, mut catalog) = load_snapshot(&store, &scratch, ticket.job, ticket.id)?;
            let expected = ticket.check_snapshot(&snapshot)?;
            // The actual staging directory, not an inferred system temp path.
            // Read-only admission must finish before restore_root creates anything.
            let staging = LocalRoot::open(scratch.path())?;
            check_inventory(&expected, &staging)?;
            staging.check_path()?;
            checkpoint(store.cancel)?;
            let root = local::restore_root(to)?;
            restore_entries(&store, &mut catalog, &scratch, &root, snapshot)?;
            ensure!(
                scan(&root, cancel)? == expected,
                "restored tree or bytes differ"
            );
            Ok(ticket.id.to_owned())
        },
    )
}
