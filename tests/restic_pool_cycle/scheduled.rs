//! Additive R231 scheduled-generation path of `restic_pool_cycle` (`RPOOL_R231_SCHEDULED=YES`).
//!
//! The publisher profile enrols a dedicated live repository (`live/repo`, journal beside it)
//! for `source`, and saves REAL 60-second slots S1 and S2 (same-length, different bytes; S2
//! keeps an empty file and an empty directory). ID1 and ID2 come only from a fully checked
//! snapshot listing after each save. The exact S2 is exported with the product CLI
//! `protection schedule --repo LIVE freeze-preview|freeze --expect-slot --snapshot --to NEW`
//! into the fresh wrapper `repo` (`repo/rpool-frozen-repo-v1` + `repo/frozen.json`). A later
//! S3 must not change it. The unchanged exercise then replicates, recovers and restores S2.
//! Only fixed labels are printed: no ID, approval, ticket, path or child stream.
use super::*;
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

const INTERVAL: u64 = 60;
const MAX_WAIT: Duration = Duration::from_secs(90);
/// Live dedicated repository; its schedule journal is `live/rpool-restic-schedule-v1`.
const LIVE: &str = "live/repo";
/// Fresh, previously nonexistent freeze wrapper (NEW).
const WRAPPER: &str = "repo";
pub(super) const FROZEN: &str = "repo/rpool-frozen-repo-v1";
/// Sender side of the scheduled path: profile, source, frozen bundle, live repo + journal.
pub(super) const SIDE: [&str; 4] = ["publisher", "source", "repo", "live"];
const PREVIEW: &str = "freeze-preview";
const FREEZE: &str = "freeze";
/// `Problem::Busy`: a dedicated scheduled repository is never a pool source.
const BUSY: &str = "Repository locked or changed";

type Tree = BTreeMap<String, Option<Vec<u8>>>;

pub(super) struct Scheduled {
    id1: String,
    id2: String,
    /// Pre-captured plaintext trees of S1, S2, S3.
    expected: [Tree; 3],
    /// Physical file count and bytes of the frozen repository.
    files: u64,
    bytes: u64,
    /// `state` of the wrapper and of `live` (repo + journal) after S3.
    frozen: Files,
    live: Files,
}

fn unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    getrandom::fill(&mut bytes).expect("fixture randomness");
    bytes
}

fn lower_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn object_id(id: &str) -> bool {
    lower_hex(id) && !id.bytes().all(|b| b == b'0')
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v.get(key).and_then(Value::as_u64).context("missing number")
}

/// First non-empty line as JSON.
fn line(bytes: &[u8]) -> Result<Value> {
    let l = bytes
        .split(|b| *b == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|l| !l.is_empty())
        .context("no JSON line")?;
    Ok(serde_json::from_slice(l)?)
}

/// Relative path to None (directory) or exact bytes; nothing else is accepted.
fn tree(root: &Path) -> Result<Tree> {
    fn visit(root: &Path, dir: &Path, out: &mut Tree) -> Result<()> {
        for item in fs::read_dir(dir)? {
            let p = item?.path();
            let m = p.symlink_metadata()?;
            let rel = p.strip_prefix(root)?.to_str().context("name")?.to_owned();
            if m.is_dir() {
                out.insert(rel, None);
                visit(root, &p, out)?;
            } else {
                ensure!(m.is_file(), "only regular files and directories");
                out.insert(rel, Some(fs::read(&p)?));
            }
        }
        Ok(())
    }
    let mut out = Tree::new();
    visit(root, root, &mut out)?;
    Ok(out)
}

/// Physical repository walk. `single`: every file must have exactly one link.
#[derive(Default)]
struct Walk {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
    nodes: BTreeSet<(u64, u64)>,
}

impl Walk {
    fn of(root: &Path, single: bool) -> Result<Self> {
        fn visit(root: &Path, dir: &Path, single: bool, w: &mut Walk) -> Result<()> {
            for item in fs::read_dir(dir)? {
                let p = item?.path();
                let m = p.symlink_metadata()?;
                let rel = p.strip_prefix(root)?.to_str().context("name")?.to_owned();
                if m.is_dir() {
                    w.dirs.insert(rel);
                    visit(root, &p, single, w)?;
                } else {
                    ensure!(m.is_file(), "symbolic link or special file in a repository");
                    ensure!(
                        !single || m.nlink() == 1,
                        "hard link in the frozen repository"
                    );
                    w.nodes.insert((m.dev(), m.ino()));
                    w.files.insert(rel, fs::read(&p)?);
                }
            }
            Ok(())
        }
        let mut w = Walk::default();
        visit(root, root, single, &mut w)?;
        Ok(w)
    }
}

fn populate(src: &Path, alpha: &[u8]) -> Result<()> {
    private(src)?;
    put(&src.join("alpha.bin"), alpha)?;
    put(&src.join("fixed.bin"), random(100_000))?;
    put(&src.join("empty.dat"), b"")?;
    private(&src.join("empty-dir"))?;
    private(&src.join("nested"))?;
    private(&src.join("nested/deep"))?;
    put(&src.join("nested/deep/leaf.txt"), b"stable nested leaf\n")?;
    Ok(())
}

/// Same length as every earlier generation, different bytes from each of them.
fn next_alpha(earlier: &[&[u8]]) -> Vec<u8> {
    loop {
        let b = random(earlier[0].len());
        if earlier.iter().all(|e| *e != b.as_slice()) {
            return b;
        }
    }
}

fn rewrite(src: &Path, alpha: &[u8]) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(src.join("alpha.bin"))?
        .write_all(alpha)?;
    Ok(())
}

/// Plain rpool in the isolated profile (as in restic_schedule_cycle), no `--rclone`.
fn rpool(lab: &Lab, profile: &str) -> Command {
    isolated(&lab.root, Path::new(env!("CARGO_BIN_EXE_rpool")), profile)
}

fn sched(lab: &Lab) -> Command {
    let mut c = rpool(lab, "publisher");
    c.args(["protection", "schedule", "--repo"])
        .arg(lab.root.join(LIVE));
    c
}

fn enrol(lab: &Lab, flags: &[&str]) -> Command {
    let mut c = sched(lab);
    c.arg("enrol")
        .arg("--source")
        .arg(lab.root.join("source"))
        .arg("--executable")
        .arg(&lab.restic)
        .args(["--sha256", &lab.pin, "--password-file"])
        .arg(lab.root.join("password"))
        .args(["--interval-seconds", &INTERVAL.to_string()])
        .args(flags);
    c
}

fn status(out: &[u8]) -> Result<Value> {
    let v = line(out)?;
    ensure!(v["schema"] == "rpool.restic.schedule.v1" && v["interval_seconds"] == INTERVAL);
    Ok(v)
}

/// Read-only human readiness checkpoint of the live job.
fn checkpoint(lab: &Lab) -> Result<Value> {
    let mut c = rpool(lab, "publisher");
    c.args(["protection", "readiness", "schedule", "--repo"])
        .arg(lab.root.join(LIVE));
    let v = line(&run(&mut c, "readiness schedule checkpoint", None)?)?;
    ensure!(
        v["schema"] == "rpool.readiness.v1"
            && v["remote_verified"] == false
            && v["restore_verified"] == false
            && v["evidence"]["kind"] == "schedule",
        "readiness evidence overclaims or has the wrong shape"
    );
    Ok(v["evidence"]["checkpoint"].clone())
}

/// Poll until the real slot is due. The clock is never faked.
fn wait_due(lab: &Lab, slot: u64) -> Result<()> {
    eprintln!(
        "R231 fixture: waiting for a real due slot (max {}s)",
        MAX_WAIT.as_secs()
    );
    let start = Instant::now();
    loop {
        let c = checkpoint(lab)?;
        ensure!(number(&c, "next_due")? == slot, "unexpected next slot");
        if c["due"] == true {
            ensure!(c["phase"] == "ready" && number(&c, "missed_slots")? == 0);
            return Ok(());
        }
        ensure!(start.elapsed() < MAX_WAIT, "slot not due within the limit");
        thread::sleep(Duration::from_secs(1));
    }
}

/// One real scheduled save of exactly `slot`, no missed slot.
fn run_due(lab: &Lab, slot: u64) -> Result<()> {
    let v = status(&run(sched(lab).arg("run-due"), "scheduled run-due", None)?)?;
    let j = &v["journal"];
    ensure!(
        j["phase"] == "ready" && j["last_attempt_slot"] == slot && j["last_saved_slot"] == slot
    );
    ensure!(
        number(j, "next_due")? == slot + INTERVAL && number(j, "missed_slots")? == 0,
        "scheduled slot was not saved on time"
    );
    Ok(())
}

/// Full `check --read-data`, then the exact, distinct snapshot ID set (never `latest`).
fn verified(lab: &Lab, repo: &str) -> Result<BTreeSet<String>> {
    let check = report(
        lab.bridge("publisher", repo, "check").arg("--read-data"),
        "check",
    )?;
    ensure!(check["read_data"] == true);
    let list = report(&mut lab.bridge("publisher", repo, "snapshots"), "snapshots")?;
    let entries = list["entries"].as_array().context("entries")?;
    let mut ids = BTreeSet::new();
    for e in entries {
        let id = e["id"].as_str().context("id")?;
        ensure!(object_id(id), "snapshot ID is not a full restic ID");
        ids.insert(id.to_owned());
    }
    ensure!(ids.len() == entries.len(), "duplicate snapshot IDs");
    Ok(ids)
}

/// Human CLI and assistant alert data agree, are `clear` (or `due` only when the slot is
/// actually due), never promise an automatic retry and never echo a private value.
fn alerts(lab: &Lab, saved: u64, next: u64, secrets: &[Vec<u8>]) -> Result<()> {
    let live = lab.root.join(LIVE);
    let t0 = unix();
    ensure!(
        t0 < next + INTERVAL,
        "alert observation is a full interval late"
    );
    let mut human = rpool(lab, "publisher");
    human
        .args(["protection", "readiness", "alerts", "--repo"])
        .arg(&live);
    let (ok, out, err) = observe(&mut human, "readiness alerts (human)")?;
    ensure!(ok && !leaks(&[&out, &err], secrets));
    let h = line(&out)?;
    let mut ai = rpool(lab, "publisher");
    ai.args(["assistant", "protection", "alerts", "--repo"])
        .arg(&live);
    let (ok, out, err) = observe(&mut ai, "readiness alerts (assistant)")?;
    ensure!(ok && !leaks(&[&out, &err], secrets));
    let envelope = line(&out)?;
    ensure!(
        envelope["schema"] == "rpool.assistant.v1"
            && envelope["operation"] == "protection.alerts"
            && envelope["outcome"] == "ok"
            && envelope["exit_code"] == 0,
        "unexpected assistant envelope"
    );
    let a = envelope["data"].clone();
    let t1 = unix();
    for v in [&h, &a] {
        ensure!(v["schema"] == "rpool.schedule.alerts.v1");
        ensure!(
            v["automatic_retry"] == false
                && v["remote_verified"] == false
                && v["restore_verified"] == false
        );
        ensure!(v["phase"] == "ready" && v["clock"] == "current");
        ensure!(v["last_saved_slot"] == saved && v["next_due"] == next);
        ensure!(v["missed_slots"] == 0 && v["unrecorded_missed_slots"] == 0);
        match v["kind"].as_str() {
            Some("clear") => {
                ensure!(
                    t0 < next
                        && v["due"] == false
                        && v["severity"] == "none"
                        && v["action"] == "none",
                    "clear alert while the slot was due"
                );
            }
            Some("due") => {
                ensure!(
                    t1 >= next && v["due"] == true && v["severity"] == "info",
                    "due alert before the slot"
                );
            }
            _ => anyhow::bail!("unexpected alert kind"),
        }
    }
    let strip = |v: &Value| -> Result<_> {
        let mut m = v.as_object().context("alert object")?.clone();
        for k in ["kind", "severity", "action", "due"] {
            m.remove(k);
        }
        Ok(m)
    };
    ensure!(
        strip(&h)? == strip(&a)?,
        "human and assistant alerts disagree"
    );
    Ok(())
}

/// Exactly one JSON line with exactly the contract fields; the approval only in a preview.
fn receipt(out: &[u8], op: &str, slot: u64) -> Result<Value> {
    ensure!(out.len() < 4096 && out.ends_with(b"\n"));
    ensure!(out.iter().filter(|&&b| b == b'\n').count() == 1);
    let v: Value = serde_json::from_slice(out)?;
    let mut keys: Vec<&str> = v
        .as_object()
        .context("receipt")?
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut want = vec![
        "bytes",
        "files",
        "operation",
        "remote_verified",
        "restore_verified",
        "schema",
        "slot",
        "snapshots",
    ];
    if op == PREVIEW {
        want.push("approval");
    }
    want.sort_unstable();
    ensure!(keys == want, "freeze receipt has unexpected fields");
    let operation = if op == PREVIEW { PREVIEW } else { "frozen" };
    ensure!(
        v["schema"] == "rpool.restic.freeze.v1"
            && v["operation"] == operation
            && v["slot"] == slot
            && v["snapshots"] == 2
    );
    ensure!(v["remote_verified"] == false && v["restore_verified"] == false);
    ensure!(
        v["files"].as_u64().is_some_and(|n| n > 0) && v["bytes"].as_u64().is_some_and(|n| n > 0)
    );
    if op == PREVIEW {
        ensure!(lower_hex(v["approval"].as_str().context("approval")?));
    }
    Ok(v)
}

/// Exported layout, privacy, link freedom and byte equality with the live repository.
fn exported(root: &Path) -> Result<(u64, u64)> {
    let new = root.join(WRAPPER);
    let mut names = BTreeSet::new();
    for e in fs::read_dir(&new)? {
        names.insert(e?.file_name().to_str().context("name")?.to_owned());
    }
    ensure!(
        names == BTreeSet::from(["frozen.json".to_owned(), "rpool-frozen-repo-v1".to_owned()]),
        "unexpected frozen wrapper entries"
    );
    let uid = unsafe { libc::geteuid() };
    for p in [new.clone(), root.join(FROZEN), new.join("frozen.json")] {
        let m = p.symlink_metadata()?;
        ensure!(
            !m.is_symlink() && m.uid() == uid && m.mode() & 0o077 == 0,
            "frozen output is not private"
        );
    }
    let manifest = new.join("frozen.json").symlink_metadata()?;
    ensure!(manifest.is_file() && manifest.nlink() == 1);
    let doc: Value = serde_json::from_slice(&fs::read(new.join("frozen.json"))?)?;
    ensure!(doc.is_object());
    let live = Walk::of(&root.join(LIVE), false)?;
    let copy = Walk::of(&root.join(FROZEN), true)?;
    ensure!(
        copy.files == live.files,
        "frozen bytes differ from the live repository"
    );
    ensure!(
        copy.dirs.is_subset(&live.dirs),
        "frozen repository has extra directories"
    );
    ensure!(
        copy.nodes.is_disjoint(&live.nodes),
        "frozen repository shares an inode with live"
    );
    let files = copy.files.len() as u64;
    let bytes: u64 = copy.files.values().map(|v| v.len() as u64).sum();
    Ok((files, bytes))
}

fn freeze(
    lab: &Lab,
    (slot1, slot2): (u64, u64),
    (id1, id2): (&str, &str),
    secrets: &mut Vec<Vec<u8>>,
) -> Result<(u64, u64)> {
    let root = &lab.root;
    let new = root.join(WRAPPER);
    let live = root.join("live");
    ensure!(gone(&new)?, "freeze wrapper must not exist yet");
    // Overlapping (inside the dedicated parent or the live repository, or the live parent
    // itself) and occupied (existing directory or file) outputs.
    let fresh = [root.join("live/frozen"), root.join("live/repo/frozen")];
    let occupied = root.join("occupied-dir");
    let occupied_file = root.join("occupied-file");
    private(&occupied)?;
    put(&occupied_file, b"occupied")?;
    let mut blocked: Vec<PathBuf> = fresh.to_vec();
    blocked.extend([live.clone(), occupied.clone(), occupied_file.clone()]);
    let before = state(&live)?;
    let untouched = || -> Result<()> {
        ensure!(gone(&new)?, "a refused freeze created the output");
        ensure!(
            state(&live)? == before,
            "a freeze request changed the live job"
        );
        for p in &fresh {
            ensure!(gone(p)?, "a refused freeze wrote into the live job");
        }
        ensure!(fs::read_dir(&occupied)?.next().is_none());
        ensure!(fs::read(&occupied_file)? == b"occupied");
        Ok(())
    };
    let cmd = |op: &str, slot: u64, id: &str, to: &Path, confirm: Option<&str>| {
        let mut c = sched(lab);
        c.arg(op)
            .args(["--expect-slot", &slot.to_string(), "--snapshot", id, "--to"])
            .arg(to);
        if let Some(a) = confirm {
            c.args(["--confirm", a]);
        }
        c
    };
    let refuse = |mut c: Command, step: &'static str, secrets: &[Vec<u8>]| -> Result<()> {
        let (ok, out, err) = observe(&mut c, step)?;
        ensure!(!ok, "freeze request was not refused");
        ensure!(!String::from_utf8_lossy(&out).contains("rpool.restic.freeze.v1"));
        ensure!(!leaks(&[&out, &err], secrets));
        Ok(())
    };
    let late = slot2 + INTERVAL;
    let wrong: [(u64, &str, &'static str); 3] = [
        (slot1, id2, "freeze-preview: wrong slot"),
        (late, id2, "freeze-preview: unsaved slot"),
        (slot2, id1, "freeze-preview: wrong snapshot"),
    ];
    for (slot, id, step) in wrong {
        refuse(cmd(PREVIEW, slot, id, &new, None), step, secrets)?;
        untouched()?;
    }
    for to in &blocked {
        refuse(
            cmd(PREVIEW, slot2, id2, to, None),
            "freeze-preview: overlapping or occupied output",
            secrets,
        )?;
        untouched()?;
    }
    let (ok, out, err) = observe(&mut cmd(PREVIEW, slot2, id2, &new, None), "freeze-preview")?;
    ensure!(ok && !leaks(&[&out, &err], secrets));
    let preview = receipt(&out, PREVIEW, slot2)?;
    untouched()?;
    let approval = preview["approval"].as_str().context("approval")?.to_owned();
    let mut bad = approval.clone();
    let last = bad.pop().context("approval")?;
    bad.push(if last == '0' { '1' } else { '0' });
    secrets.push(approval.clone().into_bytes());
    secrets.push(bad.clone().into_bytes());
    refuse(
        cmd(FREEZE, slot2, id2, &new, None),
        "freeze: missing confirmation",
        secrets,
    )?;
    untouched()?;
    refuse(
        cmd(FREEZE, slot2, id2, &new, Some(&bad)),
        "freeze: wrong confirmation",
        secrets,
    )?;
    untouched()?;
    let wrong: [(u64, &str, &'static str); 3] = [
        (slot1, id2, "freeze: wrong slot"),
        (late, id2, "freeze: unsaved slot"),
        (slot2, id1, "freeze: wrong snapshot"),
    ];
    for (slot, id, step) in wrong {
        refuse(cmd(FREEZE, slot, id, &new, Some(&approval)), step, secrets)?;
        untouched()?;
    }
    for to in &blocked {
        refuse(
            cmd(FREEZE, slot2, id2, to, Some(&approval)),
            "freeze: overlapping or occupied output",
            secrets,
        )?;
        untouched()?;
    }
    let (ok, out, err) = observe(
        &mut cmd(FREEZE, slot2, id2, &new, Some(&approval)),
        "freeze",
    )?;
    ensure!(ok && !leaks(&[&out, &err], secrets));
    let frozen = receipt(&out, FREEZE, slot2)?;
    for k in ["slot", "snapshots", "files", "bytes"] {
        ensure!(
            frozen[k] == preview[k],
            "freeze receipt differs from its preview"
        );
    }
    ensure!(
        state(&live)? == before,
        "freeze changed the live repository or journal"
    );
    let (files, bytes) = exported(root)?;
    ensure!(
        frozen["files"] == files && frozen["bytes"] == bytes,
        "freeze counts differ"
    );
    let sealed = state(&new)?;
    refuse(
        cmd(FREEZE, slot2, id2, &new, Some(&approval)),
        "freeze: occupied output (replay)",
        secrets,
    )?;
    ensure!(state(&new)? == sealed && state(&live)? == before);
    let both = BTreeSet::from([id1.to_owned(), id2.to_owned()]);
    ensure!(
        verified(lab, FROZEN)? == both,
        "frozen repository is not exactly S1 and S2"
    );
    ensure!(state(&new)? == sealed && state(&live)? == before);
    Ok((files, bytes))
}

/// Everything before the loopback server: S1, S2, freeze of S2, S3.
pub(super) fn prepare(lab: &Lab) -> Result<Scheduled> {
    let root = &lab.root;
    for name in ["live", "source", WRAPPER] {
        ensure!(gone(&root.join(name))?);
    }
    let native = || isolated(root, &lab.restic, "publisher");
    let version: Value =
        serde_json::from_slice(&run(native().args(["--json", "version"]), "version", None)?)?;
    ensure!(version["message_type"] == "version" && version["version"] == "0.20.0");
    put(&root.join("password"), secret())?;
    private(&root.join("live"))?;
    private(&root.join(LIVE))?;
    run(
        native()
            .args(["--no-cache", "--repo"])
            .arg(root.join(LIVE))
            .arg("--password-file")
            .arg(root.join("password"))
            .arg("init"),
        "restic init live repository",
        None,
    )?;
    let source = root.join("source");
    let a1 = random(4099);
    populate(&source, &a1)?;
    let e1 = tree(&source)?;
    let journal = root.join("live/rpool-restic-schedule-v1");
    let (ok, _, _) = observe(&mut enrol(lab, &[]), "enrol without consent")?;
    ensure!(!ok && gone(&journal)?, "enrolment without consent");
    let flags = ["--confirm-dedicated", "--allow-unattended-backup"];
    let st = status(&run(&mut enrol(lab, &flags), "enrol live job", None)?)?;
    let slot1 = number(&st["journal"], "next_due")?;
    ensure!(slot1 == number(&st["journal"], "enrolled_at")? + INTERVAL);
    ensure!(
        verified(lab, LIVE)?.is_empty(),
        "enrolment saved a snapshot"
    );

    // ---- S1 ----
    wait_due(lab, slot1)?;
    run_due(lab, slot1)?;
    let ids = verified(lab, LIVE)?;
    ensure!(ids.len() == 1, "S1 did not create exactly one snapshot");
    let id1 = ids.into_iter().next().context("ID1")?;

    // ---- S2: same length, different bytes; empty file and directory kept ----
    let a2 = next_alpha(&[&a1]);
    rewrite(&source, &a2)?;
    let e2 = tree(&source)?;
    ensure!(e2 != e1 && e2.keys().eq(e1.keys()));
    ensure!(e2["empty.dat"] == Some(Vec::new()) && e2["empty-dir"].is_none());
    let slot2 = slot1 + INTERVAL;
    wait_due(lab, slot2)?;
    run_due(lab, slot2)?;
    let ids = verified(lab, LIVE)?;
    ensure!(
        ids.len() == 2 && ids.contains(&id1),
        "S2 did not add exactly one snapshot"
    );
    let id2 = ids.into_iter().find(|i| *i != id1).context("ID2")?;

    let mut secrets: Vec<Vec<u8>> = vec![
        root.as_os_str().as_encoded_bytes().to_vec(),
        id1.clone().into_bytes(),
        id2.clone().into_bytes(),
        fs::read(root.join("password"))?.trim_ascii().to_vec(),
    ];
    let slot3 = slot2 + INTERVAL;
    alerts(lab, slot2, slot3, &secrets)?;
    let (files, bytes) = freeze(lab, (slot1, slot2), (&id1, &id2), &mut secrets)?;
    alerts(lab, slot2, slot3, &secrets)?;
    let frozen = state(&root.join(WRAPPER))?;

    // ---- S3: a real later generation; the frozen bundle must not follow it ----
    let a3 = next_alpha(&[&a1, &a2]);
    rewrite(&source, &a3)?;
    let e3 = tree(&source)?;
    ensure!(e3 != e1 && e3 != e2);
    wait_due(lab, slot3)?;
    run_due(lab, slot3)?;
    let ids = verified(lab, LIVE)?;
    ensure!(ids.len() == 3 && ids.contains(&id1) && ids.contains(&id2));
    let id3 = ids
        .into_iter()
        .find(|i| *i != id1 && *i != id2)
        .context("ID3")?;
    secrets.push(id3.into_bytes());
    alerts(lab, slot3, slot3 + INTERVAL, &secrets)?;
    ensure!(
        state(&root.join(WRAPPER))? == frozen,
        "S3 changed the frozen bundle"
    );
    let both = BTreeSet::from([id1.clone(), id2.clone()]);
    ensure!(
        verified(lab, FROZEN)? == both,
        "frozen repository is not exactly S1 and S2"
    );
    ensure!(state(&root.join(WRAPPER))? == frozen);
    let live = state(&root.join("live"))?;
    eprintln!("R231 fixture: S1, S2 saved; S2 frozen exactly; S3 saved without changing it");
    Ok(Scheduled {
        id1,
        id2,
        expected: [e1, e2, e3],
        files,
        bytes,
        frozen,
        live,
    })
}

impl Scheduled {
    pub(super) fn id2(&self) -> &str {
        &self.id2
    }

    /// Exactly the two original snapshots S1 and S2 (not S3) in the replicated repository.
    pub(super) fn original(&self, entries: &Value) -> Result<()> {
        let entries = entries.as_array().context("entries")?;
        let ids: BTreeSet<_> = entries.iter().filter_map(|e| e["id"].as_str()).collect();
        ensure!(
            entries.len() == 2 && ids == BTreeSet::from([self.id1.as_str(), self.id2.as_str()])
        );
        Ok(())
    }

    /// Neither the live dedicated repository nor a non-frozen snapshot of the frozen
    /// repository can be planned. Nothing reaches the server or any local state.
    pub(super) fn reject_plans(&self, lab: &Lab) -> Result<()> {
        let root = &lab.root;
        let plan = |repo: &str, id: &str| {
            let mut c = lab.bridge("publisher", repo, "pool-plan");
            c.args(["--pool", "Synthetic", "--sftp-routes"])
                .arg(root.join("routes.json"))
                .args(["--snapshot", id]);
            c
        };
        let quiet = || -> Result<_> {
            Ok((
                fs::read(root.join("wire"))?,
                fs::read(root.join("index-reads"))?,
                files(&root.join("replicas"))?,
                files(&root.join("oracle"))?,
                state(&root.join("live"))?,
                state(&root.join(WRAPPER))?,
                gone(&root.join("plan.json"))?,
            ))
        };
        let before = quiet()?;
        ensure!(
            before.0.is_empty()
                && before.1.is_empty()
                && before.2.is_empty()
                && before.3.is_empty()
        );
        ensure!(before.4 == self.live && before.5 == self.frozen && before.6);
        run(
            &mut plan(LIVE, &self.id2),
            "pool-plan of the live scheduled repository",
            Some(BUSY),
        )?;
        ensure!(quiet()? == before);
        let secrets: Vec<Vec<u8>> = vec![
            root.as_os_str().as_encoded_bytes().to_vec(),
            self.id1.clone().into_bytes(),
            self.id2.clone().into_bytes(),
        ];
        let (ok, out, err) = observe(
            &mut plan(FROZEN, &self.id1),
            "pool-plan of the non-frozen ID1",
        )?;
        ensure!(!ok && out.is_empty() && !leaks(&[&out, &err], &secrets));
        ensure!(quiet()? == before, "a refused plan wrote somewhere");
        Ok(())
    }

    /// The plan is over the exact frozen physical repository.
    pub(super) fn plan(&self, plan: &Value) -> Result<()> {
        ensure!(plan["snapshot"] == self.id2.as_str() && plan["snapshots"] == 2);
        ensure!(plan["files"] == self.files && plan["bytes"] == self.bytes);
        Ok(())
    }

    /// Full plaintext byte tree of S2 under its absolute source prefix; not S1 or S3.
    pub(super) fn restored(&self, root: &Path, r: &Value) -> Result<()> {
        let [e1, e2, e3] = &self.expected;
        let files = e2.values().flatten().count() as u64;
        let bytes: u64 = e2.values().flatten().map(|v| v.len() as u64).sum();
        ensure!(r["snapshot"] == self.id2.as_str());
        ensure!(
            r["files"] == files && r["bytes"] == bytes,
            "restore counts differ from S2"
        );
        let source = root.join("source");
        let rel = source.strip_prefix("/")?;
        let plain = root.join("plaintext");
        let got = tree(&plain.join(rel))?;
        ensure!(got == *e2, "restored bytes or layout differ from S2");
        ensure!(got != *e1 && got != *e3);
        for (name, value) in tree(&plain)? {
            let p = Path::new(&name);
            ensure!(
                p.starts_with(rel) || (value.is_none() && rel.starts_with(p)),
                "restore wrote outside the source prefix"
            );
        }
        Ok(())
    }

    /// The sender phase never changed the frozen bundle or the live job.
    pub(super) fn after(&self, root: &Path) -> Result<()> {
        ensure!(
            state(&root.join(WRAPPER))? == self.frozen,
            "frozen bundle changed"
        );
        ensure!(state(&root.join("live"))? == self.live, "live job changed");
        Ok(())
    }
}

/// Offline contract of the scheduled clean-receiver side (own tempdir, no tools).
#[test]
fn scheduled_side_is_unreachable_then_restored_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in SIDE {
        private(&root.join(name)).unwrap();
        put(&root.join(name).join("marker"), name).unwrap();
    }
    let mut clean = Clean::begin_with(&root, true, &SIDE).unwrap();
    assert!(SIDE.iter().all(|n| gone(&root.join(n)).unwrap()));
    clean.still_clean(&root).unwrap();
    clean.finish(&root).unwrap();
    assert!(SIDE.iter().all(|n| root.join(n).join("marker").is_file()));
    // A recreated original name is never clobbered.
    let mut clean = Clean::begin_with(&root, true, &SIDE).unwrap();
    private(&root.join("live")).unwrap();
    assert!(clean.still_clean(&root).is_err() && clean.finish(&root).is_err());
}
