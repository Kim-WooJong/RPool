//! A single user-confirmed logical change. Never a wildcard, a recursive
//! removal, a purge, or a command that can target an OS mount by path.
use super::{app_session, drop_import, ops::Op, request};
use crate::mount::namespace::valid_path;
use crate::pool::browse_local::MountedStamp;
use crate::prelude::*;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRequest {
    pub(super) session: String,
    pub(super) generation: u64,
    pub(super) files: Vec<(String, String)>,
}

pub(super) fn validate(files: &[(String, String)]) -> Result<()> {
    anyhow::ensure!(
        (2..=64).contains(&files.len()),
        "select 2 to 64 published files"
    );
    let parent = files[0].0.rsplit_once('/').map(|p| p.0);
    let mut previous = None;
    for (path, id) in files {
        valid_path(path)?;
        anyhow::ensure!(
            path.len() <= 4096
                && path.rsplit_once('/').map(|p| p.0) == parent
                && previous.is_none_or(|p: &str| p < path.as_str())
                && id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "select distinct published files in one folder"
        );
        previous = Some(path.as_str());
    }
    Ok(())
}

pub(crate) fn delete_batch(
    pool: &str,
    stamp: &MountedStamp,
    files: &[(String, String)],
) -> Result<()> {
    validate(files)?;
    let session = app_session::session_id(pool).context("open a writable Explorer workspace")?;
    let mount = drop_import::mounted(pool)?;
    anyhow::ensure!(
        mount.frontend == "explorer"
            && mount.id == session
            && stamp.is_session(&session)
            && stamp.matches(&mount),
        "selection changed; refresh and review the files again"
    );
    let control = app_session::channel(&mount)?;
    let op = Op::ExplorerDelete(DeleteRequest {
        session: session.clone(),
        generation: stamp.generation,
        files: files.to_vec(),
    });
    let ticket = request::send(&control, pool, &op)?;
    match request::wait_for_receipt(&control, &ticket, Duration::from_secs(300), true, || {
        let alive = crate::monitor::registry::pid_alive(mount.pid);
        (
            alive
                && app_session::session_id(pool).as_deref() == Some(session.as_str())
                && drop_import::ready_file(&control, &session).is_file(),
            alive,
        )
    }) {
        request::CopyWait::Answer(a) if a.ok && a.value.is_null() => Ok(()),
        request::CopyWait::Answer(a) if !a.ok => bail!(
            "{}",
            a.error
                .unwrap_or_else(|| "batch not confirmed; refresh before retrying".into())
        ),
        request::CopyWait::Withdrawn => bail!("the batch was withdrawn before it was accepted"),
        _ => bail!("batch result unknown; reopen and check the files before retrying"),
    }
}

#[cfg(test)]
mod tests;
