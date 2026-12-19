//! Fail-closed, fixed crypt-over-SFTP routes for the strict backup candidate.
use crate::storage::reader::StorageReader;
use serde_json::Value;
use std::path::Path;

/// Load the candidate once: never fall back to rclone for a configured route.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, feature = "windows-strict-backup")
))]
pub(super) fn load(
    path: &Path,
    remotes: &[String],
    config: &Value,
    before_connect: impl FnOnce(&str, &[&Path]) -> anyhow::Result<()>,
) -> anyhow::Result<StorageReader> {
    fixed::load(path, remotes, config, before_connect)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, feature = "windows-strict-backup")
)))]
pub(super) fn load(
    _path: &Path,
    _remotes: &[String],
    _config: &Value,
    _before_connect: impl FnOnce(&str, &[&Path]) -> anyhow::Result<()>,
) -> anyhow::Result<StorageReader> {
    anyhow::bail!("fixed SFTP backup routes unavailable for this target")
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, feature = "windows-strict-backup")
))]
mod fixed {
    use super::*;
    use crate::crypt::{
        cipher::Cipher,
        options::{CryptConfig, NameMode},
    };
    use crate::storage::{
        reference::BackendId, sftp_atomic::AtomicSftp, sftp_ssh::PinnedSsh, traits::StorageBackend,
    };
    use anyhow::{ensure, Context, Result};
    use serde::{
        de::{self, MapAccess, Visitor},
        Deserialize, Deserializer,
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        fmt,
        path::PathBuf,
        sync::Arc,
    };
    #[cfg(unix)]
    use std::{
        fs::{self, Metadata, OpenOptions},
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    use zeroize::{Zeroize, Zeroizing};

    const FILE_LIMIT: u64 = 256 * 1024;
    const ROUTE_LIMIT: usize = 32;
    const ALIAS_LIMIT: usize = 128;
    // Leave space in the transport's 4096-byte path budget for encrypted object names.
    const ROOT_LIMIT: usize = 3072;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RouteFile {
        version: u8,
        #[serde(deserialize_with = "unique_routes")]
        routes: BTreeMap<String, Route>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Route {
        ssh_executable: PathBuf,
        host: String,
        port: u16,
        user: String,
        identity_file: PathBuf,
        known_hosts_file: PathBuf,
        sftp_root: String,
    }

    /// A regular map deserializer silently keeps the last duplicate JSON key.
    fn unique_routes<'de, D>(deserializer: D) -> Result<BTreeMap<String, Route>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = BTreeMap<String, Route>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded mapping of unique route aliases")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Self::Value, A::Error> {
                let mut routes = BTreeMap::new();
                while let Some(alias) = input.next_key::<String>()? {
                    if routes.len() == ROUTE_LIMIT || routes.contains_key(&alias) {
                        return Err(de::Error::custom(
                            "duplicate or too many SFTP route aliases",
                        ));
                    }
                    routes.insert(alias, input.next_value()?);
                }
                Ok(routes)
            }
        }
        deserializer.deserialize_map(Unique)
    }

    #[cfg(unix)]
    fn euid() -> u32 {
        // SAFETY: geteuid takes no arguments and cannot fail.
        unsafe { libc::geteuid() }
    }

    #[cfg(unix)]
    type Stamp = (u64, u64, u32, u64, i64, i64, i64, i64);

    #[cfg(unix)]
    fn config_stamp(meta: &Metadata) -> Result<Stamp> {
        ensure!(
            meta.is_file()
                && meta.uid() == euid()
                && meta.mode() & 0o7077 == 0
                && meta.nlink() == 1
                && (1..=FILE_LIMIT).contains(&meta.len()),
            "fixed SFTP route file must be a private, single-link, current-user-owned regular file of at most 256 KiB"
        );
        Ok((
            meta.dev(),
            meta.ino(),
            meta.mode(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        ))
    }

    #[cfg(unix)]
    fn read_routes(path: &Path) -> Result<RouteFile> {
        let path = std::path::absolute(path).context("resolve fixed SFTP route file path")?;
        let normalized: PathBuf = path.components().collect();
        ensure!(
            normalized.as_os_str() == path.as_os_str()
                && !path
                    .components()
                    .any(|p| matches!(p, std::path::Component::ParentDir)),
            "fixed SFTP route file path must not traverse parent directories"
        );
        crate::storage::sftp_ssh::check_local_parents(&path)?;
        let meta = fs::symlink_metadata(&path).context("inspect fixed SFTP route file")?;
        let observed = config_stamp(&meta)?;
        #[cfg(target_os = "macos")]
        crate::storage::sftp_ssh::check_local_acl(&path, &meta)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .context("open fixed SFTP route file")?;
        ensure!(
            config_stamp(&file.metadata()?)? == observed,
            "fixed SFTP route file changed before reading"
        );
        let mut bytes = Zeroizing::new(Vec::new());
        (&mut file).take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == observed.3
                && config_stamp(&file.metadata()?)? == observed
                && config_stamp(&fs::symlink_metadata(&path)?)? == observed,
            "fixed SFTP route file changed during reading"
        );
        decode(&bytes)
    }

    #[cfg(windows)]
    fn read_routes(path: &Path) -> Result<RouteFile> {
        let bytes = Zeroizing::new(crate::storage::sftp_ssh::read_windows_route_file(
            path, FILE_LIMIT,
        )?);
        decode(&bytes)
    }

    /// Serde also accepts struct fields positionally. Require real JSON maps
    /// and still deserialize the original bytes to catch duplicate keys.
    fn decode(bytes: &[u8]) -> Result<RouteFile> {
        let shape: Value = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid fixed SFTP document"))?;
        ensure!(
            shape
                .get("routes")
                .and_then(Value::as_object)
                .is_some_and(|map| map.values().all(Value::is_object)),
            "fixed SFTP document requires a map of route objects"
        );
        serde_json::from_slice(bytes).map_err(|error| {
            // Serde diagnostics may include arbitrary keys/values from the input.
            anyhow::anyhow!(
                "invalid fixed SFTP route JSON at line {}, column {}",
                error.line(),
                error.column()
            )
        })
    }

    fn valid_alias(alias: &str) -> bool {
        !alias.is_empty()
            && alias.len() <= ALIAS_LIMIT
            && alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }

    fn valid_root(root: &str) -> bool {
        root.len() <= ROOT_LIMIT
            && !root
                .chars()
                .any(|c| c.is_control() || matches!(c, '\\' | ':'))
            && root.strip_prefix('/').is_some_and(|rest| {
                rest.split('/')
                    .all(|component| !matches!(component, "" | "." | ".."))
            })
    }

    fn contains_root(parent: &str, child: &str) -> bool {
        parent == child
            || child
                .strip_prefix(parent)
                .is_some_and(|tail| tail.starts_with('/'))
    }

    fn validate_routes(file: &RouteFile, remotes: &[String]) -> Result<()> {
        ensure!(
            file.version == 1,
            "unsupported fixed SFTP route file version"
        );
        ensure!(
            !remotes.is_empty() && remotes.len() <= ROUTE_LIMIT,
            "fixed SFTP needs 1..=32 destinations"
        );
        let mut wanted = BTreeSet::new();
        for remote in remotes {
            let alias = remote
                .strip_suffix(':')
                .filter(|alias| valid_alias(alias))
                .context(
                    "fixed SFTP requires unique logical alias: destinations with no folder prefix",
                )?;
            ensure!(
                wanted.insert(alias),
                "duplicate fixed SFTP logical destination"
            );
        }
        ensure!(
            wanted
                .iter()
                .copied()
                .eq(file.routes.keys().map(String::as_str)),
            "fixed SFTP route file must cover exactly the effective pool destinations"
        );

        let mut roots = Vec::<String>::new();
        for route in file.routes.values() {
            ensure!(
                valid_root(&route.sftp_root),
                "fixed SFTP requires a canonical absolute, non-root SFTP path"
            );
            // Host spellings, ports, users and host keys do not prove disjoint
            // storage namespaces. Conservatively reject lexical overlaps even
            // across different endpoints (including ASCII case variants).
            let root = route.sftp_root.to_ascii_lowercase();
            ensure!(
                !roots
                    .iter()
                    .any(|seen| contains_root(seen, &root) || contains_root(&root, seen)),
                "fixed SFTP physical roots must not overlap"
            );
            roots.push(root);
        }
        Ok(())
    }

    fn validate_base(dump: &Value, base_ref: &str, route: &Route) -> Result<()> {
        let (base, root) = base_ref
            .split_once(':')
            .filter(|(alias, _)| valid_alias(alias))
            .context("fixed SFTP crypt must point directly to base:/absolute/root")?;
        ensure!(
            root == route.sftp_root,
            "fixed SFTP crypt base path does not match the pinned root"
        );
        let entry = dump
            .get(base)
            .and_then(Value::as_object)
            .context("fixed SFTP base remote is not configured")?;
        ensure!(
            entry.get("type").and_then(Value::as_str) == Some("sftp"),
            "fixed SFTP crypt base must be an SFTP remote"
        );
        // Permit only known options that cannot redirect the SFTP path or
        // endpoint. None of these paths/commands is ever used by this client.
        const BASE_OPTIONS: &[&str] = &[
            "type",
            "host",
            "user",
            "port",
            "description",
            "key_file",
            "known_hosts_file",
            "shell_type",
            "md5sum_command",
            "sha1sum_command",
            "disable_hashcheck",
        ];
        ensure!(
            entry.keys().all(|key| BASE_OPTIONS.contains(&key.as_str())),
            "unsupported option on fixed SFTP base remote"
        );
        let port = match entry.get("port") {
            None => Some(22),
            Some(Value::String(value)) => value.parse::<u16>().ok(),
            Some(Value::Number(value)) => value.as_u64().and_then(|n| u16::try_from(n).ok()),
            _ => None,
        };
        ensure!(
            entry.get("host").and_then(Value::as_str) == Some(route.host.as_str())
                && entry.get("user").and_then(Value::as_str) == Some(route.user.as_str())
                && port == Some(route.port),
            "fixed SFTP crypt base endpoint does not match the pinned endpoint"
        );
        Ok(())
    }

    fn digest_field(digest: &mut blake3::Hasher, value: &[u8]) {
        digest.update(&(value.len() as u64).to_le_bytes());
        digest.update(value);
    }

    fn cipher(
        dump: &Value,
        alias: &str,
        route: &Route,
        digest: &mut blake3::Hasher,
    ) -> Result<Cipher> {
        let entry = dump
            .get(alias)
            .and_then(Value::as_object)
            .context("fixed SFTP crypt destination is not configured")?;
        // A named compatibility/wrapper alias is intentionally not resolved.
        ensure!(
            entry.get("type").and_then(Value::as_str) == Some("crypt"),
            "fixed SFTP requires a direct crypt destination"
        );
        let remote = entry
            .get("remote")
            .and_then(Value::as_str)
            .context("fixed SFTP crypt has no base path")?;
        validate_base(dump, remote, route)?;
        ensure!(entry.len() <= 16, "too many fixed SFTP crypt options");
        let mut section: BTreeMap<String, String> = entry
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::String(text) if text.len() <= 8192 && key.len() <= 128 => text.clone(),
                    Value::Bool(flag) => flag.to_string(),
                    _ => anyhow::bail!("unsupported fixed SFTP crypt option value"),
                };
                Ok((key.clone(), value))
            })
            .collect::<Result<_>>()?;
        let parsed = CryptConfig::from_section(&section);
        for key in ["password", "password2"] {
            if let Some(mut obscured) = section.remove(key) {
                obscured.zeroize();
            }
        }
        let parsed =
            parsed.map_err(|_| anyhow::anyhow!("unsupported fixed SFTP crypt configuration"))?;
        ensure!(
            !parsed.password.is_empty() && parsed.name_mode == NameMode::Standard && parsed.directory_name_encryption,
            "fixed SFTP requires a crypt password, standard filenames and directory name encryption"
        );
        let cipher = Cipher::new(&parsed).context("derive fixed SFTP crypt keys")?;
        digest.update(&(section.len() as u64).to_le_bytes());
        for (key, value) in &section {
            digest_field(digest, key.as_bytes());
            digest_field(digest, value.as_bytes());
        }
        // Rclone obfuscation uses a random IV. Bind the effective secret inputs
        // via a domain-specific EME evaluation after scrypt, not via a fast
        // password hash or the serialized obscured password. No object is created.
        let check =
            cipher.encrypt_file_name(&format!("rpool-fixed-backup-policy-key-check-v1/{alias}"))?;
        digest_field(digest, check.as_bytes());
        Ok(cipher)
    }

    struct Prepared {
        id: BackendId,
        root: String,
        ssh: PinnedSsh,
        cipher: Arc<Cipher>,
    }

    fn prepare(
        path: &Path,
        remotes: &[String],
        dump: &Value,
    ) -> Result<(Vec<(String, Prepared)>, String)> {
        let file = read_routes(path)?;
        validate_routes(&file, remotes)?;
        let mut digest = blake3::Hasher::new_derive_key("rpool fixed backup SFTP routes v1");
        digest.update(&(file.routes.len() as u64).to_le_bytes());
        let mut routes = Vec::with_capacity(file.routes.len());
        for (alias, route) in file.routes {
            digest_field(&mut digest, alias.as_bytes());
            digest_field(&mut digest, route.sftp_root.as_bytes());
            let cipher = Arc::new(cipher(dump, &alias, &route, &mut digest)?);
            let ssh = PinnedSsh::new(
                &route.ssh_executable,
                &route.host,
                route.port,
                &route.user,
                &route.identity_file,
                &route.known_hosts_file,
            )?;
            digest_field(&mut digest, ssh.backup_policy_fingerprint()?.as_bytes());
            let id = BackendId::new(format!("fixed-backup-{alias}"))?;
            routes.push((
                alias,
                Prepared {
                    id,
                    root: route.sftp_root,
                    ssh,
                    cipher,
                },
            ));
        }
        Ok((routes, digest.finalize().to_hex().to_string()))
    }

    pub(super) fn load(
        path: &Path,
        remotes: &[String],
        dump: &Value,
        before_connect: impl FnOnce(&str, &[&Path]) -> Result<()>,
    ) -> Result<StorageReader> {
        let (routes, policy) = prepare(path, remotes, dump)?;
        let inputs: Vec<_> = routes
            .iter()
            .flat_map(|(_, route)| route.ssh.trust_inputs())
            .collect();
        before_connect(&policy, &inputs)?;
        let mut fixed: BTreeMap<String, Arc<dyn StorageBackend>> = BTreeMap::new();
        // All local validation and policy snapshotting precede the first SSH
        // connection. This constructor probes extension/root availability only.
        for (alias, route) in routes {
            let backend = AtomicSftp::encrypted(route.id, route.ssh, route.root, route.cipher)?;
            fixed.insert(alias, Arc::new(backend));
        }
        StorageReader::with_fixed_routes(fixed)
    }

    #[cfg(test)]
    #[test]
    fn no_positional_routes_or_duplicate_aliases() {
        for invalid in [
            r#"[1,{}]"#,
            r#"{"version":1,"routes":{"a":[]}}"#,
            r#"{"version":1,"routes":{},"routes":{}}"#,
        ] {
            assert!(decode(invalid.as_bytes()).is_err());
        }
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use serde_json::json;
        use std::os::unix::fs::{symlink, PermissionsExt};

        fn route(root: &str) -> Value {
            json!({
                "ssh_executable": "/usr/bin/ssh", "host": "storage.example.invalid", "port": 22,
                "user": "backup", "identity_file": "/private/client_key",
                "known_hosts_file": "/private/known_hosts", "sftp_root": root
            })
        }

        fn parse(value: Value) -> RouteFile {
            serde_json::from_value(value).unwrap()
        }

        #[test]
        fn exact_destinations_and_nonoverlapping_roots_only() {
            let file = parse(json!({ "version": 1, "routes": {
                "data": route("/backup/a"), "parity": route("/backup/ab")
            }}));
            let valid = ["data:".into(), "parity:".into()];
            assert!(validate_routes(&file, &valid).is_ok());
            for invalid in [
                vec!["data:".into()],
                vec!["data:".into(), "data:".into()],
                vec!["data:".into(), "parity:prefix".into()],
                vec!["data:".into(), "parity:".into(), "extra:".into()],
            ] {
                assert!(validate_routes(&file, &invalid).is_err());
            }
            for path in [
                "/backup/a",
                "/backup/a/b",
                "/BACKUP/A/B",
                "/backup/a/..",
                "/",
                "relative",
            ] {
                let overlap = parse(json!({ "version": 1, "routes": {
                    "data": route("/backup/a"), "parity": route(path)
                }}));
                assert!(validate_routes(&overlap, &valid).is_err());
            }
            let unknown_version =
                parse(json!({ "version": 2, "routes": {"data": route("/backup/a")} }));
            assert!(validate_routes(&unknown_version, &valid[..1]).is_err());
            let r = route("/backup/a");
            let duplicate = format!(r#"{{"version":1,"routes":{{"data":{r},"data":{r}}}}}"#);
            assert!(serde_json::from_str::<RouteFile>(&duplicate).is_err());
        }

        #[test]
        fn requires_direct_sftp_base_with_exact_path_and_endpoint() {
            let route: Route = serde_json::from_value(route("/backup/a")).unwrap();
            let mut dump = json!({ "base": {"type":"sftp", "host":"storage.example.invalid", "user":"backup"} });
            assert!(validate_base(&dump, "base:/backup/a", &route).is_ok());
            for base_ref in [
                ":sftp:/backup/a",
                "base:backup/a",
                "base:/backup/a/",
                "other:/backup/a",
            ] {
                assert!(validate_base(&dump, base_ref, &route).is_err());
            }
            for (field, invalid) in [
                ("type", json!("alias")),
                ("host", json!("other.example.invalid")),
                ("port", json!(2222)),
                ("user", json!("other")),
                ("ssh", json!("external program is unsupported")),
            ] {
                let mut invalid_dump = dump.clone();
                invalid_dump["base"][field] = invalid;
                assert!(validate_base(&invalid_dump, "base:/backup/a", &route).is_err());
            }
            dump["base"]["port"] = json!("22");
            assert!(validate_base(&dump, "base:/backup/a", &route).is_ok());
        }

        fn file(path: &Path, data: &[u8], mode: u32) {
            fs::write(path, data).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        // A parallel test creating files under the same TMPDIR legitimately
        // changes its ctime. CI pre-creates distinct, quiet physical parents.
        // Do not retry an ACL rejection or relax the production checks.
        fn trust_fixture(case: &str) -> tempfile::TempDir {
            if let Some(root) = std::env::var_os("RPOOL_TEST_TRUST_ROOT") {
                let parent = std::path::PathBuf::from(root).join(case);
                assert!(parent.is_absolute());
                assert_eq!(parent.canonicalize().unwrap(), parent);
                return tempfile::tempdir_in(parent).unwrap();
            }
            tempfile::tempdir().unwrap()
        }

        #[test]
        fn refuses_unprotected_or_symlink_route_file() {
            let temp = trust_fixture("permissions");
            let dir = temp.path().canonicalize().unwrap();
            let path = dir.join("routes.json");
            file(&path, br#"{"version":1,"routes":{}}"#, 0o644);
            assert!(read_routes(&path).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(read_routes(&path).is_ok());
            let link = dir.join("link");
            symlink(&path, &link).unwrap();
            assert!(read_routes(&link).is_err());
            let other = dir.join("hardlink");
            fs::hard_link(&path, other).unwrap();
            assert!(read_routes(&path).is_err());
        }

        #[test]
        fn policy_stable_across_reobscuring_but_changes_with_crypt_or_trust() {
            use crate::crypt::obscure::obscure;

            let temp = trust_fixture("policy");
            let dir = temp.path().canonicalize().unwrap();
            let ssh = dir.join("ssh");
            let identity = dir.join("identity");
            let known = dir.join("known_hosts");
            let path = dir.join("routes.json");
            // Synthetic files: prepare never starts an SSH program.
            file(&ssh, b"not an executable program", 0o700);
            file(&identity, b"synthetic", 0o600);
            file(&known, b"first trust contents", 0o600);
            let mut r = route("/backup/a");
            r["ssh_executable"] = json!(ssh);
            r["identity_file"] = json!(identity);
            r["known_hosts_file"] = json!(known);
            let routes = json!({ "version": 1, "routes": { "data": r } });
            file(&path, &serde_json::to_vec(&routes).unwrap(), 0o600);
            let mut dump = json!({
                "data": { "type":"crypt", "remote":"base:/backup/a", "password": obscure("synthetic").unwrap() },
                "base": { "type":"sftp", "host":"storage.example.invalid", "user":"backup" }
            });
            let remotes = ["data:".into()];
            let first = prepare(&path, &remotes, &dump).unwrap().1;
            dump["data"]["password"] = json!(obscure("synthetic").unwrap());
            assert_eq!(first, prepare(&path, &remotes, &dump).unwrap().1);
            dump["data"]["password2"] = json!(obscure("different synthetic salt").unwrap());
            let changed_crypt = prepare(&path, &remotes, &dump).unwrap().1;
            assert_ne!(first, changed_crypt);
            file(&known, b"second trust contents", 0o600);
            assert_ne!(changed_crypt, prepare(&path, &remotes, &dump).unwrap().1);
            dump["data"]["directory_name_encryption"] = json!(false);
            assert!(prepare(&path, &remotes, &dump).is_err());
        }
    }
}
