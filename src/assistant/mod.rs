//! Explicit, single-call interface for automated consumers. No daemon, shell
//! wrapper, ambient opt-in, GUI invocation, or parsing of existing text output.
mod journal;
mod reply;
#[cfg(test)]
mod tests;

use crate::{backup, collections::organize, protection};
use clap::{Parser, Subcommand};
pub(crate) use journal::reserve_preview;
pub(crate) use reply::Reply;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::ExitCode;

/// Machine requests are limited to bounded operations. Paths in argv may be
/// visible to the operating system; secrets must not be supplied as values.
#[derive(Parser)]
#[command(name = "rpool assistant", version, disable_help_subcommand = true)]
struct Args {
    /// Explicit trusted rclone selector. A named pool may require it even for previews.
    #[arg(long, global = true, default_value = "rclone")]
    rclone: String,
    /// New caller-held 32 lowercase hex digits for a single changing request.
    #[arg(long, global = true)]
    job_id: Option<String>,
    /// Exactly one operation. No command opens the GUI or starts a service.
    #[command(subcommand)]
    action: Action,
}

/// Explicit allowlist; no generic dispatch of arbitrary application commands.
#[derive(Subcommand)]
enum Action {
    /// Build-time support, without probing accounts, credentials or paths.
    Capabilities,
    /// Generate an unclaimed operation ID. Store it locally before dispatch.
    NewId,
    /// Inspect one local operation, never dispatch or automatically resume it.
    Status {
        /// Previously supplied operation identifier, not a snapshot ID.
        id: String,
    },
    /// Look up the native driver locally, without mounting anything.
    Doctor,
    /// Folder snapshots, preview, recovery checks and explicit dispatch.
    Backup(backup::assistant::Options),
    /// Shared-label planning and operator-approved selections only.
    Organize(organize::assistant::Options),
    /// Bounded file protection, trend and read-only restic observations.
    Protection(protection::assistant::Options),
}

impl Action {
    /// Only controlled static identifiers can appear in the job journal.
    fn operation(&self) -> &'static str {
        match self {
            Self::Capabilities => "capabilities",
            Self::NewId => "new_id",
            Self::Status { .. } => "status",
            Self::Doctor => "doctor.native",
            Self::Backup(args) => args.operation(),
            Self::Organize(args) => args.operation(),
            Self::Protection(args) => args.operation(),
        }
    }

    /// Explicitly deny anonymous mutations; no automatic retries on disconnect.
    fn mutating(&self) -> bool {
        match self {
            Self::Backup(args) => args.mutating(),
            Self::Organize(args) => args.mutating(),
            Self::Protection(_)
            | Self::Capabilities
            | Self::NewId
            | Self::Status { .. }
            | Self::Doctor => false,
        }
    }

    /// The collection service takes a lease too; both are shared. The outer
    /// guard binds a changing operation to one profile through the final receipt.
    fn lease(&self) -> bool {
        match self {
            Self::Backup(options) => options.operation() != "backup.status",
            Self::Organize(_) => true,
            Self::Protection(options) => options.needs_lease(),
            _ => false,
        }
    }

    /// Typed handlers return structured data only. No raw provider errors.
    fn execute(self, rclone: &str) -> Reply {
        match self {
            Self::Capabilities => capabilities(),
            Self::NewId => {
                let mut bytes = [0; 16];
                if getrandom::fill(&mut bytes).is_err() {
                    return Reply::error("random_unavailable", "inspect");
                }
                Reply::ok(json!({"id":data_encoding::HEXLOWER.encode(&bytes),"reserved":false}))
            }
            Self::Status { id } => status(&id),
            Self::Doctor => Reply::ok(crate::doctor::native::snapshot()),
            Self::Backup(options) => backup::assistant::execute(rclone, options),
            Self::Organize(options) => organize::assistant::execute(rclone, options),
            Self::Protection(options) => protection::assistant::execute(rclone, options),
        }
    }
}

/// No storage lookup, executable download, credentials, or write to the profile.
fn capabilities() -> Reply {
    Reply::ok(json!({
        "version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS,
        "operations":["backup","organize","protection","doctor","status","new-id"],
        "backup":{"incremental":true,"strict_routes":backup::STRICT_ROUTES,
            "resume":backup::STRICT_ROUTES,"unattended":false,"routes_qualified":false},
        "organize":{"shared_labels":true,"batch_limit":64,"body_reads":false,"moves":false},
        "restic":{"required_version":"0.20.0","preview":!cfg!(windows),"writes":false,
            "schedule_status":cfg!(all(feature="restic-readiness",any(target_os="macos",target_os="linux"))),
            "schedule_alerts":cfg!(all(feature="restic-readiness",any(target_os="macos",target_os="linux")))},
        "mutations":{"job_id_required":true,"automatic_replay":false,"profile_local":true},
        "exit_codes":{"ok":0,"usage":2,"error":10,"partial":11,"unknown":12,"approval_required":13,"output_failure":70}
    }))
}

/// Accept only unambiguous canonical keys; never mirror untrusted free text.
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Evidence of a specific CLI attempt only. A missing file proves nothing
/// about the remote outcome and does not grant permission to replay a write.
fn status(id: &str) -> Reply {
    if !valid_id(id) {
        return Reply::usage();
    }
    match journal::status(id) {
        Ok(mut value) => {
            value["job_id"] = json!(id);
            value["remote_verified"] = json!(false);
            Reply::ok(value)
        }
        Err(_) => Reply::unknown("status_unavailable", Value::Null),
    }
}

/// No panic message or transport diagnostics may expose request parameters.
fn dispatch(args: Args) -> Reply {
    let op = args.action.operation();
    let changes = args.action.mutating();
    if args.job_id.as_deref().is_some_and(|id| !valid_id(id)) || (!changes && args.job_id.is_some())
    {
        return Reply::usage();
    }
    if changes && args.job_id.is_none() {
        return Reply::approval("job_id_required");
    }
    let _lease = if args.action.lease() {
        match crate::config_sync::location_use::acquire(false) {
            Ok(guard) => Some(guard),
            Err(_) => return Reply::error("profile_unavailable", "check_profile"),
        }
    } else {
        None
    };
    let attempt = if let Some(id) = &args.job_id {
        match journal::Attempt::begin(id, op) {
            Ok(guard) => Some(guard),
            Err(_) => {
                return Reply::unknown(
                    "job_claim_unavailable",
                    json!({"dispatched_this_call":false}),
                )
            }
        }
    } else {
        None
    };
    let reply = catch_unwind(AssertUnwindSafe(|| args.action.execute(&args.rclone)))
        .unwrap_or_else(|_| {
            if changes {
                Reply::unknown("interrupted", Value::Null)
            } else {
                Reply::error("internal", "inspect")
            }
        });
    if let Some(attempt) = attempt {
        if attempt
            .finish(reply.outcome, reply.code, reply.retry)
            .is_err()
        {
            return Reply::unknown(
                "receipt_unconfirmed",
                json!({"operation_outcome":reply.outcome}),
            );
        }
    }
    reply
}

/// Recognize a single top-level word, respecting the global rclone value. An
/// argument named `assistant` elsewhere must not change the legacy parser.
fn arguments(argv: &[OsString]) -> Option<Vec<OsString>> {
    let mut n = 1;
    while let Some(word) = argv.get(n) {
        if word == "--rclone" {
            n += 2;
            continue;
        }
        if word.to_str().is_some_and(|v| v.starts_with("--rclone=")) {
            n += 1;
            continue;
        }
        if word != "assistant" {
            return None;
        }
        let mut args = argv.to_vec();
        args.remove(n);
        args[0] = "rpool assistant".into();
        return Some(args);
    }
    None
}

/// All parse failures have the same safe vocabulary. Help/version are static
/// clap-generated strings; other clap errors may contain input values.
fn run(argv: Vec<OsString>) -> ExitCode {
    let args = match Args::try_parse_from(argv) {
        Ok(args) => args,
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            return Reply::ok(json!({"text":error.to_string()})).emit("help", None);
        }
        Err(_) => return Reply::usage().emit("parse", None),
    };
    let op = args.action.operation();
    let id = args.job_id.clone().filter(|id| valid_id(id));
    dispatch(args).emit(op, id.as_deref())
}

/// The application stays silent during worker cleanup. No change to the legacy
/// CLI, GUI or service processes unless this invocation explicitly opts in.
pub(crate) fn entry(argv: &[OsString]) -> Option<ExitCode> {
    let args = arguments(argv)?;
    crate::utils::console::reserve_for_machine();
    std::panic::set_hook(Box::new(|_| {}));
    Some(
        catch_unwind(AssertUnwindSafe(|| run(args)))
            .unwrap_or_else(|_| Reply::unknown("internal", Value::Null).emit("unknown", None)),
    )
}
