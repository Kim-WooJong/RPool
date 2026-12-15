//! Extract a small, non-secret diagnostic while the read reply is still available.
//! Never apply these heuristics to mutations, upload retry policy or RC status codes.
use crate::storage::error::{ReadSignal, StorageError, StorageErrorKind};
use std::time::Duration;

/// Input is already ASCII-lowercased by the read classifier. Never interpret a
/// bare number, an RC status or a reset epoch as a delay. Take the largest
/// valid explicit wait in a multi-line reply; bound even a huge decimal.
fn retry_after(text: &str) -> Option<Duration> {
    let now = crate::utils::now_unix();
    retry_seconds(text, now).map(Duration::from_secs)
}

/// Shared by the daemon and subprocess read paths. Preserve the classifier's
/// retriable kind but do not inject new waits into get/put or readback policy.
pub(super) fn limited(text: &str) -> StorageError {
    match retry_after(text) {
        Some(wait) => StorageError::ReadRefusal {
            signal: ReadSignal::RequestLimit,
            class: StorageErrorKind::RateLimited,
            read_wait: Some(wait),
        },
        None => StorageError::RateLimited {
            retry_after: None,
            detail: "rclone rate limited".into(),
        },
    }
}

fn retry_seconds(text: &str, now: u64) -> Option<u64> {
    ["retry-after", "retry_after", "retry after"]
        .into_iter()
        .flat_map(|key| text.match_indices(key).filter_map(move |(i, _)| {
            let before = &text[..i];
            if !before.is_empty() && !before.ends_with([' ', '\t', '\n', '\r', '"', '\'', '(', '[', '{', ',', ':', ';']) {
                return None;
            }
            let tail = &text[i + key.len()..];
            let tail = tail.strip_prefix('"').unwrap_or(tail).trim_start_matches([' ', '\t']);
            let value = match tail.strip_prefix([':', '=']) {
                Some(s) => s.trim_start_matches([' ', '\t', '"']),
                None if key == "retry after" && text[i + key.len()..].starts_with(' ') => tail,
                None => return None,
            };
            let n = value.bytes().take_while(u8::is_ascii_digit).count();
            let seconds = if n == 0 {
                http_date(value)?.saturating_sub(now)
            } else {
                let rest = &value[n..];
                let unit = rest.trim_start_matches([' ', '\t']);
                let word = unit.split(|c: char| !c.is_ascii_alphabetic()).next()?;
                if !matches!(word, "" | "s" | "sec" | "secs" | "second" | "seconds")
                    || !unit[word.len()..].starts_with([' ', '\t', '\r', '\n', ',', ';', '"', '\'', ']', '}', ')'])
                        && !unit[word.len()..].is_empty()
                {
                    return None;
                }
                value[..n].parse::<u64>().unwrap_or(u64::MAX)
            };
            Some(seconds.min(86_400))
        }))
        .max()
}

/// IMF-fixdate, e.g. `Wed, 21 Oct 2015 07:28:00 GMT`.
fn http_date(value: &str) -> Option<u64> {
    use crate::monitor::history::{civil_from_days, days_from_civil};
    let date = value.get(..29)?;
    if !date.is_ascii() || &date[3..5] != ", " || &date[7..8] != " "
        || &date[11..12] != " " || &date[16..17] != " " || &date[19..20] != ":"
        || &date[22..23] != ":" || &date[25..] != " gmt"
        || value[29..].starts_with(|c: char| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter().position(|&m| m == &date[8..11])? as u32 + 1;
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    let day = number(&date[5..7])?;
    let year = i64::from(number(&date[12..16])?);
    let days = days_from_civil(year, month, day);
    let weekday = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"][days.rem_euclid(7) as usize];
    let (h, m, s) = (number(&date[17..19])?, number(&date[20..22])?, number(&date[23..25])?);
    if weekday != &date[..3] || civil_from_days(days) != (year, month, day) || h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    Some(u64::try_from(days).ok()? * 86_400 + u64::from(h * 3600 + m * 60 + s))
}

fn http_code(text: &str, code: &str) -> bool {
    text.match_indices(code).any(|(pos, _)| {
        let before = &text[..pos];
        let after = &text[pos + code.len()..];
        if after.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return false;
        }
        let word = before
            .trim_end_matches([' ', ':', '='])
            .split_whitespace()
            .next_back();
        let context = matches!(
            word,
            Some(
                "http"
                    | "http/1.1"
                    | "http/2"
                    | "http/2.0"
                    | "status"
                    | "statuscode"
                    | "error"
                    | "code"
            )
        );
        context
            || (code == "403"
                && after.starts_with(" forbidden")
                && !before.ends_with(|c: char| c.is_ascii_alphanumeric()))
    })
}

/// The read classifier already decided the operational kind. Keep that decision
/// except that a contradictory missing response is *not* proof of absence.
pub(super) fn annotate(error: StorageError, message: &str) -> StorageError {
    let class = match error {
        StorageError::PermissionDenied { .. } => StorageErrorKind::PermissionDenied,
        StorageError::Other { .. } | StorageError::NotFound { .. } => StorageErrorKind::Other,
        _ => return error,
    };
    let text = message.to_ascii_lowercase();
    let signal = if text.contains("token expired") || text.contains("expired access token") {
        ReadSignal::ExpiredToken
    } else if http_code(&text, "429")
        || [
            "too many requests",
            "too_many_requests",
            "rate limit exceeded",
            "rate limit reached",
            "ratelimitexceeded",
            "rate_limit_exceeded",
        ]
        .iter()
        .any(|s| text.contains(s))
    {
        ReadSignal::RequestLimit
    } else if http_code(&text, "403") {
        ReadSignal::Http403
    } else {
        return error;
    };
    StorageError::ReadRefusal {
        signal,
        class,
        read_wait: retry_after(&text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_wait_does_not_change_transfer_retry_policy() {
        let limited = limited("http 429; retry-after: 90");
        assert_eq!(limited.kind(), StorageErrorKind::RateLimited);
        assert!(limited.is_retriable());
        assert!(limited.retry_after().is_none());
        assert!(matches!(limited, StorageError::ReadRefusal { read_wait: Some(d), .. } if d.as_secs() == 90));
        let denied = annotate(StorageError::not_found("object"), "HTTP 403 Forbidden; Retry-After: 45");
        assert_eq!(denied.kind(), StorageErrorKind::Other);
        assert!(!denied.is_retriable());
    }

    #[test]
    fn explicit_read_waits_only() {
        assert_eq!(retry_seconds("http 429\nretry-after: 17\r\n", 0), Some(17));
        assert_eq!(retry_seconds(r#"{"retry_after":35,"error":"retry after 20 seconds"}"#, 0), Some(35));
        assert_eq!(retry_seconds("retry-after: thu, 01 jan 1970 00:01:00 gmt", 10), Some(50));
        assert_eq!(retry_seconds("retry-after: 9999999999999999999999999", 0), Some(86_400));
        for raw in ["retry-after: -10", "retry-after: 3.5", "retry-after: 200ms", "retry after 5 minutes", "x/retry-after: 10", "retry-after: fri, 30 feb 2024 00:00:00 gmt"] {
            assert_eq!(retry_seconds(raw, 0), None, "{raw}");
        }
    }
}
