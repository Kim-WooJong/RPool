//! Link path rules (the service checks them again) and display helpers.

use crate::collections::links::{Item, View};

/// Longest accepted link path, in bytes.
pub(super) const MAX_ALIAS: usize = 1024;
/// Longest accepted path part, in bytes.
const MAX_PART: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Issue {
    Empty,
    Shape,
    Long,
    Used,
    Overlap,
    Unchanged,
}

/// A listed path without its outer slashes.
pub(super) fn norm(path: &str) -> &str {
    path.trim_matches('/')
}

/// The last part of a path.
pub(super) fn file_name(path: &str) -> &str {
    norm(path).rsplit('/').next().unwrap_or("")
}

/// The link path suggested for `original` inside the open folder `cwd`.
pub(super) fn seed(cwd: &str, original: &str) -> String {
    let name = file_name(original);
    if cwd.is_empty() {
        name.to_owned()
    } else {
        format!("{cwd}/{name}")
    }
}

/// Text for display: control and bidirectional formatting characters are
/// replaced and the length is bounded.
pub(super) fn safe(text: &str, limit: usize) -> String {
    let mut out: String = text
        .chars()
        .take(limit)
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
                )
            {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect();
    if text.chars().nth(limit).is_some() {
        out.push('…');
    }
    out
}

/// The first characters of a revision id.
pub(super) fn short(revision: &str) -> String {
    safe(&revision.chars().take(12).collect::<String>(), 12)
}

/// A stable File ID as reported by the service, when there is one. A blank
/// value is no ID. The raw text is kept for comparisons, never for display.
pub(super) fn present_id(id: Option<&str>) -> Option<String> {
    id.map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// A File ID for display: sanitized and bounded.
pub(super) fn show_id(id: &str) -> String {
    safe(id.trim(), 24)
}

/// A typed link path, trimmed, when its shape is acceptable.
pub(super) fn check(input: &str) -> Result<String, Issue> {
    let text = input.trim();
    if text.is_empty() {
        return Err(Issue::Empty);
    }
    if text.len() > MAX_ALIAS {
        return Err(Issue::Long);
    }
    if text.starts_with('/')
        || text.ends_with('/')
        || text.chars().any(|c| c.is_control() || c == '\\')
    {
        return Err(Issue::Shape);
    }
    for part in text.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.trim() != part {
            return Err(Issue::Shape);
        }
        if part.len() > MAX_PART {
            return Err(Issue::Long);
        }
    }
    Ok(text.to_owned())
}

/// `long` is strictly inside the folder `short`.
fn inside(long: &str, short: &str) -> bool {
    long.len() > short.len() && long.starts_with(short) && long.as_bytes()[short.len()] == b'/'
}

/// Whether `alias` is taken or overlaps a link of another item (case
/// insensitive). The item `except` is the one being moved.
pub(super) fn clash(items: &[Item], alias: &str, except: Option<&str>) -> Option<Issue> {
    let mine = alias.to_lowercase();
    for item in items.iter().filter(|item| Some(item.id.as_str()) != except) {
        for path in &item.paths {
            let theirs = norm(path).to_lowercase();
            if theirs.is_empty() {
                continue;
            }
            if theirs == mine {
                return Some(Issue::Used);
            }
            if inside(&mine, &theirs) || inside(&theirs, &mine) {
                return Some(Issue::Overlap);
            }
        }
    }
    None
}

/// Memoized verdict on a typed path, so a large listing is not rescanned
/// on every frame.
#[derive(Default)]
pub(super) struct Check {
    key: Option<(String, String, Option<String>)>,
    result: Option<Result<String, Issue>>,
}

impl Check {
    pub(super) fn get(
        &mut self,
        view: &View,
        text: &str,
        except: Option<&str>,
    ) -> Result<String, Issue> {
        let key = (
            view.stamp.clone(),
            text.to_owned(),
            except.map(str::to_owned),
        );
        if self.key.as_ref() != Some(&key) {
            let result = check(text).and_then(|alias| match clash(&view.items, &alias, except) {
                Some(issue) => Err(issue),
                None => Ok(alias),
            });
            self.key = Some(key);
            self.result = Some(result);
        }
        self.result.clone().unwrap_or(Err(Issue::Empty))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, paths: &[&str]) -> Item {
        Item {
            id: id.into(),
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            original: "Docs/a.txt".into(),
            revision: "r1".into(),
            current: true,
            conflict: false,
            follow: false,
            file_id: None,
        }
    }

    #[test]
    fn file_ids_are_optional_and_safe_to_show() {
        assert_eq!(present_id(None), None);
        assert_eq!(present_id(Some(" ")), None);
        assert_eq!(present_id(Some(" ab12 ")), Some("ab12".into()));
        assert_eq!(show_id("ab\u{202e}12"), "ab\u{fffd}12");
        assert_eq!(show_id(&"f".repeat(40)), format!("{}…", "f".repeat(24)));
    }

    #[test]
    fn link_paths_are_relative_and_clean() {
        assert_eq!(
            check(" Research/Links/report.pdf "),
            Ok("Research/Links/report.pdf".into())
        );
        assert_eq!(check(""), Err(Issue::Empty));
        for bad in [
            "/a", "a/", "a//b", "a/./b", "a/../b", "a\\b", "a/ b", "a\nb",
        ] {
            assert_eq!(check(bad), Err(Issue::Shape), "{bad:?}");
        }
        assert_eq!(check(&"x".repeat(MAX_PART + 1)), Err(Issue::Long));
        assert!(check(&"x".repeat(MAX_PART)).is_ok());
    }

    #[test]
    fn clashes_ignore_case_and_the_moved_item() {
        let items = vec![
            item("1", &["Research/Links/a.txt"]),
            item("2", &["Misc/b.txt"]),
        ];
        assert_eq!(
            clash(&items, "research/links/A.TXT", None),
            Some(Issue::Used)
        );
        assert_eq!(
            clash(&items, "Research/Links/a.txt/x", None),
            Some(Issue::Overlap)
        );
        assert_eq!(clash(&items, "Research", None), Some(Issue::Overlap));
        assert_eq!(clash(&items, "Research/Links/a.txt", Some("1")), None);
        assert_eq!(clash(&items, "Research/Links2", None), None);
    }

    #[test]
    fn display_text_loses_control_characters() {
        assert_eq!(safe("a\u{0}b\u{202e}c", 10), "a\u{fffd}b\u{fffd}c");
        assert_eq!(safe("abcdef", 3), "abc…");
        assert_eq!(seed("A/B", "/Docs/a.txt"), "A/B/a.txt");
        assert_eq!(seed("", "Docs/a.txt"), "a.txt");
    }
}
