//! Short-lived review binding and local replay fence. The token is a digest,
//! not a signature or evidence that the owner consented outside this application.
use super::Problem;
use crate::drive_history::export_local::LocalRoot;
use crate::mount::offline::inspection as safe;
use std::io::Write;

/// Ten minutes from issuing a review, including time spent refreshing.
const TTL: u64 = 600;

/// Reject abbreviated, stale, future and untrusted path-like marker names.
pub(super) fn validate(id: &str) -> Result<(), Problem> {
    if id.len() != 112
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Problem::Stale);
    }
    let issued = u64::from_str_radix(&id[..16], 16).map_err(|_| Problem::Stale)?;
    if crate::utils::now_unix()
        .checked_sub(issued)
        .is_none_or(|age| age > TTL)
    {
        return Err(Problem::Stale);
    }
    Ok(())
}

/// Use a fresh nonce for deliberate replanning after an operator has reconciled
/// the previous result. Revalidation keeps the original nonce and issue time.
pub(super) fn bind<T: serde::Serialize>(
    material: &T,
    expected: Option<&str>,
) -> Result<String, Problem> {
    let header = if let Some(id) = expected {
        validate(id)?;
        id[..48].to_owned()
    } else {
        format!(
            "{:016x}{}",
            crate::utils::now_unix(),
            crate::monitor::registry::new_id()
        )
    };
    let profile = crate::config::app_config_dir().map_err(|_| Problem::Blocked)?;
    let root = LocalRoot::open(&profile).map_err(|_| Problem::Blocked)?;
    let (dev, ino) = crate::drive_history::export_local::identity(root.directory())
        .map_err(|_| Problem::Blocked)?;
    let mut h = blake3::Hasher::new_derive_key("RPool folder organizer review v1");
    h.update(header.as_bytes());
    h.update(&dev.to_le_bytes());
    h.update(&ino.to_le_bytes());
    h.update(&serde_json::to_vec(material).map_err(|_| Problem::Blocked)?);
    let id = format!("{header}{}", h.finalize().to_hex());
    if expected.is_some_and(|old| old != id) {
        return Err(Problem::Stale);
    }
    Ok(id)
}

/// Consume BEFORE dispatch. Retain only a hashed claim and a constant marker;
/// no file names, request text, labels, tokens, credentials or provider paths.
pub(super) fn claim(id: &str) -> Result<(), Problem> {
    validate(id)?;
    let profile = crate::config::app_config_dir().map_err(|_| Problem::Blocked)?;
    claim_at(&profile, id)
}

fn claim_at(profile: &std::path::Path, id: &str) -> Result<(), Problem> {
    let claim = || -> anyhow::Result<()> {
        let config = LocalRoot::open(profile)?;
        let scope = "organize-claims-v1";
        let dir = if safe::metadata(&config.path().join(scope))?.is_none() {
            config.create_child(scope)?
        } else {
            safe::child(&config, scope)?
        };
        safe::owner_only(dir.directory(), true)?;
        let name = blake3::hash(id.as_bytes()).to_hex().to_string();
        dir.install_new(&name, |file| {
            file.write_all(b"consumed\n")?;
            Ok(())
        })?;
        #[cfg(unix)]
        {
            dir.directory().sync_all()?;
            config.directory().sync_all()?;
        }
        dir.check_path()?;
        Ok(())
    };
    claim().map_err(|_| Problem::Consumed)
}

#[test]
fn replay_is_blocked_even_without_a_collection_change() {
    let temp =
        tempfile::tempdir_in(crate::drive_history::export_local::user_temp_dir().unwrap()).unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let id = "b".repeat(112);
    claim_at(&dir, &id).unwrap();
    assert_eq!(claim_at(&dir, &id), Err(Problem::Consumed));
    let name = blake3::hash(id.as_bytes()).to_hex().to_string();
    let markers = dir.join("organize-claims-v1");
    assert_eq!(std::fs::read_dir(&markers).unwrap().count(), 1);
    assert_eq!(std::fs::read(markers.join(name)).unwrap(), b"consumed\n");
}
