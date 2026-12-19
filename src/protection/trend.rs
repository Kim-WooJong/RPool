//! Opt-in pool quota observations and UTC calendar-window trend analysis.
use crate::mount::capacity::CapacityStatus;
use crate::prelude::*;

/// Log schema and analysis semantics are deliberately independent of pool-capacity JSON.
const VERSION: u32 = 1;
/// UTC seconds per day; date arithmetic is not affected by local time or DST.
const DAY: u64 = 86_400;
/// Bound input memory, including malformed records. Rotate manually before this limit.
const MAX_LOG: u64 = 16 * 1024 * 1024;

/// An account-quota snapshot, with no raw account identifiers or configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Quota {
    /// One fingerprint of sorted declared capacity-domain IDs and their total bytes.
    cohort: String,
    total_bytes: u64,
    free_bytes: u64,
}

/// One append-only observation. A partial/undeclared quota is not a zero reading.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    version: u32,
    scope: String,
    unix: u64,
    quota: Option<Quota>,
    /// Pool-scoped capacity-domain hashes. Never store provider paths or names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    accounts: BTreeMap<String, Quota>,
}

/// Offline log scope check: no saved pool lookup and no plaintext pool name in the log.
fn scope(pool: &str) -> String {
    blake3::derive_key("rpool protection trend v1 pool scope", pool.as_bytes())
        .iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().concat()
}

/// Only complete declared, deduplicated physical quota is comparable across days.
fn snapshot(c: &CapacityStatus) -> Result<Option<Quota>> {
    if !c.quota_complete { return Ok(None); }
    let mut members: Vec<(&str, u64)> = c.accounts.iter().map(|a| (a.domain.as_str(), a.total)).collect();
    members.sort_unstable();
    let mut h = blake3::Hasher::new_derive_key("rpool protection trend v1 quota cohort");
    h.update(&serde_json::to_vec(&members)?);
    Ok(Some(Quota { cohort: h.finalize().to_hex().to_string(),
        total_bytes: c.physical_total, free_bytes: c.physical_free }))
}

/// One series per declared capacity domain; multiple aliases count once.
fn accounts(c: &CapacityStatus, pool_scope: &str) -> Result<BTreeMap<String, Quota>> {
    let mut out = BTreeMap::new();
    for a in c.accounts.iter().filter(|a| a.declared) {
        let key = blake3::hash(&serde_json::to_vec(&(pool_scope, &a.domain))?).to_hex().to_string();
        anyhow::ensure!(a.free <= a.total && !a.domain.is_empty(), "inconsistent account capacity");
        let quota = Quota { cohort: key.clone(), total_bytes: a.total, free_bytes: a.free };
        anyhow::ensure!(out.insert(key, quota).is_none(), "duplicate account capacity");
    }
    Ok(out)
}

/// An explicit regular file only; trusted local parent required. Never create directories.
fn open(path: &Path, observe: bool) -> Result<File> {
    match fs::symlink_metadata(path) {
        Ok(meta) => anyhow::ensure!(meta.is_file(), "history must be a regular, non-symlink file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && observe => (),
        Err(e) => return Err(e).context("unable to inspect the requested local history"),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(observe).create(observe);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).context("unable to open the requested local history")?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file() && !metadata.file_type().is_symlink(), "history must be a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(metadata.nlink() == 1 && metadata.mode() & 0o077 == 0,
            "history must have one filesystem link and no group/other permissions (owner-only)");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        anyhow::ensure!(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "history cannot be a reparse point");
    }
    Ok(file)
}

/// Reject other schemas, other pools and invalid readings without echoing supplied data.
fn validate(row: &Observation, scope: &str, now: u64) -> Result<()> {
    anyhow::ensure!(row.version == VERSION, "unsupported history version");
    for (key, q) in &row.accounts {
        anyhow::ensure!(key.len()==64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && key == &q.cohort && q.free_bytes <= q.total_bytes, "invalid account series");
    }
    anyhow::ensure!(row.scope == scope, "history belongs to another pool");
    anyhow::ensure!(row.unix <= now, "history has a future-dated observation; check the clock");
    if let Some(q) = &row.quota {
        anyhow::ensure!(q.total_bytes >= q.free_bytes
            && q.cohort.len() == 64 && q.cohort.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid quota observation");
    }
    Ok(())
}

/// Validate the whole log while locked. A torn tail is not silently repaired or extended.
fn read_log(file: &mut File, scope: &str, now: u64) -> Result<(Vec<Observation>, u64)> {
    let mut bytes = Vec::new();
    file.take(MAX_LOG + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_LOG, "history exceeds the size limit");
    anyhow::ensure!(bytes.is_empty() || bytes.ends_with(b"\n"), "history has an incomplete final line");
    let mut rows = Vec::new();
    if bytes.is_empty() { return Ok((rows, 0)); }
    for (i, line) in bytes[..bytes.len() - 1].split(|&b| b == b'\n').enumerate() {
        let row = serde_json::from_slice::<Observation>(line)
            .map_err(|_| anyhow!("invalid history record at line {}", i + 1))?;
        validate(&row, scope, now).with_context(|| format!("history line {}", i + 1))?;
        rows.push(row);
    }
    Ok((rows, bytes.len() as u64))
}

/// Persist one line after validation; held exclusive file lock serializes cooperating writers.
fn append(file: &mut File, row: &Observation, size: u64) -> Result<()> {
    let mut bytes = serde_json::to_vec(row)?;
    bytes.push(b'\n');
    anyhow::ensure!(size + bytes.len() as u64 <= MAX_LOG, "history reached the size limit");
    file.seek(SeekFrom::End(0))?;
    file.write_all(&bytes)?;
    file.sync_all().context("unable to sync the history observation (it may already be written)")?;
    Ok(())
}

/// A day's last observation, with a segment ID that preserves intraday capacity changes.
struct Daily<'a> {
    segment: usize,
    observation: &'a Observation,
}

/// Order by wall time, breaking exact ties by append order. Incomplete rows start a new segment.
fn daily(rows: &[Observation]) -> BTreeMap<u64, Daily<'_>> {
    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_by_key(|row| row.unix);
    let mut days = BTreeMap::new();
    let mut segment = 0;
    let mut last = None::<&Quota>;
    for row in ordered {
        let current = row.quota.as_ref();
        if last.zip(current).is_none_or(|(a, b)| a.cohort != b.cohort || a.total_bytes != b.total_bytes) {
            segment += 1;
        }
        days.insert(row.unix / DAY, Daily { segment, observation: row });
        last = current;
    }
    days
}

/// UTC date indices and quota growth; positive growth consumes physical free quota.
#[derive(Serialize)]
struct Window {
    window_days: u64,
    as_of_utc_day: u64,
    observed_days: usize,
    missing_days: u64,
    comparable_days: usize,
    from_utc_day: Option<u64>,
    through_utc_day: Option<u64>,
    span_days: Option<u64>,
    net_occupied_change_bytes: Option<i128>,
    occupied_bytes_per_day: Option<f64>,
    estimated_days_to_zero_free: Option<u64>,
    projection_status: &'static str,
}

/// Fit only the most recent comparable segment in this calendar window.
fn window(days: &BTreeMap<u64, Daily<'_>>, today: u64, width: u64) -> Window {
    let start = today.saturating_sub(width);
    let range = || days.range(start..=today);
    let observed_days = range().count();
    let mut out = Window { window_days: width, as_of_utc_day: today, observed_days,
        missing_days: today - start + 1 - observed_days as u64,
        comparable_days: 0, from_utc_day: None, through_utc_day: None, span_days: None,
        net_occupied_change_bytes: None, occupied_bytes_per_day: None,
        estimated_days_to_zero_free: None, projection_status: "no-observation-in-window" };
    let Some((&end, latest)) = range().next_back() else { return out; };
    let Some(last_quota) = &latest.observation.quota else {
        out.projection_status = "latest-quota-incomplete";
        return out;
    };
    let comparable: Vec<_> = range().filter(|(_, day)| day.segment == latest.segment).collect();
    let Some((first, first_quota)) = comparable.first().and_then(|(day, sample)|
        sample.observation.quota.as_ref().map(|quota| (**day, quota))) else { return out; };
    let span = end - first;
    out.from_utc_day = Some(first);
    out.through_utc_day = Some(end);
    out.span_days = Some(span);
    out.comparable_days = comparable.len();
    // Total is constant throughout this segment; decreases in free equal increases in occupied.
    let growth = i128::from(first_quota.free_bytes) - i128::from(last_quota.free_bytes);
    if span > 0 {
        out.net_occupied_change_bytes = Some(growth);
        out.occupied_bytes_per_day = Some(growth as f64 / span as f64);
    }
    out.projection_status = if end != today {
        "latest-quota-stale"
    } else if last_quota.free_bytes == 0 {
        out.estimated_days_to_zero_free = Some(0);
        "observed-zero-free"
    } else if span < width.div_ceil(2) || comparable.len() as u64 <= width / 2 {
        "insufficient-comparable-coverage"
    } else if growth <= 0 {
        "not-growing"
    } else {
        let days_left = (u128::from(last_quota.free_bytes) * u128::from(span)).div_ceil(growth as u128);
        out.estimated_days_to_zero_free = u64::try_from(days_left).ok();
        if out.estimated_days_to_zero_free.is_some() { "linear-extrapolation" } else { "estimate-out-of-range" }
    };
    out
}

/// Today and two windows; only metric data are emitted, never the local history path.
#[derive(Serialize)]
struct Report {
    observation_appended: bool,
    accounts: Vec<AccountTrend>,
    day_units: &'static str,
    latest_observation_unix: Option<u64>,
    latest_total_bytes: Option<u64>,
    latest_free_bytes: Option<u64>,
    windows: [Window; 2],
    metric: &'static str,
}

/// Forecast intervals per actual capacity identity, never per alias.
#[derive(Serialize)]
struct AccountTrend {
    quota_id: String,
    total_bytes: u64,
    free_bytes: u64,
    windows: [Window; 2],
}

fn account_trends(rows: &[Observation], today: u64) -> Vec<AccountTrend> {
    let mut ordered: Vec<_> = rows.iter().filter(|r| r.unix / DAY >= today.saturating_sub(30)).collect();
    ordered.sort_by_key(|r| r.unix);
    let Some(latest) = ordered.last() else { return Vec::new() };
    latest.accounts.iter().map(|(key, q)| {
        // Never extrapolate through a missing domain, even if its quota returns.
        let mut records: Vec<_> = ordered.iter().rev().map_while(|row| {
            let quota = row.accounts.get(key)?;
            Some(Observation { version: VERSION, scope: String::new(), unix: row.unix,
                quota: Some(quota.clone()), accounts: BTreeMap::new() })
        }).collect();
        records.reverse();
        let days = daily(&records);
        AccountTrend { quota_id: key.clone(), total_bytes: q.total_bytes, free_bytes: q.free_bytes,
            windows: [window(&days, today, 7), window(&days, today, 30)] }
    }).collect()
}

/// Analyze offline, or query, append and analyze under the appropriate file lock.
fn inspect(pool: &str, history: &Path, observation_tool: Option<&str>) -> Result<Report> {
    crate::pool::validate_pool_name(pool)?;
    let scope = scope(pool);
    let observe = observation_tool.is_some();
    let row = if let Some(rclone) = observation_tool {
        let capacity = crate::pool::capacity::query(rclone, &super::policy(pool)?)
            .map_err(|_| anyhow!("pool quota observation failed; no history was appended"))?.capacity;
        Some(Observation { version: VERSION, scope: scope.clone(), unix: capacity.observed_unix,
            accounts: accounts(&capacity, &scope)?, quota: snapshot(&capacity)? })
    } else { None };
    let mut file = open(history, observe)?;
    if observe { file.try_lock().context("history is locked by another process")?; }
    else { file.try_lock_shared().context("history is locked by another process")?; }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let (mut rows, size) = read_log(&mut file, &scope, now)?;
    if let Some(row) = row {
        validate(&row, &scope, now)?;
        append(&mut file, &row, size)?;
        rows.push(row);
    }
    drop(file);
    let days = daily(&rows);
    let latest = days.values().next_back().map(|day| day.observation);
    let quota = latest.and_then(|row| row.quota.as_ref());
    Ok(Report { observation_appended: observe, accounts: account_trends(&rows, now / DAY), day_units: "UTC days since 1970-01-01",
        latest_observation_unix: latest.map(|row| row.unix),
        latest_total_bytes: quota.map(|q| q.total_bytes), latest_free_bytes: quota.map(|q| q.free_bytes),
        windows: [window(&days, now / DAY, 7), window(&days, now / DAY, 30)],
        metric: "deduplicated physical account quota after metadata reserve (not namespace or placement fit)" })
}

pub(super) fn run(rclone: &str, pool: &str, history: &Path, observe: bool) -> Result<()> {
    let report = inspect(pool, history, observe.then_some(rclone))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Pool-level totals and calendar windows only; never expose even hashed quota identities.
fn summary(report: Report) -> serde_json::Value {
    use serde_json::json;
    let windows = report.windows.map(|w| json!({
        "window_days": w.window_days,
        "as_of_utc_day": w.as_of_utc_day,
        "observed_days": w.observed_days,
        "missing_days": w.missing_days,
        "comparable_days": w.comparable_days,
        "from_utc_day": w.from_utc_day,
        "through_utc_day": w.through_utc_day,
        "span_days": w.span_days,
        // Signed decimal string (or null): the exact i128 delta can exceed i64.
        "net_occupied_change_bytes": w.net_occupied_change_bytes.map(|n| n.to_string()),
        "occupied_bytes_per_day": w.occupied_bytes_per_day,
        "estimated_days_to_zero_free": w.estimated_days_to_zero_free,
        "projection_status": w.projection_status,
    }));
    json!({
        "observation_appended": report.observation_appended,
        "quota_account_count": report.accounts.len(),
        "day_units": report.day_units,
        "latest_observation_unix": report.latest_observation_unix,
        "latest_total_bytes": report.latest_total_bytes,
        "latest_free_bytes": report.latest_free_bytes,
        "windows": windows,
        "metric": report.metric,
    })
}

/// There is no observation switch or rclone invocation in the assistant route.
pub(super) fn query(pool: &str, history: &Path) -> Result<serde_json::Value> {
    inspect(pool, history, None).map(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(day: u64, hour: u64, total: u64, free: u64) -> Observation {
        Observation { version: VERSION, scope: "test".into(), unix: DAY * day + 3600 * hour, accounts: BTreeMap::new(),
            quota: Some(Quota { cohort: total.to_string(), total_bytes: total, free_bytes: free }) }
    }

    #[test]
    fn gaps_use_elapsed_days_and_duplicates_use_latest() {
        let rows = [row(10, 0, 100, 80), row(11, 0, 100, 75), row(14, 0, 100, 60),
            row(17, 1, 100, 45), row(17, 2, 100, 38)];
        let days = daily(&rows);
        let w = window(&days, 17, 7);
        assert_eq!((w.comparable_days, w.missing_days, w.span_days), (4, 4, Some(7)));
        assert_eq!(w.occupied_bytes_per_day, Some(6.));
        assert_eq!(w.estimated_days_to_zero_free, Some(7));
        assert_eq!(window(&days, 18, 7).projection_status, "latest-quota-stale");
    }

    #[test]
    fn a_quota_change_even_within_one_day_breaks_the_segment() {
        let rows = [row(10, 0, 100, 80), row(15, 1, 200, 180), row(15, 2, 100, 66), row(17, 0, 100, 60)];
        let days = daily(&rows);
        let w = window(&days, 17, 7);
        assert_eq!((w.comparable_days, w.net_occupied_change_bytes), (2, Some(6)));
        assert_eq!(w.estimated_days_to_zero_free, None);
    }

    #[test]
    fn assistant_keeps_exact_delta_and_omits_account_identity() {
        let rows = [row(10, 0, u64::MAX, 0), row(17, 0, u64::MAX, u64::MAX)];
        let days = daily(&rows);
        let data = summary(Report {
            observation_appended: false,
            accounts: vec![AccountTrend {
                quota_id: "private-quota-id".into(), total_bytes: 100, free_bytes: 65,
                windows: [window(&days, 17, 7), window(&days, 17, 30)],
            }],
            day_units: "UTC days since 1970-01-01",
            latest_observation_unix: Some(17 * DAY),
            latest_total_bytes: Some(u64::MAX),
            latest_free_bytes: Some(u64::MAX),
            windows: [window(&days, 17, 7), window(&days, 17, 30)],
            metric: "deduplicated physical account quota after metadata reserve (not namespace or placement fit)",
        });
        assert_eq!(data["windows"][0]["net_occupied_change_bytes"], "-18446744073709551615");
        assert_eq!(data["quota_account_count"], 1);
        assert!(data.get("accounts").is_none());
        assert!(!data.to_string().contains("private-quota-id"));
    }
}
