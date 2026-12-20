//! The operator must stop an active scheduler before an observation or drill.
//! Hold its existing private policy lock; never start, renew or update it.
use super::{
    journal::{Journal, DIRECTORY},
    state::Phase,
    Problem,
};
use crate::protection::restic::paths::inside;
use std::path::Path;

pub(in crate::protection::restic) struct Guard(Option<Journal>);
impl Guard {
    pub(in crate::protection::restic) fn check(&self) -> Result<(), Problem> {
        if let Some(job) = &self.0 {
            job.verify().map_err(|_| Problem::Changed)?;
            if job.time.phase != Phase::Ready
                || job.policy.generation().map_err(|_| Problem::Changed)? != job.generation
            {
                return Err(Problem::Changed);
            }
        }
        Ok(())
    }
}

pub(in crate::protection::restic) fn acquire(
    repo: &Path,
    evidence: &Path,
    key: &Path,
    output: Option<&Path>,
) -> Result<Guard, Problem> {
    if !super::dedicated(repo)? {
        return Ok(Guard(None));
    }
    let job = Journal::open(repo, true).map_err(|_| Problem::Busy)?;
    let journal = repo.parent().ok_or(Problem::Path)?.join(DIRECTORY);
    for location in [evidence, key].into_iter().chain(output) {
        for forbidden in [&journal, &job.policy.inputs.source] {
            if inside(location, forbidden) || inside(forbidden, location) {
                return Err(Problem::Path);
            }
        }
    }
    let guard = Guard(Some(job));
    guard.check()?;
    Ok(guard)
}
