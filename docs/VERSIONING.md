# Version policy

User-authorized policy as of 2026-09-28:

- Patch: compatible bug fixes.
- Minor: compatible feature additions.
- Major: intentional incompatible public behavior, configuration or data changes, with migration notes.
- Choose the level from the change, not a mandatory patch → minor → major sequence.
- Group related, validated changes; do not bump for every edit or commit. Ordinary work can accumulate between version changes.
- Update Cargo.toml, the rpool package entry in Cargo.lock and the changelog together. Keep the README a short, version-independent overview. Preserve historical version records in the changelog.
- Keep source directly in Git. No separate source snapshots or ZIP delivery. A local version commit/tag does not authorize remote push or external publication.

See [Cargo.toml](../Cargo.toml) for the source version. Publication requires the exact commit to pass native CI and release builds. CI local-crypt/WinFsp and loopback DAV fixtures do not replace real desktop-login, real-provider or kernel mount testing; provider/server errors remain operational failures, not proof of data loss. Continue reporting platform and provider feedback.
