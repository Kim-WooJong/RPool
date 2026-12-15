//! Dedicated readers for the three command outputs this screen interprets:
//! the protection files report, the capacity trend report and backup check
//! receipts. They are independent of the command's private types, tolerate new
//! fields, and fail closed: a truncated, mismatched or self-contradicting
//! output is discarded rather than partly shown.

use super::assess::{self, Class, Tally};
use super::request::CheckLevel;
use super::text::clean;
use serde::Deserialize;

pub(super) const MSG_EMPTY: &str = "The command printed nothing to read.";
pub(super) const MSG_BAD_JSON: &str =
    "The output is not in the expected JSON format. This screen may not match the installed command.";
pub(super) const MSG_WRONG_LEVEL: &str = "The report was made at a different evidence level than requested.";
pub(super) const MSG_INCONSISTENT: &str = "The report contradicts itself and was discarded.";
pub(super) const MSG_WRONG_JOB: &str = "A receipt belongs to a different backup name and was discarded.";
pub(super) const MSG_UNSUPPORTED: &str = "The receipt format version is not supported.";

/// Longest receipt line accepted; the command itself stores at most 64 KiB.
const RECEIPT_LINE_LIMIT: usize = 64 * 1024;

// ---------------------------------------------------------------- files ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Readability {
    Readable,
    Unconfirmed,
    Unrecoverable,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Outage {
    SurvivesOne,
    Unconfirmed,
    FailsOne,
    NotApplicable,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum ReportCheck {
    Metadata,
    Size,
    Full,
    #[serde(other)]
    Unknown,
}

/// One recovery unit with a gap. Counts are independent: an unchecked slot is
/// not a missing slot.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Gap {
    pub unit: u32,
    pub required_rs_slots: usize,
    pub required_file_slots: usize,
    pub available: usize,
    pub missing: usize,
    pub bad_size: usize,
    pub corrupt: usize,
    pub unchecked: usize,
    pub group_below_recovery_threshold: bool,
    pub barely: bool,
    pub duplicate_object_slots: bool,
    pub unknown_failure_identity: bool,
    pub readability: Readability,
    pub one_outage: Outage,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct FileGap {
    pub path: String,
    pub revision: String,
    pub archive: usize,
    pub packed: bool,
    pub unit_kind: String,
    pub readability: Readability,
    pub one_outage: Outage,
    pub gaps: Vec<Gap>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct FilesReport {
    #[serde(default)]
    pub epoch: Option<String>,
    pub check: ReportCheck,
    pub hash_requested: bool,
    pub catalog_available: bool,
    pub checked_files: usize,
    pub excluded_partial_tail_events: usize,
    pub files_with_gaps: Vec<FileGap>,
}

/// A listed file with its class, prepared off the UI thread.
pub(super) struct Row {
    pub index: usize,
    pub class: Class,
    /// Display-safe path.
    pub text: String,
    pub lower: String,
}

/// A files report plus everything the view needs per frame.
pub(super) struct FilesData {
    pub report: FilesReport,
    pub level: CheckLevel,
    /// Most severe first, then by path.
    pub rows: Vec<Row>,
    pub tally: Tally,
}

/// Reads a protection files report made at exactly the requested level.
pub(super) fn files(bytes: &[u8], expected: CheckLevel) -> Result<FilesData, &'static str> {
    let bytes = bytes.trim_ascii();
    if bytes.is_empty() {
        return Err(MSG_EMPTY);
    }
    let report: FilesReport = serde_json::from_slice(bytes).map_err(|_| MSG_BAD_JSON)?;
    let level = match report.check {
        ReportCheck::Metadata => CheckLevel::Metadata,
        ReportCheck::Size => CheckLevel::Size,
        ReportCheck::Full => CheckLevel::Full,
        ReportCheck::Unknown => return Err(MSG_BAD_JSON),
    };
    if level != expected {
        return Err(MSG_WRONG_LEVEL);
    }
    if report.hash_requested != (level == CheckLevel::Full)
        || report.files_with_gaps.len() > report.checked_files
    {
        return Err(MSG_INCONSISTENT);
    }
    let mut rows: Vec<Row> = report
        .files_with_gaps
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let text = clean(&file.path, 400);
            Row { index, class: assess::classify(file), lower: text.to_lowercase(), text }
        })
        .collect();
    rows.sort_by(|a, b| a.class.cmp(&b.class).then_with(|| a.text.cmp(&b.text)));
    let tally = assess::tally(report.checked_files, &rows);
    Ok(FilesData { report, level, rows, tally })
}

// ---------------------------------------------------------------- trend ----

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Window {
    pub window_days: u64,
    pub observed_days: usize,
    pub missing_days: u64,
    pub comparable_days: usize,
    #[serde(default)]
    pub span_days: Option<u64>,
    #[serde(default)]
    pub net_occupied_change_bytes: Option<i64>,
    #[serde(default)]
    pub occupied_bytes_per_day: Option<f64>,
    #[serde(default)]
    pub estimated_days_to_zero_free: Option<u64>,
    pub projection_status: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct AccountTrend {
    pub quota_id: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub windows: Vec<Window>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct TrendReport {
    pub observation_appended: bool,
    #[serde(default)]
    pub accounts: Vec<AccountTrend>,
    #[serde(default)]
    pub latest_observation_unix: Option<u64>,
    #[serde(default)]
    pub latest_total_bytes: Option<u64>,
    #[serde(default)]
    pub latest_free_bytes: Option<u64>,
    pub windows: Vec<Window>,
}

/// Reads a capacity trend report; "appended" must match what was requested.
pub(super) fn trend(bytes: &[u8], observed: bool) -> Result<TrendReport, &'static str> {
    let bytes = bytes.trim_ascii();
    if bytes.is_empty() {
        return Err(MSG_EMPTY);
    }
    let report: TrendReport = serde_json::from_slice(bytes).map_err(|_| MSG_BAD_JSON)?;
    let widths_ok = |windows: &[Window]| {
        windows.len() == 2 && windows[0].window_days == 7 && windows[1].window_days == 30
    };
    let free_ok = match (report.latest_free_bytes, report.latest_total_bytes) {
        (Some(free), Some(total)) => free <= total,
        (None, None) => true,
        _ => false,
    };
    if report.observation_appended != observed
        || !widths_ok(&report.windows)
        || !free_ok
        || report
            .accounts
            .iter()
            .any(|a| a.free_bytes > a.total_bytes || !widths_ok(&a.windows))
    {
        return Err(MSG_INCONSISTENT);
    }
    Ok(report)
}

// ------------------------------------------------------------- receipts ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReceiptKind {
    Verify,
    RestoreDrill,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReceiptOutcome {
    Ok,
    Failed,
    #[serde(other)]
    Unknown,
}

/// A local check receipt: ids, counts and times only; never paths or names.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Receipt {
    pub version: u32,
    pub kind: ReceiptKind,
    pub outcome: ReceiptOutcome,
    pub job: String,
    #[serde(default)]
    pub snapshot: Option<String>,
    pub started_unix: u64,
    pub finished_unix: u64,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub integrity: Option<String>,
    #[serde(default)]
    pub files: Option<u64>,
    #[serde(default)]
    pub directories: Option<u64>,
    #[serde(default)]
    pub logical_bytes: Option<u64>,
    #[serde(default)]
    pub unique_blobs: Option<u64>,
    #[serde(default)]
    pub inventory_digest: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
}

/// Success receipts, newest first, and how many lines were not usable.
pub(super) struct ReceiptList {
    pub receipts: Vec<Receipt>,
    pub skipped: usize,
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|b| *b == b'\n')
        .map(|line| line.trim_ascii())
        .filter(|line| !line.is_empty())
}

/// One JSON receipt per line. A line that is oversized, unreadable, of another
/// version or kind is skipped and counted, never guessed at.
pub(super) fn receipts(bytes: &[u8], job: &str) -> Result<ReceiptList, &'static str> {
    let mut list = ReceiptList { receipts: Vec::new(), skipped: 0 };
    for line in lines(bytes) {
        if line.len() > RECEIPT_LINE_LIMIT {
            list.skipped += 1;
            continue;
        }
        match serde_json::from_slice::<Receipt>(line) {
            Ok(receipt) if receipt.version == 1 && receipt.kind != ReceiptKind::Unknown => {
                if receipt.job != job {
                    return Err(MSG_WRONG_JOB);
                }
                list.receipts.push(receipt);
            }
            _ => list.skipped += 1,
        }
    }
    Ok(list)
}

/// The last attempt record: none, or exactly one receipt.
pub(super) fn attempt(bytes: &[u8], job: &str) -> Result<Option<Receipt>, &'static str> {
    let mut all = lines(bytes);
    let Some(first) = all.next() else {
        return Ok(None);
    };
    if all.next().is_some() {
        return Err(MSG_INCONSISTENT);
    }
    let receipt: Receipt = serde_json::from_slice(first).map_err(|_| MSG_BAD_JSON)?;
    if receipt.version != 1 {
        return Err(MSG_UNSUPPORTED);
    }
    if receipt.job != job {
        return Err(MSG_WRONG_JOB);
    }
    Ok(Some(receipt))
}
