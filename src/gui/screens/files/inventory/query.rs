//! Search language shared by Explorer and the archive inventory. Keep the
//! entire search in the text field so navigation can restore it verbatim.

#[derive(Debug, Default)]
pub(super) struct Query {
    pub(super) text: String,
    name: Option<String>,
    ext: Option<String>,
    min: Option<u64>,
    max: Option<u64>,
    from: Option<u64>,
    to: Option<u64>,
    pub(super) duplicates: bool,
}

impl Query {
    /// Only known prefixes introduce filters. Unknown prefixes (e.g. a
    /// remote address) and runs of whitespace inside a phrase stay literal.
    /// Malformed or repeated conditions must not silently widen the search.
    pub(super) fn parse(input: &str) -> Option<Self> {
        let mut q = Self::default();
        let lower = input.trim().to_lowercase();
        let mut rest = lower.as_str();
        let mut space = "";
        while !rest.is_empty() {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let (token, mut tail) = rest.split_at(end);
            match token.split_once(':') {
                Some(("name", value)) if q.name.is_none() => {
                    let name = if let Some(quoted) = rest.strip_prefix("name:\"") {
                        let (name, after) = quoted.split_once('"')?;
                        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
                            return None;
                        }
                        tail = after;
                        name
                    } else {
                        value
                    };
                    if name.is_empty() {
                        return None;
                    }
                    q.name = Some(name.to_owned());
                }
                Some(("ext", value)) if q.ext.is_none() => {
                    let ext = value.strip_prefix('.').unwrap_or(value);
                    if ext.is_empty() || ext.contains('.') {
                        return None;
                    }
                    q.ext = Some(ext.to_owned());
                }
                Some(("min", value)) if q.min.is_none() => q.min = Some(bytes(value)?),
                Some(("max", value)) if q.max.is_none() => q.max = Some(bytes(value)?),
                Some(("from", value)) if q.from.is_none() => q.from = Some(day(value)?),
                Some(("to", value)) if q.to.is_none() => q.to = Some(day(value)?),
                Some(("dup", "yes")) if !q.duplicates => q.duplicates = true,
                Some(("name" | "ext" | "min" | "max" | "from" | "to" | "dup", _)) => {
                    return None;
                }
                _ => {
                    if !q.text.is_empty() {
                        q.text.push_str(space);
                    }
                    q.text.push_str(token);
                }
            }
            rest = tail.trim_start();
            space = &tail[..tail.len() - rest.len()];
        }
        if q.min.zip(q.max).is_some_and(|(a, b)| a > b)
            || q.from.zip(q.to).is_some_and(|(a, b)| a > b)
        {
            return None;
        }
        Some(q)
    }

    pub(super) fn archives(input: &str) -> Option<Self> {
        Self::parse(input).filter(|q| !q.duplicates)
    }

    pub(super) fn needs_date(&self) -> bool {
        self.from.is_some() || self.to.is_some()
    }

    pub(super) fn allows_folders(&self) -> bool {
        self.name.is_none()
            && self.ext.is_none()
            && self.min.is_none()
            && self.max.is_none()
            && !self.needs_date()
            && !self.duplicates
    }

    /// `text` is matched by the caller (more fields for archives). All
    /// explicit conditions are ANDed. UTC bounds include the entire end day.
    pub(super) fn matches_file(&self, lower: &str, size: u64, created: Option<u64>) -> bool {
        if self.name.as_ref().is_some_and(|name| !lower.contains(name))
            || self.ext.as_ref().is_some_and(|ext| {
                !lower
                    .rsplit_once('.')
                    .is_some_and(|(stem, suffix)| !stem.is_empty() && suffix == ext)
            })
            || self.min.is_some_and(|min| size < min)
            || self.max.is_some_and(|max| size > max)
        {
            return false;
        }
        !self.needs_date()
            || created.is_some_and(|seconds| {
                let day = seconds / 86_400;
                self.from.is_none_or(|from| day >= from) && self.to.is_none_or(|to| day <= to)
            })
    }
}

fn bytes(value: &str) -> Option<u64> {
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (count, unit) = value.split_at(end);
    let multiplier = match unit {
        "" | "b" => 1,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return None,
    };
    count.parse::<u64>().ok()?.checked_mul(multiplier)
}

/// Gregorian calendar day since 1970-01-01. No local time or DST conversion.
fn day(value: &str) -> Option<u64> {
    let (year, rest) = value.split_once('-')?;
    let (month, date) = rest.split_once('-')?;
    if (year.len(), month.len(), date.len()) != (4, 2, 2)
        || ![year, month, date]
            .iter()
            .all(|s| s.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let year = year.parse::<u64>().ok()?;
    let month = month.parse::<usize>().ok()?.checked_sub(1)?;
    let date = date.parse::<u64>().ok()?.checked_sub(1)?;
    let leap_days = |y: u64| y / 4 - y / 100 + y / 400;
    let years = year.checked_sub(1970)?;
    let leap = leap_days(year) - leap_days(year - 1);
    let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if date >= *months.get(month)? {
        return None;
    }
    let prior_years = years * 365 + leap_days(year - 1) - leap_days(1969);
    Some(prior_years + months[..month].iter().sum::<u64>() + date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_phrases_and_explicit_file_conditions() {
        let q = Query::parse("  My  Summer Photo  ").unwrap();
        assert_eq!(q.text, "my  summer photo");
        assert!(q.allows_folders());
        let q = Query::parse("crypt:Home  Docs name:\"My Report\" ext:.PDF min:1KiB max:1024").unwrap();
        assert_eq!(q.text, "crypt:home  docs");
        assert!(q.matches_file("my report.pdf", 1024, None));
        assert!(!q.matches_file("my report.pdf", 1023, None));
        assert!(!q.matches_file("my report.pdf", 1025, None));
        assert!(!q.matches_file("my report.pdfx", 1024, None));
        assert!(!Query::parse("ext:env").unwrap().matches_file(".env", 0, None));
        assert!(!q.allows_folders());
        assert!(Query::archives("dup:yes").is_none());
    }

    #[test]
    fn date_is_the_whole_utc_day_not_the_local_day() {
        assert_eq!(day("1970-01-01"), Some(0));
        assert_eq!(day("2000-02-29"), Some(11016));
        assert_eq!(day("2100-02-29"), None);
        let q = Query::parse("from:2024-02-29 to:2024-02-29").unwrap();
        let start = 1_709_164_800;
        assert!(!q.matches_file("x", 1, None));
        assert!(!q.matches_file("x", 1, Some(start - 1)));
        assert!(q.matches_file("x", 1, Some(start)));
        assert!(q.matches_file("x", 1, Some(start + 86_399)));
        assert!(!q.matches_file("x", 1, Some(start + 86_400)));
    }

    #[test]
    fn invalid_queries_do_not_turn_into_unfiltered_results() {
        for input in [
            "min:3 max:2", "max:1.2GiB", "min:18446744073709551615KiB", "min:-1",
            "from:2025-02-29", "to:2026-13-01", "to:2026-04-31", "ext:.", "ext:a ext:b",
            "from:2025-01-01 to:2024-12-31", "name:\"unfinished", "dup:no",
        ] {
            assert!(Query::parse(input).is_none(), "{input}");
        }
    }
}
