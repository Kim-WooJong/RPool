//! Evidence for CLI put, not an alternative implementation of `stat_raw`.
//! A bucket's synthetic root is not evidence about a nonempty relative key.
//! Neither a failed operation nor a negative listing is a create capability.

use super::*;
use crate::storage::error::StorageErrorKind;
use serde::Deserialize;
use std::collections::HashSet;

/// Read observations only, never a creation capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BucketPath {
    /// Relative stat and both raw list operations agree on absence.
    Missing,
    /// Exact stored ciphertext length, not plaintext length.
    File(u64),
    /// A matching directory entry in the raw parent listing.
    Directory,
}

/// Only a direct crypt with identical directory and file name transforms.
/// No secret or configuration value is copied to a diagnostic.
pub(crate) struct BucketProbe<'a> {
    /// Original runner with the writer's frozen environment.
    rclone: &'a RcloneContext,
    /// The writer's cancellation and deadline.
    ctx: &'a OperationContext,
    /// Configured crypt name.
    alias: String,
    /// Physical crypt root including any plain prefix.
    base: String,
    /// Physical bucket root without a key.
    root: String,
}

/// A conservative portable segment with no normalization or escaping.
fn component(text: &str) -> bool {
    !matches!(text, "" | "." | "..")
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// One redacted rejection for unsupported address and policy options.
fn unsupported() -> StorageError {
    StorageError::unsupported("bucket put requires direct standard crypt on a qualified AWS S3 bucket")
}

/// A failed *probe* (including a missing bucket, base or parent) says nothing
/// about the leaf. In particular do not let exit 3/4 reach recoverable-loss code.
fn probe_error(error: StorageError) -> StorageError {
    if error.kind() == StorageErrorKind::NotFound {
        invalid("bucket probe did not complete; absence unconfirmed")
    } else {
        error
    }
}

/// Resolve a direct crypt to (physical base, bucket root) or decline the route.
fn binding(dump: &Value, alias: &str) -> Result<Option<(String, String)>, StorageError> {
    let entry = crate::crypt::alias::crypt_entry(dump, alias).map_err(|_| unsupported())?;
    let base = entry.get("remote").and_then(Value::as_str).ok_or_else(unsupported)?;
    let Some((name, path)) = base.split_once(':') else {
        return Ok(None); // local filesystem behind crypt
    };
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() && path.starts_with(['/', '\\']) {
        return Ok(None); // Windows local filesystem
    }
    let (account, kind) = write_account(dump, name);
    if matches!(kind.as_str(), "" | "alias" | "crypt" | "chunker" | "compress" | "cache" | "hasher") {
        return Err(unsupported()); // unconfigured, inline, cyclic or unresolved wrapper
    }
    if kind != "s3" {
        // No new behavior for other adapters. Never infer S3 from a stat.
        return Ok(None);
    }
    let s3 = dump.get(name).and_then(Value::as_object).ok_or_else(unsupported)?;
    let crypt = entry.as_object().ok_or_else(unsupported)?;
    if account != name || dump[alias]["type"] != "crypt" || !component(alias) || !component(name)
        || s3.get("provider").and_then(Value::as_str) != Some("AWS")
        || s3.keys().any(|k| !matches!(k.as_str(),
            "type" | "provider" | "region" | "env_auth" | "access_key_id" | "secret_access_key"
            | "session_token" | "acl" | "storage_class" | "description"))
        || crypt.keys().any(|k| !matches!(k.as_str(),
            "type" | "remote" | "password" | "password2" | "description" | "filename_encryption"
            | "directory_name_encryption" | "filename_encoding" | "no_data_encryption"))
        || crypt.get("filename_encryption").is_some_and(|v| v != "standard")
        || crypt.get("filename_encoding").is_some_and(|v| v != "base32")
        || crypt.get("directory_name_encryption").is_some_and(|v| v != "true" && v.as_bool() != Some(true))
        || !crypt.get("password").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
        || !path.split('/').all(component)
    {
        return Err(unsupported());
    }
    let bucket = path.split('/').next().ok_or_else(unsupported)?;
    if !(3..=63).contains(&bucket.len()) || bucket.ends_with("--x-s3")
        || !bucket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(unsupported());
    }
    Ok(Some((base.to_owned(), format!("{name}:{bucket}"))))
}

impl RcloneContext {
    /// Called after the writer's own gate. `None` is the unchanged non-S3 route,
    /// not an unsuccessful probe. A recognized but unsupported S3 route errors.
    pub(crate) fn put_bucket<'a>(
        &'a self,
        ctx: &'a OperationContext,
        address: &str,
    ) -> Result<Option<BucketProbe<'a>>, StorageError> {
        process::check(ctx)?;
        let alias = remote_name(address)?;
        if self.environment.iter().any(|(key, _)| {
            matches!(key.to_string_lossy().to_ascii_uppercase().as_str(),
                "RCLONE_CRYPT_REMOTE" | "RCLONE_ALIAS_REMOTE")
        }) {
            return Err(unsupported());
        }
        let dump = self.config_dump(ctx).map_err(probe_error)?;
        let Some((base, root)) = binding(&dump, alias)? else {
            return Ok(None);
        };
        // Do not inherit a filter, endpoint, alternate route or an RC option.
        if self.environment.iter().any(|(key, _)| {
            let key = key.to_string_lossy().to_ascii_uppercase();
            (key.starts_with("RCLONE_") && !matches!(key.as_str(), "RCLONE_CONFIG" | "RCLONE_CONFIG_PASS"))
                || key.starts_with("AWS_ENDPOINT_URL")
        }) {
            return Err(unsupported());
        }
        self.ensure_crypt(ctx, address).map_err(probe_error)?;
        Ok(Some(BucketProbe { rclone: self, ctx, alias: alias.to_owned(), base, root }))
    }
}

impl BucketProbe<'_> {
    /// Loopback runs inside a fresh rclone process; no external RC server,
    /// daemon fallback or second stat rooted at the candidate path.
    fn request(&self, address: &str, method: &str, remote: &str) -> Result<Vec<u8>, StorageError> {
        let args = json!({"fs": self.root, "remote": remote,
            "opt": {"noMimeType": true, "noModTime": true}}).to_string();
        self.rclone.capture_for(self.ctx,
            &["rc", "--loopback", "--json", &args, method], Some(address))
            .map_err(probe_error)
    }

    /// Map the logical path through crypt itself, then inspect the base only.
    pub(crate) fn inspect(&self, address: &str) -> Result<BucketPath, StorageError> {
        let (alias, path) = address.split_once(':').ok_or_else(unsupported)?;
        if alias != self.alias || !path.split('/').all(component) {
            return Err(unsupported());
        }
        let stored = self.rclone.crypt_base_object(self.ctx, address, &self.base).map_err(probe_error)?;
        let encrypted = stored.strip_prefix(&self.base).and_then(|s| s.strip_prefix('/')).ok_or_else(unsupported)?;
        if encrypted.split('/').count() != path.split('/').count()
            || encrypted.split('/').any(|part| part.is_empty()
                || !part.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b)))
        {
            return Err(unsupported());
        }
        let key = stored.strip_prefix(&self.root).and_then(|s| s.strip_prefix('/'))
            .filter(|s| !s.is_empty() && s.len() <= 1024).ok_or_else(unsupported)?;
        let parent = key.rsplit_once('/').map_or("", |(p, _)| p);
        let stat = self.request(address, "operations/stat", key)?;
        let listing = self.request(address, "operations/list", parent)?;
        let result = classify(key, &stat, &listing, || self.request(address, "operations/list", key))?;
        process::check(self.ctx)?;
        Ok(result)
    }
}

/// A missing `item` must not deserialize as a successful explicit JSON null.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lookup {
    /// A successful stat with identity and type.
    Entry(Item),
    /// Explicit negative result from the relative lookup.
    Null(()),
}
/// Success envelope; reject errors, partial markers or extra fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stat {
    /// Mandatory even on a negative result.
    item: Lookup,
}
/// Complete non-recursive RC list envelope.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    /// Mandatory array, not a null default.
    list: Vec<Item>,
}
/// Identity and size fields of an lsjson entry, not an untyped map.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    /// Full bucket-relative key.
    path: String,
    /// Single final segment.
    name: String,
    /// Directory discriminator.
    is_dir: bool,
    /// Signed because a directory may carry -1.
    size: i64,
}

/// No provider text is propagated.
fn ambiguous() -> StorageError {
    invalid("incomplete or contradictory bucket evidence; no write sent")
}

impl Item {
    /// Reject different parents, path normalization and indeterminate sizes.
    fn evidence(&self, parent: &str) -> Result<BucketPath, StorageError> {
        let (dir, leaf) = self.path.rsplit_once('/').map_or(("", self.path.as_str()), |v| v);
        if dir != parent || self.path.starts_with('/') || self.name != leaf || !component(leaf) {
            return Err(ambiguous());
        }
        match (self.is_dir, self.size) {
            (true, -1 | 0) => Ok(BucketPath::Directory),
            (false, n) if n >= 0 => Ok(BucketPath::File(n as u64)),
            _ => Err(ambiguous()),
        }
    }
}

/// Cross-check relative stat, entire parent and (unless a directory is
/// already proven) absence of child keys. Any disagreement is terminal.
fn classify(
    key: &str,
    stat: &[u8],
    parent_list: &[u8],
    prefix_list: impl FnOnce() -> Result<Vec<u8>, StorageError>,
) -> Result<BucketPath, StorageError> {
    let parent = key.rsplit_once('/').map_or("", |(p, _)| p);
    let exact = match serde_json::from_slice::<Stat>(stat).map_err(|_| ambiguous())?.item {
        Lookup::Null(()) => None,
        Lookup::Entry(item) if item.path == key => Some(item.evidence(parent)?),
        Lookup::Entry(_) => return Err(ambiguous()),
    };
    let listing: Listing = serde_json::from_slice(parent_list).map_err(|_| ambiguous())?;
    let mut seen = HashSet::new();
    let mut listed = None;
    for item in &listing.list {
        let evidence = item.evidence(parent)?;
        if !seen.insert(&item.path) { return Err(ambiguous()); }
        if item.path == key { listed = Some(evidence); }
    }
    let candidate = match (exact, listed) {
        (None | Some(BucketPath::Directory), Some(BucketPath::Directory)) => {
            return Ok(BucketPath::Directory);
        }
        (Some(BucketPath::File(a)), Some(BucketPath::File(b))) if a == b => BucketPath::File(a),
        (None, None) => BucketPath::Missing,
        _ => return Err(ambiguous()),
    };
    let children: Listing = serde_json::from_slice(&prefix_list()?).map_err(|_| ambiguous())?;
    if !children.list.is_empty() { return Err(ambiguous()); }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[u8] = br#"{"item":null}"#;
    const EMPTY: &[u8] = br#"{"list":[]}"#;
    const FILE: &[u8] = br#"{"item":{"Path":"p/k","Name":"k","IsDir":false,"Size":32}}"#;
    const ONE: &[u8] = br#"{"list":[{"Path":"p/k","Name":"k","IsDir":false,"Size":32}]}"#;
    const DIR: &[u8] = br#"{"list":[{"Path":"p/k","Name":"k","IsDir":true,"Size":-1}]}"#;

    #[test]
    fn absence_requires_explicit_null_and_two_successful_lists() {
        let sibling = br#"{"list":[{"Path":"p/k2","Name":"k2","IsDir":false,"Size":42}]}"#;
        assert_eq!(classify("p/k", NONE, sibling, || Ok(EMPTY.to_vec())).unwrap(), BucketPath::Missing);
        for bad in [b"{}".as_slice(), br#"{"item":null,"error":"denied"}"#, br#"{"item":null,"item":null}"#, br#"{"item":false}"#] {
            assert!(classify("p/k", bad, EMPTY, || panic!()).is_err());
        }
        for bad in [b"{".as_slice(), br#"{"list":null}"#, br#"{"list":[],"next":"x"}"#,
            br#"{"list":[{"Path":"other/k","Name":"k","IsDir":true,"Size":0}]}"#] {
            assert!(classify("p/k", NONE, bad, || panic!()).is_err());
        }
        assert!(classify("p/k", NONE, EMPTY, || Ok(ONE.to_vec())).is_err());
        let denied = StorageError::PermissionDenied { path: "denied".into() };
        assert_eq!(classify("p/k", NONE, EMPTY, || Err(denied.clone())).unwrap_err(), denied);
        assert_ne!(probe_error(StorageError::not_found("parent")).kind(), StorageErrorKind::NotFound);
    }

    #[test]
    fn exact_object_and_prefix_are_not_interchangeable() {
        assert_eq!(classify("p/k", FILE, ONE, || Ok(EMPTY.to_vec())).unwrap(), BucketPath::File(32));
        assert!(classify("p/k", FILE, ONE, || Ok(ONE.to_vec())).is_err());
        assert_eq!(classify("p/k", NONE, DIR, || panic!()).unwrap(), BucketPath::Directory);
        assert!(classify("p/k", FILE, EMPTY, || panic!()).is_err());
        assert!(classify("p/k", FILE, DIR, || panic!()).is_err());
        assert!(classify("p/k", NONE, ONE, || panic!()).is_err());
        assert!(classify("p/other", FILE, ONE, || panic!()).is_err());
        let collision = br#"{"list":[{"Path":"p/k","Name":"k","IsDir":false,"Size":32},{"Path":"p/k","Name":"k","IsDir":true,"Size":-1}]}"#;
        assert!(classify("p/k", FILE, collision, || panic!()).is_err());
    }

    #[test]
    fn only_direct_standard_crypt_is_qualified() {
        let dump = json!({"c":{"type":"crypt","remote":"store:bucket/root","password":"fixture"},
                          "store":{"type":"s3","provider":"AWS"}});
        assert_eq!(binding(&dump, "c").unwrap(), Some(("store:bucket/root".into(), "store:bucket".into())));
        for (section, key, value) in [("c", "filename_encryption", "off"),
            ("c", "directory_name_encryption", "false"), ("c", "remote", "store:bucket/../root"),
            ("store", "provider", "Other"), ("store", "endpoint", "custom"), ("store", "versions", "true"),
            ("c", "remote", ":s3:bucket"), ("c", "remote", "unconfigured:bucket")] {
            let mut bad = dump.clone();
            bad[section][key] = json!(value);
            assert!(binding(&bad, "c").is_err());
        }
        let mut other = dump;
        other["store"]["type"] = json!("drive");
        assert_eq!(binding(&other, "c").unwrap(), None);
    }
}
