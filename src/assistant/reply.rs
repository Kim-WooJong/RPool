//! Wire vocabulary. Free-form diagnostics, stdout text and argv are never inputs.
use serde_json::{json, Value};
use std::io::Write;
use std::process::ExitCode;

/// Maximum whole envelope. Never emit a truncated JSON prefix deliberately.
const LIMIT: usize = 2 * 1024 * 1024;

/// A typed operation verdict, not a shell exit status or an authorization.
pub(crate) struct Reply {
    /// One of the protocol's closed outcome states.
    pub(super) outcome: &'static str,
    /// Non-sensitive, stable reason key.
    pub(super) code: &'static str,
    /// Guidance for the human or calling tool, never authority for automatic retry.
    pub(super) retry: &'static str,
    /// Data already reduced to the domain's allowed projection.
    pub(super) data: Value,
}

impl Reply {
    /// Success of the requested operation only, not a claim about peer receipt.
    pub(crate) fn ok(data: Value) -> Self {
        Self {
            outcome: "ok",
            code: "ok",
            retry: "none",
            data,
        }
    }

    /// A rejected operation or a failed observation with no confirmed mutation.
    pub(crate) fn error(code: &'static str, retry: &'static str) -> Self {
        Self {
            outcome: "error",
            code,
            retry,
            data: Value::Null,
        }
    }

    /// No side effect is authorized until the caller obtains explicit consent.
    pub(crate) fn approval(code: &'static str) -> Self {
        Self {
            outcome: "approval_required",
            code,
            retry: "review",
            data: Value::Null,
        }
    }

    /// A completed prefix cannot authorize resending the whole batch.
    pub(crate) fn partial(code: &'static str, data: Value) -> Self {
        Self {
            outcome: "partial",
            code,
            retry: "verify_first",
            data,
        }
    }

    /// Include only confirmed evidence. A lost reply does not establish failure.
    pub(crate) fn unknown(code: &'static str, data: Value) -> Self {
        Self {
            outcome: "unknown",
            code,
            retry: "verify_first",
            data,
        }
    }

    /// Invalid syntax is distinct from an attempted storage operation.
    pub(super) fn usage() -> Self {
        Self {
            outcome: "usage",
            code: "invalid_arguments",
            retry: "fix_input",
            data: Value::Null,
        }
    }

    /// Reserved exit codes are particular to this opt-in interface.
    fn exit(&self) -> u8 {
        match self.outcome {
            "ok" => 0,
            "usage" => 2,
            "error" => 10,
            "partial" => 11,
            "unknown" => 12,
            "approval_required" => 13,
            _ => 70,
        }
    }

    /// The only serialization boundary for machine output.
    pub(super) fn envelope(&self, op: &str, id: Option<&str>) -> Value {
        json!({"schema":"rpool.assistant.v1", "operation":op,"job_id":id,
            "outcome":self.outcome,"code":self.code,"retry":self.retry,
            "exit_code":self.exit(),"data":self.data})
    }

    /// Broken output is never a reason to dispatch a second time. The caller
    /// must look up the original local job, even when no bytes arrived.
    pub(super) fn emit(&self, op: &str, id: Option<&str>) -> ExitCode {
        let blob = serde_json::to_vec(&self.envelope(op, id));
        let (mut bytes, exit) = match blob {
            Ok(bytes) if bytes.len() < LIMIT => (bytes, self.exit()),
            _ => {
                let fallback = if id.is_some() {
                    Self::unknown("result_unavailable", Value::Null)
                } else {
                    Self::error("result_too_large", "narrow_request")
                };
                let Ok(bytes) = serde_json::to_vec(&fallback.envelope(op, id)) else {
                    return ExitCode::from(70);
                };
                (bytes, fallback.exit())
            }
        };
        bytes.push(b'\n');
        let mut out = std::io::stdout().lock();
        if out.write_all(&bytes).and_then(|()| out.flush()).is_err() {
            return ExitCode::from(70);
        }
        ExitCode::from(exit)
    }
}
