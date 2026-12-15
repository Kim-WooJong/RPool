//! A bounded, verified in-memory view. Hash and capture in the same pass:
//! even an in-place change after verification cannot change the displayed bytes.
use super::super::{Entry, Part, Snapshot, Store};
use anyhow::{ensure, Context, Result};
use std::io::Read;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use zeroize::Zeroizing;

/// One screen of bytes, independent of encoding and file size.
pub(super) const PAGE: u64 = 4096;
/// Recheck the file only on open or when leaving this aligned window.
const WINDOW: u64 = 4 << 20;
/// A UTF-8 code point may straddle a page or window boundary.
const EDGE: u64 = 3;

/// Only a completed full-file scan can construct a view.
pub(super) struct Preview {
    /// Exact logical key, never an OS path.
    pub(super) path: String,
    /// Complete logical length, not the length of the window.
    pub(super) size: u64,
    /// Current zero-based byte page.
    page: u64,
    /// Logical start of the buffer including leading UTF-8 context.
    origin: u64,
    /// Page data and up to three context bytes at either end.
    bytes: Zeroizing<Vec<u8>>,
}

/// Abort at bounded intervals, including between empty files.
fn checkpoint(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "offline read cancelled");
    Ok(())
}

/// One ordinary owner-only file at a time; never interpret a logical name.
fn part_file(store: &Store, part: &Part) -> Result<std::fs::File> {
    let file = store.get(&part.name())?.context("missing offline part")?;
    ensure!(file.metadata()?.len() == part.size, "wrong offline part length");
    Ok(file)
}

/// Nothing escapes this function on error, including a valid prefix followed
/// by a corrupt or missing suffix. The caller provides a reusable scratch area.
fn scan<R: Read>(
    entry: &Entry,
    keep: Range<u64>,
    scratch: &mut [u8],
    stop: &AtomicBool,
    mut read_part: impl FnMut(&Part) -> Result<R>,
) -> Result<Zeroizing<Vec<u8>>> {
    checkpoint(stop)?;
    ensure!(
        !scratch.is_empty() && keep.start <= keep.end && keep.end <= entry.size
            && keep.end - keep.start <= WINDOW + 2 * EDGE,
        "invalid offline window"
    );
    let len = (keep.end - keep.start) as usize;
    let mut bytes = Zeroizing::new(Vec::with_capacity(len));
    let mut whole = blake3::Hasher::new();
    let mut pos = 0u64;
    for part in &entry.parts {
        checkpoint(stop)?;
        let mut reader = read_part(part)?;
        let mut digest = blake3::Hasher::new();
        let mut left = part.size;
        while left != 0 {
            checkpoint(stop)?;
            let n = left.min(scratch.len() as u64);
            let end = pos.checked_add(n).context("invalid offline part length")?;
            ensure!(end <= entry.size, "excess offline bytes");
            let block = &mut scratch[..n as usize];
            reader.read_exact(block)?;
            digest.update(block);
            whole.update(block);
            let lo = keep.start.max(pos);
            let hi = keep.end.min(end);
            if lo < hi {
                bytes.extend_from_slice(&block[(lo - pos) as usize..(hi - pos) as usize]);
            }
            pos = end;
            left -= n;
        }
        ensure!(
            reader.read(&mut scratch[..1])? == 0 && digest.finalize().to_hex().as_str() == part.hash,
            "offline part failed verification"
        );
    }
    ensure!(
        pos == entry.size && bytes.len() == len && whole.finalize().to_hex().as_str() == entry.hash,
        "offline file failed verification"
    );
    checkpoint(stop)?;
    Ok(bytes)
}

/// Do not publish even the directory model until every file has passed.
pub(super) fn check_all(store: &Store, snap: &Snapshot, stop: &AtomicBool) -> Result<()> {
    let mut scratch = Zeroizing::new(vec![0u8; 256 << 10]);
    for entry in snap.files.values() {
        scan(entry, 0..0, &mut scratch, stop, |part| part_file(store, part))?;
    }
    Ok(())
}

/// Upper exclusive bound of a UTF-8 character crossing `at`, or `at` if
/// already aligned. Invalid bytes are never silently discarded as context.
fn boundary(bytes: &[u8], at: usize) -> usize {
    for start in at.saturating_sub(3)..at {
        for end in at + 1..=bytes.len().min(start + 4) {
            if std::str::from_utf8(&bytes[start..end]).is_ok_and(|s| s.chars().count() == 1) {
                return end;
            }
        }
    }
    at
}

impl Preview {
    /// Read from the checked store again, not from a workspace or live mount.
    pub(super) fn open(
        store: &Store,
        snap: &Snapshot,
        path: String,
        page: u64,
        stop: &AtomicBool,
    ) -> Result<Self> {
        let entry = snap.files.get(&path).context("unknown offline file")?;
        ensure!(page <= entry.size.saturating_sub(1) / PAGE, "invalid page");
        let base = page * PAGE / WINDOW * WINDOW;
        let origin = base.saturating_sub(EDGE);
        let end = base.saturating_add(WINDOW + EDGE).min(entry.size);
        let mut scratch = Zeroizing::new(vec![0u8; 256 << 10]);
        let bytes = scan(entry, origin..end, &mut scratch, stop, |part| part_file(store, part))?;
        Ok(Self { path, size: entry.size, page, origin, bytes })
    }

    /// Zero-based page used by the controls and the hex offsets.
    pub(super) fn page(&self) -> u64 {
        self.page
    }

    /// Only verified pages in the same in-memory window can be switched locally.
    pub(super) fn seek(&mut self, page: u64) -> bool {
        if page > self.size.saturating_sub(1) / PAGE
            || page * PAGE / WINDOW != self.page * PAGE / WINDOW
        {
            return false;
        }
        self.page = page;
        true
    }

    /// Exact byte page, or extend to the next UTF-8 character boundary.
    pub(super) fn data(&self, text: bool) -> &[u8] {
        let start = (self.page * PAGE - self.origin) as usize;
        let end = (start + PAGE as usize).min(self.bytes.len());
        if text {
            &self.bytes[boundary(&self.bytes, start)..boundary(&self.bytes, end)]
        } else {
            &self.bytes[start..end]
        }
    }
}

#[cfg(test)]
mod tests;
