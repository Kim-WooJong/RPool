//! Device-local Ed25519 identity for peer status evidence.
//!
//! One protected seed per device, written only by an explicit [`create`]
//! under a fresh name in an existing owner-only local directory. Reads never
//! create, repair or replace a key. Trust is not decided here: the caller
//! supplies domain-separated messages, compares the returned public key with
//! an independently enrolled expectation and checks the evidence scope.
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use anyhow::{anyhow, ensure, Context, Result};
use data_encoding::HEXLOWER;
use ed25519_dalek::{
    Signature, Signer, SigningKey, VerifyingKey, PUBLIC_KEY_LENGTH, SECRET_KEY_LENGTH,
    SIGNATURE_LENGTH,
};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

/// Typed, versioned header. Other credentials or random bytes never start
/// with it, and a future format must use a different header.
const MAGIC: &[u8] = b"RPool peer device identity\nalgorithm=ed25519-seed\nversion=1\n";
/// Header, raw 32-byte seed, then its derived public key as a consistency check.
const SIZE: usize = MAGIC.len() + SECRET_KEY_LENGTH + PUBLIC_KEY_LENGTH;
/// Ed25519 group order L, little endian. Canonical scalars are below it.
const ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

/// Generate a new device key at `path` and return its public key (64 hex).
/// An existing entry of any kind is an error; nothing is ever replaced.
pub(super) fn create(path: &Path) -> Result<String> {
    supported()?;
    let (dir, leaf) = locate(path)?;
    ensure!(
        safe::metadata(&dir.path().join(leaf))?.is_none(),
        "a device identity key already exists at this path; nothing was replaced"
    );
    let mut seed = Zeroizing::new([0_u8; SECRET_KEY_LENGTH]);
    getrandom::fill(seed.as_mut_slice()).map_err(|_| anyhow!("OS random generator failed"))?;
    ensure!(seed.iter().any(|b| *b != 0), "OS random generator failed");
    let key = SigningKey::from_bytes(&seed);
    let public = key.verifying_key();
    check_public(&public)?;
    // Exact capacity: the buffer never reallocates and leaves no stray copy.
    let mut record = Zeroizing::new(Vec::with_capacity(SIZE));
    record.extend_from_slice(MAGIC);
    record.extend_from_slice(seed.as_slice());
    record.extend_from_slice(public.as_bytes());
    drop(key);
    drop(seed);
    ensure!(record.len() == SIZE, "internal device identity size mismatch");
    dir.install_new(leaf, |file| seal(file, &record))?;
    drop(record);
    #[cfg(unix)]
    dir.directory().sync_all()?;
    dir.check_path()?;
    // Read back through the same checks every later use applies.
    ensure!(
        load(path)?.verifying_key() == public,
        "device identity key changed after creation"
    );
    Ok(HEXLOWER.encode(public.as_bytes()))
}

/// Public key (64 lowercase hex) of an existing device key.
pub(super) fn public(path: &Path) -> Result<String> {
    Ok(HEXLOWER.encode(load(path)?.verifying_key().as_bytes()))
}

/// Sign caller-framed bytes. Returns (64-hex public key, 128-hex signature).
pub(super) fn sign(path: &Path, message: &[u8]) -> Result<(String, String)> {
    let key = load(path)?;
    let public = key.verifying_key();
    let signature = key.sign(message).to_bytes();
    drop(key);
    // Fault check: never hand out a signature that strict verification rejects.
    verify_parsed(&public, message, &signature).context("device signature self-check failed")?;
    Ok((
        HEXLOWER.encode(public.as_bytes()),
        HEXLOWER.encode(&signature),
    ))
}

/// Strictly verify a signature. The caller separately requires that `key`
/// equals an independently enrolled public key for the expected scope.
pub(super) fn verify(key: &str, message: &[u8], signature: &str) -> Result<()> {
    let key = hex::<PUBLIC_KEY_LENGTH>(key)
        .context("device public key must be 64 lowercase hex digits")?;
    let signature = hex::<SIGNATURE_LENGTH>(signature)
        .context("device signature must be 128 lowercase hex digits")?;
    let public =
        VerifyingKey::from_bytes(&key).map_err(|_| anyhow!("invalid device public key"))?;
    check_public(&public)?;
    verify_parsed(&public, message, &signature)
}

/// Fail closed where no owner/ACL or no-replace implementation exists.
fn supported() -> Result<()> {
    ensure!(
        cfg!(any(target_os = "linux", target_os = "macos", windows)),
        "device identity keys are unsupported on this platform"
    );
    Ok(())
}

/// Check the spelling, then pin an existing, local, owner-only parent.
/// Nothing is created here.
fn locate(path: &Path) -> Result<(LocalRoot, &str)> {
    safe::plain(path)?;
    // Path::file_name would silently treat a directory spelling as a file.
    let raw = path.as_os_str().as_encoded_bytes();
    ensure!(
        !raw.ends_with(b"/") && !raw.ends_with(b"\\"),
        "the device identity path must name a file"
    );
    let leaf = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid device identity file name")?;
    crate::mount::namespace::valid_path(leaf)?;
    let text = path
        .to_str()
        .context("invalid device identity path")?
        .replace('\\', "/")
        .to_lowercase();
    // A roaming profile is copied to other machines by the domain.
    ensure!(
        !text.contains("/appdata/roaming/"),
        "a device identity key cannot live in a roaming profile"
    );
    let dir = safe::directory(path.parent().context("missing device identity folder")?)?;
    safe::owner_only(dir.directory(), true)
        .context("the device identity folder must be private to this user")?;
    Ok((dir, leaf))
}

/// Protect the staged inode before writing and leave it read-only.
fn seal(file: &mut File, record: &[u8]) -> Result<()> {
    safe::owner_only(file, false)?;
    file.write_all(record)?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    safe::owner_only(file, false)
}

/// Open without following links, require privacy, exact size and format.
fn load(path: &Path) -> Result<SigningKey> {
    supported()?;
    let (dir, leaf) = locate(path)?;
    let mut file = safe::file(&dir, leaf)?
        .context("no device identity key exists at this path; create one explicitly")?;
    safe::owner_only(&file, false).context("device identity key is not private to this user")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.permissions().readonly(),
        "device identity key is writable"
    );
    ensure!(
        metadata.len() == SIZE as u64,
        "not an RPool device identity key"
    );
    let mut record = Zeroizing::new([0_u8; SIZE]);
    file.read_exact(record.as_mut_slice())
        .context("cannot read device identity key")?;
    let mut extra = [0_u8; 1];
    ensure!(
        file.read(&mut extra)? == 0,
        "not an RPool device identity key"
    );
    dir.check_path()?;
    parse(&record)
}

/// Accept only this exact type and version with a self-consistent key pair.
fn parse(record: &[u8; SIZE]) -> Result<SigningKey> {
    let (magic, rest) = record.split_at(MAGIC.len());
    ensure!(
        magic == MAGIC,
        "not an RPool device identity key (unknown type or version)"
    );
    let (secret, stored) = rest.split_at(SECRET_KEY_LENGTH);
    let mut seed = Zeroizing::new([0_u8; SECRET_KEY_LENGTH]);
    seed.as_mut_slice().copy_from_slice(secret);
    ensure!(seed.iter().any(|b| *b != 0), "device identity key is invalid");
    let key = SigningKey::from_bytes(&seed);
    let public = key.verifying_key();
    ensure!(
        public.as_bytes().as_slice() == stored,
        "device identity key is damaged"
    );
    check_public(&public)?;
    Ok(key)
}

/// Reject small-order, mixed-order and non-canonically encoded keys.
fn check_public(key: &VerifyingKey) -> Result<()> {
    let point = key.to_edwards();
    ensure!(
        !key.is_weak()
            && point.is_torsion_free()
            && point.compress().to_bytes() == key.to_bytes(),
        "weak or non-canonical device public key"
    );
    Ok(())
}

/// Canonical S even if another crate enables `legacy_compatibility`;
/// `verify_strict` already rejects small-order and non-canonical R.
fn verify_parsed(
    public: &VerifyingKey,
    message: &[u8],
    signature: &[u8; SIGNATURE_LENGTH],
) -> Result<()> {
    ensure!(
        canonical_scalar(&signature[32..]),
        "non-canonical device signature"
    );
    public
        .verify_strict(message, &Signature::from_bytes(signature))
        .map_err(|_| anyhow!("device signature does not verify"))
}

/// Little-endian comparison with the group order.
fn canonical_scalar(scalar: &[u8]) -> bool {
    if scalar.len() != ORDER.len() {
        return false;
    }
    for (byte, limit) in scalar.iter().rev().zip(ORDER.iter().rev()) {
        if byte != limit {
            return byte < limit;
        }
    }
    false
}

/// Exactly 2N lowercase hex digits; no prefix, case or whitespace variants.
fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N
        || !text
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    HEXLOWER.decode(text.as_bytes()).ok()?.try_into().ok()
}

#[cfg(test)]
mod tests;
