//! Small text helpers shared by the protection center views.

use crate::gui::i18n::{relative_age_at, tr, trf};

/// Display-safe copy of untrusted text (file paths, CLI messages): control and
/// bidirectional-override characters become U+FFFD and the length is bounded.
pub(super) fn clean(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    for (index, c) in text.chars().enumerate() {
        if index >= max_chars {
            out.push('…');
            break;
        }
        let hidden = c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        out.push(if hidden { '\u{FFFD}' } else { c });
    }
    out
}

/// First characters of an opaque identifier, with an ellipsis when cut.
pub(super) fn short(id: &str, chars: usize) -> String {
    clean(id, chars)
}

/// Relative age such as "3h ago" in the current language.
pub(super) fn age(now: u64, then: u64) -> String {
    relative_age_at(now, then)
}

/// Share of a whole in percent, or None for an empty whole.
pub(super) fn percent(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 * 100.0 / whole as f64)
}

/// A day count as a short phrase.
pub(super) fn days(count: u64) -> String {
    if count >= 3650 {
        tr("10 years or more").to_string()
    } else if count >= 365 {
        trf("about {n} years", &[("n", &(count / 365))])
    } else if count == 1 {
        tr("1 day").to_string()
    } else {
        trf("{n} days", &[("n", &count)])
    }
}

/// A signed byte rate per day; a dash when it is not a finite number.
pub(super) fn rate(per_day: f64) -> String {
    if !per_day.is_finite() {
        return "–".to_string();
    }
    let sign = if per_day < 0.0 { "-" } else { "+" };
    trf(
        "{sign}{amount} per day",
        &[
            ("sign", &sign),
            ("amount", &crate::presentation::format_bytes(per_day.abs() as u64)),
        ],
    )
}

/// A signed byte change over a period.
pub(super) fn change(bytes: i64) -> String {
    let sign = if bytes < 0 { "-" } else { "+" };
    format!("{sign}{}", crate::presentation::format_bytes(bytes.unsigned_abs()))
}
