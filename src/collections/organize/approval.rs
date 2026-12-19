//! Local handoff, not proof of human identity or intent. The private bearer
//! contains a claim locator, ciphertext commitment and fresh secretbox key.
//! The profile retains only ciphertext, never rows or the bearer itself.
use super::{consent, rules, By, Outcome, Problem, Query};
use crypto_secretbox::{aead::Aead, KeyInit, XSalsa20Poly1305};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Bound every read, including the nonce and authentication tag.
const LIMIT: usize = 16 * 1024;
/// Version tag outside the fixed-length lowercase hex reference.
const PREFIX: &str = "org1_";

/// The exact original request, not a replacement list of paths or revisions.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    /// Validated again against the live profile, generation and review rows.
    plan: String,
    /// Keep the input spelling so normalization runs exactly once per review.
    query: Query,
    /// Distinct, ascending, one-based numbers only.
    selected: Vec<usize>,
    /// Reject a different executable string even before refreshing metadata.
    rclone_hash: String,
}

/// Keep the machine lane label-only even if lab features are enabled later.
pub(super) fn labels_only(query: &Query) -> Result<(), Problem> {
    if query.move_to.is_some() || query.by == By::Content {
        return Err(Problem::Input);
    }
    Ok(())
}

/// Revalidate the entire local review and reserve it without dispatching.
pub(super) fn approve(
    rclone: &str,
    query: &Query,
    confirm: &str,
    selected: &[usize],
) -> Result<String, Problem> {
    labels_only(query)?;
    let q = rules::checked(query)?;
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let (_, _, selected) = super::reviewed(rclone, &q, confirm, selected)?;
    let (reference, sealed) = seal(&Grant {
        plan: confirm.to_owned(),
        query: query.clone(),
        selected,
        rclone_hash: blake3::hash(rclone.as_bytes()).to_hex().to_string(),
    })?;
    consent::delegate(confirm, &sealed)?;
    Ok(reference)
}

/// Neither a query nor a selection is accepted from the redeeming caller.
pub(super) fn apply(rclone: &str, reference: &str) -> Result<Outcome, Problem> {
    let _lease = crate::config_sync::location_use::acquire(false).map_err(|_| Problem::Blocked)?;
    let grant = open(rclone, reference, consent::lookup)?;
    let q = rules::checked(&grant.query)?;
    super::apply_checked(rclone, &q, &grant.plan, &grant.selected, consent::redeem)
}

/// One random key per handoff; the key never goes into the claim directory.
fn seal(grant: &Grant) -> Result<(String, Vec<u8>), Problem> {
    let mut key = Zeroizing::new([0u8; 32]);
    let mut nonce = [0u8; 24];
    getrandom::fill(key.as_mut()).map_err(|_| Problem::Blocked)?;
    getrandom::fill(&mut nonce).map_err(|_| Problem::Blocked)?;
    let plain = Zeroizing::new(serde_json::to_vec(grant).map_err(|_| Problem::Blocked)?);
    let mut sealed = nonce.to_vec();
    let cipher = XSalsa20Poly1305::new((&*key).into());
    sealed.extend(
        cipher
            .encrypt((&nonce).into(), plain.as_slice())
            .map_err(|_| Problem::Blocked)?,
    );
    if sealed.len() > LIMIT {
        return Err(Problem::Input);
    }
    let reference = format!(
        "{PREFIX}{}{}{}",
        blake3::hash(grant.plan.as_bytes()).to_hex(),
        blake3::hash(&sealed).to_hex(),
        HEXLOWER.encode(key.as_ref()),
    );
    Ok((reference, sealed))
}

/// Parse only a canonical, bounded reference. Check the commitment as well as
/// secretbox authentication so even a replacement sealed with the same key
/// cannot change the selection under an existing reference.
fn open(
    rclone: &str,
    reference: &str,
    lookup: impl FnOnce(&blake3::Hash, usize) -> Result<Vec<u8>, Problem>,
) -> Result<Grant, Problem> {
    let raw = reference.strip_prefix(PREFIX).ok_or(Problem::Stale)?;
    if raw.len() != 192 || !raw.is_ascii() {
        return Err(Problem::Stale);
    }
    let bytes = Zeroizing::new(
        HEXLOWER
            .decode(raw.as_bytes())
            .map_err(|_| Problem::Stale)?,
    );
    let name = blake3::Hash::from_bytes(bytes[..32].try_into().map_err(|_| Problem::Stale)?);
    let sealed = lookup(&name, LIMIT)?;
    if sealed.len() > LIMIT || blake3::hash(&sealed).as_bytes() != &bytes[32..64] {
        return Err(Problem::Stale);
    }
    let (nonce, body) = sealed.split_first_chunk::<24>().ok_or(Problem::Stale)?;
    let cipher = XSalsa20Poly1305::new_from_slice(&bytes[64..]).map_err(|_| Problem::Stale)?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(nonce.into(), body)
            .map_err(|_| Problem::Stale)?,
    );
    let grant: Grant = serde_json::from_slice(&plain).map_err(|_| Problem::Stale)?;
    if blake3::hash(grant.plan.as_bytes()) != name
        || grant.rclone_hash != blake3::hash(rclone.as_bytes()).to_hex().as_str()
        || super::selection(super::MAX_ROWS, &grant.selected, false)? != grant.selected
    {
        return Err(Problem::Stale);
    }
    consent::validate(&grant.plan)?;
    labels_only(&grant.query)?;
    Ok(grant)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Grant {
        Grant {
            plan: format!("{:016x}{}", crate::utils::now_unix(), "a".repeat(96)),
            query: Query {
                pool: "fixture".into(),
                folder: "private-folder".into(),
                extension: Some(".PDF".into()),
                label: Some("private-label".into()),
                ..Query::default()
            },
            selected: vec![1, 3, 64],
            rclone_hash: blake3::hash(b"fixture-tool").to_hex().to_string(),
        }
    }

    fn unpack(reference: &str, sealed: &[u8]) -> Result<Grant, Problem> {
        open("fixture-tool", reference, |_, _| Ok(sealed.to_vec()))
    }

    #[test]
    fn only_the_original_bearer_opens_the_exact_selection() {
        let grant = fixture();
        let (reference, mut sealed) = seal(&grant).unwrap();
        let decoded = unpack(&reference, &sealed).unwrap();
        assert!(decoded.query == grant.query);
        assert_eq!(decoded.selected, grant.selected);
        assert_eq!(decoded.plan, grant.plan);
        for text in ["private-folder", "private-label", &grant.plan, &reference] {
            assert!(!sealed.windows(text.len()).any(|w| w == text.as_bytes()));
        }
        assert!(open("different-tool", &reference, |_, _| Ok(sealed.clone())).is_err());
        for i in [0, 64, 128] {
            let mut invalid = reference.clone().into_bytes();
            let byte = &mut invalid[PREFIX.len() + i];
            *byte = if *byte == b'0' { b'1' } else { b'0' };
            assert!(unpack(std::str::from_utf8(&invalid).unwrap(), &sealed).is_err());
        }
        let mut other = fixture();
        other.selected = vec![2];
        assert!(unpack(&reference, &seal(&other).unwrap().1).is_err());
        sealed[30] ^= 1;
        assert!(unpack(&reference, &sealed).is_err());
        // Even a recomputed commitment cannot bypass authentication.
        let mut replaced = reference.clone();
        let at = PREFIX.len() + 64;
        replaced.replace_range(at..at + 64, blake3::hash(&sealed).to_hex().as_str());
        assert!(unpack(&replaced, &sealed).is_err());
    }

    #[test]
    fn malformed_references_never_reach_storage() {
        for bad in [
            "../x".to_string(),
            format!("{PREFIX}{}", "a".repeat(191)),
            format!("{PREFIX}{}", "a".repeat(193)),
            format!("{PREFIX}{}", "A".repeat(192)),
            format!("{PREFIX}{}", "é".repeat(96)),
        ] {
            assert!(open("tool", &bad, |_, _| panic!("unexpected lookup")).is_err());
        }
    }

    #[test]
    fn sealing_does_not_refresh_or_relax_admission() {
        let refused = |grant: Grant| {
            let (reference, sealed) = seal(&grant).unwrap();
            assert!(unpack(&reference, &sealed).is_err());
        };
        let mut expired = fixture();
        expired.plan.replace_range(..16, "0000000000000000");
        refused(expired);
        for selected in [vec![], vec![0], vec![65], vec![3, 1], vec![1, 1]] {
            refused(Grant { selected, ..fixture() });
        }
        let mut moving = fixture();
        moving.query.move_to = Some("Other".into());
        refused(moving);
        let mut content = fixture();
        content.query.by = By::Content;
        refused(content);
    }
}
