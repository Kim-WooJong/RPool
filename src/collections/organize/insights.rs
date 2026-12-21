//! Session-local facts about *displayed* proposals only. No content hashes,
//! approval material, or details from held and unshown rows cross this boundary.
use super::{Plan, MAX_ROWS};
use serde::Serialize;

/// Same-looking names with different stored contents; candidates only.
mod versions;
pub(crate) use versions::{VersionGroup, VersionMember, MISSING_EVIDENCE};
pub(super) use versions::{derive as derive_versions, Named};

/// Hints are orthogonal. Only the proposal itself is an action, never a hint.
#[derive(Serialize)]
pub(crate) struct RowNote {
    pub number: usize,
    pub file_type: Option<String>,
    pub project: Option<String>,
    pub year: Option<String>,
    /// Count only. Existing shared collection names may be sensitive.
    pub current_labels: usize,
    /// First displayed row of an equal-size, equal-stored-digest group.
    pub group: Option<usize>,
    /// First row of the version-candidate group of this row. Never an action.
    pub version: Option<usize>,
}

/// Indices are meaningful only for this one page, never across refreshes.
#[derive(Serialize)]
pub(crate) struct DuplicateGroup {
    pub number: usize,
    pub rows: Vec<usize>,
    /// Logical bytes per member, not a savings estimate.
    pub size: u64,
    pub more_matches: bool,
}

/// Bounded to the same 64 proposals as the underlying selection.
#[derive(Serialize)]
pub(crate) struct Insights {
    pub notes: Vec<RowNote>,
    pub groups: Vec<DuplicateGroup>,
    /// Same-looking names with different stored contents among displayed rows.
    /// Informational only: not a duplicate, ancestry or ordering claim.
    pub versions: Vec<VersionGroup>,
}

impl Insights {
    /// The candidate group and member entry of one displayed row, if any.
    pub(crate) fn version_of(&self, number: usize) -> Option<(&VersionGroup, &VersionMember)> {
        self.versions
            .iter()
            .find_map(|g| g.rows.iter().find(|m| m.row == number).map(|m| (g, m)))
    }

    /// Refuse a misleading preview if the display order or either side of a
    /// group reference drifts. A lone duplicate hint may refer off the page.
    pub(super) fn matches(&self, plan: &Plan) -> bool {
        if self.notes.len() != plan.rows.len() || self.notes.len() > MAX_ROWS {
            return false;
        }
        let mut membership = [None; MAX_ROWS];
        let mut previous = 0;
        for group in &self.groups {
            if group.number <= previous || group.rows.len() < 2
                || group.rows.first() != Some(&group.number)
                || !group.rows.windows(2).all(|pair| pair[0] < pair[1])
            {
                return false;
            }
            previous = group.number;
            for &number in &group.rows {
                let Some(index) = number.checked_sub(1) else { return false };
                let Some(row) = plan.rows.get(index) else { return false };
                if !row.duplicate || row.size != group.size || membership[index].is_some() {
                    return false;
                }
                membership[index] = Some(group.number);
            }
        }
        let aligned = self.notes.iter().zip(&plan.rows).enumerate().all(|(i, (note, row))| {
            row.number == i + 1 && note.number == row.number && note.group == membership[i]
        });
        // Version candidates are a pure function of the displayed names and the
        // validated duplicate groups, so any drift is detected by recomputing.
        aligned && self.versions == self.rederive(plan) && self.version_notes_match()
    }

    fn rederive(&self, plan: &Plan) -> Vec<VersionGroup> {
        derive_versions(plan.rows.iter().zip(&self.notes).map(|(row, note)| Named {
            number: row.number,
            path: &row.path,
            exact: note.group,
        }))
    }

    /// Each row's pointer must name exactly the candidate group containing it.
    fn version_notes_match(&self) -> bool {
        self.notes.iter().all(|note| {
            self.version_of(note.number).map(|(g, _)| g.number) == note.version
        })
    }
}
