//! One isolated libtest process per step. Transfer only the two crypt trees,
//! never the temp directory. The public vector does not authenticate a CI run:
//! consume only the preceding job's artifact from this run and commit.
use super::*;
use crate::storage::reader::StorageReader;
use std::env;

const POOL: &str = "peer-test";
const FILE: &str = "vector.bin";
const VECTOR: &str = "rpool-public-peer-test-v1";
const PAYLOAD: &[u8] = b"RPool public cross-host fixture\n";

fn real(path: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        assert_eq!(m.file_attributes() & 0x400, 0, "reparse point");
    }
    assert!(m.is_dir() || m.is_file());
    Ok(m)
}

// Recreate files, not their permissions, links, alternate streams or timestamps.
fn transfer(src: &Path, dst: &Path, depth: usize) -> Result<()> {
    assert!(depth < 16 && real(src)?.is_dir() && real(dst)?.is_dir());
    assert!(fs::read_dir(dst)?.next().is_none());
    let mut count = 0;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .ok()
            .context("non-ASCII name")?;
        let m = real(&entry.path())?;
        if depth == 0 {
            assert!(matches!(name.as_str(), "1" | "2") && m.is_dir());
        } else {
            assert!(
                name.len() >= 26 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'v'))
            );
        }
        let target = dst.join(name);
        if m.is_dir() {
            fs::create_dir(&target)?;
            transfer(&entry.path(), &target, depth + 1)?;
        } else {
            assert!((32..=(4 << 20)).contains(&m.len()));
            let bytes = fs::read(entry.path())?;
            assert!(bytes.starts_with(b"RCLONE\0\0"));
            for marker in [PAYLOAD, VECTOR.as_bytes()] {
                assert!(!bytes.windows(marker.len()).any(|window| window == marker));
            }
            File::create_new(target)?.write_all(&bytes)?;
        }
        count += 1;
    }
    assert!(if depth == 0 { count == 2 } else { count > 0 });
    Ok(())
}

fn configure(root: &Path) -> Result<()> {
    let config = root.join("config");
    fs::create_dir(&config)?;
    let conf = root.join("rclone.conf");
    let password = crate::crypt::obscure::obscure(VECTOR)?;
    let mut text = String::new();
    for i in 1..=2 {
        let dir = root.join("objects").join(i.to_string());
        let base = dir.to_str().context("non-UTF8 temp path")?;
        assert!(dir.is_absolute() && !base.contains(['\r', '\n']));
        #[cfg(windows)]
        let base = base.replace('\\', "/");
        assert!(!base.contains('\\') && !base.starts_with("//"));
        text.push_str(&format!(
            "[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{base}\npassword = {password}\n\n"
        ));
    }
    fs::write(&conf, text)?;
    // SAFETY: dedicated ignored process, before any RPool workers or rclone calls.
    unsafe {
        for (key, _) in env::vars_os() {
            let upper = key.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("RCLONE_") || upper.starts_with("RPOOL_") {
                env::remove_var(key);
            }
        }
        env::set_var("RCLONE_CONFIG", conf);
        env::set_var("RPOOL_CONFIG_DIR", config);
    }
    crate::storage::admin::domains::update(
        &["b1=a1".into(), "b2=a2".into()],
        &["b1=g1".into(), "b2=g2".into()],
    )?;
    let mut pools = PoolStore::default();
    pools.pools.insert(
        POOL.into(),
        PoolDefinition {
            remotes: vec!["c1:".into(), "c2:".into()],
            data_shards: 1,
            parity_shards: 1,
            shard_size: crate::models::shard_size::ShardSize::from_mib(1)?,
            native_crypt: true,
            ..PoolDefinition::default()
        },
    );
    crate::pool::save_pool_store(&pools)?;
    Ok(())
}

fn publish(drive: &VirtualDrive, data: &[u8]) -> Result<()> {
    let intent = drive.begin(FILE)?;
    fs::write(drive.spool_path(&intent), data)?;
    drive.seal(intent)?;
    drive.sync()?;
    assert!(drive.state.lock().unwrap().pending.is_empty());
    Ok(())
}

fn read_cloud(drive: &VirtualDrive, rev: &Revision, expected: &[u8]) -> Result<()> {
    let Revision::Cloud { content, .. } = rev else {
        bail!("unexpected spool read")
    };
    assert_eq!(rev.size(), expected.len() as u64);
    for shard in &content.manifest.shards {
        assert!(drive.policy.remotes.contains(&shard.remote));
        assert!(shard.object.starts_with(&shard.remote) && !shard.object.contains(".."));
    }
    assert!(
        drive.read(rev, 0, expected.len())? == expected,
        "wrong revision bytes"
    );
    Ok(())
}

fn receive(drive: &VirtualDrive, first: &[u8], reply: Option<&[u8]>) -> Result<Revision> {
    drive.pull()?;
    let view = drive.view()?;
    assert_eq!(view.len(), 1);
    let head = &view[FILE];
    drive.pin_read(FILE, head)?;
    let events = drive.state.lock().unwrap().events.clone();
    assert_eq!(events.len(), 1 + usize::from(reply.is_some()));
    let mut original = head.clone();
    if let Some(bytes) = reply {
        let child = &events[head.id()];
        assert_eq!(child.worker, "reply");
        assert_eq!(child.parents.len(), 1);
        let id = child.parents[0].clone();
        let parent = &events[&id];
        assert_ne!(parent.device, child.device);
        original = Revision::Cloud {
            id,
            content: parent.content.clone().unwrap(),
        };
        read_cloud(drive, head, bytes)?;
    }
    let seed = &events[original.id()];
    assert!(seed.worker == "seed" && seed.path == FILE && seed.parents.is_empty());
    read_cloud(drive, &original, first)?;
    Ok(head.clone())
}

#[test]
#[ignore = "isolated local crypt peer; run alone with --ignored --exact --test-threads=1"]
fn cross_os_crypt_reopen() -> Result<()> {
    for arg in [
        "--ignored",
        "--exact",
        "--test-threads=1",
        "mount::virtual_drive::peer::cross_os_crypt_reopen",
    ] {
        assert!(env::args_os().any(|a| a == arg));
    }
    let step = env::var("RPOOL_PEER_STEP")?;
    assert!(matches!(step.as_str(), "seed" | "reply" | "confirm"));
    let exe = env::var("RPOOL_TEST_RCLONE")?;
    assert!(Path::new(&exe).is_absolute() && Path::new(&exe).is_file());
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let objects = root.join("objects");
    fs::create_dir(&objects)?;
    let out = if step != "confirm" {
        let path = PathBuf::from(env::var("RPOOL_PEER_OUT")?);
        assert!(path.is_absolute());
        if !path.try_exists()? {
            fs::create_dir(&path)?;
        }
        assert!(real(&path)?.is_dir() && fs::read_dir(&path)?.next().is_none());
        Some(path.canonicalize()?)
    } else {
        None
    };
    if step == "seed" {
        for account in ["1", "2"] {
            fs::create_dir(objects.join(account))?;
        }
    } else {
        let input = PathBuf::from(env::var("RPOOL_PEER_IN")?);
        assert!(input.is_absolute() && real(&input)?.is_dir());
        let input = input.canonicalize()?;
        if let Some(output) = &out {
            assert!(!input.starts_with(output) && !output.starts_with(&input));
        }
        transfer(&input, &objects, 0)?;
    }
    configure(root)?;
    let open = |worker: &str| -> Result<VirtualDrive> {
        let mut drive = VirtualDrive::open(&exe, POOL, &root.join(worker), worker, 64 << 20)?;
        drive.cache.mounted = Some(Arc::new(StorageReader::for_mount(
            &exe,
            &drive.policy.remotes,
            true,
        )?));
        Ok(drive)
    };
    let first = PAYLOAD.repeat(8192);
    let mut next = first.clone();
    next[65535..65537].copy_from_slice(b"V2");
    if step == "seed" {
        publish(&open("seed")?, &first)?;
        receive(&open("observer")?, &first, None)?;
    } else if step == "reply" {
        let reader = open("observer")?;
        let old = receive(&reader, &first, None)?;
        let editor = open("reply")?;
        assert_eq!(receive(&editor, &first, None)?.id(), old.id());
        publish(&editor, &next)?;
        drop(editor);
        reader.pull()?;
        let current = reader.view()?[FILE].clone();
        assert_ne!(current.id(), old.id());
        let error = reader.pin_read(FILE, &current).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<ReadPinError>(),
            Some(ReadPinError::PriorRevision)
        ));
        read_cloud(&reader, &old, &first)?;
        drop(reader);
        let reopened = receive(&open("observer")?, &first, Some(&next))?;
        assert_eq!(reopened.id(), current.id());
    } else {
        receive(&open("confirm")?, &first, Some(&next))?;
    }
    if let Some(out) = out {
        transfer(&objects, &out, 0)?;
    }
    Ok(())
}
