//! RPool updater release contract: the one canonical, signed proof that
//! binds an offered release tag to the fixed build target, the exact engine
//! size and SHA-256, a short validity window and the oldest installed version
//! allowed to take it.
//!
//! Self-contained on purpose: both `rpool` and the `rpool-gui` launcher
//! compile this file, so it uses only `std`, `anyhow`, `ed25519-dalek`,
//! `sha2` and `data-encoding`, never `crate::` or `super::`. It holds no
//! secret and never signs or generates keys: the release *public* key is
//! baked in at compile time through `RPOOL_UPDATE_PUBLIC_KEY`.
//!
//! A proof is at most 2048 bytes and is exactly these eight LF-terminated
//! lines, with no BOM, CR, whitespace, case, padding or alternate encoding:
//!
//! ```text
//! RPOOL-UPDATE-V1
//! {tag}        vX.Y.Z of the offered release
//! {target}     windows-x86_64 | macos-arm64 | macos-x86_64 | linux-x86_64
//! {size}       engine bytes, canonical decimal 1..=268435456
//! {sha256}     64 lowercase hex SHA-256 of the raw engine
//! {expires}    unix seconds, canonical decimal, now < expires <= now + 120 days
//! {minimum}    vX.Y.Z, oldest installed version allowed to take this release
//! {sig}        128 lowercase hex Ed25519 signature
//! ```
//!
//! `sig` signs every byte before the signature line: from the `R` of the
//! magic line through the LF that ends `{minimum}`.

use anyhow::{anyhow, ensure, Context, Result};
use data_encoding::HEXLOWER;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

/// First line of every proof; being signed, it also domain-separates the key.
const MAGIC: &[u8] = b"RPOOL-UPDATE-V1";
/// Largest proof file accepted; checked before any parsing.
const MAX_PROOF_BYTES: usize = 2048;
/// Largest engine a proof may describe (256 MiB).
const MAX_ENGINE_BYTES: u64 = 268_435_456;
/// Longest validity window a proof may claim: 120 days in seconds.
const MAX_VALIDITY_SECS: u64 = 120 * 24 * 60 * 60;
/// The tag an official build of this package must carry.
const PACKAGE_TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));
/// Ed25519 group order ℓ, little-endian, for the canonical-S check.
const ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

/// A release whose proof verified against this build; the caller must still
/// check the downloaded engine against `size` and `sha256` (see
/// [`Release::check`]) before installing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Release {
    /// Offered release tag, canonical `vX.Y.Z`.
    pub(crate) tag: String,
    /// Exact engine size in bytes, `1..=268435456`.
    pub(crate) size: u64,
    /// SHA-256 of the raw engine, 64 lowercase hex digits.
    pub(crate) sha256: String,
}

impl Release {
    /// Errors unless `engine` is exactly the bytes this proof describes.
    pub(crate) fn check(&self, engine: &[u8]) -> Result<()> {
        ensure!(
            u64::try_from(engine.len()).ok() == Some(self.size),
            "downloaded engine size does not match the update proof"
        );
        ensure!(
            HEXLOWER.encode(&Sha256::digest(engine)) == self.sha256,
            "downloaded engine SHA-256 does not match the update proof"
        );
        Ok(())
    }
}

/// Everything a proof is checked against; fixed at compile time in an
/// official build (tests construct their own).
struct Trust {
    /// Release public key.
    key: VerifyingKey,
    /// Version of this build (`RPOOL_RELEASE_TAG`).
    build: [u32; 3],
    /// Exact target name of this build.
    target: &'static str,
}

/// A syntactically canonical proof, not yet authenticated or policy-checked.
struct Proof<'a> {
    /// Signed prefix: magic line through the LF after `minimum`.
    signed: &'a [u8],
    /// Offered version.
    version: [u32; 3],
    /// Target line, compared byte-exactly with the build's target.
    target: &'a [u8],
    /// Engine size in bytes.
    size: u64,
    /// Engine SHA-256.
    sha256: [u8; 32],
    /// Expiry, unix seconds.
    expires: u64,
    /// Oldest installed version allowed to update.
    minimum: [u32; 3],
    /// Ed25519 signature bytes (R ‖ S).
    signature: [u8; 64],
}

/// Release-artifact name of the compile-time target, or `None` when this
/// target is not shipped (no updates there). Exact matches only: Windows
/// x86_64 MSVC, macOS arm64, macOS x86_64, Linux x86_64 GNU (64-bit ABI).
pub(crate) fn target() -> Option<&'static str> {
    if cfg!(all(
        target_os = "windows",
        target_arch = "x86_64",
        target_env = "msvc",
        target_pointer_width = "64"
    )) {
        Some("windows-x86_64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("macos-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("macos-x86_64")
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu",
        target_pointer_width = "64"
    )) {
        Some("linux-x86_64")
    } else {
        None
    }
}

/// Parses a strict `vX.Y.Z` tag: lowercase `v`, three canonical decimal
/// `u32` components (no leading zeros, signs or whitespace), no pre-release
/// or build suffix.
pub(crate) fn version(tag: &str) -> Result<[u32; 3]> {
    parse_version(tag.as_bytes()).context("release tag is not a strict vX.Y.Z version")
}

/// True only for an official release build: no `debug_assertions`, a
/// supported target, a valid non-weak `RPOOL_UPDATE_PUBLIC_KEY` (64
/// lowercase hex) and `RPOOL_RELEASE_TAG` exactly `v` + a stable
/// `CARGO_PKG_VERSION`. Every other build never accepts an update.
pub(crate) fn official() -> bool {
    compiled().is_some()
}

/// Verifies a downloaded proof for an update from the installed `from_tag`
/// at unix time `now` and returns the release it authorizes. Errors (with
/// fixed messages that never echo the input) unless this is an official
/// build and the proof is canonical, signed by the release key, for this
/// exact target, unexpired and within 120 days, in the same major version as
/// `from_tag` and this build, and strictly newer than `from_tag`, which must
/// itself be at least this build's version and the proof's minimum.
pub(crate) fn verify(bytes: &[u8], from_tag: &str, now: u64) -> Result<Release> {
    let trust =
        compiled().context("updates are disabled: this is not an official release build")?;
    check_proof(&trust, bytes, from_tag, now)
}

/// The compile-time trust anchor of an official build, `None` otherwise.
fn compiled() -> Option<Trust> {
    if cfg!(debug_assertions) {
        return None;
    }
    let target = target()?;
    let key = release_key(option_env!("RPOOL_UPDATE_PUBLIC_KEY")?)?;
    let tag = option_env!("RPOOL_RELEASE_TAG")?;
    if tag != PACKAGE_TAG {
        return None;
    }
    let build = parse_version(tag.as_bytes())?;
    Some(Trust { key, build, target })
}

/// Decodes the release public key; rejects non-lowercase-hex, small-order,
/// mixed-order and non-canonically encoded points.
fn release_key(hex: &str) -> Option<VerifyingKey> {
    let key = VerifyingKey::from_bytes(&lower_hex::<32>(hex.as_bytes())?).ok()?;
    let point = key.to_edwards();
    let strong =
        !key.is_weak() && point.is_torsion_free() && point.compress().to_bytes() == key.to_bytes();
    strong.then_some(key)
}

/// Full check of `bytes` against `trust`: size, syntax, signature, policy.
fn check_proof(trust: &Trust, bytes: &[u8], from_tag: &str, now: u64) -> Result<Release> {
    ensure!(
        bytes.len() <= MAX_PROOF_BYTES,
        "update proof is larger than 2048 bytes"
    );
    let from = version(from_tag).context("installed version is not a strict vX.Y.Z tag")?;
    let proof =
        parse(bytes).context("update proof is not in the canonical RPOOL-UPDATE-V1 form")?;
    // Canonical S even if another crate enables `legacy_compatibility`;
    // `verify_strict` already rejects small-order keys/R and non-canonical R.
    ensure!(
        canonical_scalar(&proof.signature[32..]),
        "update proof signature is not canonical"
    );
    trust
        .key
        .verify_strict(proof.signed, &Signature::from_bytes(&proof.signature))
        .map_err(|_| anyhow!("update proof signature does not verify"))?;
    ensure!(
        proof.target == trust.target.as_bytes(),
        "update proof is for a different platform"
    );
    ensure!(proof.expires > now, "update proof has expired");
    ensure!(
        proof.expires - now <= MAX_VALIDITY_SECS,
        "update proof expires more than 120 days from now"
    );
    let major = trust.build[0];
    ensure!(
        from[0] == major && proof.version[0] == major && proof.minimum[0] == major,
        "update proof crosses a major version"
    );
    ensure!(
        from >= trust.build,
        "installed version is older than this updater"
    );
    ensure!(
        from >= proof.minimum,
        "installed version is older than the release minimum"
    );
    ensure!(
        proof.version > from,
        "offered release is not newer than the installed version"
    );
    let [x, y, z] = proof.version;
    Ok(Release {
        tag: format!("v{x}.{y}.{z}"),
        size: proof.size,
        sha256: HEXLOWER.encode(&proof.sha256),
    })
}

/// Splits and decodes the eight canonical lines; `None` on any deviation.
fn parse(bytes: &[u8]) -> Option<Proof<'_>> {
    let body = bytes.strip_suffix(b"\n")?;
    let fields: Vec<&[u8]> = body.split(|&b| b == b'\n').collect();
    let &[magic, tag, target, size, sha256, expires, minimum, signature] = fields.as_slice() else {
        return None;
    };
    if magic != MAGIC {
        return None;
    }
    let size = decimal(size, 9)?;
    if !(1..=MAX_ENGINE_BYTES).contains(&size) {
        return None;
    }
    // The signature line is last, so the signed prefix ends right before it.
    let signed = &bytes[..bytes.len() - (signature.len() + 1)];
    Some(Proof {
        signed,
        version: parse_version(tag)?,
        target,
        size,
        sha256: lower_hex(sha256)?,
        expires: decimal(expires, 20)?,
        minimum: parse_version(minimum)?,
        signature: lower_hex(signature)?,
    })
}

/// `vX.Y.Z` with canonical `u32` components.
fn parse_version(tag: &[u8]) -> Option<[u32; 3]> {
    let rest = tag.strip_prefix(b"v")?;
    let mut parts = rest.split(|&b| b == b'.');
    let mut out = [0u32; 3];
    for slot in &mut out {
        *slot = u32::try_from(decimal(parts.next()?, 10)?).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Canonical unsigned decimal: 1..=`max_digits` ASCII digits, no sign, no
/// leading zero (except `0` itself), no overflow.
fn decimal(field: &[u8], max_digits: usize) -> Option<u64> {
    let canonical = !field.is_empty()
        && field.len() <= max_digits
        && field.iter().all(u8::is_ascii_digit)
        && (field.len() == 1 || field[0] != b'0');
    if !canonical {
        return None;
    }
    field.iter().try_fold(0u64, |value, &digit| {
        value.checked_mul(10)?.checked_add(u64::from(digit - b'0'))
    })
}

/// Exactly `N` bytes written as `2N` lowercase hex digits.
fn lower_hex<const N: usize>(field: &[u8]) -> Option<[u8; N]> {
    let canonical =
        field.len() == 2 * N && field.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !canonical {
        return None;
    }
    HEXLOWER.decode(field).ok()?.try_into().ok()
}

/// Little-endian `scalar < ℓ`.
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

/// Contract tests against a test-only key; the release key is never used.
#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// Fixed, public, test-only signing seed. Never a release key.
    const SEED: [u8; 32] = [0x42; 32];
    /// A different test-only seed, for wrong-key cases.
    const OTHER_SEED: [u8; 32] = [0x24; 32];
    /// "Now" for every test.
    const NOW: u64 = 1_800_000_000;
    /// Engine bytes of the happy path.
    const ENGINE: &[u8] = b"engine";

    /// Test trust anchor: build v3.1.0 for linux-x86_64 with the test key.
    fn trust() -> Trust {
        Trust {
            key: SigningKey::from_bytes(&SEED).verifying_key(),
            build: [3, 1, 0],
            target: "linux-x86_64",
        }
    }

    /// The six data fields of a proof, as raw text.
    struct Fields {
        /// Offered tag.
        tag: String,
        /// Target name.
        target: String,
        /// Engine size.
        size: String,
        /// Engine SHA-256 hex.
        sha256: String,
        /// Expiry.
        expires: String,
        /// Minimum installed version.
        minimum: String,
    }

    impl Fields {
        /// A valid v3.2.0 proof for `ENGINE`, minimum v3.1.0, one hour left.
        fn ok() -> Self {
            Self {
                tag: "v3.2.0".into(),
                target: "linux-x86_64".into(),
                size: ENGINE.len().to_string(),
                sha256: HEXLOWER.encode(&Sha256::digest(ENGINE)),
                expires: (NOW + 3600).to_string(),
                minimum: "v3.1.0".into(),
            }
        }

        /// Magic line plus the six fields, each LF-terminated.
        fn head(&self) -> Vec<u8> {
            let Self {
                tag,
                target,
                size,
                sha256,
                expires,
                minimum,
            } = self;
            format!("RPOOL-UPDATE-V1\n{tag}\n{target}\n{size}\n{sha256}\n{expires}\n{minimum}\n")
                .into_bytes()
        }

        /// The complete proof signed with the test key.
        fn proof(&self) -> Vec<u8> {
            let head = self.head();
            with_signature(&head, &sign(&SEED, &head))
        }
    }

    /// Signature bytes of `message` under `seed`.
    fn sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(seed).sign(message).to_bytes()
    }

    /// `head` followed by the signature line.
    fn with_signature(head: &[u8], signature: &[u8; 64]) -> Vec<u8> {
        let mut out = head.to_vec();
        out.extend_from_slice(HEXLOWER.encode(signature).as_bytes());
        out.push(b'\n');
        out
    }

    /// `Fields::ok()` with one edit applied.
    fn edited(edit: impl FnOnce(&mut Fields)) -> Fields {
        let mut fields = Fields::ok();
        edit(&mut fields);
        fields
    }

    /// Checks `bytes` from `from` with the test trust at `NOW`.
    fn run(bytes: &[u8], from: &str) -> Result<Release> {
        check_proof(&trust(), bytes, from, NOW)
    }

    /// The canonical proof verifies and yields its release, which matches
    /// only the exact engine.
    #[test]
    fn accepts_canonical_proof() {
        let release = run(&Fields::ok().proof(), "v3.1.0").unwrap();
        assert_eq!(release.tag, "v3.2.0");
        assert_eq!(release.size, ENGINE.len() as u64);
        assert_eq!(release.sha256, HEXLOWER.encode(&Sha256::digest(ENGINE)));
        release.check(ENGINE).unwrap();
        assert!(release.check(b"engin").is_err());
        assert!(release.check(b"Engine").is_err());
    }

    /// Inclusive size and expiry bounds are accepted.
    #[test]
    fn accepts_boundaries() {
        for size in ["1", "268435456"] {
            let fields = Fields {
                size: size.into(),
                ..Fields::ok()
            };
            assert!(run(&fields.proof(), "v3.1.0").is_ok(), "{size}");
        }
        for expires in [NOW + 1, NOW + MAX_VALIDITY_SECS] {
            let fields = Fields {
                expires: expires.to_string(),
                ..Fields::ok()
            };
            assert!(run(&fields.proof(), "v3.1.0").is_ok(), "{expires}");
        }
        let fields = Fields {
            tag: "v3.1.1".into(),
            ..Fields::ok()
        };
        assert!(run(&fields.proof(), "v3.1.0").is_ok());
        assert!(run(&Fields::ok().proof(), "v3.1.9").is_ok());
    }

    /// Correctly signed proofs with any non-canonical or out-of-policy field
    /// are rejected.
    #[test]
    fn rejects_bad_fields() {
        let bad = [
            ("tag no v", edited(|f| f.tag = "3.2.0".into())),
            ("tag upper V", edited(|f| f.tag = "V3.2.0".into())),
            ("tag two parts", edited(|f| f.tag = "v3.2".into())),
            ("tag four parts", edited(|f| f.tag = "v3.2.0.0".into())),
            ("tag pre-release", edited(|f| f.tag = "v3.2.0-rc.1".into())),
            ("tag build", edited(|f| f.tag = "v3.2.0+b1".into())),
            ("tag padded", edited(|f| f.tag = "v3.02.0".into())),
            ("tag not newer", edited(|f| f.tag = "v3.1.0".into())),
            ("tag older", edited(|f| f.tag = "v3.0.9".into())),
            ("tag next major", edited(|f| f.tag = "v4.0.0".into())),
            ("target other", edited(|f| f.target = "macos-arm64".into())),
            ("target upper", edited(|f| f.target = "LINUX-X86_64".into())),
            (
                "target space",
                edited(|f| f.target = "linux-x86_64 ".into()),
            ),
            ("size zero", edited(|f| f.size = "0".into())),
            ("size padded", edited(|f| f.size = "06".into())),
            ("size sign", edited(|f| f.size = "+6".into())),
            ("size space", edited(|f| f.size = " 6".into())),
            ("size too big", edited(|f| f.size = "268435457".into())),
            ("size empty", edited(|f| f.size = String::new())),
            ("sha upper", edited(|f| f.sha256 = f.sha256.to_uppercase())),
            ("sha short", edited(|f| f.sha256.truncate(63))),
            ("sha long", edited(|f| f.sha256.push('0'))),
            ("expires now", edited(|f| f.expires = NOW.to_string())),
            (
                "expires past",
                edited(|f| f.expires = (NOW - 1).to_string()),
            ),
            (
                "expires too far",
                edited(|f| f.expires = (NOW + MAX_VALIDITY_SECS + 1).to_string()),
            ),
            (
                "expires padded",
                edited(|f| f.expires = format!("0{}", NOW + 60)),
            ),
            (
                "expires overflow",
                edited(|f| f.expires = "18446744073709551616".into()),
            ),
            (
                "minimum above from",
                edited(|f| f.minimum = "v3.1.1".into()),
            ),
            (
                "minimum other major",
                edited(|f| f.minimum = "v2.9.0".into()),
            ),
            ("minimum no v", edited(|f| f.minimum = "3.1.0".into())),
        ];
        for (name, fields) in bad {
            assert!(run(&fields.proof(), "v3.1.0").is_err(), "{name}");
        }
    }

    /// Byte-level variants of a valid proof are rejected.
    #[test]
    fn rejects_bad_encoding() {
        let fields = Fields::ok();
        let good = fields.proof();
        let mut no_lf = good.clone();
        no_lf.pop();
        let mut extra_lf = good.clone();
        extra_lf.push(b'\n');
        let mut bom = b"\xef\xbb\xbf".to_vec();
        bom.extend_from_slice(&good);
        let crlf_head = String::from_utf8(fields.head())
            .unwrap()
            .replace('\n', "\r\n");
        let crlf = with_signature(crlf_head.as_bytes(), &sign(&SEED, crlf_head.as_bytes()));
        let upper_sig = {
            let head = fields.head();
            let mut out = head.clone();
            out.extend_from_slice(
                HEXLOWER
                    .encode(&sign(&SEED, &head))
                    .to_uppercase()
                    .as_bytes(),
            );
            out.push(b'\n');
            out
        };
        let other_magic = {
            let head = String::from_utf8(fields.head())
                .unwrap()
                .replace("-V1", "-V2");
            with_signature(head.as_bytes(), &sign(&SEED, head.as_bytes()))
        };
        let extra_line = {
            let mut head = fields.head();
            head.extend_from_slice(b"x\n");
            with_signature(&head, &sign(&SEED, &head))
        };
        let mut oversized = good.clone();
        oversized.resize(MAX_PROOF_BYTES + 1, b'\n');
        for (name, bytes) in [
            ("no final LF", no_lf),
            ("extra LF", extra_lf),
            ("BOM", bom),
            ("CRLF", crlf),
            ("upper signature", upper_sig),
            ("other magic", other_magic),
            ("extra line", extra_line),
            ("empty", Vec::new()),
        ] {
            assert!(run(&bytes, "v3.1.0").is_err(), "{name}");
        }
        let error = run(&oversized, "v3.1.0").unwrap_err().to_string();
        assert!(error.contains("2048"), "{error}");
    }

    /// The signature covers exactly the prefix through the LF after
    /// `minimum`, under the release key, with canonical S.
    #[test]
    fn signature_binds_exact_prefix() {
        let fields = Fields::ok();
        let head = fields.head();
        // Any change to a signed byte.
        let mut tampered = fields.proof();
        let at = head.len() - 2;
        tampered[at] ^= 1;
        assert!(run(&tampered, "v3.1.0").is_err());
        // Signed without the LF after `minimum`.
        let short = with_signature(&head, &sign(&SEED, &head[..head.len() - 1]));
        assert!(run(&short, "v3.1.0").is_err());
        // Signed without the magic line.
        let tail = &head[MAGIC.len() + 1..];
        let headless = with_signature(&head, &sign(&SEED, tail));
        assert!(run(&headless, "v3.1.0").is_err());
        // Signed by another key.
        let foreign = with_signature(&head, &sign(&OTHER_SEED, &head));
        assert!(run(&foreign, "v3.1.0").is_err());
        // Malleated S + ℓ.
        let mut signature = sign(&SEED, &head);
        let mut carry = 0u16;
        for (byte, limit) in signature[32..].iter_mut().zip(ORDER) {
            let sum = u16::from(*byte) + u16::from(limit) + carry;
            *byte = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);
        let malleated = with_signature(&head, &signature);
        assert!(run(&malleated, "v3.1.0").is_err());
    }

    /// `from_tag` must be strict, same major, at least this build and the
    /// minimum, and older than the offered release.
    #[test]
    fn checks_installed_version() {
        let proof = Fields::ok().proof();
        for from in [
            "v3.0.9", "v3.2.0", "v3.3.0", "v4.1.0", "v2.1.0", "3.1.0", "v3.1.0 ", "v3.1",
        ] {
            assert!(run(&proof, from).is_err(), "{from}");
        }
        let fields = Fields {
            tag: "v4.0.0".into(),
            minimum: "v4.0.0".into(),
            ..Fields::ok()
        };
        assert!(run(&fields.proof(), "v4.0.0").is_err());
    }

    /// `version` accepts only strict `vX.Y.Z`.
    #[test]
    fn version_is_strict() {
        assert_eq!(version("v0.0.0").unwrap(), [0, 0, 0]);
        assert_eq!(version("v3.10.2").unwrap(), [3, 10, 2]);
        assert_eq!(version("v4294967295.0.0").unwrap(), [u32::MAX, 0, 0]);
        for tag in [
            "",
            "v",
            "3.0.0",
            "V3.0.0",
            " v3.0.0",
            "v3.0.0\n",
            "v3.0",
            "v3.0.0.0",
            "v03.0.0",
            "v3.00.0",
            "v3..0",
            "v+3.0.0",
            "v3.0.0-rc.1",
            "v3.0.0+b",
            "v4294967296.0.0",
            "v3.0.0 ",
            "v٣.0.0",
        ] {
            assert!(version(tag).is_err(), "{tag:?}");
        }
    }

    /// `target` reports only one of the four shipped names.
    #[test]
    fn target_names() {
        if let Some(name) = target() {
            assert!([
                "windows-x86_64",
                "macos-arm64",
                "macos-x86_64",
                "linux-x86_64"
            ]
            .contains(&name));
        }
    }

    /// Only a strong, lowercase-hex key is a release key.
    #[test]
    fn release_key_is_strict() {
        let key = SigningKey::from_bytes(&SEED).verifying_key();
        let hex = HEXLOWER.encode(key.as_bytes());
        assert!(release_key(&hex).is_some());
        assert!(release_key(&hex.to_uppercase()).is_none());
        assert!(release_key(&hex[1..]).is_none());
        assert!(release_key(&format!("{hex}0")).is_none());
        let identity = format!("01{}", "00".repeat(31));
        assert!(release_key(&identity).is_none());
        assert!(release_key(&"00".repeat(32)).is_none());
    }

    /// Non-official builds (tests are debug builds) never accept a proof.
    #[test]
    fn unofficial_build_rejects() {
        if cfg!(debug_assertions) {
            assert!(!official());
        }
        if !official() {
            assert!(verify(&Fields::ok().proof(), "v3.1.0", NOW).is_err());
        }
    }
}
