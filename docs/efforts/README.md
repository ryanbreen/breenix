# The effort path

`path.json` is the plan for Breenix: an ordered list of efforts that together make a POSIX kernel with a
userspace you can build on. Each effort has an outcome and a set of milestones. Vigil's Efforts page reads this
file from main and shows each milestone's state from live evidence; nothing in it is a rating someone sets.

## Efforts

    { "id", "title", "outcome",
      "suite":      the effort's suite id (docs/suites/<id>.json), when it has one,
      "area":       the POSIX area its system interfaces belong to, as Vigil's syscall coverage names it,
      "subsystems": issue/merge taxonomy ids whose open issues and recent merges belong to this effort,
      "targets":    the targets the effort is measured on, explicitly listed (see below),
      "needsGpu":   true when the effort requires a GPU (omit otherwise),
      "targetsNote": one line on the target policy, only beside "targets",
      "milestones": [ { "id", "title", "measure" } ] }

`needsGpu` declares a GPU requirement for Vigil to use when filtering efforts;
repository runners do not act on this field. The GPU-less `x86-metal` target
(Vigil platform `metal`) follows the five efforts in `metal.json`.
The field is a boolean; only `true` is written, and absence means no GPU requirement.

## Targets

`path.json` is measured on `arm64-qemu` (ARM64 QEMU), and `metal.json` on `x86-metal`, the
[metal boot loop](../metal/README.md); Vigil's platform for it is `metal` ("x86-64 metal"). A `path.json` effort
that is also measured on the R240 adds `x86-metal` at the end of its list. An effort measured on `x86-metal` alone
belongs in `metal.json`. A target left out does not count toward or block the effort. x86 hardware-profile
milestones remain defined but are not measured. The two paths advance independently.

`metal.json` uses the same effort schema with exactly `["x86-metal"]` on its efforts. Its `bootPath`
measures resolve against `docs/metal/boot-path.json`; suite measures use the existing manifests.
Storage is scheduled after `metal-userspace`, in parallel with `metal-network`. The linear display
order keeps networking first, followed by storage, so Vigil continues to show networking as the
current step; this order is not a dependency between them. SATA remains enabled in AHCI mode,
and storage includes disk writes and the Breenix filesystem. Earlier boots use the RAM-disk root
and do not depend on the disk. The top-level `later` list records unscheduled work and is not
part of the effort sequence; link aggregation follows networking when scheduled.

### Metal definitions and evidence

The metal boot path uses production x86-64 and `scoring: "modes"`: select a mode's list, or the
`x86_64` list of a `kernel: true` milestone. Mode stage names resolve against `gateArch`'s catalog.
Its modes are Boot (`default`), Shell, Probe and Suite. `{name, host}` stages require host events,
not serial substrings. Inline `{name, marker}` stages use serial markers; `match: "line"` requires
an exact whole-line result so echoed shell input cannot satisfy the console computation.

Delivery and first-light define the initial contract. Later boot milestones carry `stub: true` and
proposed, non-empty stage lists; their producing lanes finalize the markers with their code and
remove the stub flag. A stub is a definition under construction, not a completion claim.
The `firsts` array names stages to celebrate from a finished valid capture; a first with `suite`
also requires the complete passing manifest verdict, beyond the named DONE stage.

Metal evidence comes from finished, clean main-code boots on platform `metal`, scored against that
boot's saved definition, with no console gap or interrupted/incomplete capture. Lane boots show work
in progress. Metal evidence does not complete main-path efforts, nor does main-path evidence complete
metal efforts. The kernel reads both boot paths only to protect serial marker lines from log drops.

## Measures

A milestone has exactly one measure:

- `{"bootPath": "<milestone id>"}`: the docs/boot-path.json milestone passes in the newest boot on the targets
  listed by the effort.
- `{"profiles": "<milestone id>"}`: a retained x86 hardware-profile definition from docs/x86-profiles.json,
  not measured.
- `{"suite": "<id>", "categories": ["<category id>", ...]}`: the cases in those categories of that suite
  must pass. It is done when it passes on the targets listed by the effort; until the suite
  has cases in each named category the milestone is not measured yet, even if the populated categories pass.
  A planned category with no cases blocks completion on each target and therefore blocks the milestone.
  Scorers and tools must check category presence and non-empty case lists before summing case results;
  missing or empty categories cannot be omitted from completion requirements. This rule applies to both effort paths.
  Full-suite acceptance also requires cases in each manifest category (`scripts/suite-verdict.py`, shared by
  `scripts/suite-sequence.py` and the boot watchers). A selected case or category run is incremental evidence,
  not full-suite or milestone completion. Metal milestone acceptance uses
  `metal-run boot --suite <suite> --milestone <effort>/<milestone>` to score the named measure's category set
  from the boot commit while retaining the full boot's record, memory, disk and fatal-output checks.
- `{"interfaces": "<area>"}` or `{"interfaces": ["name", ...]}`: those POSIX system interfaces are backed by a
  dispatched syscall on the architectures in the effort's target list.

Ids are lowercase words joined by `-`. Add an effort or milestone by editing this file; Vigil picks it up.

Profile milestones on efforts without x86 are retained as out of scope: Vigil's existing `BreenixPath.swift` defines `outOfScope` as excluded from progress and non-blocking, and excludes those milestones from the effort count. See `BreenixPath.swift:56-59,168-170,232-234`.
