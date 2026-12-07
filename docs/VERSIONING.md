# Version policy

User-authorized policy as of 2026-09-28:

- Patch: compatible bug fixes.
- Minor: compatible feature additions.
- Major: intentional incompatible public behavior, configuration or data changes, with migration notes.
- Choose the level from the change, not a mandatory patch → minor → major sequence.
- Group related, validated changes; do not bump for every edit or commit. Ordinary work can accumulate between version changes.
- Update Cargo.toml, the rpool package entry in Cargo.lock, current README and changelog together. Preserve historical version records.
- Keep source directly in Git. No separate source snapshots or ZIP delivery. A local version commit/tag does not authorize remote push or external publication.

Current source version: 2.25.0-rc.2 (2026-12-07; test prerelease). The stable release remains 2.24.1 (2026-12-03). The stable patch prevents known hidden folder records from reviving old paths after a move, without changing the drive format or cross-PC synchronization semantics. Publication requires the exact commit to pass native CI and release builds. CI local-crypt/WinFsp fixtures do not replace real desktop-login, real-provider or macFUSE-kernel testing; provider/server errors remain operational failures, not proof of data loss. Continue reporting platform and provider feedback.
