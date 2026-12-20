# Redactions

These files are the October 2026 build-measurement record. They were edited once after the fact.

- Ruling DEV-548 (2026-12-20) retired one userspace program and asked that references to it be removed.
  Its entry was deleted from `cold-inventory.json` and `incremental-inventory.json` (194 entries, now 193),
  and from `cold-target-times.json` and `incremental-target-times.json` (184 targets, now 183).
- No other value changed. The image hashes and `files=194` in `landing-build-excerpt.txt` describe the
  build as measured, so they still count that program.
- The unredacted files are in git history at commit `d8c24f5900d4`.
