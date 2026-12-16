# Virtual-drive phase timing

**Adapter calls:** `phase_timing.routes` is process-local, cumulative from
registration. `errors` retains its historical meaning for compatibility: all
definite non-OK daemon replies, including missing objects and cancellation.
Optional `outcomes` splits these replies by category and includes `ok`.
Fallback signals are separate and do not confirm a retry. An absent breakdown
does not mean zero misses. Not found is neither proof of a transport failure
nor proof that the requested object was optional. Adapter p95 is a bucket
upper bound over all calls, not latency of successful reads alone.
See [Performance](GUI_WORKFLOWS.md#performance-and-smart-read) for per-drive
read samples, which are independent from these counters.

Optional net-status.json field: phase_timing. The v1 version is unchanged.
Absent means no matching registered-drive collector; empty rows means no
finished observations. Existing freshness and mount-id binding apply. Timings
do not enter history, pool metadata, alerts, or the control plane.

| Phase | Exact boundary and interpretation |
|---|---|
| Drive read pin | VirtualDrive::pin_read entry to return, including existing locks and save. Only callers using this helper; not all frontend open/close. Expected stale-pin errors are failed attempts. |
| Local write acknowledgement | From entry to `seal_hashed` until the pending namespace and local pin are recorded. Does not measure OS/VFS buffering, spool fsync or hashing before this call. |
| Pack gathering | Existing gather start after the first eligible claim to batch return, including scans and wait. Can return a singleton or a batch selected before cancellation. Excludes enqueue/claim wait. |
| Pack staging | Deterministic pack ID, staging, size checks and per-member verification, before upload. Can reuse a staged pack. |
| Pack archive upload | Staged archive uploader plus returned manifest size check, once per pack, not per member. Commit is separate. |
| Incremental upload path | Incremental helper where a base exists; can return success without a manifest and fall back to full upload. |
| Full archive upload | Full eligible uploader call. Excludes preceding spool checks, content reuse, staging and the route receipt. Reuse and deletions do not fabricate uploads. |
| Local upload commit | Commit gate wait, validation, projection/retries, namespace save and pin updates. Includes reuse and deletions; implies no remote publication. |
| Metadata publication pass | On shared drives: publish_committed including gate wait, waves, fences and durable acknowledgements; excludes cleanup. A pass may have no records. |
| File/folder metadata replica | Actual EventStore::publish invocation on its worker, including transport checks and retries. Separate file/folder rows by one-based ordinal in the resolved pool-sync roots (not traffic-table row); 17+ aggregated. No samples for untouched replicas or spawn failures. |
| Metadata pull | receive_metadata including real listing, checkpoint and tail reads, local application and cache persistence. Partial success differs from failure. Empty refreshes count; bookkeeping and interval are excluded. |
| First cloud-revision read | First admitted non-empty in-range VirtualDrive::read attempt per cloud revision, through read_shared return, including possible cache hits. Skips local images, EOF, and zero length. Failure counts and is not replaced by a retry. |

Each finished span updates one fixed, relaxed atomic histogram bucket labeled
success/failure/partial. The completed count includes failures and partials.
The p95 is a bucket upper bound across all outcomes, or null for >60,000 ms.
Concurrent sampling is observational, not a transactional cut. Unwound spans
are not credited. Overlapping spans and different populations cannot be added
or subtracted as if they described one file's flow.

At most 45 rows: 11 non-replica phases and 17 per replica kind. First-read
tracking uses 8,192 non-evicting 64-bit slots, at most eight probes per call.
A fixed prefix fingerprint of the existing event ID stays in memory only.
Slot pressure can skip candidates; the skip count is calls, not revisions.
Fingerprint collisions can suppress observations. The new field contains no
path, account name, ID/fingerprint, raw error or content. Existing status
fields are unchanged. There are no new operation-path mutexes or I/O; snapshot
assembly/formatting stays on the monitor/consumer side.

The collector binds to the existing reception tracker identity once a
registered monitor exists. A native-to-DAV fallback on the same drive keeps
its samples. Pre-registration startup pulls (including bootstrap), sync-only,
other drive objects and processes without registration are not measured. A
new mount process starts empty; another drive in the same process cannot
inherit the first drive's numbers.

Not measured: kernel/Finder write/open/close scheduling, frontend scheduling,
pre-seal hashing and queue residence, client writeback, cold network fetch versus
shard-cache hit, time to first byte on the wire, remote visibility, sender
to receiver delivery delay, and publish→pull→first-read correlation. There is
no common frontend boundary, cache disposition or correlated clock/identity
at the owned measurement points. Do not infer these from this field.
