//! Bounded reads through private, pinned local record and key handles.
use super::{record::MAX_BYTES, Failure};
pub(super) use crate::protection::recovery_input::Input;
use zeroize::Zeroizing;

/// Reject obvious password files and repeated-byte placeholders. No test can
/// prove entropy or independent custody; those remain operator prerequisites.
fn raw_key(bytes: &[u8]) -> bool {
    bytes.len() == 32
        && !bytes.iter().all(|b| *b == bytes[0])
        && !std::str::from_utf8(bytes)
            .is_ok_and(|text| text.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

/// Exactly 32 raw bytes, read directly into zeroizing storage.
pub(super) fn key(input: &mut Input<'_>) -> Result<Zeroizing<[u8; 32]>, Failure> {
    let mut key = Zeroizing::new([0u8; 32]);
    let len = input.read(&mut key[..]).map_err(|_| Failure::Input)?;
    if !raw_key(&key[..len]) {
        return Err(Failure::Key);
    }
    Ok(key)
}

/// Capped before parsing; contents and paths are never printed.
pub(super) fn read_record(input: &mut Input<'_>) -> Result<Vec<u8>, Failure> {
    let mut buf = vec![0; MAX_BYTES];
    let len = input.read(&mut buf).map_err(|_| Failure::Input)?;
    buf.truncate(len);
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_binary_key_only() {
        assert!(!raw_key(&[]));
        assert!(!raw_key(&[0; 32]));
        assert!(!raw_key(b"01234567890123456789012345678901"));
        assert!(!raw_key("가나다라마바사아자차01".as_bytes()));
        let mut bytes: Vec<_> = (0u8..32).collect();
        assert!(raw_key(&bytes));
        assert!(!raw_key(&bytes[..31]));
        bytes.push(b'\n');
        assert!(!raw_key(&bytes));
    }
}
