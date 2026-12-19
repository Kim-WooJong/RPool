//! Read only the selected set and its published generation. In particular,
//! don't use the writer's directory-sync or lock-initialization path.
use super::*;

pub(super) fn read_in(config: &Path, pool: &str, job: &str) -> Result<Option<State>> {
    model::check_job(job)?;
    let config = open_config(config)?;
    let Some(journals) = child(&config, JOURNALS)? else {
        return Ok(None);
    };
    let Some(pool) = child(&journals, &pool_dir(pool))? else {
        return Ok(None);
    };
    let Some(set) = child(&pool, &format!("job-{job}"))? else {
        return Ok(None);
    };
    let lock = open_optional(&set, LOCK, Access::Read)?.context("backup set lock is missing")?;
    lock_result(lock.try_lock_shared())?;
    check_lock(&set, &lock)?;
    let state = match current(&set, job)? {
        Some((_, dir, state)) => {
            let state = state.validate_strict(job)?;
            dir.check_path()?;
            Some(state)
        }
        None => {
            check_unpublished(&set)?;
            None
        }
    };
    check_lock(&set, &lock)?;
    Ok(state)
}

impl State {
    /// Verify the saved plan without the source or a connection. Comparing
    /// actual source identity and policy binding remains the caller's job.
    pub(super) fn validate_strict(self, job: &str) -> Result<Self> {
        ensure!(self.version == 2, "not a strict backup run journal");
        ensure!(digest(&self.policy), "invalid strict backup policy digest");
        let tree: BTreeMap<_, _> = self
            .entries
            .iter()
            .map(|(path, entry)| {
                let file = match entry {
                    Entry::Directory => None,
                    Entry::File(blob) => Some((blob.size, &blob.hash)),
                };
                (path, file)
            })
            .collect();
        let files = tree.values().flatten().filter(|(size, _)| *size > 0).count();
        ensure!(self.reused_files <= files, "invalid backup run reuse count");
        ensure!(
            blake3::hash(&serde_json::to_vec(&tree)?).to_hex().as_str() == self.tree_hash,
            "backup run entries differ from the saved source fingerprint"
        );
        drop(tree);
        // Move, rather than clone, the potentially large inventory.
        let snapshot = model::Snapshot {
            version: 1,
            job: job.to_owned(),
            id: self.id.clone(),
            entries: self.entries,
        };
        model::validate(&snapshot, job, &self.id)?;
        ensure!(
            serde_json::to_vec(&snapshot)?.len() as u64 <= INDEX_LIMIT,
            "backup index exceeds size limit"
        );
        Ok(Self {
            entries: snapshot.entries,
            ..self
        })
    }
}
