use super::*;
use std::fs;
use std::path::PathBuf;

/// RFC 8032 section 7.1, test 1: public key and signature of the empty message.
const RFC_PUBLIC: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const RFC_SIGNATURE: &str = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";

/// A fresh owner-only folder made by the same LocalRoot API callers use.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp =
        tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir().unwrap()).unwrap();
    // macOS reaches the temporary folder through the /var link; Windows
    // canonical paths are verbatim (\\?\), which plain path checks refuse.
    #[cfg(not(windows))]
    let base = temp.path().canonicalize().unwrap();
    #[cfg(windows)]
    let base = temp.path().to_path_buf();
    LocalRoot::open(&base)
        .unwrap()
        .create_child("identity")
        .unwrap();
    (temp, base.join("identity").join("device.key"))
}

/// S + L: the same group element under a second, malleable encoding.
fn add_order(signature: &str) -> String {
    let mut bytes = HEXLOWER.decode(signature.as_bytes()).unwrap();
    let mut carry = 0_u16;
    for (byte, add) in bytes[32..].iter_mut().zip(ORDER) {
        let sum = u16::from(*byte) + u16::from(add) + carry;
        *byte = sum as u8;
        carry = sum >> 8;
    }
    assert_eq!(carry, 0);
    HEXLOWER.encode(&bytes)
}

#[test]
fn rfc_vector_verifies_strictly_and_rejects_ambiguous_forms() {
    verify(RFC_PUBLIC, b"", RFC_SIGNATURE).unwrap();
    assert!(verify(RFC_PUBLIC, b"x", RFC_SIGNATURE).is_err());
    assert!(verify(&RFC_PUBLIC.to_uppercase(), b"", RFC_SIGNATURE).is_err());
    assert!(verify(RFC_PUBLIC, b"", &RFC_SIGNATURE.to_uppercase()).is_err());
    assert!(verify(&format!(" {RFC_PUBLIC}"), b"", RFC_SIGNATURE).is_err());
    assert!(verify(&RFC_PUBLIC[..62], b"", RFC_SIGNATURE).is_err());
    assert!(verify(RFC_PUBLIC, b"", &format!("{RFC_SIGNATURE}00")).is_err());
    assert!(verify(RFC_PUBLIC, b"", &add_order(RFC_SIGNATURE)).is_err());
    // Identity point, canonical and non-canonical (y = p + 1), and zero (order 4).
    let identity = format!("01{}", "00".repeat(31));
    let alias = format!("ee{}7f", "ff".repeat(30));
    let zero = "00".repeat(32);
    for weak in [identity, alias, zero] {
        assert!(verify(&weak, b"", RFC_SIGNATURE).is_err());
    }
    assert!(!canonical_scalar(&ORDER));
    assert!(canonical_scalar(&[0; 32]));
}

#[test]
fn parse_accepts_only_typed_consistent_records() {
    let mut record = [0_u8; SIZE];
    record[..MAGIC.len()].copy_from_slice(MAGIC);
    assert!(parse(&record).is_err()); // zero seed
    record[MAGIC.len()..MAGIC.len() + SECRET_KEY_LENGTH].fill(7);
    let error = parse(&record).unwrap_err(); // wrong stored public key
    assert!(!format!("{error:?}").contains("0707"));
    let public = SigningKey::from_bytes(&[7; SECRET_KEY_LENGTH]).verifying_key();
    record[MAGIC.len() + SECRET_KEY_LENGTH..].copy_from_slice(public.as_bytes());
    assert_eq!(parse(&record).unwrap().verifying_key(), public);
    record[MAGIC.len() - 2] ^= 1; // another version
    assert!(parse(&record).is_err());
}

#[test]
fn create_sign_verify_and_never_replace() {
    let (_temp, path) = fixture();
    let public_key = create(&path).unwrap();
    assert_eq!(public_key.len(), 64);
    assert_eq!(public(&path).unwrap(), public_key);
    let message = b"RPool test domain\0payload";
    let (signer, signature) = sign(&path, message).unwrap();
    assert_eq!(signer, public_key);
    assert_eq!(signature.len(), 128);
    verify(&signer, message, &signature).unwrap();
    assert!(verify(&signer, b"RPool test domain\0other", &signature).is_err());
    let before = fs::read(&path).unwrap();
    assert_eq!(before.len(), SIZE);
    assert!(create(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(public(&path).unwrap(), public_key);
}

#[test]
fn reads_never_create_a_key() {
    let (_temp, path) = fixture();
    assert!(public(&path).is_err());
    assert!(sign(&path, b"x").is_err());
    assert!(path.parent().unwrap().read_dir().unwrap().next().is_none());
    assert!(public(&path.with_file_name("..")).is_err());
    let mut folder = path.parent().unwrap().as_os_str().to_owned();
    folder.push("/");
    assert!(create(Path::new(&folder)).is_err());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn rejects_links_shared_modes_and_foreign_files() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (_temp, path) = fixture();
    let dir = path.parent().unwrap().to_path_buf();
    let key = create(&path).unwrap();

    let link = dir.join("link.key");
    symlink(&path, &link).unwrap();
    assert!(public(&link).is_err());

    let hard = dir.join("hard.key");
    fs::hard_link(&path, &hard).unwrap();
    assert!(public(&path).is_err());
    assert!(public(&hard).is_err());
    fs::remove_file(&hard).unwrap();
    assert_eq!(public(&path).unwrap(), key);

    let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
    mode(&path, 0o440);
    assert!(public(&path).is_err());
    mode(&path, 0o600);
    assert!(public(&path).is_err()); // writable
    mode(&path, 0o400);
    assert_eq!(public(&path).unwrap(), key);

    let foreign = dir.join("foreign.key");
    fs::write(&foreign, vec![0x41; SIZE]).unwrap();
    mode(&foreign, 0o400);
    assert!(public(&foreign).is_err());

    mode(&dir, 0o750);
    assert!(public(&path).is_err());
    assert!(create(&dir.join("new.key")).is_err());
    assert!(!dir.join("new.key").exists());
    mode(&dir, 0o700);
}
