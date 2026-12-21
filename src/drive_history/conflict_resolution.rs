//! Resolve only an explicitly reviewed conflict on the same logical file.
use super::{checkpoint, drop_import, ops::Op, request};
use crate::mount::{fs_core::FsCore, history_bridge::VirtualDrive, namespace::valid_path};
use crate::prelude::*;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub(crate) id: String,
    pub(crate) worker: String,
    pub(crate) size: u64,
    pub(crate) display_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub(crate) path: String,
    pub(crate) selected: String,
    pub(crate) candidates: Vec<Candidate>,
}

/// Mount-only evidence. Never send manifests or archive routes to the client.
/// The public preview stays a Plan + token.
#[derive(Serialize)]
pub(crate) struct Evidence {
    pub(crate) originals: BTreeMap<String, String>,
    pub(crate) payloads: BTreeMap<String, super::graph::Payload>,
    // Both record families are append-only during a mount. A read can save
    // a new ancestry baseline without adding a revision; it isn't a new edit.
    pub(crate) events: usize,
    pub(crate) folders: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preview {
    pub(crate) plan: Plan,
    pub(crate) confirm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) path: String,
    pub(crate) revision: String,
    pub(crate) publication_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) mount_id: String,
    pub(crate) path: String,
    pub(crate) take: String,
    pub(crate) confirm: Option<String>,
}

fn token(pool: &str, mount_id: &str, review: &impl Serialize) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(&(
        "rpool-conflict-resolution-v2",
        pool,
        mount_id,
        review,
    ))?)
    .to_hex()
    .to_string())
}

pub(crate) fn preview(pool: &str, path: &str, take: &str) -> Result<Preview> {
    transact(pool, path, take, None)
}

pub(crate) fn resolve(pool: &str, path: &str, take: &str, confirm: &str) -> Result<Receipt> {
    transact(pool, path, take, Some(confirm))
}

fn validate(path: &str, take: &str, confirm: Option<&str>) -> Result<()> {
    valid_path(path)?;
    anyhow::ensure!(
        super::checkpoint_store::hex(take),
        "select the full published revision ID"
    );
    anyhow::ensure!(
        confirm.is_none_or(super::checkpoint_store::hex),
        "use the exact preview token"
    );
    Ok(())
}

fn transact<T: serde::de::DeserializeOwned>(
    pool: &str,
    path: &str,
    take: &str,
    confirm: Option<&str>,
) -> Result<T> {
    let path = path.strip_prefix('/').unwrap_or(path);
    validate(path, take, confirm)?;
    let mount = drop_import::mounted(pool)?;
    let workspace = &super::app_session::channel(&mount)?;
    let op = Op::ResolveConflict(Request {
        mount_id: mount.id.clone(),
        path: path.into(),
        take: take.into(),
        confirm: confirm.map(str::to_owned),
    });
    let id = request::send(workspace, pool, &op)?;
    let timeout = Duration::from_secs(if confirm.is_some() { 6 * 3600 } else { 300 });
    match request::wait_copy(workspace, &id, timeout, || {
        let alive = crate::monitor::registry::pid_alive(mount.pid);
        (
            alive && drop_import::ready_file(workspace, &mount.id).is_file(),
            alive,
        )
    }) {
        request::CopyWait::Answer(answer) if answer.ok => Ok(serde_json::from_value(answer.value)?),
        request::CopyWait::Answer(answer) => bail!(
            "{}",
            answer
                .error
                .unwrap_or_else(|| "conflict resolution failed".into())
        ),
        request::CopyWait::Withdrawn => {
            bail!("the mount did not accept the request; no resolution was saved")
        }
        request::CopyWait::Unknown { .. } => {
            bail!("request {id} has no confirmed result; refresh and check before retrying")
        }
    }
}

pub(crate) fn receive(
    core: &FsCore,
    drive: &VirtualDrive,
    req: &Request,
    stopped: &AtomicBool,
) -> Result<Value> {
    validate(&req.path, &req.take, req.confirm.as_deref())?;
    // Reject incomplete observations and stale approvals before remote work.
    // Preview never pulls; only an explicit apply performs the two strict pulls.
    checkpoint::ensure_running(stopped)?;
    let observed = core.conflict_observation()?;
    let (plan, evidence) = core.conflict_plan(&req.path, &req.take)?;
    let fingerprint = |plan: &Plan, evidence: &Evidence| {
        token(&drive.pool, &req.mount_id, &(plan, evidence))
    };
    let reviewed = fingerprint(&plan, &evidence)?;
    let approval = |observation: u64| {
        token(&drive.pool, &req.mount_id, &(&reviewed, observation))
    };
    let recheck = || -> Result<u64> {
        checkpoint::ensure_running(stopped)?;
        let (current, peers) = core.conflict_plan(&req.path, &req.take)?;
        anyhow::ensure!(
            fingerprint(&current, &peers)? == reviewed,
            "peer revisions changed; preview again"
        );
        let current_epoch = core.conflict_observation()?;
        anyhow::ensure!(current_epoch == observed, "metadata reception interrupted; preview again");
        Ok(current_epoch)
    };
    let Some(expected) = &req.confirm else {
        checkpoint::remote_check(drive, &evidence.payloads)?;
        let confirm = approval(recheck()?)?;
        return Ok(serde_json::to_value(Preview { plan, confirm })?);
    };
    // Bind to the uninterrupted observation epoch and exact immutable evidence.
    // A successful pull which did not change either keeps the review usable.
    anyhow::ensure!(
        *expected == approval(observed)?,
        "the mount, peer observation or conflict changed; preview again"
    );
    drive
        .pull_for_conflict_resolution()
        .context("could not refresh peer metadata; no resolution was saved")?;
    recheck()?;
    checkpoint::remote_check(drive, &evidence.payloads)?;
    // Every edit loses its conflict alias. Verify every exact payload before
    // making any of them history-only. This does not extend retention.
    super::export::checkpoint_payloads(
        &drive.rclone,
        &drive.policy,
        &evidence.payloads,
        |id, _, write| {
            checkpoint::ensure_running(stopped)?;
            write(&mut std::io::sink())
                .with_context(|| format!("could not verify conflict revision {id}"))
        },
    )
    .context("not all conflict copies could be verified; no resolution was saved")?;
    checkpoint::ensure_running(stopped)?;
    drive
        .pull_for_conflict_resolution()
        .context("could not recheck peer metadata; no resolution was saved")?;
    checkpoint::remote_check(drive, &evidence.payloads)?;
    let receipt = core.conflict_commit_observed(&plan, &evidence, observed, stopped)?;
    Ok(serde_json::to_value(receipt)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_resolution_token_binds_mount_path_choice_heads_and_display_slots() {
        let entry = |id: char, name: &str| Candidate {
            id: id.to_string().repeat(64),
            worker: "pc".into(),
            size: 4,
            display_path: name.into(),
        };
        let mut plan = Plan {
            path: "doc".into(),
            selected: "a".repeat(64),
            candidates: vec![entry('a', "doc-left"), entry('b', "doc-right")],
        };
        let first = token("pool", "first-mount", &plan).unwrap();
        assert_eq!(first, token("pool", "first-mount", &plan).unwrap());
        assert_ne!(first, token("pool", "other-mount", &plan).unwrap());
        assert_ne!(first, token("other-pool", "first-mount", &plan).unwrap());
        for changed in [
            Plan {
                path: "another-doc".into(),
                ..plan.clone()
            },
            Plan {
                selected: "b".repeat(64),
                ..plan.clone()
            },
            Plan {
                candidates: vec![entry('a', "doc-left"), entry('c', "doc-third")],
                ..plan.clone()
            },
        ] {
            assert_ne!(first, token("pool", "first-mount", &changed).unwrap());
        }
        plan.candidates[0].display_path = "other-alias".into();
        assert_ne!(first, token("pool", "first-mount", &plan).unwrap());
        assert!(validate("doc", &plan.selected, Some(&first)).is_ok());
        assert!(validate("doc", "abcd", None).is_err());
        assert!(validate("doc", &plan.selected, Some("bad-token")).is_err());
        assert!(validate("", &plan.selected, None).is_err());
    }
}
