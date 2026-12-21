//! Display-only preview notes for the displayed rows of one review.
//! Derived from names and stored metadata already observed; never consent input.
use super::super::{
    insights::{derive_versions, DuplicateGroup, Insights, Named, RowNote},
    rules, signals, Row,
};
use super::Seen;

/// Group only displayed rows with an equal stored size and validated digest.
/// Groups follow the first row number; no hidden path or digest is exposed.
/// Version candidates add only row numbers, never a stored digest.
pub(super) fn build(folder: &str, rows: &[Row], seen: &[Seen]) -> Insights {
    let mut group: Vec<Option<usize>> = vec![None; rows.len()];
    let mut groups = Vec::new();
    for (i, (row, s)) in rows.iter().zip(seen).enumerate() {
        let Some(hash) = s.hash.as_deref() else {
            continue;
        };
        if group[i].is_some() {
            continue;
        }
        let mut members = vec![i];
        for (j, (other, t)) in rows.iter().zip(seen).enumerate().skip(i + 1) {
            if group[j].is_none() && other.size == row.size && t.hash.as_deref() == Some(hash) {
                members.push(j);
            }
        }
        if members.len() < 2 {
            continue;
        }
        for &j in &members {
            group[j] = Some(row.number);
        }
        groups.push(DuplicateGroup {
            number: row.number,
            more_matches: s.total > members.len(),
            rows: members.iter().map(|&j| rows[j].number).collect(),
            size: row.size,
        });
    }
    // Names plus the exact groups above; never a digest, body or hidden row.
    let versions = derive_versions(rows.iter().zip(&group).map(|(row, exact)| Named {
        number: row.number,
        path: &row.path,
        exact: *exact,
    }));
    let mut candidate = vec![None; rows.len()];
    for g in &versions {
        for m in &g.rows {
            if let Some(slot) = m.row.checked_sub(1).and_then(|i| candidate.get_mut(i)) {
                *slot = Some(g.number);
            }
        }
    }
    let notes = rows
        .iter()
        .zip(seen)
        .zip(group)
        .zip(candidate)
        .map(|(((row, s), group), version)| {
            let (project, year) = signals::evidence(folder, &row.path);
            RowNote {
                number: row.number,
                file_type: rules::automatic(row.path.rsplit('/').next().unwrap_or_default())
                    .map(str::to_owned),
                project,
                year,
                current_labels: s.labels,
                group,
                version,
            }
        })
        .collect();
    Insights {
        notes,
        groups,
        versions,
    }
}
