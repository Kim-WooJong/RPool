//! Pre-v3 qualification: signed peer folder observation between two real,
//! independent, clean v6 workspaces of one local crypt pool, driven only
//! through the freshly built CLI (`RPOOL_QA_CLI ... peer`).
//!
//! Product path only: offer -> paired acknowledge -> verify, the opt-in cloud
//! `peer view` (matched_view), and refusals: wrong key, wrong selection,
//! tamper, replay, changed tree, missing folder, previous path still present,
//! open/locked/pending workspace. Every CLI call is bracketed by a byte-level
//! check of both workspaces, both replicas and both transition lock files,
//! plus a metadata-only check of the key directories (key files are never
//! read by this test).
//!
//! Output hygiene: no key file, token, receipt, row list or raw CLI
//! stdout/stderr is printed. Failures report a stage label and a fixed
//! refusal class only.
//!
//! Not covered: the one-hour offer expiry and clock skew (needs real elapsed
//! time or a clock hook; nothing here fakes time).
//!
//! Run alone, after building the binary under test:
//! RPOOL_QA_DISPOSABLE=YES RPOOL_TEST_RCLONE=/abs/rclone RPOOL_QA_CLI=/abs/rpool \
//!   cargo test --bin rpool collections::qualification::peer -- --ignored --test-threads=1
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const SELECTED: &str = "Project";
const PREVIOUS: &str = "Staging";
const OTHER: &str = "Other";
const FRESH: &str = "Fresh";
const A_BYTES: &[u8] = b"alpha\n";
const B_BYTES: &[u8] = b"bravo bytes\n";
const X_BYTES: &[u8] = b"fresh x\n";

const PEER_REFUSED: &str = "peer-refused";
const VIEW_REFUSED: &str = "view-refused";
const INPUT_REFUSED: &str = "input-refused";

/// Absolute path of the binary under test; never a cargo-built guess.
fn cli() -> PathBuf {
    let path = PathBuf::from(
        std::env::var_os("RPOOL_QA_CLI")
            .expect("set RPOOL_QA_CLI to the absolute path of the rpool binary under test"),
    );
    assert!(
        path.is_absolute() && path.is_file(),
        "RPOOL_QA_CLI must be an absolute path to an existing binary"
    );
    path
}

/// Distinct record times (listing ModTimes have one-second resolution).
fn pause() {
    std::thread::sleep(Duration::from_millis(1100));
}

/// Ordinary seal + sync through the parent helper, then a distinct record time.
fn publish(drive: &VirtualDrive, path: &str, bytes: &[u8]) {
    let _revision = write(drive, path, bytes);
    pause();
}

fn transition_lock(workspace: &Path) -> PathBuf {
    let name = workspace.file_name().and_then(|n| n.to_str()).unwrap();
    workspace
        .parent()
        .unwrap()
        .join(format!(".{name}.pool-transition.lock"))
}

/// Normal closed state as `rpool mount` leaves it: the transition lock file
/// exists (created exactly like `pool_transition::lock_workspace_transition`,
/// no truncation, then released), no transition journal, no mount lease.
fn settle(workspace: &Path) {
    let name = workspace.file_name().and_then(|n| n.to_str()).unwrap();
    let parent = workspace.parent().unwrap();
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(transition_lock(workspace))
        .unwrap();
    assert!(
        !parent.join(format!(".{name}.pool-transition.json")).exists(),
        "fixture: unexpected transition journal"
    );
    assert!(
        !workspace.join(".rpool").join("mount-process.json").exists(),
        "fixture: unexpected mount lease"
    );
}

/// Owner-only key directory outside every workspace.
fn private_dir(path: &Path) {
    fs::create_dir(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

/// Recursive state: content hashes for data, length only for lock files,
/// metadata only (never content) for key directories.
fn walk(temp: &Path, path: &Path, keys: bool, out: &mut BTreeMap<PathBuf, String>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let rel = path.strip_prefix(temp).unwrap_or(path).to_path_buf();
    if meta.is_dir() {
        out.insert(rel, "dir".into());
        let mut entries: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for entry in entries {
            walk(temp, &entry, keys, out);
        }
    } else if !meta.is_file() {
        out.insert(rel, "special".into());
    } else if keys {
        out.insert(
            rel,
            format!(
                "key:{}:{}:{:?}",
                meta.len(),
                meta.permissions().readonly(),
                meta.modified().ok()
            ),
        );
    } else if path.extension().is_some_and(|e| e == "lock") {
        out.insert(rel, format!("lock:{}", meta.len()));
    } else {
        let bytes = fs::read(path).unwrap();
        out.insert(
            rel,
            format!("file:{}:{}", bytes.len(), blake3::hash(&bytes).to_hex()),
        );
    }
}

fn first_difference(a: &BTreeMap<PathBuf, String>, b: &BTreeMap<PathBuf, String>) -> Option<PathBuf> {
    a.keys()
        .chain(b.keys())
        .find(|k| a.get(*k) != b.get(*k))
        .cloned()
}

/// Fixed classes only; raw diagnostics never leave this function.
fn classify(stderr: &str) -> &'static str {
    if stderr.contains("Peer observation unavailable.") {
        PEER_REFUSED
    } else if stderr.contains("No matched view.") {
        VIEW_REFUSED
    } else if stderr.contains("Expected only the original peer message") {
        INPUT_REFUSED
    } else if stderr.trim().is_empty() {
        "silent"
    } else {
        "other"
    }
}

/// Flip one base64url character in the middle of a token.
fn tamper(token: &str) -> String {
    let mut bytes = token.as_bytes().to_vec();
    let at = bytes.len() / 2;
    bytes[at] = if bytes[at] == b'A' { b'B' } else { b'A' };
    String::from_utf8(bytes).unwrap()
}

fn lines<S: AsRef<str>>(tokens: &[S]) -> String {
    tokens.iter().map(|t| format!("{}\n", t.as_ref())).collect()
}

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `offer`, `acknowledge` or `verify` with an explicit selection.
#[allow(clippy::too_many_arguments)]
fn select(
    op: &str,
    key: &Path,
    workspace: &Path,
    pool: &str,
    folder: &str,
    absent: Option<&str>,
    peer: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        op.into(),
        "--key-file".into(),
        key.into(),
        "--workspace".into(),
        workspace.into(),
        "--pool".into(),
        pool.into(),
        "--folder".into(),
        folder.into(),
        "--peer-key".into(),
        peer.into(),
    ];
    if let Some(previous) = absent {
        args.extend(["--absent".into(), previous.into()]);
    }
    if op != "verify" {
        args.push("--confirm".into());
    }
    args
}

fn view(key: &Path, folder: &str, absent: Option<&str>, peer: &str, details: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "view".into(),
        "--key-file".into(),
        key.into(),
        "--pool".into(),
        POOL.into(),
        "--folder".into(),
        folder.into(),
        "--peer-key".into(),
        peer.into(),
        "--allow-metadata".into(),
    ];
    if let Some(previous) = absent {
        args.extend(["--absent".into(), previous.into()]);
    }
    if details {
        args.push("--details".into());
    }
    args
}

struct Outcome {
    ok: bool,
    json: Option<Value>,
    class: &'static str,
    stdout_empty: bool,
}

struct Qa {
    cli: PathBuf,
    tool: String,
    temp: PathBuf,
    /// Workspaces, replicas and transition lock files: bytes must not move.
    watched: Vec<PathBuf>,
    /// Key directories: metadata must not move (except on create).
    keys: Vec<PathBuf>,
    /// Local paths and selection names that must never leave in diagnostics,
    /// summaries or signed tokens.
    needles: Vec<String>,
}

impl Qa {
    fn snapshot(&self, roots: &[PathBuf], keys: bool) -> BTreeMap<PathBuf, String> {
        let mut out = BTreeMap::new();
        for root in roots {
            walk(&self.temp, root, keys, &mut out);
        }
        out
    }

    /// One CLI invocation under the currently activated PC profile
    /// (RPOOL_CONFIG_DIR, RCLONE_CONFIG inherited).
    fn call(&self, stage: &str, args: Vec<OsString>, input: &str, keys_may_change: bool) -> Outcome {
        let before = self.snapshot(&self.watched, false);
        let keys_before = self.snapshot(&self.keys, true);
        let mut child = Command::new(&self.cli)
            .arg("--rclone")
            .arg(&self.tool)
            .arg("peer")
            .args(&args)
            .env("RUST_BACKTRACE", "0")
            .env("RUST_LIB_BACKTRACE", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|_| panic!("[{stage}] cannot start the CLI under test"));
        if let Some(mut stdin) = child.stdin.take() {
            // A command that does not read stdin may exit first; ignore EPIPE.
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child
            .wait_with_output()
            .unwrap_or_else(|_| panic!("[{stage}] CLI did not finish"));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        for needle in &self.needles {
            assert!(
                !stderr.contains(needle.as_str()),
                "[{stage}] diagnostics expose a local path or selection name"
            );
        }
        let after = self.snapshot(&self.watched, false);
        assert!(
            before == after,
            "[{stage}] peer command changed workspace/replica state at {:?}",
            first_difference(&before, &after)
        );
        if !keys_may_change {
            let keys_after = self.snapshot(&self.keys, true);
            assert!(
                keys_before == keys_after,
                "[{stage}] peer command changed a key directory"
            );
        }
        let ok = output.status.success();
        let json = if ok {
            Some(
                serde_json::from_str::<Value>(stdout.trim())
                    .unwrap_or_else(|_| panic!("[{stage}] stdout is not one JSON value")),
            )
        } else {
            None
        };
        Outcome {
            ok,
            json,
            class: classify(&stderr),
            stdout_empty: stdout.trim().is_empty(),
        }
    }

    /// Success, one JSON value; summary (without token or rows) has no
    /// local path or selection name.
    fn accepted(&self, stage: &str, args: Vec<OsString>, input: &str) -> Value {
        let out = self.call(stage, args, input, false);
        assert!(out.ok, "[{stage}] expected success, refusal class {}", out.class);
        let json = out.json.unwrap();
        let mut summary = json.clone();
        if let Some(object) = summary.as_object_mut() {
            object.remove("message");
            object.remove("rows");
        }
        let summary = summary.to_string();
        for needle in &self.needles {
            assert!(
                !summary.contains(needle.as_str()),
                "[{stage}] summary exposes a local path or selection name"
            );
        }
        eprintln!("[peer-qa] {stage}: accepted");
        json
    }

    /// Failure with no stdout at all and the expected fixed class.
    fn refused(&self, stage: &str, args: Vec<OsString>, input: &str, class: &str) {
        let out = self.call(stage, args, input, false);
        assert!(!out.ok, "[{stage}] expected refusal, command succeeded");
        assert!(out.stdout_empty, "[{stage}] refusal still wrote to stdout");
        assert!(
            out.class == class,
            "[{stage}] expected refusal class {class}, got {}",
            out.class
        );
        eprintln!("[peer-qa] {stage}: refused ({class})");
    }

    fn create(&self, stage: &str, key: &Path) -> String {
        let args = vec!["create".into(), "--key-file".into(), key.into(), "--confirm".into()];
        let out = self.call(stage, args, "", true);
        assert!(out.ok, "[{stage}] key creation failed, class {}", out.class);
        let public = out.json.unwrap()["public_key"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(hex64(&public), "[{stage}] public key is not 64 lowercase hex");
        eprintln!("[peer-qa] {stage}: accepted");
        public
    }

    fn public(&self, stage: &str, key: &Path) -> String {
        let args = vec!["public".into(), "--key-file".into(), key.into()];
        self.accepted(stage, args, "")["public_key"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// Only commitments travel: the decoded signed payload carries no
    /// selection name or local path.
    fn commitments_only(&self, stage: &str, token: &str, prefix: &str) {
        let body = token
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("[{stage}] wrong token kind"));
        let bytes = data_encoding::BASE64URL_NOPAD
            .decode(body.as_bytes())
            .unwrap_or_else(|_| panic!("[{stage}] token is not canonical base64url"));
        let text = String::from_utf8_lossy(&bytes);
        for needle in &self.needles {
            assert!(
                !text.contains(needle.as_str()),
                "[{stage}] signed token exposes a local path or selection name"
            );
        }
    }
}

/// Fixed peer report fields; values compared without printing them.
fn report(stage: &str, v: &Value, op: &str, public: &str, files: u64, folders: u64) {
    let checks = [
        (v["schema"] == "rpool.peer.v1", "schema"),
        (v["operation"] == op, "operation"),
        (v["public_key"].as_str() == Some(public), "own public key"),
        (v["files"].as_u64() == Some(files), "file count"),
        (v["folders"].as_u64() == Some(folders), "folder count"),
        (v["file_bodies_verified"].as_bool() == Some(false), "file_bodies_verified=false"),
        (v["atomic_move_proven"].as_bool() == Some(false), "atomic_move_proven=false"),
        (v["live_peer_status"] == "unknown", "live_peer_status=unknown"),
        (
            v["signed_metadata_receipt_verified"].as_bool() == Some(op == "verify"),
            "signed_metadata_receipt_verified",
        ),
    ];
    for (ok, what) in checks {
        assert!(ok, "[{stage}] report field mismatch: {what}");
    }
}

fn message(stage: &str, v: &Value, prefix: &str) -> String {
    let token = v["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        token.starts_with(prefix) && token.len() <= 4096 && token.is_ascii(),
        "[{stage}] expected one {prefix} token"
    );
    token
}

fn matched(stage: &str, v: &Value, files: u64, folders: u64, details: bool) {
    let checked = v["checked_at"].as_u64().unwrap_or(0);
    let expires = v["expires_at"].as_u64().unwrap_or(0);
    let checks = [
        (v["schema"] == "rpool.peer.view.v1", "schema"),
        (v["matched"].as_bool() == Some(true), "matched"),
        (v["source"] == "published_metadata", "source"),
        (v["files"].as_u64() == Some(files), "file count"),
        (v["folders"].as_u64() == Some(folders), "folder count"),
        (v["workspace_updated"].as_bool() == Some(false), "workspace_updated=false"),
        (v["receipt_issued"].as_bool() == Some(false), "receipt_issued=false"),
        (v["file_bodies_verified"].as_bool() == Some(false), "file_bodies_verified=false"),
        (checked > 0 && expires > checked && expires - checked <= 3600, "expiry window"),
        (v.get("rows").is_some() == details, "rows only with --details"),
    ];
    for (ok, what) in checks {
        assert!(ok, "[{stage}] view field mismatch: {what}");
    }
}

fn rows(v: &Value) -> Vec<(String, Option<u64>, bool)> {
    let mut out: Vec<_> = v["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some((
                        row["path"].as_str()?.to_owned(),
                        row["size"].as_u64(),
                        row["directory"].as_bool()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

#[test]
#[ignore = "isolated private rclone, run alone"]
fn peer_offer_acknowledge_verify_between_two_clean_workspaces() {
    let dir = root();
    // /var -> /private/var on macOS: the product refuses linked ancestors.
    let temp = dir.path().canonicalize().unwrap();
    let tool = rclone();
    assert!(Path::new(&tool).is_absolute(), "fixture: rclone must be absolute");
    let (a, b) = setup(&temp, &tool);
    let ws_a = temp.join("pc-a").join("workspace");
    let ws_b = temp.join("pc-b").join("workspace");

    // Stage 1. PC-A publishes a folder (files, an empty file, an explicit
    // empty subfolder) under its previous name, then moves it.
    a.activate();
    let drive = open(&tool, &ws_a, "PC-A");
    publish(&drive, &format!("{PREVIOUS}/a.txt"), A_BYTES);
    publish(&drive, &format!("{PREVIOUS}/sub/b.txt"), B_BYTES);
    publish(&drive, &format!("{PREVIOUS}/sub/zero.txt"), b"");
    publish(&drive, &format!("{OTHER}/c.txt"), b"outside the selection\n");
    drive.create_directory(&format!("{PREVIOUS}/empty")).unwrap();
    drive.sync().unwrap();
    pause();
    drive.rename_directory(PREVIOUS, SELECTED).unwrap();
    drive.sync().unwrap();
    pause();
    drop(drive);
    eprintln!("[peer-qa] fixture: PC-A published and moved the folder");

    // Stage 2. PC-B: independent clean workspace, pulls the published state.
    b.activate();
    let drive = open(&tool, &ws_b, "PC-B");
    drive.sync().unwrap();
    {
        let seen = drive.view().unwrap();
        assert!(
            seen.get(format!("{SELECTED}/sub/b.txt").as_str()).is_some()
                && seen.get(format!("{PREVIOUS}/a.txt").as_str()).is_none(),
            "fixture: PC-B did not receive the moved folder"
        );
    }
    drop(drive);
    pause();
    // PC-A catches up with anything PC-B published while opening.
    a.activate();
    let drive = open(&tool, &ws_a, "PC-A");
    drive.sync().unwrap();
    drop(drive);
    settle(&ws_a);
    settle(&ws_b);
    eprintln!("[peer-qa] fixture: two clean stopped workspaces");

    // Stage 3. Device keys, outside both workspaces, created by the CLI.
    let keys_a = temp.join("pc-a").join("peer-key");
    let keys_b = temp.join("pc-b").join("peer-key");
    let keys_c = temp.join("pc-c-peer-key");
    for keys in [&keys_a, &keys_b, &keys_c] {
        private_dir(keys);
    }
    let (key_a, key_b, key_c) = (
        keys_a.join("device.key"),
        keys_b.join("device.key"),
        keys_c.join("device.key"),
    );
    let qa = Qa {
        cli: cli(),
        tool: tool.clone(),
        temp: temp.clone(),
        watched: vec![
            ws_a.clone(),
            ws_b.clone(),
            temp.join("data1"),
            temp.join("data2"),
            transition_lock(&ws_a),
            transition_lock(&ws_b),
        ],
        keys: vec![keys_a.clone(), keys_b.clone(), keys_c.clone()],
        needles: [
            temp.to_str().unwrap(),
            SELECTED,
            PREVIOUS,
            OTHER,
            FRESH,
            "PC-A",
            "PC-B",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    };
    a.activate();
    let pa = qa.create("keys: create PC-A", &key_a);
    b.activate();
    let pb = qa.create("keys: create PC-B", &key_b);
    let pc = qa.create("keys: create unrelated PC-C", &key_c);
    assert!(pa != pb && pa != pc && pb != pc, "keys: identities are not independent");
    a.activate();
    assert!(qa.public("keys: public PC-A", &key_a) == pa, "keys: public PC-A differs");

    // Stage 4. Sender gate refusals and the active-workspace predicates.
    let sel = |op: &str, key: &Path, ws: &Path, folder: &str, absent: Option<&str>, peer: &str| {
        select(op, key, ws, POOL, folder, absent, peer)
    };
    qa.refused(
        "gate: missing folder",
        sel("offer", &key_a, &ws_a, "Missing", None, &pb),
        "",
        PEER_REFUSED,
    );
    qa.refused(
        "gate: previous path still present",
        sel("offer", &key_a, &ws_a, SELECTED, Some(OTHER), &pb),
        "",
        PEER_REFUSED,
    );
    qa.refused(
        "gate: previous path overlaps selection",
        sel("offer", &key_a, &ws_a, SELECTED, Some(format!("{SELECTED}/sub").as_str()), &pb),
        "",
        PEER_REFUSED,
    );
    qa.refused(
        "gate: root selection",
        sel("offer", &key_a, &ws_a, "/", None, &pb),
        "",
        PEER_REFUSED,
    );
    qa.refused(
        "gate: own key as peer",
        sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pa),
        "",
        PEER_REFUSED,
    );
    qa.refused(
        "gate: workspace of another pool",
        select("offer", &key_a, &ws_a, "qa-unrelated-pool", SELECTED, Some(PREVIOUS), &pb),
        "",
        PEER_REFUSED,
    );
    {
        let drive = open(&tool, &ws_a, "PC-A");
        qa.refused(
            "active: drive open on sender",
            sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
            "",
            PEER_REFUSED,
        );
        drop(drive);
    }
    settle(&ws_a);
    {
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .open(transition_lock(&ws_a))
            .unwrap();
        held.try_lock().unwrap();
        qa.refused(
            "active: transition lock held on sender",
            sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
            "",
            PEER_REFUSED,
        );
        drop(held);
    }
    {
        let drive = open(&tool, &ws_a, "PC-A");
        queue(&drive, &format!("{OTHER}/pending.txt"), b"pending change\n");
        drop(drive);
        settle(&ws_a);
        qa.refused(
            "active: pending unpublished change on sender",
            sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
            "",
            PEER_REFUSED,
        );
        let drive = open(&tool, &ws_a, "PC-A");
        drive.sync().unwrap();
        drop(drive);
        pause();
        settle(&ws_a);
    }
    let control = qa.accepted(
        "gate: control offer after the predicates cleared",
        sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        "",
    );
    report("gate: control offer", &control, "offer", &pa, 3, 2);

    // Stage 5. Paired round: offer -> cloud view -> acknowledge -> verify.
    let offer1 = qa.accepted(
        "round1: offer",
        sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        "",
    );
    report("round1: offer", &offer1, "offer", &pa, 3, 2);
    assert!(offer1["observed_unix"].is_null(), "[round1: offer] unexpected observation time");
    let offer1 = message("round1: offer", &offer1, "rpo1_");
    qa.commitments_only("round1: offer", &offer1, "rpo1_");

    b.activate();
    let summary = qa.accepted(
        "round1: cloud matched_view",
        view(&key_b, SELECTED, Some(PREVIOUS), &pa, false),
        &lines(&[&offer1]),
    );
    matched("round1: cloud matched_view", &summary, 3, 2, false);
    let detailed = qa.accepted(
        "round1: cloud matched_view details",
        view(&key_b, SELECTED, Some(PREVIOUS), &pa, true),
        &lines(&[&offer1]),
    );
    matched("round1: cloud matched_view details", &detailed, 3, 2, true);
    let mut expected = vec![
        (format!("{SELECTED}/a.txt"), Some(A_BYTES.len() as u64), false),
        (format!("{SELECTED}/empty"), None, true),
        (format!("{SELECTED}/sub"), None, true),
        (format!("{SELECTED}/sub/b.txt"), Some(B_BYTES.len() as u64), false),
        (format!("{SELECTED}/sub/zero.txt"), Some(0), false),
    ];
    expected.sort();
    assert!(
        rows(&detailed) == expected,
        "[round1: cloud matched_view details] rows differ from the published tree"
    );

    let ack1 = qa.accepted(
        "round1: paired acknowledge",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&offer1]),
    );
    report("round1: acknowledge", &ack1, "acknowledge", &pb, 3, 2);
    let observed1 = ack1["observed_unix"].as_u64();
    assert!(observed1.is_some_and(|t| t > 0), "[round1: acknowledge] no observation time");
    let receipt1 = message("round1: acknowledge", &ack1, "rpa1_");
    qa.commitments_only("round1: acknowledge", &receipt1, "rpa1_");

    a.activate();
    let verified = qa.accepted(
        "round1: verify",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer1, &receipt1]),
    );
    report("round1: verify", &verified, "verify", &pa, 3, 2);
    assert!(verified["message"].is_null(), "[round1: verify] verify emitted a token");
    assert!(
        verified["observed_unix"].as_u64() == observed1,
        "[round1: verify] remote observation time differs from the receipt"
    );

    // Stage 6. Wrong keys, wrong selection, tamper, malformed input, replay.
    b.activate();
    qa.refused(
        "wrong-key: acknowledge pins PC-C as sender",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pc),
        &lines(&[&offer1]),
        PEER_REFUSED,
    );
    qa.refused(
        "wrong-key: PC-C answers an offer addressed to PC-B",
        sel("acknowledge", &key_c, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&offer1]),
        PEER_REFUSED,
    );
    qa.refused(
        "wrong-key: view pins PC-C as sender",
        view(&key_b, SELECTED, Some(PREVIOUS), &pc, false),
        &lines(&[&offer1]),
        VIEW_REFUSED,
    );
    qa.refused(
        "selection: acknowledge another folder",
        sel("acknowledge", &key_b, &ws_b, OTHER, None, &pa),
        &lines(&[&offer1]),
        PEER_REFUSED,
    );
    qa.refused(
        "selection: acknowledge without the previous path",
        sel("acknowledge", &key_b, &ws_b, SELECTED, None, &pa),
        &lines(&[&offer1]),
        PEER_REFUSED,
    );
    qa.refused(
        "selection: view another folder",
        view(&key_b, OTHER, None, &pa, false),
        &lines(&[&offer1]),
        VIEW_REFUSED,
    );
    qa.refused(
        "tamper: acknowledge a modified offer",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&tamper(&offer1)]),
        PEER_REFUSED,
    );
    qa.refused(
        "tamper: view a modified offer",
        view(&key_b, SELECTED, Some(PREVIOUS), &pa, false),
        &lines(&[&tamper(&offer1)]),
        VIEW_REFUSED,
    );
    qa.refused(
        "replay: acknowledge fed a receipt",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&receipt1]),
        PEER_REFUSED,
    );
    qa.refused(
        "input: acknowledge with two lines",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&offer1, &offer1]),
        INPUT_REFUSED,
    );
    a.activate();
    qa.refused(
        "wrong-key: verify pins PC-C as receiver",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pc),
        &lines(&[&offer1, &receipt1]),
        PEER_REFUSED,
    );
    qa.refused(
        "selection: verify without the previous path",
        sel("verify", &key_a, &ws_a, SELECTED, None, &pb),
        &lines(&[&offer1, &receipt1]),
        PEER_REFUSED,
    );
    qa.refused(
        "tamper: verify a modified receipt",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer1, &tamper(&receipt1)]),
        PEER_REFUSED,
    );
    qa.refused(
        "tamper: verify with swapped lines",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&receipt1, &offer1]),
        PEER_REFUSED,
    );
    qa.refused(
        "replay: verify a receipt as its own offer",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&receipt1, &receipt1]),
        PEER_REFUSED,
    );
    qa.refused(
        "input: verify with one line",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer1]),
        INPUT_REFUSED,
    );

    // Stage 7. The tree changes after an offer.
    let offer2 = qa.accepted(
        "changed: offer before the change",
        sel("offer", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        "",
    );
    let offer2 = message("changed: offer", &offer2, "rpo1_");
    let drive = open(&tool, &ws_a, "PC-A");
    publish(&drive, &format!("{SELECTED}/late.txt"), b"late change\n");
    publish(&drive, &format!("{FRESH}/x.txt"), X_BYTES);
    drive.create_directory(&format!("{FRESH}/inbox")).unwrap();
    drive.sync().unwrap();
    pause();
    drop(drive);
    settle(&ws_a);

    b.activate();
    qa.refused(
        "changed: view of the superseded offer",
        view(&key_b, SELECTED, Some(PREVIOUS), &pa, false),
        &lines(&[&offer2]),
        VIEW_REFUSED,
    );
    // PC-B has not pulled: its stopped tree still matches the offer, so the
    // receipt is legitimate evidence of PC-B's own (stale) state.
    let ack2 = qa.accepted(
        "changed: stale receiver still acknowledges its own tree",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&offer2]),
    );
    report("changed: stale acknowledge", &ack2, "acknowledge", &pb, 3, 2);
    let receipt2 = message("changed: stale acknowledge", &ack2, "rpa1_");
    a.activate();
    qa.refused(
        "changed: verify after the sender tree moved",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer2, &receipt2]),
        PEER_REFUSED,
    );
    qa.refused(
        "stale: verify with the receipt of an earlier offer",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer2, &receipt1]),
        PEER_REFUSED,
    );
    qa.refused(
        "stale: verify the completed first round again",
        sel("verify", &key_a, &ws_a, SELECTED, Some(PREVIOUS), &pb),
        &lines(&[&offer1, &receipt1]),
        PEER_REFUSED,
    );

    // Stage 8. A folder the receiver does not have yet, then a second round.
    let offer3 = qa.accepted(
        "round2: offer new folder",
        sel("offer", &key_a, &ws_a, FRESH, None, &pb),
        "",
    );
    report("round2: offer", &offer3, "offer", &pa, 1, 1);
    let offer3 = message("round2: offer", &offer3, "rpo1_");
    b.activate();
    qa.refused(
        "missing: receiver lacks the folder",
        sel("acknowledge", &key_b, &ws_b, FRESH, None, &pa),
        &lines(&[&offer3]),
        PEER_REFUSED,
    );
    let drive = open(&tool, &ws_b, "PC-B");
    drive.sync().unwrap();
    qa.refused(
        "active: drive open on receiver",
        sel("acknowledge", &key_b, &ws_b, FRESH, None, &pa),
        &lines(&[&offer3]),
        PEER_REFUSED,
    );
    drop(drive);
    pause();
    settle(&ws_b);
    qa.refused(
        "changed: receiver tree now differs from the earlier offer",
        sel("acknowledge", &key_b, &ws_b, SELECTED, Some(PREVIOUS), &pa),
        &lines(&[&offer2]),
        PEER_REFUSED,
    );
    let fresh = qa.accepted(
        "round2: cloud matched_view",
        view(&key_b, FRESH, None, &pa, false),
        &lines(&[&offer3]),
    );
    matched("round2: cloud matched_view", &fresh, 1, 1, false);
    let ack3 = qa.accepted(
        "round2: paired acknowledge",
        sel("acknowledge", &key_b, &ws_b, FRESH, None, &pa),
        &lines(&[&offer3]),
    );
    report("round2: acknowledge", &ack3, "acknowledge", &pb, 1, 1);
    let observed3 = ack3["observed_unix"].as_u64();
    let receipt3 = message("round2: acknowledge", &ack3, "rpa1_");
    a.activate();
    let verified = qa.accepted(
        "round2: verify",
        sel("verify", &key_a, &ws_a, FRESH, None, &pb),
        &lines(&[&offer3, &receipt3]),
    );
    report("round2: verify", &verified, "verify", &pa, 1, 1);
    assert!(
        verified["observed_unix"].as_u64() == observed3,
        "[round2: verify] remote observation time differs from the receipt"
    );

    // Keys unchanged by every operation above.
    assert!(qa.public("final: public PC-A", &key_a) == pa, "final: PC-A key changed");
    b.activate();
    assert!(qa.public("final: public PC-B", &key_b) == pb, "final: PC-B key changed");
    drop(dir);
}
