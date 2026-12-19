//! A local, single-use fence, not a queue. The directory consumes the ID even
//! if the process dies before publication. Neither inspection nor Drop repairs it.
mod disk;
#[cfg(test)]
mod tests;

use crate::drive_history::export_local::{identity, LocalRoot};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::fs::{File, TryLockError};
use std::path::Path;

/// Windows locks can prevent reading the locked bytes. Keep the kernel lock
/// separate from the two receipts; an empty lock alone never proves a start.
const OWNER: &str = "owner.lock";
/// Published under the owner lock, before returning control to the dispatcher.
const START: &str = "start";
/// Only a complete, independently published terminal receipt proves completion.
const FINISH: &str = "finish";

/// The only caller-selected path component.
fn validate_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "expected a 32-character lowercase hexadecimal job ID"
    );
    Ok(())
}

/// Protocol labels only. Never persist errors, operation arguments or results.
fn label(value: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&value.len())
            && value.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
            }),
        "invalid assistant receipt label"
    );
    Ok(())
}

/// Exactly N newline-terminated fields. Reject truncation, blank fields,
/// additional payloads and noncanonical encodings instead of projecting them.
fn fields<const N: usize>(record: &str) -> Result<[&str; N]> {
    let body = record
        .strip_suffix('\n')
        .context("truncated assistant receipt")?;
    let mut parts = body.split('\n');
    let mut values = [""; N];
    for value in &mut values {
        *value = parts.next().context("missing assistant receipt field")?;
        label(value)?;
    }
    ensure!(parts.next().is_none(), "unexpected assistant receipt field");
    Ok(values)
}

/// Require both the lock inode and the receipt bound to this exact ID.
fn started(dir: &LocalRoot, id: &str) -> Result<(File, String)> {
    let owner = disk::file(dir, OWNER)?.context("missing assistant owner lock")?;
    ensure!(owner.metadata()?.len() == 0, "invalid assistant owner lock");
    let start = disk::read(dir, START)?.context("missing assistant start receipt")?;
    let [seen, operation] = fields::<2>(&start)?;
    ensure!(seen == id, "mismatched assistant start receipt");
    Ok((owner, operation.to_owned()))
}

/// Kept alive through terminal publication, inside the caller's location lease.
pub(super) struct Attempt {
    /// Pinned, private, exclusively created claim directory.
    dir: LocalRoot,
    /// Only this instance ever takes an exclusive lock.
    owner: File,
    /// Bind both receipts to the same directory name and operation.
    id: String,
    /// Static protocol identifier, never a command line.
    operation: &'static str,
}

impl Attempt {
    /// Failure, including ambiguous publication, never authorizes dispatch.
    pub(super) fn begin(id: &str, operation: &'static str) -> Result<Self> {
        Self::begin_at(&disk::profile()?, id, operation)
    }

    /// Explicit profile lets tests exercise real storage without changing process state.
    fn begin_at(profile: &Path, id: &str, operation: &'static str) -> Result<Self> {
        validate_id(id)?;
        label(operation)?;
        let dir = disk::claim(profile, id)?;
        disk::publish(&dir, OWNER, b"")?;
        let owner = disk::file(&dir, OWNER)?.context("missing assistant owner lock")?;
        owner.try_lock().context("cannot lock assistant attempt")?;
        disk::publish(&dir, START, format!("{id}\n{operation}\n").as_bytes())?;
        let attempt = Self {
            dir,
            owner,
            id: id.to_owned(),
            operation,
        };
        attempt.check()?;
        Ok(attempt)
    }

    /// Fail closed if the claim or lock was replaced, or a result already exists.
    fn check(&self) -> Result<()> {
        let (owner, operation) = started(&self.dir, &self.id)?;
        ensure!(
            identity(&owner)? == identity(&self.owner)?
                && operation == self.operation
                && disk::file(&self.dir, FINISH)?.is_none(),
            "assistant attempt changed"
        );
        Ok(())
    }

    /// Consume the guard even on failure. Never synthesize success on Drop.
    pub(super) fn finish(
        self,
        outcome: &'static str,
        code: &'static str,
        retry: &'static str,
    ) -> Result<()> {
        for value in [outcome, code, retry] {
            label(value)?;
        }
        self.check()?;
        let record = format!(
            "{}\n{}\n{outcome}\n{code}\n{retry}\n",
            self.id, self.operation
        );
        disk::publish(&self.dir, FINISH, record.as_bytes())
    }
}

/// Inspection has no create path and returns only bounded protocol fields.
pub(super) fn status(id: &str) -> Result<Value> {
    status_at(&disk::profile()?, id)
}

/// Only for a validated, current review, before any write to storage.
pub(crate) fn reserve_preview(token: &str) -> Result<()> {
    disk::reserve_preview(&disk::profile()?, token)
}

/// Probe *shared* so two inspectors never mistake one another for a writer.
/// Probe before checking finish: a released owner may just have published it.
fn status_at(profile: &Path, id: &str) -> Result<Value> {
    validate_id(id)?;
    let Some(dir) = disk::lookup(profile, id)? else {
        return Ok(json!({"state": "not_found"}));
    };
    let (owner, operation) = started(&dir, id)?;
    let state = match owner.try_lock_shared() {
        Err(TryLockError::WouldBlock) => "in_progress",
        // An unavailable probe is not evidence of an owner or a failed job.
        Ok(()) | Err(TryLockError::Error(_)) => "unknown",
    };
    let Some(record) = disk::read(&dir, FINISH)? else {
        return Ok(json!({"state": state, "operation": operation}));
    };
    let [seen, op, outcome, code, retry] = fields::<5>(&record)?;
    if seen != id || op != operation {
        bail!("mismatched assistant finish receipt");
    }
    Ok(json!({
        "state": "finished", "operation": operation,
        "outcome": outcome, "code": code, "retry": retry,
    }))
}
