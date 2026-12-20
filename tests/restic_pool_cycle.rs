//! Disposable, mount-free R4 qualification. Explicitly run only `restic_pool_cycle`:
//! cargo test --features restic-operations,strict-sftp-candidate --test restic_pool_cycle -- --ignored --exact restic_pool_cycle
//! RPOOL_R4_DISPOSABLE=YES RPOOL_R4_LOOPBACK=YES RPOOL_R4_SCRATCH=/private/tmp/<private-dir>
//! RPOOL_R4_RESTIC and RPOOL_R4_RCLONE: absolute, physical binaries; supply independent
//! RPOOL_R4_RESTIC_SHA256 and RPOOL_R4_RCLONE_SHA256 pins. Keep all evidence private:
//! the retained r4-* directory includes synthetic keys, passwords and plaintext.
//! RPOOL_R4_CRASH_SENDER=YES also kills only this test's own synthetic sender
//! after the first committed link and before the successful reply is delivered.
//!
//! Additive, opt-in R231 readiness path (all of the above remains in force):
//! cargo test --features restic-scheduled,strict-sftp-candidate,restic-readiness --test restic_pool_cycle -- --ignored --exact restic_pool_cycle
//! RPOOL_R6_RECORD=YES RPOOL_R231_READINESS=YES (plus the RPOOL_R4_* variables)
//! It runs `protection readiness recovery` on the fresh receiver profile before
//! recovery and again before the restore, and moves this fixture's own
//! publisher/source/repo directories aside (same parent, never overwriting) from
//! after the seal until the recovery and restore are done. RPOOL_R231_ASIDE=NO
//! keeps them in place and only proves they were not touched (weaker).
//!
//! Additive, opt-in R231 scheduled-generation path (everything above remains in force):
//! cargo test --features restic-scheduled,strict-sftp-candidate --test restic_pool_cycle -- --ignored --exact restic_pool_cycle
//! RPOOL_R231_SCHEDULED=YES RPOOL_R231_READINESS=YES RPOOL_R6_RECORD=YES RPOOL_R4_CRASH_SENDER=YES
//! (RPOOL_R231_ASIDE must be unset). Real 60-second slots S1, S2 of a dedicated live
//! repository, an exact `protection schedule ... freeze` of S2 into a fresh wrapper, a later
//! S3, then the exercise below on the frozen S2 repository. See restic_pool_cycle/scheduled.rs.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "restic_pool_cycle/loopback.rs"]
mod loopback;
#[path = "restic_pool_cycle/scheduled.rs"]
mod scheduled;

const ALIASES: [&str; 3] = ["fixture_a", "fixture_b", "fixture_c"];
const DATA: &[u8] = b"disposable R4 first snapshot\x00\xff\n";
const RUNS: &str = "publisher/transfer-runs-v1";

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

fn secret() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("fixture randomness");
    format!("{}\n", data_encoding::HEXLOWER.encode(&bytes))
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

fn pinned(name: &str) -> Result<(PathBuf, String)> {
    let path = PathBuf::from(env::var(name)?);
    physical(&path)?;
    let m = path.metadata()?;
    ensure!(m.is_file() && m.mode() & 0o111 != 0 && m.mode() & 0o6000 == 0);
    let pin = env::var(format!("{name}_SHA256"))?.to_ascii_lowercase();
    let mut hash = Sha256::new();
    io::copy(&mut File::open(&path)?, &mut hash)?;
    ensure!(format!("{:x}", hash.finalize()) == pin);
    Ok((path, pin))
}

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

// Small fixed-output commands only. Never print a Command, its streams or raw errors.
fn run(c: &mut Command, step: &'static str, rejection: Option<&str>) -> Result<Vec<u8>> {
    eprintln!("R4 fixture: {step}");
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > Duration::from_secs(600) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{step}: deadline exceeded");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    if let Some(reason) = rejection {
        assert!(
            !out.status.success() && String::from_utf8_lossy(&out.stderr).contains(reason),
            "{step}: expected specific refusal"
        );
    } else {
        assert!(out.status.success(), "{step}: child failed");
    }
    Ok(out.stdout)
}

fn report(c: &mut Command, op: &'static str) -> Result<Value> {
    let v: Value = serde_json::from_slice(&run(c, op, None)?)?;
    assert!(
        v["operation"] == op && v["version"] == "0.20.0",
        "wrong CLI report"
    );
    Ok(v)
}

// ---- R231 additive helpers (no existing helper above is changed) ----

/// Directories the sender side owns. Only these are ever moved, only inside the
/// fixture root and only to a fresh sibling name.
const SENDER_SIDE: [&str; 3] = ["publisher", "source", "repo"];
const NOT_VERIFIED: &str = "recovery record or expected selection not verified";

fn gone(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// Unset: off. Exactly `YES`: on. Anything else is a typo and must not be a silent skip.
fn opt_in(name: &str) -> Result<bool> {
    match env::var(name) {
        Err(env::VarError::NotPresent) => Ok(false),
        Ok(v) if v == "YES" => Ok(true),
        _ => anyhow::bail!("{name} must be unset or exactly YES"),
    }
}

/// Like `files`, but tolerates non-regular entries (recorded by type only).
fn state(root: &Path) -> Result<Files> {
    fn visit(root: &Path, dir: &Path, out: &mut Files) -> Result<()> {
        for item in fs::read_dir(dir)? {
            let p = item?.path();
            let m = p.symlink_metadata()?;
            if m.is_dir() {
                visit(root, &p, out)?;
            } else {
                let hash = if m.is_file() {
                    blake3::hash(&fs::read(&p)?)
                } else {
                    blake3::hash(format!("{:o}", m.mode() & 0o170000).as_bytes())
                };
                out.insert(
                    p.strip_prefix(root)?.to_owned(),
                    (m.ino(), m.mtime(), m.mtime_nsec(), hash),
                );
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    visit(root, root, &mut out)?;
    Ok(out)
}

/// Temporary same-parent rename of this fixture's own directories. It never
/// replaces anything: a release or drop finding an occupied original name
/// leaves the aside directory where it is.
struct Aside {
    root: PathBuf,
    held: Vec<(PathBuf, PathBuf)>,
}

impl Aside {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            held: Vec::new(),
        }
    }

    fn hold(&mut self, name: &str) -> Result<()> {
        ensure!(SENDER_SIDE.contains(&name) || scheduled::SIDE.contains(&name));
        let from = self.root.join(name);
        let m = from.symlink_metadata()?;
        ensure!(m.is_dir() && !m.is_symlink());
        let mut tag = [0; 8];
        getrandom::fill(&mut tag).expect("fixture randomness");
        let to = self.root.join(format!(
            ".aside-{name}-{}",
            data_encoding::HEXLOWER.encode(&tag)
        ));
        ensure!(gone(&to)?);
        fs::rename(&from, &to)?;
        self.held.push((from, to));
        Ok(())
    }

    /// Every original name is still absent and every aside directory exists.
    fn unreachable(&self) -> Result<()> {
        for (from, to) in &self.held {
            ensure!(gone(from)? && to.symlink_metadata()?.is_dir());
        }
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        while let Some((from, to)) = self.held.pop() {
            if !gone(&from)? {
                self.held.push((from, to));
                anyhow::bail!("original name is occupied; aside directory kept");
            }
            fs::rename(&to, &from)?;
        }
        Ok(())
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        for (from, to) in self.held.drain(..).rev() {
            if gone(&from).unwrap_or(false) && to.is_dir() {
                let _ = fs::rename(&to, &from);
            }
        }
    }
}

/// Sender-side clean-profile proof: either unreachable by original path, or
/// (weaker, `RPOOL_R231_ASIDE=NO`) provably untouched.
struct Clean {
    aside: Aside,
    before: Vec<(&'static str, Files)>,
    moved: bool,
    names: &'static [&'static str],
}

impl Clean {
    #[allow(dead_code)]
    fn begin(root: &Path, moved: bool) -> Result<Self> {
        Self::begin_with(root, moved, &SENDER_SIDE)
    }

    /// Same proof over an explicit sender-side name set (the scheduled path adds `live`).
    fn begin_with(root: &Path, moved: bool, names: &'static [&'static str]) -> Result<Self> {
        let mut before = Vec::new();
        for &name in names {
            before.push((name, state(&root.join(name))?));
        }
        let mut aside = Aside::new(root);
        if moved {
            for name in names {
                aside.hold(name)?;
            }
            aside.unreachable()?;
        }
        Ok(Self {
            aside,
            before,
            moved,
            names,
        })
    }

    /// Nothing may have recreated an original name while the receiver worked.
    fn still_clean(&self, root: &Path) -> Result<()> {
        if self.moved {
            self.aside.unreachable()?;
        }
        for name in self.names {
            ensure!(self.moved == gone(&root.join(name))?);
        }
        Ok(())
    }

    /// Restore the names (before the existing final journal assertions) and
    /// prove that no byte, inode or mtime of the sender side changed.
    fn finish(&mut self, root: &Path) -> Result<()> {
        self.still_clean(root)?;
        self.aside.release()?;
        for (name, before) in &self.before {
            ensure!(state(&root.join(name))? == *before);
        }
        Ok(())
    }
}

/// Never prints: returns success, stdout and stderr of a small fixed command.
fn observe(c: &mut Command, step: &'static str) -> Result<(bool, Vec<u8>, Vec<u8>)> {
    eprintln!("R231 fixture: {step}");
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{step}: deadline exceeded");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    Ok((out.status.success(), out.stdout, out.stderr))
}

fn leaks(streams: &[&[u8]], secrets: &[Vec<u8>]) -> bool {
    secrets.iter().any(|s| {
        s.is_empty()
            || streams
                .iter()
                .any(|h| h.windows(s.len()).any(|w| w == s.as_slice()))
    })
}

struct Lab {
    root: PathBuf,
    restic: PathBuf,
    pin: String,
    rclone: PathBuf,
}

impl Lab {
    fn rpool(&self, profile: &str) -> Command {
        let mut c = isolated(&self.root, Path::new(env!("CARGO_BIN_EXE_rpool")), profile);
        c.arg("--rclone").arg(&self.rclone);
        c
    }

    fn bridge(&self, profile: &str, repo: &str, action: &str) -> Command {
        let mut c = self.rpool(profile);
        c.args(["protection", "restic", "--executable"])
            .arg(&self.restic)
            .args(["--sha256", &self.pin, "--password-file"])
            .arg(self.root.join("password"))
            .arg("--repo")
            .arg(self.root.join(repo))
            .args(["--confirm-idle", action]);
        c
    }

    fn full_check(&self, profile: &str, repo: &str) -> Result<Value> {
        let check = report(
            self.bridge(profile, repo, "check").arg("--read-data"),
            "check",
        )?;
        ensure!(check["read_data"] == true);
        let list = report(&mut self.bridge(profile, repo, "snapshots"), "snapshots")?;
        ensure!(list["entries"].as_array().is_some_and(|v| v.len() == 2));
        Ok(list["entries"].clone())
    }

    fn repository(&self) -> Result<String> {
        let root = &self.root;
        let native = || isolated(root, &self.restic, "publisher");
        let version: Value =
            serde_json::from_slice(&run(native().args(["--json", "version"]), "version", None)?)?;
        ensure!(version["message_type"] == "version" && version["version"] == "0.20.0");
        put(&root.join("password"), secret())?;
        let local = |args: &[&str]| -> Result<()> {
            run(
                native()
                    .args(["--no-cache", "--repo", "local:repo"])
                    .args(args)
                    .stdin(File::open(root.join("password"))?),
                "restic setup",
                None,
            )?;
            Ok(())
        };
        local(&["init"])?;
        let backup = ["backup", "--host", "synthetic", "--", "source"];
        put(&root.join("source/sample.bin"), DATA)?;
        local(&backup)?;
        let first = report(
            &mut self.bridge("publisher", "repo", "snapshots"),
            "snapshots",
        )?;
        let id = first["entries"][0]["id"]
            .as_str()
            .context("first ID")?
            .to_owned();
        ensure!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        fs::write(
            root.join("source/sample.bin"),
            b"different, newer synthetic bytes",
        )?;
        local(&backup)?;
        Ok(id)
    }

    /// R231: `protection readiness recovery` on the fresh receiver profile. Reads
    /// local evidence only; no value or secret may appear in any output.
    fn readiness(
        &self,
        id: &str,
        archive: &str,
        ticket: &str,
        original: &Value,
        clean: &Clean,
    ) -> Result<()> {
        let root = &self.root;
        let other = original
            .as_array()
            .context("entries")?
            .iter()
            .filter_map(|e| e["id"].as_str())
            .find(|s| *s != id)
            .context("second snapshot")?
            .to_owned();
        let mut wrong_archive = archive.to_owned();
        let last = wrong_archive.pop().context("archive")?;
        wrong_archive.push(if last == '0' { '1' } else { '0' });
        let cmd = |key: &str, pool: &str, arch: &str, snap: &str| {
            let mut c = self.rpool("receiver");
            c.args(["protection", "readiness", "recovery", "--record"])
                .arg(root.join("record/selection.json"))
                .arg("--key-file")
                .arg(root.join("custody").join(key))
                .args(["--expect-pool", pool, "--expect-archive", arch])
                .args(["--expect-snapshot", snap]);
            c
        };
        let mut secrets: Vec<Vec<u8>> = vec![
            ticket.into(),
            archive.into(),
            id.into(),
            other.clone().into(),
            wrong_archive.clone().into(),
            "Synthetic".into(),
            "synthetic".into(),
            root.as_os_str().as_encoded_bytes().to_vec(),
            fs::read(root.join("password"))?.trim_ascii().to_vec(),
        ];
        for key in ["primary", "wrong"] {
            let raw = fs::read(root.join("custody").join(key))?;
            ensure!(raw.len() == 32);
            secrets.push(data_encoding::HEXLOWER.encode(&raw).into_bytes());
            secrets.push(raw);
        }
        let local = || -> Result<_> {
            Ok((
                files(&root.join("record"))?,
                files(&root.join("custody"))?,
                files(&root.join("replicas"))?,
                state(&root.join("receiver"))?,
                fs::read(root.join("wire"))?,
                gone(&root.join("receiver/transfer-runs-v1"))?,
            ))
        };
        let before = local()?;
        clean.still_clean(root)?;
        // Wrong key, and each independently expected field wrong: all rejected, same
        // fixed refusal, no output on stdout and no echo of any value.
        let cases = [
            ("wrong key", cmd("wrong", "Synthetic", archive, id)),
            ("wrong pool", cmd("primary", "synthetic", archive, id)),
            (
                "wrong archive",
                cmd("primary", "Synthetic", &wrong_archive, id),
            ),
            (
                "wrong snapshot",
                cmd("primary", "Synthetic", archive, &other),
            ),
        ];
        for (step, mut c) in cases {
            let (ok, out, err) = observe(&mut c, step)?;
            ensure!(!ok && out.is_empty());
            ensure!(String::from_utf8_lossy(&err).contains(NOT_VERIFIED));
            ensure!(!leaks(&[&out, &err], &secrets));
        }
        let (ok, out, err) = observe(
            &mut cmd("primary", "Synthetic", archive, id),
            "R231 readiness recovery",
        )?;
        ensure!(ok);
        ensure!(out.len() < 4096 && out.ends_with(b"\n"));
        ensure!(out.iter().filter(|&&b| b == b'\n').count() == 1);
        ensure!(!leaks(&[&out, &err], &secrets));
        let value: Value = serde_json::from_slice(&out)?;
        ensure!(
            value
                == json!({"schema":"rpool.readiness.v1", "remote_verified":false,
                    "restore_verified":false, "evidence":{"kind":"recovery",
                    "authenticated":true, "selection_matches":true}})
        );
        ensure!(value["remote_verified"] == false && value["restore_verified"] == false);
        // Local evidence only: nothing was created, replaced or sent anywhere.
        ensure!(local()? == before);
        clean.still_clean(root)?;
        Ok(())
    }

    /// Only the child we just spawned can be terminated. The SFTP fixture
    /// retains the first committed object while the client has no reply yet.
    fn interrupt_sender(&self, command: &mut Command) -> Result<()> {
        use std::os::unix::process::ExitStatusExt;
        let root = &self.root;
        put(&root.join("hold-first"), b"synthetic sender only")?;
        let mut sender = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        let arrived = loop {
            if sender.try_wait()?.is_some() {
                break false;
            }
            if root.join("first-link-ready").is_file() {
                break true;
            }
            if start.elapsed() > Duration::from_secs(150) {
                break false;
            }
            thread::sleep(Duration::from_millis(20));
        };
        if sender.try_wait()?.is_none() {
            sender.kill()?;
        }
        let status = sender.wait()?;
        put(&root.join("sender-reaped"), b"release fixture")?;
        ensure!(arrived && status.signal() == Some(libc::SIGKILL));
        ensure!(!root.join("dropped").try_exists()?);
        ensure!(fs::read(root.join("wire"))? == b"OL");
        eprintln!("R4 fixture: sender reaped after first committed object, no acknowledgement");
        Ok(())
    }

    /// `sched`: the additive scheduled path replicates the frozen exact S2 repository
    /// instead of `repo`; every check of the normal path still applies.
    fn exercise(&self, id: &str, sched: Option<&scheduled::Scheduled>) -> Result<()> {
        let root = &self.root;
        let repo = sched.map_or("repo", |_| scheduled::FROZEN);
        let mut set = self.rpool("publisher");
        set.args(["pool", "set", "Synthetic"]);
        for alias in ALIASES {
            set.arg("--remote").arg(format!("{alias}:"));
        }
        run(
            set.args([
                "--placement",
                "round-robin",
                "--shard-mib",
                "1",
                "--data-shards",
                "2",
                "--parity-shards",
                "1",
                "--workers",
                "1",
                "--retries",
                "1",
            ]),
            "set pool",
            None,
        )?;
        let original = self.full_check("publisher", repo)?;
        if let Some(s) = sched {
            s.original(&original)?;
            s.reject_plans(self)?;
        }
        let pool = |action: &str, ticket: Option<&str>| {
            let recovering = action == "pool-recover";
            let mut c = if recovering {
                self.bridge("receiver", "recovered", action)
            } else {
                self.bridge("publisher", repo, action)
            };
            c.args(["--pool", "Synthetic", "--sftp-routes"])
                .arg(root.join("routes.json"))
                .args(["--snapshot", id]);
            if let Some(t) = ticket {
                c.args(["--ticket", t]);
            }
            if recovering {
                c.arg("--confirm-recover");
            }
            c
        };
        let plan = report(&mut pool("pool-plan", None), "pool-plan")?;
        let ticket = plan["ticket"].as_str().context("ticket")?;
        let archive = plan["archive"].as_str().context("archive")?;
        ensure!(
            plan["snapshot"] == id
                && plan["snapshots"] == 2
                && plan["files"].as_u64().is_some_and(|n| n > 2)
        );
        ensure!(
            archive.starts_with("bki-v1-r3-")
                && archive
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        );
        ensure!(ticket.starts_with(&format!("r3v1_{archive}_")) && ticket.is_ascii());
        if let Some(s) = sched {
            s.plan(&plan)?;
        }
        put(&root.join("plan.json"), serde_json::to_vec(&plan)?)?;
        ensure!(files(&root.join("replicas"))?.is_empty());
        // Independently encrypt just the exact index name, never pre-create a replica parent.
        run(
            isolated(root, &self.rclone, "publisher")
                .args(["copyto", "plan.json"])
                .arg(format!("oracle:{archive}/manifest.json")),
            "crypt name oracle",
            None,
        )?;
        let oracle = files(&root.join("oracle"))?;
        ensure!(oracle.len() == 1);
        let target = oracle.keys().next().unwrap();
        ensure!(target.components().count() == 2);
        let interrupted = env::var("RPOOL_R4_CRASH_SENDER").as_deref() == Ok("YES");
        let mut kept = Files::new();
        if interrupted {
            self.interrupt_sender(&mut pool("pool-send", Some(ticket)))?;
            kept = files(&root.join("replicas"))?;
            ensure!(kept.len() == 2);
        }
        let operation = if interrupted {
            "pool-resume"
        } else {
            "pool-send"
        };
        run(
            &mut pool(operation, Some(ticket)),
            "lost index ACK",
            Some("A write may have taken effect"),
        )?;
        ensure!(fs::read(root.join("dropped"))? == b"FX_OK");
        let replicas = files(&root.join("replicas"))?;
        ensure!(kept
            .iter()
            .all(|(path, before)| replicas.get(path) == Some(before)));
        for alias in ALIASES {
            ensure!(replicas.contains_key(&Path::new(alias).join(target)));
        }
        let wire = fs::read(root.join("wire"))?;
        let links = wire.iter().filter(|&&b| b == b'L').count();
        ensure!(links > 3 && wire.iter().filter(|&&b| b == b'O').count() == links);
        ensure!(replicas.len() == 2 * links); // one retained stage + one final per link
        let journal = root.join(RUNS);
        let mut frozen = files(&journal)?;
        let states: Vec<_> = frozen
            .keys()
            .filter(|p| p.ends_with("state.json"))
            .cloned()
            .collect();
        ensure!(states.len() == 1);
        let state = &states[0];
        let load =
            || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(journal.join(state))?)?) };
        let mut expected = load()?;
        ensure!(
            expected["completed"] == false
                && expected["id"] == archive
                && expected["transfer"]["ticket"] == ticket
                && expected["transfer"]["dispatched"] == true
        );
        expected["completed"] = json!(true);
        // Only state.json and the transient index payload may change on completion.
        frozen.remove(state);
        let dir = state.parent().context("journal")?;
        frozen.remove(&dir.join(archive));
        let address = format!("{}:{archive}/manifest.json", ALIASES[1]);
        let claim = blake3::hash(address.as_bytes()).to_hex();
        ensure!(frozen.contains_key(&dir.join(format!("{claim}.json"))));
        let reads = || fs::metadata(root.join("index-reads")).map(|m| m.len());
        for _ in 0..2 {
            let previous_reads = reads()?;
            let delivered = report(&mut pool("pool-resume", Some(ticket)), "delivered")?;
            ensure!(
                delivered["archive"] == archive
                    && delivered["snapshot"] == id
                    && delivered["ticket"] == ticket
                    && delivered["resumed"] == true
            );
            ensure!(load()? == expected && files(&root.join("replicas"))? == replicas);
            ensure!(reads()? > previous_reads && fs::read(root.join("wire"))? == wire);
            let mut after = files(&journal)?;
            after.remove(state);
            ensure!(after == frozen);
        }
        let sealed = files(&journal)?;
        // Independent profile: provision the pool definition only, never copy a journal.
        profile(root, "receiver")?;
        put(
            &root.join("receiver/pools.json"),
            fs::read(root.join("publisher/pools.json"))?,
        )?;
        let absent =
            || -> Result<bool> { Ok(!root.join("receiver/transfer-runs-v1").try_exists()?) };
        ensure!(absent()?);
        let mut bad = ticket.to_owned();
        let last = bad.pop().context("checksum")?;
        bad.push(if last == '0' { '1' } else { '0' });
        run(
            &mut pool("pool-recover", Some(&bad)),
            "tampered ticket",
            Some("Exact confirmation"),
        )?;
        ensure!(!root.join("recovered").try_exists()? && absent()?);
        let r6 = env::var("RPOOL_R6_RECORD").as_deref() == Ok("YES");
        let r231 = opt_in("RPOOL_R231_READINESS")?;
        ensure!(!r231 || r6, "R231 readiness needs the sealed R6 record");
        let moved = !(r231 && env::var("RPOOL_R231_ASIDE").as_deref() == Ok("NO"));
        ensure!(sched.is_none() || (r6 && r231 && moved), "scheduled path needs R6, R231 and aside");
        let side: &'static [&'static str] = if sched.is_some() {
            &scheduled::SIDE
        } else {
            &SENDER_SIDE
        };
        let mut clean: Option<Clean> = None;
        let recovery = |profile: &str, action: &str, key: &str| {
            let mut c = self.rpool(profile);
            c.args(["protection", "recovery", action, "--record"])
                .arg(root.join("record/selection.json"))
                .arg("--key-file")
                .arg(root.join("custody").join(key));
            if matches!(action, "recover-repository" | "restore-files") {
                c.arg("--executable")
                    .arg(&self.restic)
                    .args(["--sha256", &self.pin, "--password-file"])
                    .arg(root.join("password"))
                    .arg("--repo")
                    .arg(root.join("recovered"))
                    .arg("--confirm-idle");
            }
            c
        };
        let recovered = if r6 {
            private(&root.join("custody"))?;
            private(&root.join("record"))?;
            for key in ["primary", "wrong"] {
                let mut bytes = [0; 32];
                getrandom::fill(&mut bytes).expect("fixture randomness");
                put(&root.join("custody").join(key), bytes)?;
            }
            let seal = || {
                let mut c = recovery("publisher", "seal", "primary");
                c.args([
                    "--pool",
                    "Synthetic",
                    "--ticket",
                    ticket,
                    "--archive",
                    archive,
                    "--snapshot",
                    id,
                    "--confirm-seal",
                ]);
                c
            };
            run(&mut seal(), "R6 seal independent selection", None)?;
            let records = files(&root.join("record"))?;
            run(
                &mut seal(),
                "R6 no record replacement",
                Some("Recovery record creation failed"),
            )?;
            ensure!(files(&root.join("record"))? == records);
            // R231: the sender is complete, the pool definition is provisioned and the
            // record is sealed. From here on only the clean receiver profile may work.
            if r231 {
                clean = Some(Clean::begin_with(root, moved, side)?);
            }
            run(
                &mut recovery("receiver", "inspect", "wrong"),
                "R6 wrong key",
                Some("Recovery record verification failed"),
            )?;
            let inspected: Value = serde_json::from_slice(&run(
                &mut recovery("receiver", "inspect", "primary"),
                "R6 authenticate on clean profile",
                None,
            )?)?;
            ensure!(
                inspected["snapshot"] == id
                    && inspected["archive"] == archive
                    && inspected.get("ticket").is_none()
            );
            ensure!(absent()? && !root.join("recovered").try_exists()?);
            if r231 {
                self.readiness(id, archive, ticket, &original, clean.as_ref().unwrap())?;
            }
            report(
                recovery("receiver", "recover-repository", "primary")
                    .arg("--sftp-routes")
                    .arg(root.join("routes.json"))
                    .args(["--confirm-recover", archive]),
                "recovered",
            )?
        } else {
            report(&mut pool("pool-recover", Some(ticket)), "recovered")?
        };
        ensure!(recovered["archive"] == archive && recovered["snapshot"] == id && absent()?);
        let before = files(&root.join("recovered"))?;
        run(
            &mut pool("pool-recover", Some(ticket)),
            "existing target",
            Some("Use distinct, protected local paths"),
        )?;
        ensure!(files(&root.join("recovered"))? == before);
        ensure!(self.full_check("receiver", "recovered")? == original);
        if r231 {
            // Same checks again, now against the recovered (still unrestored) receiver.
            self.readiness(id, archive, ticket, &original, clean.as_ref().unwrap())?;
        }
        if sched.is_some() {
            clean.as_ref().context("clean receiver")?.still_clean(root)?;
        }
        let restored = if r6 {
            report(
                recovery("receiver", "restore-files", "primary")
                    .arg("--to")
                    .arg(root.join("plaintext"))
                    .args(["--confirm-restore", id]),
                "restored",
            )?
        } else {
            report(
                self.bridge("receiver", "recovered", "restore")
                    .args(["--snapshot", id, "--to"])
                    .arg(root.join("plaintext"))
                    .arg("--confirm-restore"),
                "restored",
            )?
        };
        ensure!(restored["snapshot"] == id);
        if let Some(s) = sched {
            // Full byte tree of the pre-captured S2 under its absolute source prefix.
            s.restored(root, &restored)?;
        } else {
            ensure!(
                restored["snapshot"] == id
                    && restored["files"] == 1
                    && restored["bytes"] == DATA.len()
            );
            ensure!(fs::read(root.join("plaintext/source/sample.bin"))? == DATA);
        }
        if let Some(c) = clean.as_mut() {
            // Original names were unreachable (or untouched) for the whole recovery and
            // restore; put them back so the unchanged journal assertions below still run.
            c.finish(root)?;
        }
        ensure!(
            absent()? && files(&journal)? == sealed && files(&root.join("replicas"))? == replicas
        );
        ensure!(fs::read(root.join("wire"))? == wire);
        if let Some(s) = sched {
            s.after(root)?;
        }
        eprintln!("R4 fixture: {links} committed links, no additional writes during ACK reconciliation, replay or recovery");
        Ok(())
    }
}

type Files = BTreeMap<PathBuf, (u64, i64, i64, blake3::Hash)>;
fn files(root: &Path) -> Result<Files> {
    fn visit(root: &Path, dir: &Path, out: &mut Files) -> Result<()> {
        for item in fs::read_dir(dir)? {
            let p = item?.path();
            let m = p.symlink_metadata()?;
            if m.is_dir() {
                visit(root, &p, out)?;
            } else {
                ensure!(m.is_file());
                out.insert(
                    p.strip_prefix(root)?.to_owned(),
                    (
                        m.ino(),
                        m.mtime(),
                        m.mtime_nsec(),
                        blake3::hash(&fs::read(p)?),
                    ),
                );
            }
        }
        Ok(())
    }
    let mut out = Files::new();
    visit(root, root, &mut out)?;
    Ok(out)
}

fn profile(root: &Path, name: &str) -> Result<()> {
    let dir = root.join(name);
    private(&dir)?;
    for leaf in ["home", "tmp", "xdg", "cache", "data", "state"] {
        private(&dir.join(leaf))?;
    }
    Ok(())
}

fn cycle() -> Result<()> {
    ensure!(cfg!(all(
        feature = "restic-operations",
        feature = "strict-sftp-candidate"
    )));
    if opt_in("RPOOL_R231_READINESS")? {
        // The readiness reader and the scheduled bridge are separate, non-default gates.
        ensure!(cfg!(all(
            feature = "restic-scheduled",
            feature = "strict-sftp-candidate",
            feature = "restic-readiness"
        )));
        ensure!(env::var("RPOOL_R6_RECORD")? == "YES");
    }
    let scheduled_path = opt_in("RPOOL_R231_SCHEDULED")?;
    if scheduled_path {
        // Additive: the scheduled path never runs in a weaker configuration.
        ensure!(cfg!(all(
            feature = "restic-scheduled",
            feature = "strict-sftp-candidate"
        )));
        ensure!(opt_in("RPOOL_R231_READINESS")?, "scheduled path needs R231 readiness");
        ensure!(env::var("RPOOL_R6_RECORD")? == "YES");
        ensure!(env::var("RPOOL_R4_CRASH_SENDER")? == "YES");
        ensure!(
            env::var_os("RPOOL_R231_ASIDE").is_none(),
            "scheduled path has no weaker aside mode"
        );
    }
    ensure!(env::var("RPOOL_R4_DISPOSABLE")? == "YES" && env::var("RPOOL_R4_LOOPBACK")? == "YES");
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0);
    let scratch = PathBuf::from(env::var("RPOOL_R4_SCRATCH")?);
    ensure!(scratch.starts_with("/private/tmp") && scratch != Path::new("/private/tmp"));
    physical(&scratch)?;
    let m = scratch.metadata()?;
    ensure!(m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700);
    let (restic, pin) = pinned("RPOOL_R4_RESTIC")?;
    let (rclone, _) = pinned("RPOOL_R4_RCLONE")?;
    let root = tempfile::Builder::new()
        .prefix("r4-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(scratch)?
        .keep();
    ensure!(root.metadata()?.mode() & 0o7777 == 0o700);
    let lab = Lab {
        root,
        restic,
        pin,
        rclone,
    };
    profile(&lab.root, "publisher")?;
    if scheduled_path {
        // `repo` must not exist: it is the fresh freeze wrapper. `source` is populated there.
        for leaf in ["replicas", "oracle"] {
            private(&lab.root.join(leaf))?;
        }
        let s = scheduled::prepare(&lab)?;
        return loopback::with_server(&lab, || lab.exercise(s.id2(), Some(&s)));
    }
    for leaf in ["repo", "source", "replicas", "oracle"] {
        private(&lab.root.join(leaf))?;
    }
    let id = lab.repository()?;
    loopback::with_server(&lab, || lab.exercise(&id, None))
}

/// Offline contract of the R231 rename guard (no network, no tools, own tempdir).
#[test]
fn aside_guard_never_overwrites_and_restores() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in SENDER_SIDE {
        private(&root.join(name)).unwrap();
        put(&root.join(name).join("marker"), name).unwrap();
    }
    let before = state(&root).unwrap();
    let mut aside = Aside::new(&root);
    for name in SENDER_SIDE {
        aside.hold(name).unwrap();
    }
    aside.unreachable().unwrap();
    assert!(SENDER_SIDE.iter().all(|n| gone(&root.join(n)).unwrap()));
    assert!(aside.hold("elsewhere").is_err());
    aside.release().unwrap();
    assert_eq!(state(&root).unwrap(), before);
    // A recreated original name is never replaced; the aside copy is kept.
    aside.hold("repo").unwrap();
    private(&root.join("repo")).unwrap();
    assert!(aside.unreachable().is_err() && aside.release().is_err());
    drop(aside);
    assert!(!root.join("repo/marker").exists());
    let kept = fs::read_dir(&root)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".aside-repo-")
        })
        .count();
    assert_eq!(kept, 1);
    // Drop restores when it is safe to do so.
    let mut aside = Aside::new(&root);
    aside.hold("publisher").unwrap();
    drop(aside);
    assert!(root.join("publisher/marker").is_file());
}

#[test]
#[ignore = "requires two explicit disposable loopback consents and independently pinned tools"]
fn restic_pool_cycle() {
    // No Debug rendering: an I/O or decoding error could contain private input.
    if let Err(e) = cycle() {
        let location = e.downcast_ref::<io::Error>().map(io::Error::kind);
        panic!("R4 fixture failed ({location:?}); inspect the retained private fixture");
    }
}
