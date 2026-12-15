//! What the screen may ask the CLI, and how it validates the user's inputs.
//! Every request is built from typed inputs only; nothing is read from
//! configuration or the environment, and nothing runs until a click.

use crate::gui::i18n::tr;
use crate::models::PoolDefinition;
use std::ffi::OsString;
use std::time::Duration;

pub(super) const MSG_NO_POOL: &str = "Choose a saved pool first.";
pub(super) const MSG_BAD_POOL: &str = "The pool name is not valid.";
pub(super) const MSG_BAD_JOB: &str = "Backup name: 1–32 lowercase letters, digits or hyphens.";
pub(super) const MSG_BAD_TEXT: &str = "The text contains control characters or is too long.";
pub(super) const MSG_NEED_ABSOLUTE: &str = "Use an absolute local path.";
pub(super) const MSG_NEED_HISTORY: &str = "Enter the absolute path of this pool's own local history file.";

/// Output ceilings: a larger output is cut, never parsed, and reported.
const FILES_CAP: usize = 8 * 1024 * 1024;
const TREND_CAP: usize = 256 * 1024;
const RECEIPTS_CAP: usize = 1024 * 1024;
const ATTEMPT_CAP: usize = 128 * 1024;
/// Receipts requested per load.
pub(super) const RECEIPT_LIMIT: usize = 20;

/// How much evidence the protection audit collects from storage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CheckLevel {
    /// Topology only; no remote shard is read.
    Metadata,
    /// Remote stat and size of each shard (the command's default).
    #[default]
    Size,
    /// Reads shard bytes and verifies BLAKE3.
    Full,
}

impl CheckLevel {
    pub(super) fn flag(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Size => "size",
            Self::Full => "full",
        }
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Metadata => tr("Topology only"),
            Self::Size => tr("Existence and size"),
            Self::Full => tr("Full BLAKE3 hash"),
        }
    }
    /// Wall-clock limit before the child is stopped.
    pub(super) fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::Metadata => 180,
            Self::Size => 900,
            Self::Full => 7200,
        })
    }
}

/// User-entered inputs. Held only in memory; never saved to settings.
#[derive(Default)]
pub(super) struct Inputs {
    pub pool: String,
    /// Backup set name used to find local check receipts.
    pub job: String,
    /// Level of the pool scan: Metadata or Size (Full has its own control).
    pub level: CheckLevel,
    /// Optional online workspace folder that selects a generation.
    pub workspace: String,
    /// Exact visible path for a hash check; empty means the whole pool.
    pub deep_path: String,
    /// This pool's dedicated local capacity history file.
    pub history: String,
}

/// What a result is about. A stored result is shown as current only when its
/// key equals the key of the present inputs (pool match protection).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Key {
    pub pool: String,
    /// Fingerprint of the saved pool definition as the GUI sees it.
    pub fingerprint: String,
    /// A topology-only scan must not stand in for a newly selected size check.
    pub level: Option<CheckLevel>,
    pub workspace: String,
    pub path: String,
    pub history: String,
    pub job: String,
}

/// The four keys of the present inputs.
pub(super) struct Keys {
    pub scan: Key,
    pub deep: Key,
    pub trend: Key,
    pub receipts: Key,
}

impl Keys {
    pub(super) fn new(inputs: &Inputs, fingerprint: &str) -> Self {
        let scan = Key {
            pool: inputs.pool.clone(),
            fingerprint: fingerprint.to_owned(),
            level: Some(inputs.level),
            workspace: inputs.workspace.trim().to_owned(),
            ..Key::default()
        };
        Self {
            deep: Key { path: inputs.deep_path.clone(), level: Some(CheckLevel::Full), ..scan.clone() },
            trend: Key {
                pool: inputs.pool.clone(),
                fingerprint: fingerprint.to_owned(),
                history: inputs.history.trim().to_owned(),
                ..Key::default()
            },
            receipts: Key {
                pool: inputs.pool.clone(),
                fingerprint: fingerprint.to_owned(),
                job: inputs.job.trim().to_owned(),
                ..Key::default()
            },
            scan,
        }
    }
}

/// Why a stored result no longer matches the inputs.
pub(super) fn mismatch_reason(old: &Key, new: &Key) -> &'static str {
    if old.pool != new.pool {
        tr("another pool")
    } else if old.fingerprint != new.fingerprint {
        tr("an earlier definition of this pool")
    } else if old.job != new.job {
        tr("another backup name")
    } else {
        tr("another scope")
    }
}

/// A fixed-size fingerprint of the saved pool definition; empty when unknown.
pub(super) fn fingerprint(definition: Option<&PoolDefinition>) -> String {
    match definition.and_then(|d| serde_json::to_vec(d).ok()) {
        Some(bytes) => {
            let mut hex = blake3::hash(&bytes).to_hex().to_string();
            hex.truncate(16);
            hex
        }
        None => String::new(),
    }
}

/// One validated child invocation, after the global rclone option.
pub(super) struct Spec {
    pub args: Vec<OsString>,
    pub timeout: Duration,
    pub stdout_cap: usize,
}

pub(super) fn valid_job(job: &str) -> bool {
    !job.is_empty()
        && job.len() <= 32
        && job
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn plain(text: &str) -> bool {
    text.len() <= 4096 && !text.chars().any(char::is_control)
}

fn absolute(text: &str) -> bool {
    plain(text) && text.trim() == text && std::path::Path::new(text).is_absolute()
}

/// "--name=value": a value that starts with a dash is never read as an option.
fn assign(name: &str, value: &str) -> OsString {
    let mut text = OsString::from(name);
    text.push("=");
    text.push(value);
    text
}

fn pool_of(inputs: &Inputs) -> Result<&str, &'static str> {
    if inputs.pool.is_empty() {
        return Err(MSG_NO_POOL);
    }
    crate::pool::validate_pool_name(&inputs.pool).map_err(|_| MSG_BAD_POOL)?;
    Ok(&inputs.pool)
}

fn files_args(
    pool: &str,
    check: CheckLevel,
    workspace: &str,
    path: &str,
) -> Result<Vec<OsString>, &'static str> {
    let workspace = workspace.trim();
    if !workspace.is_empty() && !absolute(workspace) {
        return Err(MSG_NEED_ABSOLUTE);
    }
    if !plain(path) {
        return Err(MSG_BAD_TEXT);
    }
    let mut args = vec![
        OsString::from("protection"),
        OsString::from("files"),
        assign("--check", check.flag()),
    ];
    if !path.is_empty() {
        args.push(assign("--path", path));
    }
    if !workspace.is_empty() {
        args.push(assign("--workspace", workspace));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(pool));
    Ok(args)
}

/// Pool scan at the chosen level (never Full here).
pub(super) fn scan_spec(inputs: &Inputs) -> Result<Spec, &'static str> {
    let pool = pool_of(inputs)?;
    let level = if inputs.level == CheckLevel::Full { CheckLevel::Size } else { inputs.level };
    Ok(Spec {
        args: files_args(pool, level, &inputs.workspace, "")?,
        timeout: level.timeout(),
        stdout_cap: FILES_CAP,
    })
}

/// Full BLAKE3 check of one file, or of the whole pool when the path is empty.
pub(super) fn deep_spec(inputs: &Inputs) -> Result<Spec, &'static str> {
    let pool = pool_of(inputs)?;
    Ok(Spec {
        args: files_args(pool, CheckLevel::Full, &inputs.workspace, &inputs.deep_path)?,
        timeout: CheckLevel::Full.timeout(),
        stdout_cap: FILES_CAP,
    })
}

fn history_of(inputs: &Inputs) -> Result<&str, &'static str> {
    let history = inputs.history.trim();
    if history.is_empty() {
        return Err(MSG_NEED_HISTORY);
    }
    if !absolute(history) {
        return Err(MSG_NEED_ABSOLUTE);
    }
    Ok(history)
}

/// Capacity trend from the local history file only, or, with observe, a remote
/// quota query plus one appended line in that file.
pub(super) fn trend_spec(inputs: &Inputs, observe: bool) -> Result<Spec, &'static str> {
    let pool = pool_of(inputs)?;
    let history = history_of(inputs)?;
    let mut args = vec![
        OsString::from("protection"),
        OsString::from("trend"),
        assign("--history", history),
    ];
    if observe {
        args.push(OsString::from("--observe"));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(pool));
    Ok(Spec {
        args,
        timeout: Duration::from_secs(if observe { 300 } else { 30 }),
        stdout_cap: TREND_CAP,
    })
}

/// Local-only receipt reads: the newest successes and the last attempt.
pub(super) fn receipt_specs(inputs: &Inputs) -> Result<(Spec, Spec), &'static str> {
    let pool = pool_of(inputs)?;
    let job = inputs.job.trim();
    if !valid_job(job) {
        return Err(MSG_BAD_JOB);
    }
    let build = |last: bool, cap: usize| {
        let mut args = vec![
            OsString::from("backup"),
            assign("--pool", pool),
            assign("--name", job),
            OsString::from("receipts"),
        ];
        if last {
            args.push(OsString::from("--last-attempt"));
        } else {
            args.push(assign("--limit", &RECEIPT_LIMIT.to_string()));
        }
        Spec { args, timeout: Duration::from_secs(30), stdout_cap: cap }
    };
    Ok((build(false, RECEIPTS_CAP), build(true, ATTEMPT_CAP)))
}
