//! Pinned external executable, fresh offline repository, no credentials or pool.
use super::*;
use crate::drive_history::export_local::LocalRoot;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::process::Stdio;

#[test]
#[ignore = "requires an explicitly selected, pinned restic 0.20.0 executable"]
fn two_generations_inspection_only() -> anyhow::Result<()> {
    let executable = PathBuf::from(std::env::var_os("RPOOL_TEST_RESTIC").expect("test executable"));
    let sha256 = std::env::var("RPOOL_TEST_RESTIC_SHA256")?;
    assert!(executable.is_absolute() && executable.symlink_metadata()?.is_file());
    assert_eq!(
        format!("{:x}", Sha256::digest(fs::read(&executable)?)),
        sha256
    );
    let scratch = tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir()?)?;
    #[cfg(windows)]
    let base = scratch.path().to_owned();
    #[cfg(not(windows))]
    let base = scratch.path().canonicalize()?;
    let parent = LocalRoot::open(&base)?;
    let repo = parent.create_child("repository")?;
    let source = parent.create_child("source")?;
    let private = parent.create_child("credential")?;
    private.install_new("synthetic", |f| {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("random fixture");
        writeln!(f, "{}", data_encoding::HEXLOWER.encode(&bytes))?;
        Ok(())
    })?;
    // Supply normal drive-letter paths, not canonical Windows device paths.
    let req = Request {
        executable,
        sha256,
        repository: base.join("repository"),
        password_file: base.join("credential/synthetic"),
        action: Action::Snapshots,
    };
    let native = |args: &[&str]| -> anyhow::Result<()> {
        let output = process::command(&req.executable, &base)
            .args(["--no-cache", "--repo", "local:repository"])
            .args(args)
            .stdin(File::open(&req.password_file)?)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        anyhow::ensure!(output.success(), "offline setup failed");
        Ok(())
    };
    let cancel = AtomicBool::new(false);
    let inspect = |action: Action| {
        execute(
            &Request {
                action,
                ..req.clone()
            },
            "",
            &cancel,
        )
        .map(|r| r.data)
    };
    native(&["init"])?;
    let preview = || {
        inspect(Action::Preview {
            source: base.join("source"),
        })
    };
    fs::write(source.path().join("first.txt"), b"synthetic 1")?;
    if cfg!(windows) {
        assert!(matches!(preview(), Err(Problem::Path)));
    } else {
        assert!(matches!(preview()?, Data::Preview { files_new: 1, .. }));
    }
    for leaf in ["second.txt", "third.txt"] {
        native(&["backup", "--", base.join("source").to_str().unwrap()])?;
        fs::write(source.path().join(leaf), leaf.as_bytes())?;
    }
    let before = inventory::observe(&repo, &cancel)?;
    assert!(matches!(inspect(Action::Snapshots)?, Data::Snapshots {entries} if entries.len()==2));
    for read_data in [false, true] {
        assert!(
            matches!(inspect(Action::Check {read_data})?,Data::Check{read_data:actual,..} if actual==read_data)
        );
    }
    if !cfg!(windows) {
        assert!(matches!(
            preview()?,
            Data::Preview {
                files_new: 1,
                files_unmodified: 2,
                ..
            }
        ));
    }
    assert_eq!(inventory::observe(&repo, &cancel)?, before);
    assert!(fs::read_dir(repo.path().join("locks"))?.next().is_none());
    Ok(())
}
