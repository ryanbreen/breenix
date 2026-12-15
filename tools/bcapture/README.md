# Capturing GNU goldens on macOS

Install with `cargo install --locked --path tools/bcapture`. Run
`bcapture userland/<program>/suite` when GNU case inputs change.
Use a reviewed suite with deterministic inputs. Keep help, host-specific
diagnostics and other hand-written expectations marked `"source":"manual"`.

The default oracle uses the g-prefixed binary from Homebrew coreutils,
findutils, grep, gnu-sed, gawk or diffutils. Install the formula for the
suite's binary. The Mac sandbox restricts writes to the fresh fixture
directory and denies forks and network access. Use only trusted cases
with relative fixture operands. Avoid destructive commands and cases
that invoke other programs.

For Linux behavior use `bcapture --debian userland/<program>/suite`.
Docker runs the pinned Debian bookworm-slim image with a read-only
fixture mount and networking disabled. Use this for ordinary captures
of GNU commands available in that image. Exit codes above 123 are
reserved for execution errors and signals. Prefix and closed-stdout
cases require the direct Homebrew pipes.

Both paths use bu-case's manifest and fixture code, optional
`inputs/<id>.in`, a cleared environment with `PATH=/usr/bin:/bin`,
`HOME=.` (the scratch tree), `TZ=UTC` and `LC_ALL=C`. Case variables
can extend this base. For locale-sensitive cases set `LC_ALL` to `C`
in the manifest too, since btest defaults to `C.UTF-8`.

Each run stages the suite's GNU cases before replacing files in
`golden/`. Review the byte streams, normalized `{prog}:` diagnostics,
newline-terminated status and `ORACLE` together. The latter maps each
case ID to the oracle and version in tab-separated fields.
Manual files stay untouched. A suite with only manual cases has
nothing to capture and returns an error.

Run `cargo test --locked --manifest-path tools/bcapture/Cargo.toml`
with Homebrew coreutils and Docker available. The yes comparison opts
its portable prefix cases into capture in a temporary manifest.
