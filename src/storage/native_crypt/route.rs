//! Routes `crypt-remote:path` addresses to a native `CryptBackend` over the crypt
//! remote's base, for pools that opt in with `native_crypt`.
//!
//! This is also the native write gate. A write is allowed only when all of these hold:
//! - the address names a configured crypt remote that `CryptConfig` fully supports,
//!   which refuses `no_data_encryption`, `pass_bad_blocks` and unknown options;
//! - its base is a plain configured remote, not crypt or another wrapper that
//!   could hide one;
//! - no `RCLONE_CRYPT_*` or `RCLONE_CONFIG_*` environment override is present.
//!
//! The config is read once per router, except for a bounded publication chunk:
//! there, every route checks the current crypt and base binding before key reuse.
//! Failures are not cached, so a transient `config dump` error is retried.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use super::CryptBackend;
use crate::crypt::cipher::Cipher;
use crate::crypt::options::CryptConfig;
use crate::storage::error::StorageError;
use crate::storage::rclone::{remote_name, RcloneBackend, RcloneContext};
use crate::storage::reference::{BackendId, ObjectKey};
use crate::storage::traits::{OperationContext, StorageBackend};

/// Capability to write unencrypted bytes to a crypt base. Only this module can
/// create one.
pub(crate) struct BaseAccess(());

/// Remote types that may wrap another remote (and so a crypt) or rewrite names.
const WRAPPING_TYPES: &[&str] = &[
    "crypt", "alias", "union", "combine", "chunker", "hasher", "compress", "cache",
];

/// A backend and the plaintext key to write through it.
pub(crate) type Route = (Arc<dyn StorageBackend>, ObjectKey);

/// A single replica in one parent-ready chunk. Share only the immutable cipher,
/// not routes, verification results, nonce streams or a writer. Never serialized.
#[derive(Default)]
pub(crate) struct RecordCipher {
    binding: OnceLock<blake3::Hash>,
    cipher: Mutex<Option<Arc<Cipher>>>,
}

#[cfg(test)]
static DERIVATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl RecordCipher {
    #[cfg(test)]
    pub(crate) fn derivations() -> usize {
        DERIVATIONS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Bind to the crypt section and base settings, not just the alias or
    /// password. The base's renewable OAuth token is not a cipher input. This
    /// is a key-reuse guard, NOT proof of the authenticated provider account.
    /// Never log settings or their in-memory digest.
    fn check(&self, dump: &Value, alias: &str) -> Result<(), StorageError> {
        let entry = crate::crypt::alias::crypt_entry(dump, alias)
            .map_err(|_| invalid("unresolved publication destination"))?;
        let remote = entry
            .get("remote")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("missing publication base"))?;
        validate_base(dump, remote)?;
        let base = dump
            .get(remote_name(remote)?)
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("unresolved publication base"))?;
        // rclone can refresh its OAuth token during a successful upload. Keep
        // all other options (including the base type and target identifiers).
        // Each writer still resolves its own backend and verifies the object.
        let stable_base: BTreeMap<_, _> = base.iter().filter(|(k, _)| *k != "token").collect();
        let mut hash = blake3::Hasher::new();
        serde_json::to_writer(&mut hash, &(alias, entry, stable_base))
            .map_err(|_| invalid("invalid publication configuration"))?;
        let current = hash.finalize();
        if *self.binding.get_or_init(|| current) != current {
            return Err(invalid(
                "crypt destination changed during publication; retry with a fresh chunk",
            ));
        }
        Ok(())
    }

    fn get(&self, config: &CryptConfig) -> Result<Arc<Cipher>, StorageError> {
        let mut slot = self
            .cipher
            .lock()
            .map_err(|_| invalid("publication cipher lock poisoned"))?;
        if let Some(cipher) = slot.as_ref() {
            return Ok(cipher.clone());
        }
        let cipher =
            Arc::new(Cipher::new(config).map_err(|_| invalid("crypt key derivation failed"))?);
        #[cfg(test)]
        DERIVATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *slot = Some(cipher.clone());
        Ok(cipher)
    }
}

/// Router from `crypt-remote:path` addresses to cached `CryptBackend`s.
/// Created by `storage::writer` and `speedtest::engine` when native crypt is enabled.
pub(crate) struct NativeCrypt {
    /// rclone context used for `config dump` and for the base backends.
    context: RcloneContext,
    /// `rclone config dump` read once per router; only successes are stored.
    dump: OnceLock<Value>,
    /// Built crypt backends keyed by crypt remote alias.
    backends: Mutex<BTreeMap<String, Arc<CryptBackend>>>,
    record: Option<Arc<RecordCipher>>,
}

/// Shorthand for `StorageError::invalid_input`.
fn invalid(detail: &str) -> StorageError {
    StorageError::invalid_input(detail)
}

/// A dump section as strings. Values are never copied into error text.
fn section(entry: &Value) -> Result<BTreeMap<String, String>, StorageError> {
    let object = entry
        .as_object()
        .ok_or_else(|| invalid("rclone remote entry is not an object"))?;
    object
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Bool(flag) => flag.to_string(),
                _ => return Err(invalid("unsupported rclone option value type")),
            };
            Ok((key.clone(), text))
        })
        .collect()
}

/// Rejects a crypt base that is on-the-fly (`:type:`), unconfigured, or a
/// wrapping remote type that could hide another crypt.
fn validate_base(dump: &Value, base: &str) -> Result<(), StorageError> {
    if base.starts_with(':') {
        return Err(invalid("native crypt base must be a configured remote"));
    }
    let alias =
        remote_name(base).map_err(|_| invalid("native crypt base must be a configured remote"))?;
    let kind = dump
        .get(alias)
        .and_then(|entry| entry.get("type"))
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("native crypt base remote is not configured"))?;
    if WRAPPING_TYPES.iter().any(|t| kind.eq_ignore_ascii_case(t)) {
        return Err(invalid(
            "native crypt base must not be a crypt or wrapping remote",
        ));
    }
    Ok(())
}

impl NativeCrypt {
    /// Router with no dump loaded and no backends built yet.
    pub(crate) fn new(context: RcloneContext) -> Self {
        Self {
            context,
            dump: OnceLock::new(),
            backends: Mutex::new(BTreeMap::new()),
            record: None,
        }
    }

    /// Used only when constructing a fresh writer for one publication record.
    pub(crate) fn for_record(context: RcloneContext, record: Arc<RecordCipher>) -> Self {
        Self {
            record: Some(record),
            ..Self::new(context)
        }
    }

    #[cfg(test)]
    pub(crate) fn with_dump(context: RcloneContext, dump: Value) -> Self {
        let router = Self::new(context);
        let _ = router.dump.set(dump);
        router
    }

    /// Config dump, loaded on first use after refusing rclone env overrides.
    fn dump(&self, ctx: &OperationContext) -> Result<&Value, StorageError> {
        self.context.check_policy_environment(true)?;
        if let Some(dump) = self.dump.get() {
            return Ok(dump);
        }
        let dump = self.context.config_dump(ctx)?;
        Ok(self.dump.get_or_init(|| dump))
    }

    /// Builds the `CryptBackend` for crypt remote `alias`: validates the crypt
    /// options and base, derives the cipher and attributes base traffic to `alias`.
    fn build(&self, dump: &Value, alias: &str) -> Result<Arc<CryptBackend>, StorageError> {
        let entry = crate::crypt::alias::crypt_entry(dump, alias)
            .map_err(|_| invalid("unresolved crypt destination or compatibility alias"))?;
        let section = section(entry)?;
        if !section
            .get("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("crypt"))
        {
            return Err(invalid("refusing write to non-crypt destination"));
        }
        let config = CryptConfig::from_section(&section).map_err(|error| {
            invalid(&format!(
                "unsupported crypt remote for native crypt: {error}"
            ))
        })?;
        validate_base(dump, &config.remote)?;
        let cipher = match &self.record {
            Some(record) => record.get(&config)?,
            None => {
                Arc::new(Cipher::new(&config).map_err(|_| invalid("crypt key derivation failed"))?)
            }
        };
        // Base traffic is this crypt remote's traffic in the monitor.
        let mut context = self.context.clone();
        context.attribute_traffic(remote_name(&config.remote)?, alias);
        let base = RcloneBackend::for_crypt_base(
            BackendId::new(format!("native-crypt-base-{alias}"))?,
            context,
            config.remote.clone(),
            BaseAccess(()),
        )?;
        Ok(Arc::new(CryptBackend::new(
            BackendId::new(format!("native-crypt-{alias}"))?,
            Arc::new(base),
            cipher,
        )))
    }

    /// Cached or newly built backend for the remote named in `raw`.
    fn backend(
        &self,
        ctx: &OperationContext,
        raw: &str,
    ) -> Result<Arc<CryptBackend>, StorageError> {
        let alias = remote_name(raw)?;
        let current;
        let dump = if let Some(record) = &self.record {
            self.context.check_policy_environment(true)?;
            current = self.context.config_dump(ctx)?;
            record.check(&current, alias)?;
            &current
        } else {
            self.dump(ctx)?
        };
        let mut backends = self.backends.lock().map_err(|_| StorageError::Other {
            detail: "native crypt route lock poisoned".into(),
        })?;
        if let Some(backend) = backends.get(alias) {
            return Ok(backend.clone());
        }
        let backend = self.build(dump, alias)?;
        backends.insert(alias.to_string(), backend.clone());
        Ok(backend)
    }

    /// The native write gate for a destination (a root or an object address).
    pub(crate) fn ensure(&self, ctx: &OperationContext, raw: &str) -> Result<(), StorageError> {
        self.backend(ctx, raw).map(|_| ())
    }

    /// Backend and plaintext key for an object address. `None` means the path is
    /// not a portable, canonical object key (for example non-ASCII, `a//b`, `./a`
    /// or `a/`), which rclone would clean or refuse; the caller then uses the
    /// gated rclone crypt route, which stores the same bytes.
    pub(crate) fn route(
        &self,
        ctx: &OperationContext,
        raw: &str,
    ) -> Result<Option<Route>, StorageError> {
        let backend = self.backend(ctx, raw)?;
        let (_, path) = raw.split_once(':').expect("remote_name checked the colon");
        if path
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Ok(None);
        }
        match ObjectKey::new(path) {
            Ok(key) => Ok(Some((backend, key))),
            Err(_) => Ok(None),
        }
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oauth_refresh_keeps_cipher_binding_but_route_and_key_changes_fail() {
        let mut mock = json!({
            "c": {"type":"crypt", "remote":"base:pool", "password":"synthetic"},
            "base": {"type":"drive", "root_folder_id":"one", "token":"mock-before"}
        });
        let slot = RecordCipher::default();
        slot.check(&mock, "c").unwrap();
        mock["base"]["token"] = json!("mock-after");
        slot.check(&mock, "c").unwrap();
        for key in ["/base/root_folder_id", "/c/password", "/c/remote"] {
            let mut changed = mock.clone();
            *changed.pointer_mut(key).unwrap() = json!("base:different");
            assert!(slot.check(&changed, "c").is_err());
        }
        mock["base"]["type"] = json!("alias");
        assert!(slot.check(&mock, "c").is_err());
    }

    #[test]
    fn chunk_rejects_changed_alias_crypt_or_base_without_repinning() {
        let original = json!({"c": {"type":"crypt", "remote":"base:here"},
            "alias": {"type":"alias", "remote":"c:"}, "base": {"type":"local"}});
        let slot = RecordCipher::default();
        slot.check(&original, "c").unwrap();
        assert!(slot.check(&original, "alias").is_err());
        for (field, value) in [("/c/remote", "base:elsewhere"), ("/base/type", "sftp")] {
            let mut changed = original.clone();
            *changed.pointer_mut(field).unwrap() = json!(value);
            assert!(slot.check(&changed, "c").is_err());
            RecordCipher::default().check(&changed, "c").unwrap();
        }
        let mut changed = original.clone();
        changed["c"]["password2"] = json!("synthetic-change");
        assert!(slot.check(&changed, "c").is_err());
        let mut unrelated = original.clone();
        unrelated["other"] = json!({"type":"local"});
        slot.check(&unrelated, "c").unwrap();
        slot.check(&original, "c").unwrap();
    }
}
