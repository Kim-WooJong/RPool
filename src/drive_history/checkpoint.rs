//! Mounted-workspace-only requests for an exact, local folder version set.
use super::checkpoint_store::{hex, Binding, Member, Set};
use super::cleanup::{records, select};
use super::marks::{Mark, MarkStore};
use crate::mount::{
    fs_core::FsCore,
    history_bridge::{Content, VirtualDrive},
};
use crate::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(crate) const MAX_CANDIDATES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Request {
    pub(crate) mount_id: String,
    pub(crate) action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Action {
    Capture { folder: String },
    Preview(Set),
    Apply(Plan),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Snapshot {
    pub(crate) binding: Binding,
    pub(crate) choices: Vec<Member>,
    pub(crate) truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Row {
    pub(crate) path: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) size: u64,
}

/// Full expected plan, not a wall-clock query. The server compares it again
/// under the native filesystem and namespace locks before committing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Plan {
    pub(crate) set: Set,
    pub(crate) rows: Vec<Row>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub(crate) changed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum Blocked {
    Open,
    Missing,
    Pending,
    Conflict,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct Comparison {
    pub(crate) plan: Plan,
    pub(crate) blocked: Vec<(String, Blocked)>,
    pub(crate) unverified: Option<String>,
}

/// The exact native mount in which the preview was prepared.
#[derive(Debug, Clone)]
pub(crate) struct Preview {
    pub(crate) plan: Plan,
    pub(crate) mount_id: String,
    pub(crate) blocked: Vec<(String, Blocked)>,
    pub(crate) unverified: Option<String>,
}

pub(crate) fn capture(pool: &str, folder: String) -> Result<Snapshot> {
    transact(pool, None, Action::Capture { folder }).map(|(snapshot, _)| snapshot)
}

pub(crate) fn preview(set: Set) -> Result<Preview> {
    let pool = set.binding.pool.clone();
    let (report, mount_id): (Comparison, _) = transact(&pool, None, Action::Preview(set))?;
    Ok(Preview {
        plan: report.plan,
        mount_id,
        blocked: report.blocked,
        unverified: report.unverified,
    })
}

pub(crate) fn apply(preview: Preview) -> Result<Receipt> {
    anyhow::ensure!(
        preview.blocked.is_empty() && preview.unverified.is_none(),
        "the checkpoint preview contains blocked files"
    );
    let pool = preview.plan.set.binding.pool.clone();
    transact(&pool, Some(&preview.mount_id), Action::Apply(preview.plan))
        .map(|(receipt, _)| receipt)
}

fn transact<T: serde::de::DeserializeOwned>(
    pool: &str,
    expected_mount: Option<&str>,
    action: Action,
) -> Result<(T, String)> {
    let mount = super::drop_import::mounted(pool)?;
    anyhow::ensure!(
        expected_mount.is_none_or(|id| id == mount.id),
        "the drive was remounted; preview again"
    );
    let workspace = &super::app_session::channel(&mount)?;
    let timeout = if matches!(&action, Action::Apply(_)) {
        Duration::from_secs(6 * 3600)
    } else {
        Duration::from_secs(300)
    };
    let op = super::ops::Op::FolderCheckpoint(Request {
        mount_id: mount.id.clone(),
        action,
    });
    let id = super::request::send(workspace, pool, &op)?;
    let response = super::request::wait_copy(workspace, &id, timeout, || {
        let alive = crate::monitor::registry::pid_alive(mount.pid);
        (
            alive && super::drop_import::ready_file(workspace, &mount.id).is_file(),
            alive,
        )
    });
    let answer = match response {
        super::request::CopyWait::Answer(answer) => answer,
        super::request::CopyWait::Withdrawn => {
            bail!("the mount did not accept the request; nothing changed")
        }
        super::request::CopyWait::Unknown { .. } => {
            bail!("request {id} has no confirmed result; refresh the drive before retrying")
        }
    };
    anyhow::ensure!(
        answer.ok,
        "{}",
        answer
            .error
            .unwrap_or_else(|| "folder checkpoint request failed".into())
    );
    Ok((serde_json::from_value(answer.value)?, mount.id))
}

pub(crate) fn receive(
    core: &FsCore,
    drive: &VirtualDrive,
    request: &Request,
    stopped: &AtomicBool,
) -> Result<Value> {
    ensure_running(stopped)?;
    match &request.action {
        Action::Capture { folder } => Ok(serde_json::to_value(core.checkpoint_capture(folder)?)?),
        Action::Preview(set) => {
            set.validate()?;
            let refresh = drive.pull();
            let (mut report, payloads) = core.checkpoint_comparison(set)?;
            let checked = refresh.and_then(|_| {
                if report.blocked.is_empty() {
                    remote_check(drive, &payloads)
                } else {
                    Ok(())
                }
            });
            report.unverified = checked.err().map(|error| format!("{error:#}"));
            Ok(serde_json::to_value(report)?)
        }
        Action::Apply(confirmed) => {
            confirmed.set.validate()?;
            drive
                .pull()
                .context("could not refresh the mounted drive; nothing changed")?;
            let (plan, payloads) = core.checkpoint_plan(&confirmed.set)?;
            anyhow::ensure!(
                &plan == confirmed,
                "the target versions changed; preview again"
            );
            remote_check(drive, &payloads)?;
            let mut staged = BTreeMap::new();
            super::export::checkpoint_payloads(
                &drive.rclone,
                &drive.policy,
                &payloads,
                |id, content, write| {
                    ensure_running(stopped)?;
                    if let Some(row) = plan
                        .rows
                        .iter()
                        .find(|row| row.to == id && row.from != row.to)
                    {
                        let image = core.checkpoint_stage(row, content, stopped, write)?;
                        staged.insert(row.path.clone(), image);
                    } else {
                        write(&mut std::io::sink())?;
                    }
                    Ok(())
                },
            )
            .context("a selected version could not be read and verified; nothing changed")?;
            drive
                .pull()
                .context("could not recheck the mounted drive; nothing changed")?;
            remote_check(drive, &payloads)?;
            let receipt = core.checkpoint_apply(confirmed, &payloads, staged, stopped)?;
            Ok(serde_json::to_value(receipt)?)
        }
    }
}

pub(crate) fn ensure_running(stopped: &AtomicBool) -> Result<()> {
    anyhow::ensure!(!stopped.load(Ordering::Acquire), "the drive is stopping");
    Ok(())
}

pub(super) fn remote_check(
    drive: &VirtualDrive,
    payloads: &BTreeMap<String, Content>,
) -> Result<()> {
    let policy = super::load::pool_definition(&drive.pool)?;
    let generations = crate::pool::browse_generations::discover_strict(
        &drive.rclone,
        &drive.pool,
        &policy.remotes,
    )?;
    let known = crate::migration::drive_journal::known_strict(&drive.rclone, &drive.pool)?;
    let current = crate::migration::drive_generations::effective(generations, &known)
        .into_iter()
        .next()
        .context("no current pool generation could be verified")?;
    anyhow::ensure!(
        super::load::generation_roots(&drive.pool, &current)? == drive.pool_sync_roots
            && policy.native_crypt == drive.policy.native_crypt,
        "the pool generation or mount configuration changed"
    );
    if let Some(message) = crate::migration::drive_generations::fence(
        &crate::migration::drive_generations::generation_ref(&current),
        &known,
    )
    .message(&drive.pool)
    {
        bail!("{message}");
    }
    let stores = super::marks::Remote::open(
        &drive.rclone,
        &drive.pool_sync_roots,
        drive.policy.native_crypt,
    )?;
    let stores: Vec<&dyn MarkStore> = stores.iter().map(|store| store as _).collect();
    let (mut purged, removed) = read_marks(&stores)?;
    if !purged.is_empty() {
        let (events, unpublished) = crate::mount::history_bridge::v6_events(drive);
        let history = super::source_v6::build(
            events,
            &BTreeMap::new(),
            &unpublished,
            crate::utils::now_unix(),
            BTreeSet::new(),
        )?;
        purged = purged
            .iter()
            .map(|id| {
                anyhow::ensure!(
                    history
                        .revs
                        .get(id)
                        .is_some_and(|rev| rev.content.is_none()),
                    "could not resolve a purge record"
                );
                history
                    .last_content(id)
                    .context("could not resolve purged content")
            })
            .collect::<Result<_>>()?;
    }
    for (id, content) in payloads {
        anyhow::ensure!(
            !purged.contains(id) && select::folders(&content.manifest).is_disjoint(&removed),
            "a selected revision was purged or its data is being removed"
        );
    }
    Ok(())
}

fn read_marks(stores: &[&dyn MarkStore]) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    anyhow::ensure!(!stores.is_empty(), "no retention records could be verified");
    let mut seen = BTreeSet::new();
    let mut purged = BTreeSet::new();
    let mut cleanup = Vec::new();
    for store in stores {
        for (id, bytes) in store.all()? {
            if !seen.insert(id) {
                continue;
            }
            let json: Value = serde_json::from_slice(&bytes).context("invalid retention record")?;
            match json
                .get("kind")
                .and_then(Value::as_str)
                .context("retention record has no kind")?
            {
                "purge" => {
                    let mark: Mark = serde_json::from_value(json)?;
                    anyhow::ensure!(
                        mark.format == super::marks::FORMAT && mark.ids.iter().all(|id| hex(id)),
                        "unverifiable purge record"
                    );
                    purged.extend(mark.ids);
                }
                records::KIND => {
                    let record: records::Record = serde_json::from_value(json)?;
                    anyhow::ensure!(
                        record.format == records::FORMAT
                            && record.unix.checked_add(record.grace_seconds).is_some(),
                        "unverifiable cleanup record"
                    );
                    cleanup.push(record);
                }
                _ => bail!("unknown retention record; checkpoint use is blocked"),
            }
        }
    }
    Ok((purged, records::unrestorable(&cleanup)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_checkpoint_retention_scan_refuses_unverifiable_records() {
        use super::super::marks::{fake::Store, publish};
        let store = Store::default();
        let stores: [&dyn MarkStore; 1] = [&store];
        let purged = "a".repeat(64);
        publish(
            &stores,
            &Mark::purge(BTreeSet::from([purged.clone()]), "tester", 1),
        )
        .unwrap();
        records::publish(
            &stores,
            &records::Record::new(
                records::Step::Deleting,
                "run",
                BTreeMap::from([("archive".into(), records::Info::default())]),
                "tester",
                2,
            ),
        )
        .unwrap();
        let (ids, archives) = read_marks(&stores).unwrap();
        assert!(ids.contains(&purged) && archives.contains("archive"));
        store
            .publish(
                "bad",
                br#"{"format":1,"kind":"purge","ids":"not an array"}"#,
            )
            .unwrap();
        assert!(read_marks(&stores).is_err());
        assert!(read_marks(&[]).is_err());
    }
}
