use super::{archive::Store, restore, resume::execute};
use crate::prelude::*;

fn cipher_bytes(root: &Path) -> BTreeMap<PathBuf, blake3::Hash> {
    let mut pending = vec![root.to_owned()];
    let mut seen = BTreeMap::new();
    while let Some(dir) = pending.pop() {
        for path in fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
        {
            if path.is_dir() {
                pending.push(path);
            } else {
                seen.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    blake3::hash(&fs::read(path).unwrap()),
                );
            }
        }
    }
    seen
}

#[test]
#[ignore = "uses an isolated rclone config; run single-threaded"]
fn interrupted_backup_resumes_without_republishing_verified_objects() {
    let rclone = std::env::var("RPOOL_TEST_RCLONE").unwrap_or_else(|_| "rclone".into());
    #[cfg(windows)]
    let temp = tempfile::tempdir_in(
        crate::drive_history::export_local::user_temp_dir()
            .unwrap()
            .parent()
            .unwrap(),
    )
    .unwrap();
    #[cfg(not(windows))]
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for name in ["config", "cloud", "source", "scratch"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    let cloud = root.join("cloud");
    let source = root.join("source");
    let conf = root.join("rclone.conf");
    let pw = std::process::Command::new(&rclone)
        .args(["obscure", "synthetic-resume-ci"])
        .output()
        .unwrap();
    assert!(pw.status.success());
    let cloud_path = cloud.to_string_lossy();
    let cloud_path = cloud_path
        .trim_start_matches(r"\\?\")
        .replace(char::from(92), "/");
    let config = format!(
        "[cipher]\ntype = crypt\nremote = {}\npassword = {}\n",
        cloud_path,
        String::from_utf8(pw.stdout).unwrap().trim()
    );
    fs::write(&conf, &config).unwrap();
    // Run ignored test alone; these variables name only synthetic roots.
    unsafe {
        std::env::set_var("RCLONE_CONFIG", &conf);
        std::env::set_var("RPOOL_CONFIG_DIR", root.join("config"));
    }
    #[cfg(target_os = "linux")]
    unsafe {
        std::env::set_var("TMPDIR", root.join("scratch"));
    }
    let pool = "backup-resume-fixture";
    let job = "resume-fixture";
    let mut pools = crate::pool::load_pool_store().unwrap();
    let p = PoolDefinition {
        remotes: vec!["cipher:data".into()],
        data_shards: 1,
        parity_shards: 0,
        retries: 1,
        ..PoolDefinition::default()
    };
    pools.pools.insert(pool.into(), p.clone());
    crate::pool::save_pool_store(&pools).unwrap();
    let store = || Store::new(&rclone, pool).unwrap();
    let run = |resume| execute(store(), pool, job, &source, resume);
    fs::write(source.join("a.txt"), b"first verified").unwrap();
    fs::write(source.join("b.txt"), b"second independent").unwrap();
    crate::mount::crash::arm("backup.before_upload");
    assert!(format!("{:#}", run(false).unwrap_err()).contains("injected crash"));
    assert!(cipher_bytes(&cloud).is_empty());
    assert!(format!("{:#}", run(false).unwrap_err()).contains("unfinished"));
    crate::mount::crash::arm("backup.after_blob");
    assert!(format!("{:#}", run(true).unwrap_err()).contains("injected crash"));
    assert!(store().catalog(job, true).unwrap().indices.is_empty());
    let first = cipher_bytes(&cloud);
    assert!(!first.is_empty());
    fs::write(source.join("a.txt"), b"other verified").unwrap();
    assert!(format!("{:#}", run(true).unwrap_err()).contains("source changed"));
    fs::write(source.join("a.txt"), b"first verified").unwrap();
    pools.pools.get_mut(pool).unwrap().workers += 1;
    crate::pool::save_pool_store(&pools).unwrap();
    assert!(format!("{:#}", run(true).unwrap_err()).contains("configuration changed"));
    pools.pools.insert(pool.into(), p);
    crate::pool::save_pool_store(&pools).unwrap();
    assert_eq!(cipher_bytes(&cloud), first);
    crate::mount::crash::arm("backup.after_index");
    assert!(format!("{:#}", run(true).unwrap_err()).contains("injected crash"));
    let visible = store().catalog(job, true).unwrap();
    assert_eq!(visible.indices.len(), 1);
    let id = visible.indices.keys().next().unwrap().clone();
    let before = cipher_bytes(&cloud);
    for (name, digest) in first {
        assert_eq!(before.get(&name), Some(&digest));
    }
    run(true).unwrap();
    run(true).unwrap();
    assert_eq!(cipher_bytes(&cloud), before);
    assert_eq!(
        store()
            .catalog(job, true)
            .unwrap()
            .indices
            .keys()
            .collect::<Vec<_>>(),
        [&id]
    );
    let output = root.join("restored");
    restore(&store(), job, &id, &output).unwrap();
    assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"first verified");
    assert_eq!(
        fs::read(output.join("b.txt")).unwrap(),
        b"second independent"
    );
}
