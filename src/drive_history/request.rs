//! Request files to a running mount: the mount process holds the workspace
//! lock, so drive history runs inside it and the namespace stays consistent
//! with what the mounted drive shows.
//!
//! `<workspace>/drive-history/requests/<id>.json` (written atomically) is
//! picked up by the mount's maintenance loop within seconds, renamed to
//! `<id>.working` while it runs, and answered in `responses/<id>.json`.
//! A mount of an older RPool never answers: the client times out and removes
//! its unclaimed request, so nothing runs later by surprise.
use super::ops::Op;
use crate::prelude::*;
use std::time::{Duration, Instant};

/// Version of the request file format; other versions are answered with an error.
pub(crate) const REQUEST_VERSION: u32 = 1;

/// A request's JSON result and notes for stderr.
pub(crate) type Answer = (Value, Vec<String>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// One request file written by `send`.
pub(crate) struct Request {
    /// Always `REQUEST_VERSION`.
    pub version: u32,
    /// Random hex id; also the file name.
    pub id: String,
    /// Pool the request is for; the mount refuses other pools.
    pub pool: String,
    /// Operation to run.
    pub op: Op,
    /// When the request was written (unix seconds).
    pub created_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// The mount's answer in `responses/<id>.json`.
pub(crate) struct Response {
    /// Id of the answered request.
    pub id: String,
    /// Whether the op succeeded.
    pub ok: bool,
    #[serde(default)]
    /// JSON result of the op (`Null` on failure).
    pub value: Value,
    #[serde(default)]
    /// Error text when `ok` is false.
    pub error: Option<String>,
    #[serde(default)]
    /// Notes for stderr.
    pub notes: Vec<String>,
}

/// `<workspace>/drive-history`, holding `requests/` and `responses/`.
pub(crate) fn root(workspace: &Path) -> PathBuf {
    workspace.join("drive-history")
}
/// Directory of pending request files.
fn requests(workspace: &Path) -> PathBuf {
    root(workspace).join("requests")
}
/// Directory of answers.
fn responses(workspace: &Path) -> PathBuf {
    root(workspace).join("responses")
}
/// Request ids are 1..=64 hex characters (guards file names read from disk).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Writes a request; returns its id.
pub(crate) fn send(workspace: &Path, pool: &str, op: &Op) -> Result<String> {
    let id = crate::monitor::registry::new_id();
    let request = Request {
        version: REQUEST_VERSION,
        id: id.clone(),
        pool: pool.into(),
        op: op.clone(),
        created_unix: crate::utils::now_unix(),
    };
    let dir = requests(workspace);
    fs::create_dir_all(&dir)?;
    fs::create_dir_all(responses(workspace))?;
    // Temp name without `.json`: the mount only claims complete requests.
    let temp = dir.join(format!("{id}.tmp"));
    fs::write(&temp, serde_json::to_vec(&request)?)?;
    fs::rename(&temp, dir.join(format!("{id}.json")))?;
    Ok(id)
}

/// Waits for the answer of `id` (polling every `poll`).
pub(crate) fn wait(
    workspace: &Path,
    id: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<Response> {
    let answer = responses(workspace).join(format!("{id}.json"));
    let pending = requests(workspace).join(format!("{id}.json"));
    let started = Instant::now();
    loop {
        if let Ok(bytes) = fs::read(&answer) {
            if let Ok(response) = serde_json::from_slice::<Response>(&bytes) {
                let _ = fs::remove_file(&answer);
                return Ok(response);
            }
        }
        if started.elapsed() >= timeout {
            // Unclaimed: withdraw it so it never runs unexpectedly later.
            if fs::remove_file(&pending).is_ok() {
                bail!("the mount did not answer (an RPool version without drive history, or busy); request withdrawn, nothing changed");
            }
            bail!(
                "the mount is still working on the request; its result will be in {}",
                answer.display()
            );
        }
        std::thread::sleep(poll);
    }
}

pub(crate) enum CopyWait {
    Answer(Response),
    Withdrawn,
    Unknown {
        may_read_staging: bool,
        answer: PathBuf,
    },
}

/// A stopped or replaced mount cannot let an unclaimed local copy execute
/// later. An already-claimed operation is not retried when its receipt is lost.
pub(crate) fn wait_copy(
    workspace: &Path,
    id: &str,
    timeout: Duration,
    session_status: impl Fn() -> (bool, bool),
) -> CopyWait {
    wait_for_receipt(workspace, id, timeout, false, session_status)
}

/// A private Explorer ticket is local. Briefly poll only its answer faster,
/// not the PID, the lease or any provider. Back off for lengthy downloads.
pub(super) fn wait_for_receipt(
    workspace: &Path,
    id: &str,
    timeout: Duration,
    private: bool,
    session_status: impl Fn() -> (bool, bool),
) -> CopyWait {
    let answer = responses(workspace).join(format!("{id}.json"));
    let pending = requests(workspace).join(format!("{id}.json"));
    let read_answer = || -> Option<Response> {
        let response = serde_json::from_slice::<Response>(&fs::read(&answer).ok()?).ok()?;
        if response.id != id {
            return None;
        }
        let _ = fs::remove_file(&answer);
        Some(response)
    };
    // A fast local receipt should not pay a fixed 500 ms delay. Only probe
    // this ticket more often; PID/lease checks keep their old cadence.
    const MAX_PAUSE: Duration = Duration::from_millis(500);
    let started = Instant::now();
    // Arm before checking the file. A receipt published during setup is
    // already present; notifications never replace the ticket/lease checks.
    let mut wake = if private {
        super::ticket_wake::Wake::new(&responses(workspace))
    } else {
        super::ticket_wake::Wake::default()
    };
    let mut probe_due = Duration::ZERO;
    let mut pause = Duration::from_millis(20);
    loop {
        if let Some(response) = read_answer() {
            return CopyWait::Answer(response);
        }
        let elapsed = started.elapsed();
        if elapsed >= probe_due || elapsed >= timeout {
            let (active, alive) = session_status();
            if !active || started.elapsed() >= timeout {
                if fs::remove_file(&pending).is_ok() {
                    return CopyWait::Withdrawn;
                }
                if let Some(response) = read_answer() {
                    return CopyWait::Answer(response);
                }
                return CopyWait::Unknown {
                    may_read_staging: alive,
                    answer,
                };
            }
            probe_due = started.elapsed().saturating_add(MAX_PAUSE);
        }
        let left = timeout.min(probe_due).saturating_sub(started.elapsed());
        let cap = match (private, elapsed.as_secs()) {
            (true, 0..=1) => Duration::from_millis(50),
            (true, 2..=9) => Duration::from_millis(100),
            _ => MAX_PAUSE,
        };
        if !wake.wait(pause.min(left).min(cap)) {
            pause = (pause * 2).min(MAX_PAUSE);
        }
    }
}

/// Sends `op` to the mount of `workspace` and returns its answer.
pub(crate) fn submit(workspace: &Path, pool: &str, op: &Op) -> Result<Answer> {
    let timeout = if op.long_running() {
        Duration::from_secs(6 * 3600)
    } else {
        Duration::from_secs(300)
    };
    let id = send(workspace, pool, op)?;
    let response = wait(workspace, &id, timeout, Duration::from_millis(250))?;
    if !response.ok {
        bail!(
            "{}",
            response
                .error
                .unwrap_or_else(|| "drive history request failed".into())
        );
    }
    Ok((response.value, response.notes))
}

/// Mount side: claims and answers every waiting request with `handle`.
/// Returns how many were answered.
pub(crate) fn serve(
    workspace: &Path,
    handle: &dyn Fn(&Request) -> Result<Answer>,
) -> Result<usize> {
    let dir = requests(workspace);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .filter(|id| valid_id(id))
                .map(str::to_owned)
        })
        .collect();
    ids.sort();
    let mut answered = 0;
    for id in ids {
        let claimed = dir.join(format!("{id}.working"));
        if fs::rename(dir.join(format!("{id}.json")), &claimed).is_err() {
            continue; // withdrawn by the client meanwhile
        }
        let response = match fs::read(&claimed)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| Ok(serde_json::from_slice::<Request>(&bytes)?))
        {
            Ok(request) if request.version != REQUEST_VERSION || request.id != id => {
                failure(&id, "unsupported drive history request".into())
            }
            Ok(request) => match handle(&request) {
                Ok((value, notes)) => Response {
                    id: id.clone(),
                    ok: true,
                    value,
                    error: None,
                    notes,
                },
                Err(error) => failure(&id, format!("{error:#}")),
            },
            Err(error) => failure(&id, format!("unreadable request: {error:#}")),
        };
        let out = responses(workspace);
        fs::create_dir_all(&out)?;
        let temp = out.join(format!("{id}.tmp"));
        fs::write(&temp, serde_json::to_vec(&response)?)?;
        fs::rename(&temp, out.join(format!("{id}.json")))?;
        let _ = fs::remove_file(&claimed);
        answered += 1;
    }
    Ok(answered)
}

/// An error response for request `id`.
fn failure(id: &str, error: String) -> Response {
    Response {
        id: id.into(),
        ok: false,
        value: Value::Null,
        error: Some(error),
        notes: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_answers_requests_and_unanswered_requests_are_withdrawn() {
        let ws = tempfile::tempdir().unwrap();
        let id = send(ws.path(), "p", &Op::TrashList).unwrap();
        let served = serve(ws.path(), &|request| {
            assert_eq!((request.pool.as_str(), &request.op), ("p", &Op::TrashList));
            Ok((serde_json::json!([1]), vec!["note".into()]))
        })
        .unwrap();
        assert_eq!(served, 1);
        let response = wait(
            ws.path(),
            &id,
            Duration::from_secs(1),
            Duration::from_millis(1),
        )
        .unwrap();
        assert!(response.ok && response.value == serde_json::json!([1]));
        // Errors travel back as text.
        let id = send(ws.path(), "p", &Op::TrashList).unwrap();
        serve(ws.path(), &|_| bail!("boom")).unwrap();
        let response = wait(
            ws.path(),
            &id,
            Duration::from_secs(1),
            Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(response.error.as_deref(), Some("boom"));
        // Nobody serves: the request is withdrawn and never runs later.
        let id = send(ws.path(), "p", &Op::TrashList).unwrap();
        let error = wait(
            ws.path(),
            &id,
            Duration::from_millis(20),
            Duration::from_millis(5),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("withdrawn"));
        assert_eq!(serve(ws.path(), &|_| unreachable!()).unwrap(), 0);
    }

    #[test]
    fn local_copy_wait_distinguishes_unclaimed_from_lost_receipt() {
        let ws = tempfile::tempdir().unwrap();
        let id = send(ws.path(), "p", &Op::TrashList).unwrap();
        assert!(matches!(
            wait_copy(ws.path(), &id, Duration::ZERO, || (false, false)),
            CopyWait::Withdrawn
        ));
        assert_eq!(serve(ws.path(), &|_| unreachable!()).unwrap(), 0);
        let id = send(ws.path(), "p", &Op::TrashList).unwrap();
        let dir = requests(ws.path());
        fs::rename(
            dir.join(format!("{id}.json")),
            dir.join(format!("{id}.working")),
        )
        .unwrap();
        assert!(matches!(
            wait_copy(ws.path(), &id, Duration::ZERO, || (false, true)),
            CopyWait::Unknown {
                may_read_staging: true,
                ..
            }
        ));
        assert!(matches!(
            wait_copy(ws.path(), &id, Duration::ZERO, || (false, false)),
            CopyWait::Unknown {
                may_read_staging: false,
                ..
            }
        ));
    }

    #[test]
    fn private_queue_rescan_claims_each_ticket_once_and_skips_withdrawals() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = send(root, "demo", &Op::TrashList).unwrap();
        let declined = send(root, "demo", &Op::TrashList).unwrap();
        assert!(matches!(wait_for_receipt(root, &declined, Duration::ZERO, true, || (false, false)), CopyWait::Withdrawn));
        let calls = Cell::new(0);
        let handle = |_: &Request| {
            if calls.get() == 0 {
                send(root, "demo", &Op::TrashList)?;
            }
            calls.set(calls.get() + 1);
            Ok((Value::Null, vec![]))
        };
        assert_eq!(serve(root, &handle).unwrap(), 1);
        assert_eq!(serve(root, &handle).unwrap(), 1);
        assert_eq!(serve(root, &handle).unwrap(), 0);
        assert_eq!(calls.get(), 2);
        assert!(matches!(wait_for_receipt(root, &first, Duration::ZERO, true, || panic!("answer already posted")), CopyWait::Answer(a) if a.ok));
        assert!(!responses(root).join(format!("{declined}.json")).exists());
    }

    #[test]
    fn explorer_receipt_observation_after_second_lease_probe() {
        use std::cell::Cell;
        use std::sync::mpsc;
        for private in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let id = send(root, "demo", &Op::TrashList).unwrap();
            let (tx, rx) = mpsc::channel();
            let probes = Cell::new(0);
            std::thread::scope(|scope| {
                let job = scope.spawn(move || {
                    rx.recv_timeout(Duration::from_secs(3)).unwrap();
                    std::thread::sleep(Duration::from_millis(35));
                    assert_eq!(serve(root, &|_| Ok((Value::Null, vec![]))).unwrap(), 1);
                });
                let result = wait_for_receipt(root, &id, Duration::from_secs(4), private, || {
                    probes.set(probes.get() + 1);
                    if probes.get() == 2 {
                        tx.send(()).unwrap();
                    }
                    (true, true)
                });
                assert!(matches!(result, CopyWait::Answer(a) if a.ok && a.id == id));
                job.join().unwrap();
            });
            assert!(probes.get() >= 2);
        }
    }
}
