//! End-to-end release qualification against disposable local encrypted replicas.
//! Each ignored case runs alone: the test process changes its fixture profile.
use crate::mount::history_bridge::VirtualDrive;
use crate::prelude::*;

mod peer;
mod text;
mod undo;

const POOL: &str = "collections-local";

struct Pc {
    config: PathBuf,
    rclone_conf: PathBuf,
}

impl Pc {
    fn activate(&self) {
        std::env::set_var("RPOOL_CONFIG_DIR", &self.config);
        std::env::set_var("RCLONE_CONFIG", &self.rclone_conf);
    }
}

fn root() -> tempfile::TempDir {
    assert_eq!(std::env::var("RPOOL_QA_DISPOSABLE").as_deref(), Ok("YES"));
    let parent = crate::drive_history::export_local::user_temp_dir().unwrap();
    tempfile::Builder::new().prefix("rp-qa-").tempdir_in(parent.canonicalize().unwrap()).unwrap()
}

fn rclone() -> String {
    let cmd = std::env::var("RPOOL_TEST_RCLONE").unwrap();
    assert!(Path::new(&cmd).is_absolute() && Path::new(&cmd).is_file());
    cmd
}

fn setup(temp: &Path, _tool: &str) -> (Pc, Pc) {
    use zeroize::Zeroizing;
    let mut text = Zeroizing::new(String::new());
    for i in 1..=2 {
        let data = temp.join(format!("data{i}"));
        fs::create_dir(&data).unwrap();
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut bytes[..]).unwrap();
        let local = Zeroizing::new(data_encoding::HEXLOWER.encode(&bytes[..]));
        let password = Zeroizing::new(crate::crypt::obscure::obscure(local.as_bytes()).unwrap());
        text.push_str(&format!("[b{i}]\ntype = local\n\n[c{i}]\ntype = crypt\nremote = b{i}:{}\npassword = ", data.display()));
        text.push_str(&password);
        text.push_str("\n\n");
    }
    let pc = |name: &str| {
        let home = temp.join(name);
        let config = home.join("config");
        fs::create_dir_all(&config).unwrap();
        let rclone_conf = home.join("rclone.conf");
        fs::write(&rclone_conf, text.as_bytes()).unwrap();
        let pc = Pc { config, rclone_conf };
        pc.activate();
        crate::storage::admin::domains::update(
            &["b1=a1".into(), "b2=a2".into()], &["b1=g1".into(), "b2=g2".into()],
        ).unwrap();
        let mut store = crate::pool::load_pool_store().unwrap();
        store.pools.insert(POOL.to_owned(), PoolDefinition {
            remotes: vec!["c1:".into(), "c2:".into()],
            shard_size: crate::models::shard_size::ShardSize::from_mib(1).unwrap(),
            data_shards: 1, parity_shards: 1,
            native_crypt: std::env::var_os("RPOOL_TEST_NATIVE_COLLECTIONS").is_some(),
            ..PoolDefinition::default()
        });
        crate::pool::save_pool_store(&store).unwrap();
        pc
    };
    (pc("pc-a"), pc("pc-b"))
}

fn open(rclone: &str, root: &Path, worker: &str) -> VirtualDrive {
    let drive = VirtualDrive::open(rclone, POOL, root, worker, 64 << 20).unwrap();
    fs::write(root.join("pool-worker.json"), serde_json::to_vec(worker).unwrap()).unwrap();
    drive
}

fn queue(drive: &VirtualDrive, path: &str, bytes: &[u8]) {
    drive.peer_read_pins.lock().unwrap().clear();
    let visible = drive.view().unwrap().get(path).cloned();
    if let Some(revision) = &visible { drive.pin_read(path, revision).unwrap(); }
    let intent = drive.begin_observed(path, visible.as_ref()).unwrap();
    fs::write(drive.spool_path(&intent), bytes).unwrap();
    drive.seal(intent).unwrap();
}

fn write(drive: &VirtualDrive, path: &str, bytes: &[u8]) -> String {
    queue(drive, path, bytes);
    drive.sync().unwrap();
    drive.view().unwrap()[path].id().to_owned()
}
