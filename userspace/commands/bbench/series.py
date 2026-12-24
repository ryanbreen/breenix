"""Build one schema-v1 bbench series from saved receipts.

Vigil records a series only when every text field fits its rules (vigil_rules.py),
so the writer keeps each field inside them. Anything that does not fit, and the
full provenance the caller gives, goes to a sidecar beside the series,
`<id>.provenance.json`, which the series note names.
"""

from collections import defaultdict
import json
import math
from pathlib import Path
import re
from statistics import median
import sys
from tempfile import NamedTemporaryFile
import unicodedata

from tables import DEFERRED_DISK, RETIRED, ROWS, better, unit, value, values
import vigil_rules

ELLIPSIS = "…"
# SCP, bsync and SSH are timed by the drivers, independently of the guest probe.
HOST_CASES = {"scp-upload", "bsync-upload", "download", "ssh"}
# What to remove for each kind of text vigil_rules.CREDENTIALS detects. Detection only
# needs a credential's start; removal takes the whole of it: a private key through its END
# marker (or the end of the text), an assigned value to its closing quote or the next
# space, and a bearer or GitHub token to the next space.
CREDENTIAL_TEXT = re.compile(
    r"-----begin [a-z ]*private key-----.*?(?:-----end [a-z ]*private key-----|\Z)"
    r"|\b(?:password|passwd|secret|api[_-]?key|access[_-]?token|token)\s*[:=]\s*"
    r"(?:\"[^\"]*\"?|'[^']*'?|\S+)"
    r"|\bbearer\s+\S+|\b(?:gh[pousr]_|github_pat_)\S+|\b[a-z0-9._+-]+@[a-z0-9.-]+",
    re.IGNORECASE | re.DOTALL)
REDACTED = "[redacted]"


def redact(value):
    """`value` with every credential-like text removed whole. Strings inside lists and
    dicts are redacted too, so the sidecar can carry originals without the secrets."""
    if isinstance(value, str):
        return CREDENTIAL_TEXT.sub(REDACTED, value)
    if isinstance(value, dict):
        return {key: redact(item) for key, item in value.items()}
    if isinstance(value, list):
        return [redact(item) for item in value]
    return value


def failures(samples):
    """The distinct errors of a row's failed attempts, in the order they happened."""
    return list(dict.fromkeys(sample["error"] for sample in samples if sample["error"]))


def series_rows(groups, system, target, deferred=None, cache=None):
    """Yield the rows. `deferred` maps a case a system cannot run to the reason;
    `cache` maps a case to text appended to its rows' cache description."""
    deferred = deferred or {}
    cache = cache or {}
    seed_failure = next((sample["error"] for sample in groups.get("noop-seed", [])
                         if sample["error"]), None)
    for row in ROWS:
        samples = groups.get(row.case, [])
        times = values(samples, row.fields, row.scale)
        reason = None
        if times:
            state = "measured"
            errors = failures(samples)
            if errors:
                # A partly measured row says why its other attempts gave no time.
                reason = (f"{len(samples) - len(times)} of {len(samples)} attempts failed: "
                          + ", ".join(errors))
        elif samples and failures(samples):
            state = "failed"
            reason = ", ".join(failures(samples))
        elif samples:
            state = "deferred"
            reason = "The receipts predate this row"
        elif row.case == "cargo-noop" and seed_failure:
            state = "failed"
            reason = f"Cargo no-op setup: {seed_failure}"
        else:
            state = "deferred"
            if row.case in deferred:
                reason = deferred[row.case]
            elif system == "breenix" and target == "x86-metal" and row.case in DEFERRED_DISK:
                reason = "#3226"
            elif row.case in RETIRED:
                reason = RETIRED[row.case]
            else:
                reason = "No timed receipts"
        yield {
            "id": row.id, "title": row.title, "area": row.id.split(".", 1)[0],
            "unit": unit(row), "better": better(row),
            "state": state, "median": median(times) if times else None,
            "min": min(times) if times else None, "max": max(times) if times else None,
            "completed": len(times), "attempts": len(samples),
            "cache": f"{row.cache}; {cache[row.case]}" if row.case in cache else row.cache,
            "reason": reason,
        }


def probe_version(*sittings):
    versions = {sample.get("probe_version", 1)
                for groups in sittings for case, samples in groups.items() if case not in HOST_CASES
                for sample in samples
                if sample["error"] is None}
    if len(versions) > 1:
        raise ValueError(f"mixed bbench probe versions in receipts: {sorted(versions)}")
    return next(iter(versions), 1)


def paired_rows(linux, breenix, round_size):
    """Summarize adjacent rounds, using the same successful sample ordinals on both guests."""
    probe_version(linux, breenix)
    results = {}
    for row in ROWS:
        direction = better(row)
        # Time units cancel in the ratio. Keep nanoseconds through the round medians.
        scale = 1 if direction == "lower" else row.scale
        reference, measured = (
            {sample["sample"]: sample for sample in groups.get(row.case, ())}
            for groups in (linux, breenix)
        )
        rounds = defaultdict(list)
        for name in sorted(reference.keys() | measured.keys()):
            number = int(name.rsplit("-", 1)[1])
            rounds[(number - 1) // round_size + 1].append(name)

        pairs = {}
        for number, names in sorted(rounds.items()):
            matched = []
            for name in names:
                if (name not in reference or name not in measured
                        or reference[name]["error"] is not None or measured[name]["error"] is not None):
                    continue
                left = value(reference[name], row.fields, scale)
                right = value(measured[name], row.fields, scale)
                if left is None or right is None:
                    print(f"{row.id}: skipping {name}, missing a measurement on at least one guest",
                          file=sys.stderr)
                else:
                    matched.append((left, right))
            if not matched:
                continue
            left, right = map(median, zip(*matched))
            if left > 0 and right > 0 and math.isfinite(left) and math.isfinite(right):
                pairs[str(number)] = right / left if direction == "lower" else left / right

        if rounds:
            ratios = list(pairs.values())
            results[row.id] = {
                "median": median(ratios) if ratios else None,
                "min": min(ratios) if ratios else None,
                "max": max(ratios) if ratios else None,
                "attempts": len(rounds), "pairs": pairs,
            }
    return results


def fit(value, limit):
    """`value` as Vigil accepts it: one line, at most `limit` characters, with IPv4
    literals, host names and credential-like text replaced by a placeholder."""
    if value is None:
        return None
    # Credentials go first and whole, before the line is folded or anything is shortened.
    text = redact(value)
    text = "".join(" " if unicodedata.category(ch) == "Cc" else ch for ch in text)
    text = " ".join(text.split())
    text = vigil_rules.IPV4.sub(
        lambda match: match.group(0) if vigil_rules.VERSION_PREFIX.search(
            text[:match.start()]) else "an address", text)
    text = vigil_rules.HOST.sub("a host", text)
    text = vigil_rules.APP_HOST.sub("an app", text)
    if len(text) > limit:
        text = text[:limit - 1].rstrip() + ELLIPSIS
    if not text.strip() or vigil_rules.text_problem(text, limit):
        return "See the provenance sidecar"[:limit]
    return text


def sidecar_reference(sidecar_name):
    return f"Full provenance: {sidecar_name}."


def series_id_problems(series_id):
    """Why the writer would refuse a series named `series_id` whatever its rows: the ID
    itself, or the note's reference to its sidecar, which names it. Empty when neither."""
    found = []
    if not (1 <= len(series_id) <= 120 and vigil_rules.SERIES_ID.fullmatch(series_id)):
        found.append(f"{series_id!r} is not a Vigil series ID (1-120 of A-Z a-z 0-9 . _ -)")
    problem = vigil_rules.text_problem(sidecar_reference(f"{series_id}.provenance.json"),
                                       vigil_rules.LIMITS["note"])
    if problem:
        found.append(f"the note's sidecar reference to {series_id!r} {problem}")
    return found


def fit_series(series, sidecar_name, has_provenance):
    """Fit every text field in place. Returns the original of each changed field."""
    shortened = {}
    for row in series["rows"]:
        for field, limit in vigil_rules.ROW_LIMITS.items():
            value = row.get(field)
            if value is None or (field == "cache" and value == ""):
                continue
            fitted = fit(value, limit)
            if fitted != value:
                shortened[f"rows.{row['id']}.{field}"] = value
                row[field] = fitted
    for field, limit in vigil_rules.LIMITS.items():
        value = series.get(field)
        if field == "note" or value is None:
            continue
        fitted = fit(value, limit)
        if fitted != value:
            shortened[field] = value
            series[field] = fitted
    note = series.get("note")
    limit = vigil_rules.LIMITS["note"]
    if has_provenance or shortened or (note is not None and fit(note, limit) != note):
        suffix = sidecar_reference(sidecar_name)
        body = fit(note, limit - len(suffix) - 1) if note else None
        if note is not None and body != note:
            shortened["note"] = note
        series["note"] = f"{body} {suffix}" if body else suffix
    return shortened


def atomic_write(directory, path, encoded):
    with NamedTemporaryFile(mode="w", encoding="utf-8", dir=directory, delete=False) as file:
        pending = Path(file.name)
        try:
            file.write(encoded)
            file.close()
            pending.replace(path)
        finally:
            pending.unlink(missing_ok=True)


def write_series(directory, series_id, at, metadata, groups, deferred=None, provenance=None,
                 cache=None):
    """Write `<series_id>.series.json`, and its provenance sidecar when there is
    provenance, a failed attempt or a field that had to be shortened. Refuses to
    write a series Vigil would refuse."""
    version = probe_version(groups)
    if version != 1:
        provenance = {**(provenance or {}), "probeVersion": version}
    series = {
        "version": 1, "id": series_id, "at": at, **metadata,
        "rows": list(series_rows(groups, metadata["system"], metadata["target"], deferred,
                                 cache)),
    }
    pairing = (provenance or {}).get("paired")
    if pairing is not None:
        for row in series["rows"]:
            if row["state"] != "measured":
                continue
            median_ratio = pairing["rows"].get(row["id"], {}).get("median")
            ratio_text = str(median_ratio) if median_ratio is not None else "unavailable"
            annotation = f"Paired median vs {pairing['linuxSeries']}: {ratio_text}"
            row["reason"] = f"{annotation}; {row['reason']}" if row["reason"] else annotation
    sidecar_name = f"{series_id}.provenance.json"
    # The distinct errors of each row's failed attempts, in full, measured rows included.
    failed = {row.id: failures(groups.get(row.case, [])) for row in ROWS}
    failed = {row_id: errors for row_id, errors in failed.items() if errors}
    shortened = fit_series(series, sidecar_name, provenance is not None or bool(failed))
    problems = vigil_rules.problems(series)
    if problems:
        raise ValueError(f"series {series_id} would be refused by Vigil: {'; '.join(problems)}")
    directory.mkdir(parents=True, exist_ok=True)
    if provenance is not None or shortened or failed:
        sidecar = redact({"version": 1, "series": series_id, "provenance": provenance or {},
                          "failures": failed, "shortened": shortened})
        atomic_write(directory, directory / sidecar_name,
                     json.dumps(sidecar, indent=2, allow_nan=False) + "\n")
    path = directory / f"{series_id}.series.json"
    atomic_write(directory, path, json.dumps(series, indent=2, allow_nan=False) + "\n")
    return path
