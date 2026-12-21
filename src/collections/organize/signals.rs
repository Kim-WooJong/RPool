//! Derive shared labels, never filesystem paths or operational commands.
use super::{rules, By, Query};

/// Never guess between conflicting years. No inference from upload time.
fn year(path: &str) -> Option<String> {
    let mut found = None;
    for digits in path
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| s.len() == 4)
    {
        let y = digits.parse::<u16>().ok()?;
        if !(1900..=2099).contains(&y) {
            continue;
        }
        if found.is_some_and(|previous| previous != y) {
            return None;
        }
        found = Some(y);
    }
    found.map(|y| format!("연도 {y}"))
}

/// Require an explicit first subfolder or one [Project] prefix.
fn project(relative: &str) -> Option<String> {
    let leaf = relative.rsplit('/').next()?;
    let folder = relative.split_once('/').map(|(folder, _)| folder);
    let prefix = if let Some(name) = leaf.strip_prefix('[') {
        let (tag, rest) = name.split_once(']')?;
        if rest.trim_start().starts_with('[') || rest.trim().is_empty() {
            return None;
        }
        Some(tag)
    } else {
        None
    };
    if matches!((folder, prefix), (Some(a), Some(b)) if a != b) {
        return None;
    }
    let name = folder.or(prefix)?;
    if rules::reserved(name)
        || name.len() > 64
        || !name.chars().any(char::is_alphabetic)
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
    {
        return None;
    }
    Some(format!("프로젝트 {name}"))
}

/// Path relative to the selected folder, never to any of its ancestors.
fn relative<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    path.strip_prefix(folder)?.strip_prefix('/')
}

/// Display-only project and year evidence under the same scoped rules as labels.
/// Independent of the selected strategy and of any custom label.
pub(super) fn evidence(folder: &str, path: &str) -> (Option<String>, Option<String>) {
    relative(folder, path).map_or((None, None), |r| (project(r), year(r)))
}

/// Evidence is relative to the selected folder, never to any of its ancestors.
pub(super) fn label(q: &Query, path: &str, subject: Option<&str>) -> Option<String> {
    match q.by {
        By::Type => q
            .label
            .clone()
            .or_else(|| rules::automatic(path.rsplit('/').next()?).map(str::to_owned)),
        By::Content => subject.map(str::to_owned),
        By::Year | By::Project => {
            let relative = relative(&q.folder, path)?;
            if q.by == By::Year {
                year(relative)
            } else {
                project(relative)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conflicting_or_unscoped_evidence_is_held() {
        assert_eq!(year("2024/report-2024년.txt").as_deref(), Some("연도 2024"));
        for item in ["2022/report-2024.txt", "report-20244", "20240224", "notes"] {
            assert_eq!(year(item), None);
        }
        assert_eq!(
            project("Atlas/[Atlas]report.md").as_deref(),
            Some("프로젝트 Atlas")
        );
        assert_eq!(
            project("[실험 A]자료.csv").as_deref(),
            Some("프로젝트 실험 A")
        );
        for item in [
            "A/[B]report.md",
            "[A][B]x",
            "[.ssh]x",
            "2024/file",
            "[secret]x",
            "notes.md",
        ] {
            assert_eq!(project(item), None);
        }
        let q = Query {
            folder: "2023".into(),
            by: By::Year,
            ..Query::default()
        };
        assert_eq!(label(&q, "2023/report.txt", None), None);
        assert_eq!(
            label(&q, "2023/2026-report.txt", None).as_deref(),
            Some("연도 2026")
        );
    }
}
