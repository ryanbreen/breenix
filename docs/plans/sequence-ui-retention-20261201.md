# Sequence UI retention under DEV-142

DEV-141(2)(9) requires the stopped-image scorer to read the disk-only UI bundle
after the next suite resets the filesystem. DEV-142(3) uses an empty
`retention.disk-only` file beside the completed, synced bundle to carry that
decision across the suite handoff. Reset keeps the pair and its ancestor
directories and reports one retained path per bundle. The scorer selects bundles
from the serial evidence records.

DEV-39(2) placement detail. `retain()` lives in `libs/libuitest/src/retention.rs`,
so its `evidence_bundle()` call writes the marker in `libs/libbreenix/src/suite.rs`
after the shared record cap check allows that evidence record to be emitted.
