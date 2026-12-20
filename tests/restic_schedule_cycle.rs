//! Disposable, mount-free, network-free R5/R231 qualification of the opt-in local restic
//! scheduler, its read-only readiness evidence (human CLI and assistant) and normal local restore.
//!
//! Explicitly run only `restic_schedule_cycle`:
//!   RPOOL_R231_DISPOSABLE=YES RPOOL_R4_SCRATCH=/private/tmp/<private-0700-dir> \
//!   RPOOL_R4_RESTIC=/abs/physical/restic RPOOL_R4_RESTIC_SHA256=<independently pinned hex> \
//!   cargo test --features restic-scheduled,restic-readiness,strict-sftp-candidate \
//!     --test restic_schedule_cycle -- --ignored --exact restic_schedule_cycle --nocapture
//! Optional `RPOOL_R231_BIN`: absolute physical rpool binary built with the same features
//! (default: CARGO_BIN_EXE_rpool). Takes roughly 2.5-4 minutes: two REAL 60-second slots.
//! Evidence stays private: the retained r231-* directory holds synthetic passwords, paths and
//! plaintext. Only fixed step labels are printed; no IDs, paths, stdout or stderr are echoed.
//! Nothing is deleted, no network or OS service is used, and every child gets env_clear.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const INTERVAL: u64 = 60;
const MAX_WAIT: Duration = Duration::from_secs(90);
const JOURNAL: &str = "rpool-restic-schedule-v1";

fn private(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

fn put(path: &Path, data: impl AsRef<[u8]>) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(data.as_ref())
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    getrandom::fill(&mut bytes).expect("fixture randomness");
    bytes
}

fn secret() -> String {
    format!("{}\n", data_encoding::HEXLOWER.encode(&random(32)))
}

fn unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn var(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("{name} is required"))
}

fn physical(path: &Path) -> Result<()> {
    ensure!(path.is_absolute() && path.canonicalize()?.as_os_str() == path.as_os_str());
    for part in path.ancestors() {
        let m = part.symlink_metadata()?;
        ensure!(!m.is_symlink() && (m.uid() == 0 || m.uid() == unsafe { libc::geteuid() }));
        ensure!(m.mode() & 0o022 == 0 || (m.is_dir() && m.mode() & 0o1000 != 0));
    }
    Ok(())
}

fn executable(path: &Path) -> Result<()> {
    physical(path)?;
    let m = path.metadata()?;
    ensure!(m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o6000 == 0);
    Ok(())
}

fn pinned(name: &str) -> Result<(PathBuf, String)> {
    let path = PathBuf::from(var(name)?);
    executable(&path)?;
    let pin = var(&format!("{name}_SHA256"))?.to_ascii_lowercase();
    ensure!(pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()));
    let mut hash = Sha256::new();
    io::copy(&mut File::open(&path)?, &mut hash)?;
    ensure!(format!("{:x}", hash.finalize()) == pin, "restic digest differs from the independent pin");
    Ok((path, pin))
}

fn object_id(id: &str) -> bool {
    id.len() == 64
        && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && !id.bytes().all(|b| b == b'0')
}

fn profile(root: &Path, name: &str) -> Result<()> {
    let dir = root.join(name);
    private(&dir)?;
    for leaf in ["home", "tmp", "xdg", "cache", "data", "state"] {
        private(&dir.join(leaf))?;
    }
    Ok(())
}

/// A fresh, fully isolated process environment; nothing is inherited.
fn isolated(root: &Path, bin: &Path, profile: &str) -> Command {
    let base = root.join(profile);
    let mut c = Command::new(bin);
    c.env_clear()
        .current_dir(root)
        .stdin(Stdio::null())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LC_ALL", "C")
        .env("HOME", base.join("home"))
        .env("RPOOL_CONFIG_DIR", &base)
        .env("XDG_CONFIG_HOME", base.join("xdg"))
        .env("XDG_CACHE_HOME", base.join("cache"))
        .env("XDG_DATA_HOME", base.join("data"))
        .env("XDG_STATE_HOME", base.join("state"))
        .env("RCLONE_CONFIG", root.join("rclone.conf"));
    for key in ["TMPDIR", "TMP", "TEMP"] {
        c.env(key, base.join("tmp"));
    }
    c
}

struct Out {
    ok: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

/// Fixed-label execution; the streams are returned to the caller and never printed.
fn run(c: &mut Command, step: &str) -> Result<Out> {
    eprintln!("R231 fixture: {step}");
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut so = child.stdout.take().context("stdout pipe")?;
    let mut se = child.stderr.take().context("stderr pipe")?;
    let out = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.read_to_end(&mut v);
        v
    });
    let err = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = se.read_to_end(&mut v);
        v
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > Duration::from_secs(300) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{step}: deadline exceeded");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let stdout = out.join().map_err(|_| anyhow::anyhow!("stdout reader"))?;
    let stderr = err.join().map_err(|_| anyhow::anyhow!("stderr reader"))?;
    Ok(Out {
        ok: status.success(),
        code: status.code(),
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn ok(c: &mut Command, step: &str) -> Result<Vec<u8>> {
    let o = run(c, step)?;
    ensure!(o.ok, "{step}: command failed (exit {:?})", o.code);
    Ok(o.stdout)
}

fn refused(c: &mut Command, step: &str) -> Result<Out> {
    let o = run(c, step)?;
    ensure!(!o.ok, "{step}: command was not refused");
    Ok(o)
}

/// First non-empty line only; every protocol here is one JSON object per line.
fn json_line(bytes: &[u8]) -> Result<Value> {
    let line = bytes
        .split(|b| *b == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|l| !l.is_empty())
        .context("no JSON line")?;
    Ok(serde_json::from_slice(line)?)
}

/// Assistant success envelope, returning only its data.
fn ai_data(out: &[u8], operation: &str) -> Result<Value> {
    let v = json_line(out)?;
    ensure!(
        v["schema"] == "rpool.assistant.v1"
            && v["operation"] == operation
            && v["outcome"] == "ok"
            && v["exit_code"] == 0,
        "unexpected assistant envelope"
    );
    Ok(v["data"].clone())
}

/// Assistant refusal: non-zero exit and a typed non-ok envelope.
fn ai_refused(o: &Out, code: Option<&str>) -> Result<()> {
    ensure!(!o.ok, "assistant request was not refused");
    let v = json_line(&o.stdout)?;
    ensure!(
        v["schema"] == "rpool.assistant.v1"
            && v["outcome"] != "ok"
            && v["exit_code"].as_u64().is_some_and(|n| n != 0),
        "assistant refusal is not a typed non-ok envelope"
    );
    if let Some(code) = code {
        ensure!(v["code"] == code, "unexpected assistant refusal code");
    }
    Ok(())
}

fn nullable(v: &Value, key: &str) -> Result<Option<u64>> {
    match v.get(key) {
        Some(Value::Null) => Ok(None),
        Some(x) => Ok(Some(x.as_u64().context("slot is not an integer")?)),
        None => bail!("missing field"),
    }
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v.get(key).and_then(Value::as_u64).context("missing number")
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Relative path to None (directory) or the exact bytes of a regular file.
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

struct Job {
    dir: PathBuf,
    repo: PathBuf,
    source: PathBuf,
}

impl Job {
    fn journal(&self) -> PathBuf {
        self.dir.join(JOURNAL)
    }

    /// Policy and state exactly as persisted. Never printed.
    fn bytes(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let d = self.journal();
        Ok((fs::read(d.join("policy"))?, fs::read(d.join("state"))?))
    }
}

struct Lab {
    root: PathBuf,
    rpool: PathBuf,
    restic: PathBuf,
    pin: String,
    password: PathBuf,
}

impl Lab {
    fn base(&self, profile: &str) -> Command {
        isolated(&self.root, &self.rpool, profile)
    }

    /// Normal manual operation (or the read-only assistant projection of it).
    fn manual(&self, profile: &str, repo: &Path, assistant: bool) -> Command {
        let mut c = self.base(profile);
        if assistant {
            c.arg("assistant");
        }
        c.args(["protection", "restic", "--executable"])
            .arg(&self.restic)
            .args(["--sha256", &self.pin, "--password-file"])
            .arg(&self.password)
            .arg("--repo")
            .arg(repo)
            .arg("--confirm-idle");
        c
    }

    fn sched(&self, profile: &str, repo: &Path) -> Command {
        let mut c = self.base(profile);
        c.args(["protection", "schedule", "--repo"]).arg(repo);
        c
    }

    fn enrol(&self, job: &Job, flags: &[&str]) -> Command {
        let mut c = self.sched("sched", &job.repo);
        c.arg("enrol")
            .arg("--source")
            .arg(&job.source)
            .arg("--executable")
            .arg(&self.restic)
            .args(["--sha256", &self.pin, "--password-file"])
            .arg(&self.password)
            .args(["--interval-seconds", &INTERVAL.to_string()])
            .args(flags);
        c
    }

    fn readiness(&self, profile: &str, repo: &Path, assistant: bool) -> Command {
        let mut c = self.base(profile);
        if assistant {
            c.args(["assistant", "protection", "schedule", "--repo"]);
        } else {
            c.args(["protection", "readiness", "schedule", "--repo"]);
        }
        c.arg(repo);
        c
    }

    /// Validated read-only checkpoint from the human CLI or the assistant.
    fn checkpoint(&self, profile: &str, repo: &Path, assistant: bool) -> Result<Value> {
        let label = if assistant { "readiness status (assistant)" } else { "readiness status (human)" };
        let out = ok(&mut self.readiness(profile, repo, assistant), label)?;
        let v = if assistant {
            ai_data(&out, "protection.schedule")?
        } else {
            json_line(&out)?
        };
        ensure!(
            v["schema"] == "rpool.readiness.v1"
                && v["remote_verified"] == false
                && v["restore_verified"] == false
                && v["evidence"]["kind"] == "schedule",
            "readiness evidence overclaims or has the wrong shape"
        );
        Ok(v["evidence"]["checkpoint"].clone())
    }

    /// Both readiness surfaces must agree on everything except the live clock projection.
    fn both(&self, repo: &Path) -> Result<Value> {
        let human = self.checkpoint("sched", repo, false)?;
        let ai = self.checkpoint("sched", repo, true)?;
        let strip = |v: &Value| -> Result<_> {
            let mut m = v.as_object().context("checkpoint object")?.clone();
            m.remove("due");
            m.remove("unrecorded_missed_slots");
            Ok(m)
        };
        ensure!(strip(&human)? == strip(&ai)?, "human and assistant readiness disagree");
        ensure!(human["interval_seconds"] == INTERVAL && human["clock"] == "current");
        Ok(human)
    }

    /// Every readiness surface must refuse (no journal, wrong profile, ...).
    fn readiness_refused(&self, profile: &str, repo: &Path, why: &str) -> Result<()> {
        let human = refused(&mut self.readiness(profile, repo, false), why)?;
        ensure!(human.stdout.is_empty(), "{why}: human surface printed evidence");
        let ai = refused(&mut self.readiness(profile, repo, true), why)?;
        ai_refused(&ai, Some("schedule_unavailable"))
    }

    /// Exact, distinct, newest-first snapshot IDs as seen by a normal read-only listing.
    fn ids(&self, profile: &str, repo: &Path, assistant: bool) -> Result<Vec<String>> {
        let out = ok(&mut self.manual(profile, repo, assistant).arg("snapshots"), "list snapshot IDs")?;
        let v = if assistant {
            ai_data(&out, "protection.restic.snapshots")?
        } else {
            json_line(&out)?
        };
        ensure!(v["operation"] == "snapshots" && v["version"] == "0.20.0");
        let mut ids = Vec::new();
        for entry in v["entries"].as_array().context("entries")? {
            let id = entry["id"].as_str().context("id")?;
            ensure!(object_id(id), "snapshot ID is not a full restic ID");
            ids.push(id.to_owned());
        }
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        ensure!(sorted.len() == ids.len(), "duplicate snapshot IDs");
        Ok(ids)
    }

    /// Poll the human readiness surface until a real slot is due (never fakes the clock).
    fn wait_due(&self, repo: &Path, label: &str) -> Result<Value> {
        eprintln!("R231 fixture: waiting for a real due slot ({label}, max {}s)", MAX_WAIT.as_secs());
        let start = Instant::now();
        loop {
            let c = self.checkpoint("sched", repo, false)?;
            if c["due"] == true {
                return Ok(c);
            }
            ensure!(start.elapsed() < MAX_WAIT, "{label}: slot not due within the limit");
            thread::sleep(Duration::from_secs(1));
        }
    }
}

fn scheduler_status(out: &[u8]) -> Result<Value> {
    let v = json_line(out)?;
    ensure!(v["schema"] == "rpool.restic.schedule.v1" && v["interval_seconds"] == INTERVAL);
    Ok(v)
}

/// Compare one slot-bearing journal view against the exact expected progress.
fn expect(
    status: &Value,
    phase: &str,
    attempt: Option<u64>,
    saved: Option<u64>,
    next_due: u64,
    missed: u64,
    step: &str,
) -> Result<()> {
    let j = &status["journal"];
    ensure!(j["phase"] == phase, "{step}: unexpected phase");
    ensure!(nullable(j, "last_attempt_slot")? == attempt, "{step}: unexpected last attempt slot");
    ensure!(nullable(j, "last_saved_slot")? == saved, "{step}: unexpected last saved slot");
    ensure!(number(j, "next_due")? == next_due, "{step}: unexpected next slot");
    ensure!(number(j, "missed_slots")? == missed, "{step}: unexpected missed slots");
    Ok(())
}

fn populate(src: &Path, alpha: &[u8], fixed: &[u8]) -> Result<()> {
    private(src)?;
    put(&src.join("alpha.bin"), alpha)?;
    put(&src.join("fixed.bin"), fixed)?;
    put(&src.join("empty.dat"), b"")?;
    private(&src.join("empty-dir"))?;
    private(&src.join("nested"))?;
    private(&src.join("nested/deep"))?;
    put(&src.join("nested/deep/leaf.txt"), b"stable nested leaf\n")?;
    Ok(())
}

impl Lab {
    fn exercise(&self, a: &Job, b: &Job) -> Result<()> {
        let (sched, receiver) = ("sched", "receiver");
        let restore_parent = self.root.join("restore");

        // The only intended difference between generations: same length, different bytes.
        let before_bytes = fs::read(a.source.join("alpha.bin"))?;
        let mut after_bytes = random(before_bytes.len());
        while after_bytes == before_bytes {
            after_bytes = random(before_bytes.len());
        }
        let expected1 = tree(&a.source)?;

        // ---- no grant yet: everything refuses; missing consent creates nothing ----
        self.readiness_refused(sched, &a.repo, "readiness before enrolment")?;
        refused(&mut self.sched(sched, &a.repo).arg("status"), "status before enrolment")?;
        refused(&mut self.sched(sched, &a.repo).arg("run-due"), "run-due before enrolment")?;
        for (flags, step) in [
            (&["--confirm-dedicated"][..], "enrol without unattended-backup consent"),
            (&["--allow-unattended-backup"][..], "enrol without dedicated-repository consent"),
            (&[][..], "enrol without any consent"),
        ] {
            let o = refused(&mut self.enrol(a, flags), step)?;
            ensure!(
                o.stderr.contains("--confirm-dedicated and --allow-unattended-backup"),
                "{step}: refusal is not the consent message"
            );
            ensure!(!a.journal().try_exists()?, "{step}: journal was created");
        }
        ensure!(self.ids(receiver, &a.repo, false)?.is_empty());

        // ---- enrol two independent dedicated jobs now so they share the same 60 s wait ----
        let flags = ["--confirm-dedicated", "--allow-unattended-backup"];
        let enrolled = scheduler_status(&ok(&mut self.enrol(a, &flags), "enrol job A")?)?;
        let slot1 = number(&enrolled["journal"], "next_due")?;
        let enrolled_at = number(&enrolled["journal"], "enrolled_at")?;
        ensure!(slot1 == enrolled_at + INTERVAL, "first slot is not one interval after enrolment");
        expect(&enrolled, "ready", None, None, slot1, 0, "enrolment")?;
        scheduler_status(&ok(&mut self.enrol(b, &flags), "enrol job B")?)?;
        // Enrolment is a dry-run authentication, not a save; there is no overwrite or policy edit.
        ensure!(self.ids(receiver, &a.repo, false)?.is_empty());
        let policy_a = a.bytes()?;
        refused(&mut self.enrol(a, &flags), "re-enrol must not overwrite")?;
        ensure!(a.bytes()? == policy_a, "re-enrol changed the journal");
        // Controlled hold for job B: a protected-name directory makes only the preview fail.
        private(&b.source.join(".aws"))?;

        // ---- before the first slot: readiness (human + assistant), no snapshot, no manual save ----
        let c = self.both(&a.repo)?;
        ensure!(c["phase"] == "ready" && number(&c, "next_due")? == slot1);
        ensure!(nullable(&c, "last_saved_slot")?.is_none() && number(&c, "missed_slots")? == 0);
        if unix() < slot1 {
            ensure!(c["due"] == false, "slot reported due too early");
        }
        let status = scheduler_status(&ok(&mut self.sched(sched, &a.repo).arg("status"), "scheduler status")?)?;
        expect(&status, "ready", None, None, slot1, 0, "status before the slot")?;

        let preview = json_line(&ok(
            &mut self.manual(sched, &a.repo, false).args(["preview", "--source"]).arg(&a.source),
            "manual preview for approval",
        )?)?;
        ensure!(preview["operation"] == "preview");
        let token = preview["approval"].as_str().context("approval")?.to_owned();
        ensure!(object_id(&token), "approval is not a full digest");
        let held = a.bytes()?;
        refused(
            &mut self.manual(sched, &a.repo, false).args(["backup", "--source"]).arg(&a.source).args(["--confirm", &token]),
            "manual save of the scheduled repository",
        )?;
        let o = refused(
            &mut self.manual(sched, &a.repo, true).args(["backup", "--source"]).arg(&a.source).args(["--confirm", &token]),
            "assistant save",
        )?;
        ai_refused(&o, None)?;
        ensure!(a.bytes()? == held && self.ids(receiver, &a.repo, false)?.is_empty());

        let early = scheduler_status(&ok(&mut self.sched(sched, &a.repo).arg("run-due"), "early run-due")?)?;
        if unix() < slot1 {
            expect(&early, "ready", None, None, slot1, 0, "early run-due")?;
        }
        ensure!(self.ids(receiver, &a.repo, false)?.is_empty(), "early run created a snapshot");

        // ---- real slot 1: wrong profile and assistant must not dispatch ----
        self.wait_due(&a.repo, "job A slot 1")?;
        let frozen = a.bytes()?;
        refused(&mut self.sched(receiver, &a.repo).arg("run-due"), "run-due from the wrong profile")?;
        let o = refused(
            &mut self.base(sched).args(["assistant", "protection", "schedule", "--repo"]).arg(&a.repo).arg("run-due"),
            "assistant run-due",
        )?;
        ai_refused(&o, None)?;
        self.readiness_refused(receiver, &a.repo, "readiness from the wrong profile")?;
        ensure!(a.bytes()? == frozen, "a refused dispatch changed the journal");
        ensure!(self.ids(receiver, &a.repo, false)?.is_empty(), "wrong profile or assistant saved a snapshot");
        let c = self.both(&a.repo)?;
        ensure!(c["due"] == true && c["phase"] == "ready", "grant is no longer ready and due");

        // ---- generation 1 ----
        let g1 = scheduler_status(&ok(&mut self.sched(sched, &a.repo).arg("run-due"), "run-due generation 1")?)?;
        let slot2 = slot1 + INTERVAL;
        expect(&g1, "ready", Some(slot1), Some(slot1), slot2, 0, "generation 1")?;
        let ids = self.ids(receiver, &a.repo, false)?;
        ensure!(ids.len() == 1, "generation 1 did not create exactly one snapshot");
        let id1 = ids[0].clone();
        ensure!(self.ids(sched, &a.repo, true)? == ids, "assistant listing differs from the manual listing");
        let c = self.both(&a.repo)?;
        ensure!(nullable(&c, "last_saved_slot")? == Some(slot1) && number(&c, "next_due")? == slot2);
        ensure!(number(&c, "missed_slots")? == 0 && c["phase"] == "ready");
        // Assistant restore must be refused, even with a valid exact ID and fresh destination.
        let denied = restore_parent.join("assistant-denied");
        let entries = fs::read_dir(&restore_parent)?.count();
        let o = refused(
            &mut self.manual(sched, &a.repo, true).args(["restore", "--snapshot", &id1, "--to"]).arg(&denied).arg("--confirm-restore"),
            "assistant restore",
        )?;
        ai_refused(&o, None)?;
        ensure!(!denied.try_exists()? && fs::read_dir(&restore_parent)?.count() == entries);

        // ---- job B: a controlled preview failure holds, never dispatches, never heals ----
        let c = self.wait_due(&b.repo, "job B slot 1")?;
        ensure!(c["phase"] == "ready");
        let o = refused(&mut self.sched(sched, &b.repo).arg("run-due"), "run-due with a failing preview")?;
        ensure!(o.stderr.contains("held (PreviewFailed)"), "hold alert missing");
        let c = self.both(&b.repo)?;
        ensure!(c["phase"] == "preview-failed" && c["due"] == false);
        ensure!(nullable(&c, "last_saved_slot")?.is_none());
        let held = b.bytes()?;
        refused(&mut self.sched(sched, &b.repo).arg("run-due"), "second run-due on a held job")?;
        ensure!(b.bytes()? == held, "a held job changed state");
        ensure!(self.ids(receiver, &b.repo, false)?.is_empty(), "held job saved a snapshot");

        // ---- generation 2: same length, different bytes ----
        OpenOptions::new().write(true).truncate(true).open(a.source.join("alpha.bin"))?.write_all(&after_bytes)?;
        let expected2 = tree(&a.source)?;
        ensure!(expected1 != expected2, "fixture did not change");
        ensure!(
            expected1["alpha.bin"].as_ref().map(Vec::len) == expected2["alpha.bin"].as_ref().map(Vec::len),
            "changed file must keep its length"
        );
        let c = self.wait_due(&a.repo, "job A slot 2")?;
        ensure!(number(&c, "next_due")? == slot2 && nullable(&c, "last_saved_slot")? == Some(slot1));
        let g2 = scheduler_status(&ok(&mut self.sched(sched, &a.repo).arg("run-due"), "run-due generation 2")?)?;
        let slot3 = slot2 + INTERVAL;
        expect(&g2, "ready", Some(slot2), Some(slot2), slot3, 0, "generation 2")?;
        let ids = self.ids(receiver, &a.repo, false)?;
        ensure!(ids.len() == 2 && ids[0] != ids[1] && ids[1] == id1, "unexpected exact snapshot set");
        let id2 = ids[0].clone();

        // ---- immediate third run is not due: last slot unchanged, no duplicate ----
        ensure!(unix() < slot3, "fixture exceeded slot 3");
        let g3 = scheduler_status(&ok(&mut self.sched(sched, &a.repo).arg("run-due"), "immediate third run-due")?)?;
        expect(&g3, "ready", Some(slot2), Some(slot2), slot3, 0, "third run")?;
        ensure!(self.ids(receiver, &a.repo, false)? == ids, "third run created or replaced a snapshot");
        let c = self.both(&a.repo)?;
        ensure!(nullable(&c, "last_saved_slot")? == Some(slot2) && number(&c, "missed_slots")? == 0);
        ensure!(self.ids(sched, &a.repo, true)? == ids);

        // ---- normal restore by exact ID from a separate receiver profile ----
        let before = a.bytes()?;
        let relative = a.source.strip_prefix("/")?.to_owned();
        for (label, id, dest, expected) in [
            ("generation 1", &id1, restore_parent.join("gen1"), &expected1),
            ("generation 2", &id2, restore_parent.join("gen2"), &expected2),
        ] {
            ensure!(!dest.try_exists()?, "restore destination already exists");
            let r = json_line(&ok(
                &mut self.manual(receiver, &a.repo, false).args(["restore", "--snapshot", id, "--to"]).arg(&dest).arg("--confirm-restore"),
                &format!("restore {label} by exact ID"),
            )?)?;
            let files = expected.values().flatten().count() as u64;
            let bytes: u64 = expected.values().flatten().map(|v| v.len() as u64).sum();
            ensure!(r["operation"] == "restored" && r["snapshot"] == id.as_str());
            ensure!(number(&r, "files")? == files && number(&r, "bytes")? == bytes, "restore counts differ");
            ensure!(tree(&dest.join(&relative))? == *expected, "{label}: restored bytes or layout differ");
        }
        ensure!(expected1["empty.dat"] == Some(Vec::new()) && expected1["empty-dir"].is_none());
        // A used destination is refused and left byte-identical.
        let gen1 = tree(&restore_parent.join("gen1").join(&relative))?;
        refused(
            &mut self.manual(receiver, &a.repo, false).args(["restore", "--snapshot", &id2, "--to"]).arg(restore_parent.join("gen1")).arg("--confirm-restore"),
            "restore into a used destination",
        )?;
        ensure!(tree(&restore_parent.join("gen1").join(&relative))? == gen1);
        ensure!(a.bytes()? == before, "restore changed the scheduler journal");
        let check = json_line(&ok(&mut self.manual(receiver, &a.repo, false).args(["check", "--read-data"]), "check repository data")?)?;
        ensure!(check["operation"] == "check" && check["read_data"] == true);
        ensure!(self.ids(receiver, &a.repo, false)? == ids);

        // ---- the held job stays held and empty ----
        let c = self.both(&b.repo)?;
        ensure!(c["phase"] == "preview-failed" && c["due"] == false);
        ensure!(self.ids(receiver, &b.repo, false)?.is_empty());
        eprintln!("R231 fixture: two exact generations saved, restored byte-for-byte; hold and denials verified");
        Ok(())
    }
}

fn cycle() -> Result<()> {
    ensure!(var("RPOOL_R231_DISPOSABLE")? == "YES", "RPOOL_R231_DISPOSABLE must be YES");
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0);
    let scratch = PathBuf::from(var("RPOOL_R4_SCRATCH")?);
    ensure!(scratch.starts_with("/private/tmp") && scratch != Path::new("/private/tmp"));
    physical(&scratch)?;
    let m = scratch.metadata()?;
    ensure!(m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700);
    let (restic, pin) = pinned("RPOOL_R4_RESTIC")?;
    let rpool = match env::var("RPOOL_R231_BIN") {
        Ok(p) => {
            let p = PathBuf::from(p);
            executable(&p)?;
            p
        }
        Err(_) => {
            ensure!(
                cfg!(all(feature = "restic-scheduled", feature = "restic-readiness")),
                "build with restic-scheduled and restic-readiness, or set RPOOL_R231_BIN"
            );
            let p = PathBuf::from(env!("CARGO_BIN_EXE_rpool"));
            ensure!(p.is_absolute() && p.is_file());
            p
        }
    };
    let root = tempfile::Builder::new()
        .prefix("r231-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&scratch)?
        .keep();
    ensure!(root.metadata()?.mode() & 0o7777 == 0o700);
    physical(&root)?;
    for name in ["sched", "receiver"] {
        profile(&root, name)?;
    }
    for name in ["secret", "restore"] {
        private(&root.join(name))?;
    }
    put(&root.join("rclone.conf"), b"")?;
    let password = root.join("secret/password");
    put(&password, secret())?;
    let lab = Lab { root: root.clone(), rpool, restic, pin, password };

    let version: Value = serde_json::from_slice(&ok(
        &mut isolated(&root, &lab.restic, "sched").args(["--json", "version"]),
        "restic version",
    )?)?;
    ensure!(version["message_type"] == "version" && version["version"] == "0.20.0");

    let job = |name: &str| -> Result<Job> {
        let dir = root.join(format!("sched-{name}"));
        private(&dir)?;
        let repo = dir.join("repo");
        private(&repo)?;
        Ok(Job { dir, repo, source: root.join(format!("source-{name}")) })
    };
    let (a, b) = (job("a")?, job("b")?);
    for j in [&a, &b] {
        ok(
            isolated(&root, &lab.restic, "sched")
                .args(["--no-cache", "--repo"])
                .arg(&j.repo)
                .arg("--password-file")
                .arg(&lab.password)
                .arg("init"),
            "restic init with private password file",
        )?;
    }
    populate(&a.source, &random(4099), &random(100_000))?;
    populate(&b.source, &random(64), &random(64))?;
    lab.exercise(&a, &b)
}

#[test]
#[ignore = "disposable, real 60-second slots; requires RPOOL_R231_DISPOSABLE=YES and an independently pinned restic"]
fn restic_schedule_cycle() {
    // Messages above are fixed labels only; no stream, path, ID or secret is interpolated.
    if let Err(e) = cycle() {
        panic!("R231 schedule fixture failed: {e:#}; inspect the retained private fixture");
    }
}
