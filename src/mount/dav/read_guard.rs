//! The revision fence is not a generic server failure. Only a single strong
//! If-Match for our exact immutable revision can bypass the pathname-wide
//! legacy pin, and only for the read-only handle returned by that request.
use super::FsError;
use hyper::{header, Method, Request, Response, StatusCode};
use std::sync::{
    atomic::{AtomicU64, AtomicU8, Ordering},
    Arc,
};

#[derive(Clone)]
pub(super) enum Mode {
    Legacy,
    MetadataOnly,
    Exact(String),
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Refusal {
    ChangedDuringOpen = 1,
    PriorRevision = 2,
    Precondition = 3,
}

#[derive(Clone)]
pub(super) struct ReadGuard {
    pub(super) mode: Mode,
    refused: Arc<AtomicU8>,
}

impl ReadGuard {
    pub(super) fn for_request<B>(req: &Request<B>) -> Option<Self> {
        let mode = match *req.method() {
            Method::HEAD => Mode::MetadataOnly,
            Method::GET => exactly_one_tag(req.headers()).map_or(Mode::Legacy, Mode::Exact),
            _ => return None,
        };
        Some(Self {
            mode,
            refused: Arc::new(AtomicU8::new(0)),
        })
    }

    pub(super) fn refuse(&self, why: Refusal) -> FsError {
        self.refused.store(why as u8, Ordering::Release);
        // The DAV crate has no Conflict / PreconditionFailed filesystem code.
        FsError::GeneralFailure
    }

    pub(super) fn response(
        &self,
        response: Response<dav_server::body::Body>,
    ) -> Response<dav_server::body::Body> {
        if response.status() != StatusCode::INTERNAL_SERVER_ERROR {
            return response;
        }
        let (status, code, message) = match self.refused.load(Ordering::Acquire) {
            n if n == Refusal::ChangedDuringOpen as u8 =>
                (StatusCode::CONFLICT, "revision-changed-during-open", "File revision changed during open; refresh metadata and start a new read."),
            n if n == Refusal::PriorRevision as u8 =>
                (StatusCode::CONFLICT, "revision-conflicts-with-legacy-pin", "This path is pinned to an older revision. Reopen with an exact If-Match or safely remount before reading the new revision."),
            n if n == Refusal::Precondition as u8 =>
                (StatusCode::PRECONDITION_FAILED, "revision-precondition-failed", "The requested file revision is no longer current."),
            _ => return response,
        };
        trace_read_error("open", code);
        Response::builder()
            .status(status)
            .header(header::CACHE_CONTROL, "no-store")
            .header("x-rpool-read-error", code)
            .body(dav_server::body::Body::from(message))
            .expect("static response")
    }
}

/// Bounded diagnostics: no request path, ETag, credentials or remote text.
pub(super) fn trace_read_error(stage: &'static str, code: &'static str) {
    static OPEN_RACE: AtomicU64 = AtomicU64::new(0);
    static OLD_PIN: AtomicU64 = AtomicU64::new(0);
    static CONDITION: AtomicU64 = AtomicU64::new(0);
    static BODY_IO: AtomicU64 = AtomicU64::new(0);
    static BODY_LENGTH: AtomicU64 = AtomicU64::new(0);
    let counter = match code {
        "revision-changed-during-open" => &OPEN_RACE,
        "revision-conflicts-with-legacy-pin" => &OLD_PIN,
        "revision-precondition-failed" => &CONDITION,
        "invalid-length" => &BODY_LENGTH,
        _ => &BODY_IO,
    };
    let count = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if count.is_power_of_two() {
        eprintln!("RPool DAV read failed: stage={stage}, cause={code}, occurrences={count}");
    }
}

fn exactly_one_tag(headers: &header::HeaderMap) -> Option<String> {
    let mut all = headers.get_all(header::IF_MATCH).iter();
    let tag = all.next()?.to_str().ok()?.trim();
    if all.next().is_some() {
        return None;
    }
    let revision = tag.strip_prefix('"')?.strip_suffix('"')?;
    (revision.len() == 64
        && revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| revision.to_owned())
}
