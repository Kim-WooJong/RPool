//! Disposable, mount-free, network-free R7/R9 release qualification of the operator-only
//! recovery assurance commands (status, rehearse, retention preview) and of the scoped
//! scheduler's byte-cap denial, using a REAL pinned restic 0.20.0 and the REAL rpool binary.
//!
//! Explicitly run only `operator_assurance_cycle`:
//!   RPOOL_ASSURANCE_DISPOSABLE=YES \
//!   RPOOL_TEST_RESTIC=/abs/physical/restic RPOOL_TEST_RESTIC_SHA256=<independently pinned hex> \
//!   cargo test --features restic-assurance --test assurance_cycle \
//!     -- --ignored --exact operator_assurance_cycle --nocapture
//! Local-only build: the test refuses to run when `strict-sftp-candidate` is enabled. Takes
//! roughly 1-3 minutes (one real 60-second scheduler slot overlaps the assurance cycle).
//! Every child gets env_clear, a private profile and no network. All fixtures are fresh 0700
//! directories under the physical system temporary directory (the user temp volume on macOS).
//! Nothing is deleted or removed afterwards: the retained rpool-assurance-* directory holds
//! synthetic credentials, receipts and plaintext. Only fixed step labels are printed; no
//! path, ID, key, password, stdout or stderr is ever echoed.
//! Not exercised here (human steps): `scope-review`, remote verification, the GUI.
#![cfg(all(
    feature = "restic-assurance",
    any(target_os = "macos", target_os = "linux")
))]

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

/// Scope label only; no pool is contacted or required to exist.
const POOL: &str = "ci-assurance-scope";
const INTERVAL: u64 = 60;
/// Logical-source cap of the scoped job: far above the enrolled source, far below the grown one.
const CAP: u64 = 8 * 1024;
const GROWTH: usize = 32 * 1024;
const DAY: u64 = 86_400;
const COMMAND_LIMIT: Duration = Duration::from_secs(300);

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

/// One-line restic password: 64 hex digits and a newline.
fn password() -> String {
    format!("{}\n", data_encoding::HEXLOWER.encode(&random(32)))
}

/// 32 random raw bytes that can never pass for a text passphrase or a repeated placeholder.
fn raw_key() -> Vec<u8> {
    loop {
        let key = random(32);
        if key.iter().any(|b| *b != key[0]) && std::str::from_utf8(&key).is_err() {
            return key;
        }
    }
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

/// Independently pinned restic: physical path plus a SHA-256 that is recomputed here.
fn pinned() -> Result<(PathBuf, String)> {
    let path = PathBuf::from(var("RPOOL_TEST_RESTIC")?);
    executable(&path)?;
    let pin = var("RPOOL_TEST_RESTIC_SHA256")?.to_ascii_lowercase();
    ensure!(pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()));
    let mut hash = Sha256::new();
    io::copy(&mut File::open(&path)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == pin,
        "restic digest differs from the independent pin"
    );
    Ok((path, pin))
}

/// The directory rpool itself treats as the user temporary volume.
#[cfg(target_os = "macos")]
fn system_temp() -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: confstr accepts a null buffer with length zero and returns the required size.
    let len = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    ensure!(len > 1 && len <= 65536, "no user temporary directory");
    let mut buf = vec![0_u8; len];
    // SAFETY: buf is writable for the length passed.
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), len) };
    ensure!(
        n > 1 && n <= len && buf[n - 1] == 0,
        "invalid user temporary directory"
    );
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..n - 1])))
}

#[cfg(target_os = "linux")]
fn system_temp() -> Result<PathBuf> {
    Ok(env::temp_dir())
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
    eprintln!("assurance fixture: {step}");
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
        if start.elapsed() > COMMAND_LIMIT {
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

/// Non-zero exit and nothing on stdout: a refusal never prints evidence or a report.
fn refused(c: &mut Command, step: &str) -> Result<Out> {
    let o = run(c, step)?;
    ensure!(!o.ok, "{step}: command was not refused");
    ensure!(
        o.stdout.is_empty() || o.stdout.starts_with(b"{"),
        "{step}: unexpected refusal output"
    );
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

/// Assistant refusal: non-zero exit and a typed non-ok envelope.
fn ai_refused(o: &Out) -> Result<()> {
    ensure!(!o.ok, "assistant request was not refused");
    let v = json_line(&o.stdout)?;
    ensure!(
        v["schema"] == "rpool.assistant.v1"
            && v["outcome"] != "ok"
            && v["exit_code"].as_u64().is_some_and(|n| n != 0),
        "assistant refusal is not a typed non-ok envelope"
    );
    Ok(())
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v.get(key).and_then(Value::as_u64).context("missing number")
}

fn nullable(v: &Value, key: &str) -> Result<Option<u64>> {
    match v.get(key) {
        Some(Value::Null) => Ok(None),
        Some(x) => Ok(Some(x.as_u64().context("not an integer")?)),
        None => bail!("missing field"),
    }
}

fn signed(v: &Value, key: &str) -> Result<i64> {
    v.get(key).and_then(Value::as_i64).context("missing time")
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

/// What a restore into a fresh directory must contain: the physical ancestors of the source
/// as bare directories, then the exact source tree below it.
fn restored_layout(source: &Path, expected: &Tree) -> Result<Tree> {
    let relative = source.strip_prefix("/")?;
    let base = relative.to_str().context("source name")?;
    let mut out = Tree::new();
    let mut prefix = PathBuf::new();
    for part in relative.components() {
        prefix.push(part);
        out.insert(prefix.to_str().context("source name")?.to_owned(), None);
    }
    for (name, entry) in expected {
        out.insert(format!("{base}/{name}"), entry.clone());
    }
    Ok(out)
}

/// Every evidence receipt exactly as stored: name, bytes and mode.
fn receipts(dir: &Path) -> Result<BTreeMap<String, (Vec<u8>, u32)>> {
    let mut out = BTreeMap::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let m = item.path().symlink_metadata()?;
        ensure!(m.is_file(), "evidence entry is not a regular file");
        out.insert(
            item.file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("name"))?,
            (fs::read(item.path())?, m.mode() & 0o7777),
        );
    }
    Ok(out)
}

fn names(dir: &Path) -> Result<Vec<String>> {
    let mut v = Vec::new();
    for item in fs::read_dir(dir)? {
        v.push(
            item?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("name"))?,
        );
    }
    v.sort();
    Ok(v)
}

/// Command names of a clap help listing: rows indented by exactly two spaces, never prose
/// or wrapped description lines (which are indented much deeper).
fn first_words(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split_whitespace().next().map(str::to_owned))
        .collect()
}

/// Synthetic workspace: stable names, random bytes, an empty file and an empty directory.
fn populate(src: &Path) -> Result<()> {
    private(src)?;
    put(&src.join("alpha.bin"), random(512))?;
    put(&src.join("fixed.bin"), random(512))?;
    put(&src.join("empty.dat"), b"")?;
    private(&src.join("empty-dir"))?;
    private(&src.join("nested"))?;
    private(&src.join("nested/deep"))?;
    put(&src.join("nested/deep/leaf.txt"), random(64))?;
    Ok(())
}

/// Next distinct small generation: same names, new random bytes plus one new file.
fn mutate(src: &Path, generation: u32) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(src.join("alpha.bin"))?
        .write_all(&random(700 + generation as usize))?;
    put(
        &src.join(format!("gen-{generation}.bin")),
        random(300 + generation as usize),
    )?;
    Ok(())
}

struct Lab {
    root: PathBuf,
    rpool: PathBuf,
    restic: PathBuf,
    pin: String,
    password: PathBuf,
    repo: PathBuf,
    evidence: PathBuf,
    key: PathBuf,
    wrong_key: PathBuf,
    out: PathBuf,
    source: PathBuf,
}

struct Scoped {
    dir: PathBuf,
    repo: PathBuf,
    source: PathBuf,
}

impl Lab {
    fn base(&self, profile: &str) -> Command {
        isolated(&self.root, &self.rpool, profile)
    }

    /// Plain restic child (init, backup, version only; never used for any assertion target).
    fn restic(&self) -> Command {
        isolated(&self.root, &self.restic, "op")
    }

    fn init(&self, repo: &Path) -> Result<()> {
        ok(
            self.restic()
                .args(["--no-cache", "--repo"])
                .arg(repo)
                .arg("--password-file")
                .arg(&self.password)
                .arg("init"),
            "restic init with private password file",
        )?;
        Ok(())
    }

    /// Normal manual read-only inspection (or its assistant projection).
    fn manual(&self, repo: &Path, assistant: bool) -> Command {
        let mut c = self.base("op");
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

    /// Operator assurance prefix with the selected authentication key (or assistant projection).
    fn assurance(&self, key: &Path, assistant: bool) -> Command {
        let mut c = self.base("op");
        if assistant {
            c.arg("assistant");
        }
        c.args(["protection", "assurance", "--executable"])
            .arg(&self.restic)
            .args(["--sha256", &self.pin, "--repo"])
            .arg(&self.repo)
            .arg("--password-file")
            .arg(&self.password)
            .args(["--pool", POOL, "--evidence-dir"])
            .arg(&self.evidence)
            .arg("--evidence-key-file")
            .arg(key)
            .arg("--confirm-idle");
        c
    }

    fn sched(&self, profile: &str, repo: &Path) -> Command {
        let mut c = self.base(profile);
        c.args(["protection", "schedule", "--repo"]).arg(repo);
        c
    }

    /// Exact, distinct snapshot IDs and UTC seconds, newest first, from a normal read-only listing.
    fn listing(&self, repo: &Path) -> Result<Vec<(String, i64)>> {
        let out = ok(
            &mut self.manual(repo, false).arg("snapshots"),
            "list snapshots",
        )?;
        let v = json_line(&out)?;
        ensure!(v["operation"] == "snapshots" && v["version"] == "0.20.0");
        let mut rows = Vec::new();
        for entry in v["entries"].as_array().context("entries")? {
            let id = entry["id"].as_str().context("id")?;
            ensure!(object_id(id), "snapshot ID is not a full restic ID");
            let time =
                chrono::DateTime::parse_from_rfc3339(entry["time"].as_str().context("time")?)?;
            rows.push((id.to_owned(), time.timestamp()));
        }
        let mut sorted: Vec<_> = rows.iter().map(|r| r.0.clone()).collect();
        sorted.sort();
        sorted.dedup();
        ensure!(sorted.len() == rows.len(), "duplicate snapshot IDs");
        Ok(rows)
    }

    /// One real snapshot of the synthetic workspace; returns its exact new ID and time.
    fn snapshot(&self, known: &[(String, i64)]) -> Result<(String, i64)> {
        ok(
            self.restic()
                .args(["--no-cache", "--quiet", "--repo"])
                .arg(&self.repo)
                .arg("--password-file")
                .arg(&self.password)
                .args(["backup", "--host", "rpool-ci", "--one-file-system"])
                .arg(&self.source),
            "restic backup of the synthetic workspace",
        )?;
        let now = self.listing(&self.repo)?;
        let fresh: Vec<_> = now
            .iter()
            .filter(|r| !known.iter().any(|k| k.0 == r.0))
            .collect();
        ensure!(
            fresh.len() == 1 && now.len() == known.len() + 1,
            "backup did not add exactly one snapshot"
        );
        Ok(fresh[0].clone())
    }

    fn status(&self, step: &str) -> Result<Value> {
        let v = json_line(&ok(self.assurance(&self.key, false).arg("status"), step)?)?;
        ensure!(
            v["schema"] == "rpool.restic.assurance.v1",
            "unexpected status schema"
        );
        Ok(v)
    }

    fn retention(&self, key: &Path, zero: bool) -> Command {
        let mut c = self.assurance(key, false);
        c.arg("retention");
        if zero {
            c.args([
                "--keep-last",
                "0",
                "--keep-daily",
                "0",
                "--keep-weekly",
                "0",
                "--keep-monthly",
                "0",
                "--keep-yearly",
                "0",
                "--keep-within-days",
                "0",
                "--protect-verified",
                "all",
            ]);
        }
        c
    }

    /// Everything a refused operation must leave untouched.
    fn guard(&self) -> Result<Guard> {
        Ok(Guard {
            repo: tree(&self.repo)?,
            receipts: receipts(&self.evidence)?,
            out: names(&self.out)?,
        })
    }

    fn unchanged(&self, before: &Guard, step: &str) -> Result<()> {
        ensure!(
            tree(&self.repo)? == before.repo,
            "{step}: repository bytes changed"
        );
        ensure!(
            receipts(&self.evidence)? == before.receipts,
            "{step}: evidence changed"
        );
        ensure!(
            names(&self.out)? == before.out,
            "{step}: an output appeared"
        );
        Ok(())
    }
}

struct Guard {
    repo: Tree,
    receipts: BTreeMap<String, (Vec<u8>, u32)>,
    out: Vec<String>,
}

impl Lab {
    /// R7: three real snapshots, no-proof block, S2 rehearsal, health, retention, denials.
    fn assurance_cycle(&self) -> Result<()> {
        // ---- three distinct small random generations, strictly more than one second apart ----
        populate(&self.source)?;
        let mut known: Vec<(String, i64)> = Vec::new();
        let mut trees = Vec::new();
        for generation in 1..=3_u32 {
            if generation > 1 {
                thread::sleep(Duration::from_millis(1100));
                mutate(&self.source, generation)?;
            }
            trees.push(tree(&self.source)?);
            let fresh = self.snapshot(&known)?;
            known.push(fresh);
        }
        ensure!(trees[0] != trees[1] && trees[1] != trees[2] && trees[0] != trees[2]);
        let [(id1, t1), (id2, t2), (id3, t3)] =
            [known[0].clone(), known[1].clone(), known[2].clone()];
        ensure!(
            t1 < t2 && t2 < t3,
            "snapshots are not strictly ordered in time"
        );
        let listed = self.listing(&self.repo)?;
        ensure!(
            listed
                .iter()
                .map(|r| r.0.as_str())
                .eq([id3.as_str(), id2.as_str(), id1.as_str()]),
            "listing is not the three exact IDs, newest first"
        );
        ensure!(
            receipts(&self.evidence)?.is_empty(),
            "evidence directory is not fresh"
        );

        // Baseline of every repository byte before any assurance command ran.
        let repo_before = tree(&self.repo)?;
        ensure!(!repo_before.is_empty());

        // ---- no proof yet: unknown health and blocked retention ----
        let s = self.status("status without evidence")?;
        ensure!(number(&s, "snapshots")? == 3 && signed(&s, "newest_local_snapshot_at")? == t3);
        ensure!(s["last_remote_verified_at"].is_null() && s["last_rehearsed_at"].is_null());
        ensure!(s["remote_matches_newest"] == false && s["rehearsal_matches_newest"] == false);
        let r = json_line(&ok(
            &mut self.retention(&self.key, true),
            "retention without proof",
        )?)?;
        ensure!(r["schema"] == "rpool.restic.retention-preview.v1" && r["read_only"] == true);
        ensure!(r["deletion_authorized"] == false && r["physical_savings_guaranteed"] == false);
        ensure!(
            r["status"] == "blocked" && r["actionable"] == false,
            "retention was not blocked"
        );
        ensure!(
            r["blockers"]
                .as_array()
                .is_some_and(|b| b.iter().any(|c| c == "no_verified_evidence")),
            "missing no_verified_evidence blocker"
        );
        ensure!(
            r["plan"].is_null() && r["reclaim"].is_null(),
            "blocked retention leaked a plan"
        );
        ensure!(
            receipts(&self.evidence)?.is_empty(),
            "read-only commands created evidence"
        );

        // ---- real plaintext rehearsal of S2, the middle snapshot ----
        let s2_out = self.out.join("rehearsal-s2");
        let rehearsed = json_line(&ok(
            self.assurance(&self.key, false)
                .args(["rehearse", "--confirm-restore", &id2, "--to"])
                .arg(&s2_out),
            "rehearse the middle snapshot",
        )?)?;
        ensure!(rehearsed["schema"] == "rpool.restic.assurance-receipt.v1");
        let verified_at = number(&rehearsed, "verified_at")?;
        ensure!(verified_at >= u64::try_from(t3)? && verified_at <= unix());
        let result = &rehearsed["result"];
        ensure!(result["operation"] == "rehearsed");
        let files = trees[1].values().flatten().count() as u64;
        let bytes: u64 = trees[1].values().flatten().map(|v| v.len() as u64).sum();
        ensure!(
            number(result, "files")? == files && number(result, "bytes")? == bytes,
            "rehearsal counts differ"
        );
        // Exact bytes, empty file, empty directory and nothing else.
        ensure!(trees[1]["empty.dat"] == Some(Vec::new()) && trees[1]["empty-dir"].is_none());
        ensure!(
            tree(&s2_out)? == restored_layout(&self.source, &trees[1])?,
            "rehearsed plaintext differs from the S2 workspace"
        );
        let book = receipts(&self.evidence)?;
        ensure!(
            book.len() == 1,
            "rehearsal did not record exactly one receipt"
        );
        for (name, (data, mode)) in &book {
            ensure!(
                name.starts_with("ev1-")
                    && *mode == 0o400
                    && !data.is_empty()
                    && data.len() <= 1024
            );
        }

        // ---- health: remote unknown, rehearsal is not the newest ----
        let s = self.status("status after rehearsal")?;
        ensure!(number(&s, "snapshots")? == 3 && signed(&s, "newest_local_snapshot_at")? == t3);
        ensure!(
            nullable(&s, "last_rehearsed_at")? == Some(verified_at),
            "rehearsal time not recorded"
        );
        ensure!(
            s["last_remote_verified_at"].is_null(),
            "remote evidence appeared in a local-only run"
        );
        ensure!(
            s["remote_matches_newest"] == false,
            "remote claimed to match newest"
        );
        ensure!(
            s["rehearsal_matches_newest"] == false,
            "rehearsal of S2 claimed to be the newest"
        );

        // ---- zero calendar retention keeps the newest (S3) and the rehearsed S2 only ----
        let r = json_line(&ok(
            &mut self.retention(&self.key, true),
            "retention with zero calendar rules",
        )?)?;
        ensure!(r["read_only"] == true && r["deletion_authorized"] == false);
        ensure!(r["physical_savings_guaranteed"] == false);
        ensure!(r["status"] == "candidates_available" && r["actionable"] == true);
        ensure!(r["blockers"].as_array().is_some_and(Vec::is_empty));
        let sn = &r["snapshots"];
        ensure!(number(sn, "total")? == 3 && number(sn, "verified")? == 1);
        ensure!(number(sn, "verified_records_unmatched")? == 0);
        ensure!(signed(sn, "newest_time")? == t3 && signed(sn, "oldest_time")? == t1);
        ensure!(nullable(sn, "newer_than_last_verified")? == Some(1));
        let p = &r["plan"];
        ensure!(number(p, "keep")? == 2 && number(p, "restore_points_after")? == 2);
        ensure!(
            number(p, "forget_candidates")? == 1,
            "exactly the oldest snapshot must be a candidate"
        );
        ensure!(number(p, "verified_kept")? == 1 && number(p, "unverified_kept")? == 1);
        ensure!(number(p, "verified_candidates")? == 0);
        let by = &p["kept_by"];
        ensure!(number(by, "newest")? == 1 && number(by, "verified")? == 1);
        for rule in [
            "last",
            "within",
            "daily",
            "weekly",
            "monthly",
            "yearly",
            "unclassified",
        ] {
            ensure!(number(by, rule)? == 0, "a calendar rule kept a snapshot");
        }
        ensure!(
            signed(p, "oldest_kept_time")? == t2,
            "S2 is not the oldest kept snapshot"
        );
        ensure!(
            signed(p, "oldest_candidate_time")? == t1 && signed(p, "newest_candidate_time")? == t1
        );
        ensure!(r["reclaim"]["guarantee"] == "estimate-only" && r["reclaim"]["status"] != "none");
        let book = receipts(&self.evidence)?;
        ensure!(book.len() == 1, "a read-only command changed the evidence");

        // ---- denials leave repository, evidence and outputs untouched ----
        let before = self.guard()?;
        ensure!(
            before.repo == repo_before,
            "repository changed during rehearsal or reads"
        );

        // Wrong (but otherwise valid) authentication key, only detectable once a receipt exists.
        let denied = self.out.join("denied-key");
        refused(
            self.assurance(&self.wrong_key, false).arg("status"),
            "status with the wrong key",
        )?;
        refused(
            &mut self.retention(&self.wrong_key, true),
            "retention with the wrong key",
        )?;
        refused(
            self.assurance(&self.wrong_key, false)
                .args(["rehearse", "--confirm-restore", &id3, "--to"])
                .arg(&denied),
            "rehearse with the wrong key",
        )?;
        ensure!(
            !denied.try_exists()?,
            "wrong-key rehearsal created an output"
        );
        self.unchanged(&before, "wrong key")?;

        // Occupied outputs: an unrelated directory and the earlier rehearsal itself.
        let occupied = self.out.join("occupied");
        private(&occupied)?;
        let marker = random(48);
        put(&occupied.join("marker.bin"), &marker)?;
        let before = self.guard()?;
        let occupied_tree = tree(&occupied)?;
        let s2_tree = tree(&s2_out)?;
        refused(
            self.assurance(&self.key, false)
                .args(["rehearse", "--confirm-restore", &id3, "--to"])
                .arg(&occupied),
            "rehearse into an occupied directory",
        )?;
        refused(
            self.assurance(&self.key, false)
                .args(["rehearse", "--confirm-restore", &id1, "--to"])
                .arg(&s2_out),
            "rehearse over the earlier rehearsal",
        )?;
        ensure!(
            tree(&occupied)? == occupied_tree && tree(&s2_out)? == s2_tree,
            "an occupied output was modified"
        );
        self.unchanged(&before, "occupied output")?;

        // ---- local-only build: no strict remote and no assistant write surface ----
        let before = self.guard()?;
        let help = ok(
            &mut self.base("op").args(["protection", "assurance", "--help"]),
            "assurance help",
        )?;
        let words = first_words(&help);
        for expected in ["status", "rehearse", "retention"] {
            ensure!(
                words.iter().any(|w| w == expected),
                "assurance help lacks a local command"
            );
        }
        ensure!(
            !words.iter().any(|w| w == "verify-remote"),
            "remote verification is exposed"
        );
        let help = ok(
            &mut self.base("op").args(["protection", "--help"]),
            "protection help",
        )?;
        let words = first_words(&help);
        for hidden in ["recovery", "retire-plan"] {
            ensure!(
                !words.iter().any(|w| w == hidden),
                "a strict remote command is exposed"
            );
        }
        refused(
            self.assurance(&self.key, false).arg("verify-remote"),
            "verify-remote in a local build",
        )?;
        refused(
            self.base("op")
                .args(["protection", "recovery", "inspect", "--record"])
                .arg(self.root.join("none")),
            "recovery in a local build",
        )?;
        let ai_to = self.out.join("assistant-denied");
        for (label, assistant_args) in [
            ("assistant assurance status", vec!["status"]),
            ("assistant assurance retention", vec!["retention"]),
            (
                "assistant assurance rehearse",
                vec![
                    "rehearse",
                    "--confirm-restore",
                    id3.as_str(),
                    "--to",
                    "AI_TO",
                ],
            ),
        ] {
            let mut c = self.assurance(&self.key, true);
            for a in assistant_args {
                if a == "AI_TO" {
                    c.arg(&ai_to);
                } else {
                    c.arg(a);
                }
            }
            ai_refused(&refused(&mut c, label)?)?;
        }
        let o = refused(
            self.manual(&self.repo, true)
                .args(["restore", "--snapshot", &id3, "--to"])
                .arg(&ai_to)
                .arg("--confirm-restore"),
            "assistant restore",
        )?;
        ai_refused(&o)?;
        let o = refused(
            self.manual(&self.repo, true)
                .args(["backup", "--source"])
                .arg(&self.source)
                .args(["--confirm", &"0".repeat(64)]),
            "assistant backup",
        )?;
        ai_refused(&o)?;
        ensure!(
            !ai_to.try_exists()?,
            "an assistant request created an output"
        );
        self.unchanged(&before, "local-only exposure checks")?;

        // ---- originals: byte-identical repository, exact snapshot set, one receipt ----
        ensure!(
            tree(&self.repo)? == repo_before,
            "repository files differ from the baseline"
        );
        ensure!(self.listing(&self.repo)? == listed, "snapshot set changed");
        ensure!(
            receipts(&self.evidence)?.len() == 1,
            "unexpected number of receipts"
        );
        eprintln!(
            "assurance fixture: S2 rehearsed exactly, retention, health and denials verified"
        );
        Ok(())
    }

    fn scoped_status(&self, job: &Scoped) -> Result<Value> {
        let v = json_line(&ok(
            &mut self.sched("r9", &job.repo).arg("status"),
            "scoped status",
        )?)?;
        ensure!(
            v["schema"] == "rpool.restic.schedule.scoped.v1" && v["interval_seconds"] == INTERVAL,
            "unexpected scoped status"
        );
        Ok(v)
    }

    /// R9: enrol small inside the cap now; the caller later grows the source and calls this
    /// again to wait for the real slot and verify the byte-cap duty denial.
    fn scoped_enrol(&self, job: &Scoped) -> Result<Value> {
        let now = unix();
        let minute = |t: u64| (t % DAY) / 60;
        let start = minute(now + DAY - 2 * 3600);
        let end = minute(now + 2 * 3600);
        let clock = |m: u64| format!("{:02}:{:02}", m / 60, m % 60);
        let expires = (now + DAY).to_string();
        let mut c = self.sched("r9", &job.repo);
        c.arg("enrol-scoped")
            .arg("--source")
            .arg(&job.source)
            .arg("--executable")
            .arg(&self.restic)
            .args(["--sha256", &self.pin, "--password-file"])
            .arg(&self.password)
            .args(["--interval-seconds", &INTERVAL.to_string()])
            .args([
                "--window-start-utc",
                &clock(start),
                "--window-end-utc",
                &clock(end),
            ])
            .args([
                "--expires-at",
                &expires,
                "--max-source-bytes",
                &CAP.to_string(),
            ])
            .args(["--confirm-dedicated", "--allow-unattended-backup"]);
        let v = json_line(&ok(&mut c, "enrol scoped job under the byte cap")?)?;
        ensure!(
            v["schema"] == "rpool.restic.schedule.scoped.v1",
            "unexpected enrol schema"
        );
        let j = &v["journal"];
        ensure!(j["phase"] == "ready" && number(j, "missed_slots")? == 0);
        ensure!(nullable(j, "last_saved_slot")?.is_none());
        ensure!(number(j, "next_due")? == number(j, "enrolled_at")? + INTERVAL);
        let s = &v["scope"];
        ensure!(number(s, "max_source_bytes")? == CAP && number(s, "expires_at")? == now + DAY);
        ensure!(s["review_required"] == false && s["window_start_utc"] == clock(start).as_str());
        ensure!(s["window_end_utc"] == clock(end).as_str() && s["max_growth_bytes"].is_null());
        Ok(v)
    }

    fn scoped_denial(&self, job: &Scoped, enrolled: &Value) -> Result<()> {
        ensure!(
            tree(&job.source)?
                .values()
                .flatten()
                .map(|v| v.len() as u64)
                .sum::<u64>()
                <= CAP,
            "fixture was already above the cap at enrolment"
        );
        ensure!(
            self.listing(&job.repo)?.is_empty(),
            "enrolment saved a snapshot"
        );
        // Same directory identity, stable synthetic names: only one new, oversized file.
        put(&job.source.join("grown.bin"), random(GROWTH))?;
        ensure!(
            tree(&job.source)?
                .values()
                .flatten()
                .map(|v| v.len() as u64)
                .sum::<u64>()
                > CAP
        );

        let slot = number(&enrolled["journal"], "next_due")?;
        let remaining = slot.saturating_sub(unix());
        ensure!(
            remaining <= INTERVAL + 5,
            "next slot is further away than one interval"
        );
        eprintln!(
            "assurance fixture: waiting for the real due slot (at most {}s)",
            remaining + 45
        );
        let deadline = Instant::now() + Duration::from_secs(remaining + 45);
        loop {
            let v = self.scoped_status(job)?;
            if v["due"] == true {
                ensure!(
                    v["clock_ok"] == true
                        && v["scope"]["window_open"] == true
                        && v["scope"]["expired"] == false
                );
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "scoped slot was not due within the bound"
            );
            thread::sleep(Duration::from_secs(2));
        }

        let o = refused(
            &mut self.sched("r9", &job.repo).arg("run-due"),
            "run-due above the source cap",
        )?;
        ensure!(
            o.stderr.contains("exceeds the approved cap"),
            "cap alert missing"
        );
        ensure!(
            o.stderr.contains("held (ScopeHeld)"),
            "scope hold alert missing"
        );
        ensure!(
            self.listing(&job.repo)?.is_empty(),
            "a denied duty saved a snapshot"
        );
        let v = self.scoped_status(job)?;
        ensure!(
            v["journal"]["phase"] == "scope-held",
            "job is not held for scope review"
        );
        ensure!(
            nullable(&v["journal"], "last_saved_slot")?.is_none(),
            "a save was recorded"
        );
        ensure!(v["scope"]["review_required"] == true && v["due"] == false);
        ensure!(
            number(&v["scope"], "max_source_bytes")? == CAP,
            "scope changed"
        );

        // A held job neither retries nor changes anything.
        let policy = fs::read(job.dir.join("rpool-restic-schedule-v1/policy"))?;
        let state = fs::read(job.dir.join("rpool-restic-schedule-v1/state"))?;
        refused(
            &mut self.sched("r9", &job.repo).arg("run-due"),
            "second run-due on the held job",
        )?;
        ensure!(
            fs::read(job.dir.join("rpool-restic-schedule-v1/policy"))? == policy,
            "policy changed"
        );
        ensure!(
            fs::read(job.dir.join("rpool-restic-schedule-v1/state"))? == state,
            "held state changed"
        );
        ensure!(
            self.listing(&job.repo)?.is_empty(),
            "a held job saved a snapshot"
        );
        eprintln!("assurance fixture: byte-cap duty denied, job held, no snapshot");
        Ok(())
    }
}

fn cycle() -> Result<()> {
    ensure!(
        !cfg!(feature = "strict-sftp-candidate"),
        "this qualification is for the local-only build; do not enable strict-sftp-candidate"
    );
    ensure!(
        var("RPOOL_ASSURANCE_DISPOSABLE")? == "YES",
        "RPOOL_ASSURANCE_DISPOSABLE must be YES"
    );
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0, "refusing to run as root");
    let (restic, pin) = pinned()?;
    let rpool = PathBuf::from(env!("CARGO_BIN_EXE_rpool"));
    ensure!(rpool.is_absolute() && rpool.is_file());

    let temp = system_temp()?.canonicalize()?;
    physical(&temp)?;
    let root = tempfile::Builder::new()
        .prefix("rpool-assurance-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&temp)?
        .keep();
    ensure!(root.metadata()?.mode() & 0o7777 == 0o700 && root.metadata()?.uid() == uid);
    physical(&root)?;
    // The executable must not live in the fixture, and nothing here may be a link.
    ensure!(!restic.starts_with(&root) && !rpool.starts_with(&root));
    for name in ["op", "r9"] {
        profile(&root, name)?;
    }
    for name in ["secret", "keys", "evidence", "out", "assure"] {
        private(&root.join(name))?;
    }
    put(&root.join("rclone.conf"), b"")?;
    let pw = root.join("secret/password");
    put(&pw, password())?;
    let (key, wrong_key) = (root.join("keys/evidence.key"), root.join("keys/other.key"));
    let (a, b) = (raw_key(), raw_key());
    ensure!(a != b);
    put(&key, a)?;
    put(&wrong_key, b)?;
    let lab = Lab {
        repo: root.join("assure/repo"),
        evidence: root.join("evidence"),
        out: root.join("out"),
        source: root.join("workspace-main"),
        password: pw,
        key,
        wrong_key,
        rpool,
        restic,
        pin,
        root: root.clone(),
    };

    let version: Value = serde_json::from_slice(&ok(
        lab.restic().args(["--json", "version"]),
        "restic version",
    )?)?;
    ensure!(version["message_type"] == "version" && version["version"] == "0.20.0");

    private(&lab.repo)?;
    lab.init(&lab.repo)?;
    let job = Scoped {
        dir: root.join("r9-job"),
        repo: root.join("r9-job/repo"),
        source: root.join("workspace-r9"),
    };
    private(&job.dir)?;
    private(&job.repo)?;
    lab.init(&job.repo)?;
    populate(&job.source)?;
    // Fresh and small first: the first slot starts ~60 s from now and overlaps the R7 cycle.
    let enrolled = lab.scoped_enrol(&job)?;
    lab.assurance_cycle()?;
    lab.scoped_denial(&job, &enrolled)
}

#[test]
#[ignore = "disposable, real restic and one real 60-second slot; requires RPOOL_ASSURANCE_DISPOSABLE=YES, RPOOL_TEST_RESTIC and RPOOL_TEST_RESTIC_SHA256"]
fn operator_assurance_cycle() {
    // Messages above are fixed labels only; no stream, path, ID or secret is interpolated.
    if let Err(e) = cycle() {
        panic!("assurance fixture failed: {e:#}; inspect the retained private fixture");
    }
}
