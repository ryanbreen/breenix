#!/usr/bin/env python3
"""Score one effort-suite boot against its manifest (docs/suites/README.md).

    scripts/suite-verdict.py MANIFEST RECORDS_LOG [OTHER_LOG ...] [--arch ARCH] [--disk IMAGE] [--milestone EFFORT/ID]

RECORDS_LOG is the serial the suite's stdout went to; every log given is also
searched for fatal kernel output. The boot passes when the suite's records, each
a whole line, are exactly: one START with the manifest's case count, one CASE line
per manifest case in manifest order, and one DONE whose counts match those CASE
lines with failed=0, skipped=0 and passed=total=the manifest's case count;
the suite's memory record shows its memory reclaimed; and no log shows a kernel
panic, soft lockup or EL1 abort (`fatal` in docs/boot-path.json, plus x86-64's
"KERNEL PANIC:"). VALUE, WAIT, PULSES, HOSTKEY, HOSTPOINTER and HOSTSSH records, which a case may print
while it runs, are accepted between START and DONE when they are well formed and
name a manifest case; they do not count.

The memory record (docs/suites/README.md, "Memory record") of a full run is one
`MEMORY before` line after START and before the first CASE, then after DONE one
`MEMORY after` line and one `MEMORY reclaimed=PASS|FAIL free_before= free_after=
allowance=` line whose figures are those two lines' free counts and whose allowance
equals MEMORY_RECLAIM_ALLOWANCE_PAGES read from libs/libbreenix/src/suite_memory.rs. reclaimed=FAIL,
or a reclaimed verdict its own figures contradict, fails the suite like a failing
case. Selected runs (`only`) may omit memory; when present, the same memory checks apply.

A manifest with diskChecks also requires --disk: the stopped VM image is read
directly and its persisted bytes compared, bypassing the guest cache.

A category marked "hostRunner" is scored by its host tool. The guest suite's
records leave it out, and this scorer refuses milestones that measure it.

Case targets are matched against the guest architecture given by --arch,
which defaults to x86_64.

With --milestone, the commit's effort path supplies the required category set.
Missing or planned measured categories block acceptance. The full boot's records,
memory and fatal-output checks still apply; only the measured categories' cases
must pass. The verdict names the category set and does not claim a full-suite PASS.

Prints "PASS: <DONE line>" or "FAIL: <reason>" and exits 0 or 1.
"""

import argparse
import hashlib
import json
import math
import os
import shutil
import subprocess
import tempfile
import re
import sys
from fractions import Fraction
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
# The records a case prints while it runs, which do not count.
RESULT = ("FRAME", "TREE", "INPUT", "COLLECT")
LIVE = ("VALUE", "WAIT", "PULSES", "HOSTKEY", "HOSTPOINTER", "HOSTSSH", "SMBRESTART", "SMBSTOP", "SMBSTART", "SCREEN", "SCREENPERTURB", "EVIDENCE") + RESULT
# The runner's memory record, around the cases.
MEMORY = ("MEMORY", "RECLAIMED")


def bundle_shape(suite):
    return (rf"SUITE {suite} EVIDENCE bundle ([a-z0-9/-]+) label=(uitest-[0-9a-f]{{16}})"
            r" bytes=([1-9][0-9]*) sha256=([0-9a-f]{64})"
            r" result=(?P<status>ok|disk-only:[a-z0-9]+(?:-[a-z0-9]+)*) path=(?P<path>/var/uitest/[^ ]+)")


def bundle_disk_problem(records, disk):
    """Disk-only anchors need bytes read from the stopped image, not a guest claim."""
    retained = [match for kind, match, _ in records
                if kind == 'EVIDENCE' and match['status'] != 'ok']
    if not retained:
        return None
    if not disk:
        return 'disk-only UI bundles require --disk for readback'
    debugfs = next((path for path in (
        'debugfs', '/usr/sbin/debugfs', '/sbin/debugfs',
        '/opt/homebrew/opt/e2fsprogs/sbin/debugfs',
        '/usr/local/opt/e2fsprogs/sbin/debugfs') if shutil.which(path)), None)
    if not debugfs:
        return 'UI bundle readback requires debugfs (e2fsprogs)'
    with tempfile.TemporaryDirectory(prefix='suite-bundles-') as directory:
        for index, match in enumerate(retained):
            output = Path(directory) / str(index)
            path = match['path'] + '/retention.bundle'
            try:
                read = subprocess.run([debugfs, '-R', f'dump {path} {output}', str(disk)],
                                      capture_output=True, timeout=30, check=False)
                if read.returncode or not output.is_file():
                    return f'UI bundle is missing from raw disk: {path}'
                if (output.stat().st_size != int(match[3])
                        or hashlib.sha256(output.read_bytes()).hexdigest() != match[4]):
                    return f'UI bundle raw disk size or digest differs: {path}'
            except (OSError, subprocess.TimeoutExpired) as error:
                return f'UI bundle raw disk read failed: {error}'
    return None


def upload_problem(records, serial, directory):
    """Verify receiver receipts and reassembled payloads against the serial anchors."""
    try:
        directory = Path(directory)
        route_info = json.loads((directory / 'route.json').read_text())
        intent = json.loads((directory / 'gt710-upload.json').read_text())
        token = route_info['token']
        if not isinstance(token, str) or not re.fullmatch(r'[0-9a-f]{64}', token):
            raise ValueError('invalid route token')
        route = '/gt710-upload/' + token
        boot = intent['id']
        if not isinstance(boot, str) or not boot or intent.get('route') != route or intent.get('suite') != 'ui-testing':
            raise ValueError('receiver intent differs from route')

        def received(filename, receipt_name, suffix):
            body = (directory / filename).read_bytes()
            receipt = json.loads((directory / receipt_name).read_text())
            if (not 0 < len(body) <= 2 << 20 or receipt.get('id') != boot
                    or receipt.get('route') != route + suffix or receipt.get('complete') is not True
                    or type(receipt.get('bytes')) is not int or receipt['bytes'] != len(body)
                    or receipt.get('sha256') != hashlib.sha256(body).hexdigest()):
                raise ValueError('upload receipt or payload differs')
            return body

        lines = read_lines(serial)
        part_index = 0
        total = 0
        for label, filename, receipt, suffix in (
                ('startup', 'gt710-pixels.rle', 'native-upload.json', ''),
                ('suite-final-panel', 'gt710-final.rle', 'native-final-upload.json', '/final')):
            prefix = 'SUITE_EVIDENCE ui-testing ' + label + ' '
            anchors = [(i, re.fullmatch(re.escape(prefix) + r'bytes=([1-9][0-9]*) sha256=([a-f0-9]{64})', line))
                       for i, line in enumerate(lines) if line.startswith(prefix)]
            if len(anchors) != 1 or anchors[0][1] is None:
                raise ValueError('missing, refused or malformed ' + label + ' panel')
            at, anchor = anchors[0]
            before = next((i for i, line in enumerate(lines) if line.startswith('SUITE ui-testing MEMORY before ')), None)
            after = next((i for i, line in enumerate(lines) if line.startswith('SUITE ui-testing MEMORY reclaimed=')), None)
            if before is not None and label == 'startup' and at >= before or after is not None and label == 'suite-final-panel' and at <= after:
                raise ValueError('panel outside its evidence slot')
            body = received(filename, receipt, suffix)
            total += len(body)
            parts = re.fullmatch(rb'SUITE_PARTS v=1 first=(0|[1-9]\d*) parts=([1-9]\d*) bytes=([1-9]\d*) sha256=([a-f0-9]{64})\n', body)
            if parts:
                first, count, size = map(int, parts.groups()[:3])
                if first != part_index or not (2 << 20) < size <= 64 << 20 or count != (size + (2 << 20) - 1) // (2 << 20):
                    raise ValueError('invalid multipart range')
                chunks = []
                for index in range(first, first + count):
                    chunk = received(f'gt710-breengel-{index:04}.rle', f'native-picture-upload-{index:04}.json', f'/pictures/{index}')
                    if len(chunk) != min(2 << 20, size - (index - first) * (2 << 20)):
                        raise ValueError('multipart chunk size differs')
                    chunks.append(chunk)
                body = b''.join(chunks)
                total += len(body)
                if hashlib.sha256(body).hexdigest() != parts[4].decode():
                    raise ValueError('multipart digest differs')
                part_index += count
            if len(body) != int(anchor[1]) or hashlib.sha256(body).hexdigest() != anchor[2]:
                raise ValueError('panel differs from serial anchor')
        if len(list(directory.glob('gt710-breengel-*.rle'))) != part_index:
            raise ValueError('unanchored picture parts')
        for kind, match, _ in records:
            if kind != 'EVIDENCE':
                continue
            if match['status'] != 'ok':
                raise ValueError('staged route requires bundle upload')
            label = match[2]
            body = received(f'diagnostic-{label}.bin', f'native-diagnostic-{label}.json', '/diagnostics/' + label)
            total += len(body)
            if len(body) != int(match[3]) or hashlib.sha256(body).hexdigest() != match[4]:
                raise ValueError('bundle differs from serial anchor')
        if total > 64 << 20:
            raise ValueError('uploads exceed evidence bound')
    except (OSError, ValueError, KeyError, TypeError) as error:
        return f'UI upload evidence invalid: {error}'
    return None


def read_lines(path):
    text = Path(path).read_bytes().decode("utf-8", errors="replace")
    return [line.rstrip("\r") for line in text.split("\n")]


def setup_failure(lines, suites):
    """Find a setup failure for a selected suite among complete serial lines."""
    for line in lines:
        match = re.fullmatch(r"SUITE ([a-z0-9-]+) SETUP FAIL reason=[ -~]*", line)
        if match and match[1] in suites:
            return line
    return None


def milestone_categories(path, milestone, suite):
    """Resolve a suite measure from the boot commit's effort path."""
    for effort in path["efforts"]:
        for item in effort["milestones"]:
            if effort["id"] + "/" + item["id"] == milestone:
                measure = item["measure"]
                if measure.get("suite") != suite or not measure.get("categories"):
                    raise ValueError(f"{milestone} does not measure categories of suite {suite}")
                return measure["categories"]
    raise ValueError(f"unknown milestone {milestone}")


def parse_result(line, suite, case, checks, collects):
    """The section 8.3 grammar, also exercised against suite_result.rs on the host.

    Returns (duplicate key, matched FRAME check or None, mismatch check or None).
    No image or reference bytes are read by this parser.
    """
    def name(value):
        return re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", value) is not None

    def hexdigits(value, size):
        return re.fullmatch(rf"[0-9a-f]{{{size}}}", value) is not None

    def field(token, key):
        if not token.startswith(key + "="):
            raise ValueError("malformed result field")
        return token[len(key) + 1:]

    def number(token, key):
        value = field(token, key)
        if re.fullmatch(r"[0-9]+", value) is None or len(value) > 20 or int(value) > 2**64 - 1:
            raise ValueError("malformed result number")
        return int(value)

    def artifacts(value):
        return value == "complete" or re.fullmatch(r"(?:partial|none):[a-z0-9]+(?:-[a-z0-9]+)*", value) is not None

    t = line.split(" ")
    if (len(line.encode("utf-8")) + 1 > 4096 or not line.isascii() or len(t) < 4
            or any(not token or any(ord(c) <= 32 or ord(c) == 127 for c in token) for token in t)
            or t[0] != "SUITE" or t[1] != suite or t[3] != case):
        raise ValueError("malformed or other-case result record")
    kind = t[2]
    if kind == "FRAME" and len(t) in (14, 15, 16, 20, 21):
        check = t[4]
        reference, source = field(t[6], "ref"), field(t[7], "source")
        if (not name(check) or check not in checks or not hexdigits(field(t[5], "def"), 8)
                or not (reference in ("formula", "structural") or hexdigits(reference, 8))
                or not (source in ("screen", "surface") or source.startswith("window:") and name(source[7:]))):
            raise ValueError("malformed or undeclared FRAME check")
        number(t[8], "commit")
        number(t[9], "epoch")
        width, height = number(t[10], "w"), number(t[11], "h")
        if not width or not height or not hexdigits(field(t[12], "sha256"), 64):
            raise ValueError("malformed FRAME dimensions or hash")
        result = field(t[13], "result")
        valid_path = lambda token: field(token, "path") == f"/var/uitest/{suite}/{case}"
        if result == "match" and (len(t) == 14
                or len(t) == 15 and artifacts(field(t[14], "artifacts")) and t[14] != "artifacts=complete"
                or len(t) == 16 and t[14] == "artifacts=complete" and valid_path(t[15])):
            return "FRAME:" + check, check, None
        if result == "mismatch" and len(t) in (20, 21):
            compared, differing = number(t[14], "compared"), number(t[15], "differing")
            first = field(t[16], "first").split(",")
            if len(first) != 2:
                raise ValueError("malformed first pixel")
            x, y = number("x=" + first[0], "x"), number("y=" + first[1], "y")
            if (not 0 < differing <= compared <= width * height <= 2**64 - 1 or x >= width or y >= height
                    or re.fullmatch(r"#[0-9a-f]{6}", field(t[17], "got")) is None
                    or re.fullmatch(r"#[0-9a-f]{6}", field(t[18], "want")) is None
                    or not artifacts(field(t[19], "artifacts"))
                    or len(t) == 21 and (t[19] != "artifacts=complete" or not valid_path(t[20]))):
                raise ValueError("malformed FRAME mismatch")
            return "FRAME:" + check, None, check
    elif kind == "TREE" and len(t) == 9:
        if not name(t[4]) or t[4] not in checks or not name(field(t[5], "window")) or not hexdigits(field(t[8], "sha256"), 64):
            raise ValueError("malformed or undeclared TREE check")
        number(t[6], "commit")
        number(t[7], "nodes")
        return "TREE:" + t[4], None, None
    elif kind == "INPUT" and len(t) in (9, 10):
        for token, key in zip(t[4:9], ("sent", "processed", "handled", "rejected", "lost")):
            number(token, key)
        if len(t) == 10:
            number(t[9], "missing")
        return "INPUT", None, None
    elif kind == "COLLECT" and len(t) == 9:
        screen = field(t[5], "screen")
        if (not collects or field(t[4], "trigger") not in ("fail", "crash", "timeout", "save-all")
                or not (screen in ("at-failure", "at-collection") or screen.startswith("none:") and name(screen[5:]))
                or not artifacts(field(t[8], "artifacts"))):
            raise ValueError("malformed or unrequested COLLECT")
        number(t[6], "windows")
        number(t[7], "remnants")
        return "COLLECT", None, None
    raise ValueError("malformed result record")


def result_problem(manifest, records, cases):
    """Bind records to the active case; a guest PASS must satisfy every FRAME obligation."""
    checks = {f"{cat['id']}/{row['id']}": [] for cat in manifest["categories"] for row in cat["cases"]}
    for entry in manifest.get("frameChecks", []):
        case, check = entry.get("case"), entry.get("check")
        if case not in checks:
            return "declared FRAME check names no manifest case"
        if (not isinstance(check, str) or re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", check) is None
                or check in checks[case]):
            return "invalid or duplicate declared FRAME check"
        checks[case].append(check)
        if len(checks[case]) > 256:
            return "more than 256 declared checks"
    collects = {f"{cat['id']}/{row['id']}": row.get("collects", False)
                for cat in manifest["categories"] for row in cat["cases"]}
    seen, matched, mismatched = set(), set(), set()
    count, index, started, done = 0, 0, False, False
    bundles = set()
    uploads, bundle_bytes = 0, 0
    for kind, match, line in records:
        if kind == "START":
            started = True
        elif kind == "DONE":
            done = True
        elif kind == "EVIDENCE":
            case = match.group(1)
            uploads += match['status'] == 'ok'
            bundle_bytes += int(match[3])
            if (manifest['id'] != 'ui-testing' or not started or done or index >= len(cases)
                    or case != cases[index] or case in bundles or uploads > 16 or bundle_bytes > 32 << 20
                    or match.group(2) != 'uitest-' + hashlib.sha256(case.encode()).hexdigest()[:16]
                    or int(match.group(3)) > 2 << 20
                    or match['path'] != '/var/uitest/ui-testing/' + case):
                return "UI bundle record binding, size or slot limit differs"
            bundles.add(case)
        elif kind in ("SMBSTOP", "SMBSTART"):
            if not started or done or index >= len(cases) or match.group(1) != cases[index]:
                return f"a {kind} record is not bound to the running case"
        elif kind in RESULT:
            if not started or done or index >= len(cases) or match.group(1) != cases[index]:
                return f"a {kind} record is not bound to the running case"
            case = cases[index]
            count += 1
            if count > 256:
                return "result record limit exceeded (256)"
            try:
                key, hit, miss = parse_result(line, manifest["id"], case, checks[case], collects[case])
            except ValueError as error:
                return str(error)
            if key in seen:
                return f"duplicate result record {key}"
            seen.add(key)
            if hit:
                matched.add(hit)
            if miss:
                mismatched.add(miss)
        elif kind in ("PASS", "FAIL", "SKIP"):
            if index < len(cases) and match.group(1) == cases[index] and kind == "PASS":
                if mismatched:
                    return f"frame check `{sorted(mismatched)[0]}` mismatched but CASE passed"
                missing = [check for check in checks[cases[index]] if check not in matched]
                if missing:
                    return f"frame check `{missing[0]}` never ran but CASE passed"
            index += 1
            count, seen, matched, mismatched = 0, set(), set(), set()
    return None


def bwm_case_problem(lines):
    """A self-check failure in a case's lifetime overrules its claimed verdict."""
    active = False
    failure = None
    for line in lines:
        if line.startswith("SUITE gui-apps START "):
            active = True
            failure = None
        if not active:
            continue
        # Supervisor copies are quoted to keep child text out of the kernel
        # fatal grammar. A bwm self-check is still authoritative app evidence.
        if re.match(r"(?:UI_CHILD pid=[1-9][0-9]* name=/usr/bin/bwm \| )?"
                    r"\[bwm\] .*check FAILED(?:[: ]|$)", line):
            failure = line
        case = re.match(r"SUITE gui-apps CASE (\S+) (?:PASS|FAIL|SKIP) ", line)
        if case and failure:
            return f"CASE {case[1]}: {failure[:400]}"
        if line.startswith("SUITE gui-apps DONE "):
            active = False
    return None


def verdict(manifest, records_log, logs, only=None, categories=None, disk=None, uploads=None, *, arch="x86_64"):
    suite = manifest["id"]
    root = None
    if suite == "filesystem":
        lines = read_lines(records_log)
        roots = [line for line in lines if line.startswith("SUITE filesystem ROOT")]
        if len(roots) != 1 or roots[0] not in ("SUITE filesystem ROOT ext2", "SUITE filesystem ROOT breenfs"):
            return False, "filesystem needs exactly one valid ROOT record"
        root = roots[0].split()[-1]
        if any(line.startswith("SUITE filesystem CASE ") for line in lines[:lines.index(roots[0])]):
            return False, "filesystem ROOT must precede every case"
    planned = [category["id"] for category in manifest["categories"] if not category["cases"]]
    hosted = [category["id"] for category in manifest["categories"] if category.get("hostRunner")]
    if categories is not None:
        if only or not categories:
            return False, "milestone acceptance needs categories and a full boot"
        known = {category["id"] for category in manifest["categories"]}
        missing = set(categories) - known
        if missing:
            return False, f"missing measured categories: {', '.join(sorted(missing))}"
        elsewhere = [category for category in categories if category in hosted]
        if elsewhere:
            if suite == "filesystem":
                return False, "filesystem power-cut evidence is scored by scripts/metal/breenfs_replay.py"
            return False, (f"host-run categories are scored on their persistent boot, not this one: {', '.join(elsewhere)}"
                           "; run scripts/metal/server-suite against it")
        planned = [category for category in planned if category in categories]
    if not only and planned:
        return False, f"planned categories have no cases: {', '.join(planned)}; acceptance is blocked"
    if categories is not None and any(category.get("root") not in (None, root)
                                      for category in manifest["categories"] if category["id"] in categories):
        return False, "measured category requires a different root"
    cases = [f"{category['id']}/{case['id']}" for category in manifest["categories"]
             if category["id"] not in hosted and category.get("root") in (None, root)
             for case in category["cases"] if "targets" not in case or arch in case["targets"]]
    if categories is not None:
        unavailable = set(categories) - {case.split("/", 1)[0] for case in cases}
        if unavailable:
            return False, f"measured categories have no cases on {arch}: {', '.join(sorted(unavailable))}"
    if only:
        if suite == "users" and only == "password-groundwork":
            groups = {"accounts", "su", "sudo", "login"}
            if "layout/greeter" not in cases or not groups.issubset(case.split("/", 1)[0] for case in cases):
                return False, "password-groundwork needs the greeter, accounts, su, sudo, and login cases"
            selected = [case for case in cases if case == "layout/greeter" or case.split("/", 1)[0] in groups]
            # The image comes from tools/account-staging, which removes the greeter's
            # live rows, so init must report adding each one back
            # (etc_reconcile::Report::restored_line).
            prefix = "[etc-reconcile] restored factory account rows: "
            restored = {row for log in logs for line in read_lines(log) if prefix in line
                        for row in line.split(prefix, 1)[1].split(", ")}
            if not {"passwd greeter", "group greeter", "shadow greeter"} <= restored:
                return False, ("password-groundwork needs init's line restoring the greeter's passwd, group, "
                               "and shadow rows; boot an image staged by tools/account-staging")
        else:
            selected = [case for case in cases if case == only or case.split("/", 1)[0] == only]
        if not selected:
            return False, f"unknown case {only}; valid ids: {', '.join(cases)}"
        cases = selected
    if suite == "gui-apps":
        problem = bwm_case_problem(read_lines(records_log))
        if problem:
            return False, problem
    suffix = rf" only={re.escape(only)}" if only else ""
    fatal = json.loads((REPO / "docs/boot-path.json").read_text())["fatal"] + [r"KERNEL PANIC:"]
    for log in logs:
        for line in read_lines(log):
            # Supervisor copies are quoted child diagnostics, judged by child status.
            if re.match(r"^UI_CHILD pid=[1-9][0-9]* name=[^|\r\n]* \| ", line):
                continue
            for pattern in fatal:
                if re.search(pattern, line):
                    return False, f"fatal kernel output in {log}: {line.strip()[:200]}"

    prefix = f"SUITE {suite} "
    name = r"([a-z0-9]+(?:-[a-z0-9]+)*/[a-z0-9]+(?:-[a-z0-9]+)*)"
    picture = r"(?: sha256=[0-9a-f]{64})?"
    pace = r"(?: pace_ms=([1-9][0-9]{0,9}))?" if suite == "breengel" else ""
    proof = r"(?: screen_proof=on)?" if suite in ("gpu", "breengel") else ""
    shapes = {
        "START": re.compile(rf"^SUITE {suite} START cases=(\d+){suffix}{pace}{proof}$"),
        "PASS": re.compile(rf"^SUITE {suite} CASE {name} PASS ms=\d+{picture}$"),
        "FAIL": re.compile(rf"^SUITE {suite} CASE {name} FAIL ms=\d+{picture} msg=\S.*$"),
        "SKIP": re.compile(rf"^SUITE {suite} CASE {name} SKIP msg=\S.*$"),
        "DONE": re.compile(rf"^SUITE {suite} DONE passed=(\d+) failed=(\d+) skipped=(\d+) total=(\d+){suffix}$"),
        "ELAPSED": re.compile(rf"^SUITE {suite} ELAPSED ms=(\d+)$"),
        "VALUE": re.compile(rf"^SUITE {suite} VALUE {name} [a-z0-9]+(?:-[a-z0-9]+)*=(-?\d+(?:\.\d+)?)([a-z]*)"
                            r"(?: expect=(-?\d+(?:\.\d+)?)\.\.(-?\d+(?:\.\d+)?)([a-z]*))?$"),
        "SCREEN": re.compile(rf"^SUITE {suite} SCREEN {name} "
                             r"(?:end unobservable reason=(?:device-reset|target-invalidated)"
                             r"(?: errno=[1-9][0-9]* eio_reason=[0-9]+ failed_submission=[0-9]+)?"
                             r"|[a-z0-9]+(?:-[a-z0-9]+)* "
                             r"(?:sha256=[0-9a-f]{64} mode=\d+x\d+ binding=\d+x\d+(?: crc=[0-9a-f]{8} crc2=(?:[0-9a-f]{8}|none) raster=\d+x\d+ out=sor\d+)?"
                             r"|error=[a-z0-9]+(?:-[a-z0-9]+)*(?: errno=[1-9][0-9]* eio_reason=[0-9]+ failed_submission=[0-9]+)?))$"),
        "WAIT": re.compile(rf"^SUITE {suite} WAIT {name} until=\d+ for=\d+ result=[a-z0-9]+(?:-[a-z0-9]+)*$"),
        "HOSTKEY": re.compile(rf"^SUITE {suite} HOSTKEY {name} seq=\d+ keys=[a-z0-9]+(?:-[a-z0-9]+)*(?:,[a-z0-9]+(?:-[a-z0-9]+)*)*(?: ticket=\d+)?$"),
        "HOSTPOINTER": re.compile(rf"^SUITE {suite} HOSTPOINTER {name} seq=\d+ x=\d+ y=\d+ width=\d+ height=\d+ buttons=[0-7] wheel=-?[01](?: ticket=\d+)?$"),
        "HOSTSSH": re.compile(rf"^SUITE {suite} HOSTSSH {name} seq=\d+ try=(?:account|root) addr=\d+\.\d+\.\d+\.\d+"
                              rf" port=\d+ user=[a-z_][a-z0-9_-]* fp=SHA256:[A-Za-z0-9+/]+$"),
        "PULSES": re.compile(rf"^SUITE {suite} PULSES {name} every=\d+ limit=\d+ at=(?:-?\d+(?:,-?\d+)*)?$"),
        "MEMORY": re.compile(rf"^SUITE {suite} MEMORY (before|after) free=(\d+) heap_free_kb=\d+(?: [a-z_]+=\d+)+$"),
        "RECLAIMED": re.compile(rf"^SUITE {suite} MEMORY reclaimed=(PASS|FAIL) free_before=(\d+) free_after=(\d+) allowance=(\d+)$"),
    }
    if suite == "toolchain":
        shapes["HOSTSSH"] = re.compile(
            r"^SUITE toolchain HOSTSSH (c-core/hello-over-ssh) nonce=[0-9a-f]{32}"
            r" fp=SHA256:[A-Za-z0-9+/]{43} peer=(?:[0-9]{1,3}\.){3}[0-9]{1,3}"
            r" user=[a-z_][a-z0-9_-]{0,31} uid=[1-9][0-9]* gid=[1-9][0-9]*$")
    if suite == "gui-apps":
        for action in ("SMBSTOP", "SMBSTART"):
            shapes[action] = re.compile(
                rf"^SUITE gui-apps {action} (guskit/smb-share-gone) seq=[0-9]{{1,20}}$")
    if suite == "network-shares":
        shapes['SMBRESTART'] = re.compile(
            r"^SUITE network-shares SMBRESTART (smb/server-restart) seq=[0-9]{1,20}$")
    if suite in ("gpu", "breengel"):
        # Same wire shape as screen-verdict.py; keep the suite scorer self-contained.
        fields = (r'(?:phase=[1-4] sha256=[0-9a-f]{64} mode=[1-9][0-9]*x[1-9][0-9]*'
                  r' binding=[1-9][0-9]*x[1-9][0-9]* crc=[0-9a-f]{8} crc2=(?:[0-9a-f]{8}|none)'
                  r' raster=[1-9][0-9]*x[1-9][0-9]* out=sor[0-9]+ resource=[1-9][0-9]*'
                  r' present_fence=[1-9][0-9]* fired=[0-9]+ disarmed=[01]|error=sequence-failed)')
        shapes['SCREENPERTURB'] = re.compile(rf"^SUITE {suite} SCREENPERTURB {name} end {fields}$")
    if suite == "ui-testing":
        shapes['EVIDENCE'] = re.compile('^' + bundle_shape(suite) + '$')
    shapes.update({kind: re.compile(rf"^SUITE {suite} {kind} {name} .+$") for kind in RESULT})
    record_lines = read_lines(records_log)
    if failure := setup_failure(record_lines[:-1], (suite,)):
        return False, failure
    records = []
    for line in record_lines:
        if suite == "filesystem" and line == f"SUITE filesystem ROOT {root}":
            continue
        if not line.startswith(prefix):
            if prefix in line:
                return False, f"a SUITE record does not start its line: {line.strip()[:200]}"
            continue
        if not only and re.match(rf"{re.escape(prefix)}(?:START|DONE) .* only=\S+$", line):
            return False, "one-case run is not full-suite evidence"
        if line.startswith(prefix + "ERROR "):
            return False, line
        for kind, shape in shapes.items():
            match = shape.match(line)
            if match:
                records.append((kind, match, line))
                break
        else:
            return False, f"a SUITE line has none of the known shapes: {line[:200]}"

    if not records:
        return False, f"no 'SUITE {suite}' lines in {records_log}"
    problem = result_problem(manifest, records, cases)
    if problem:
        return False, problem
    problem = upload_problem(records, records_log, uploads) if suite == "ui-testing" and uploads else None
    if problem:
        return False, problem
    problem = bundle_disk_problem(records, disk)
    if problem:
        return False, problem
    for index, (kind, match, line) in enumerate(records):
        if kind not in LIVE:
            continue
        if match.group(1) not in cases:
            return False, f"a {kind} record names no manifest case: {line[:200]}"
        if kind == "VALUE" and match.group(6) is not None and match.group(6) != match.group(3):
            return False, f"a VALUE record's expected range is in another unit: {line[:200]}"
        if not any(k == "START" for k, _, _ in records[:index]) or any(k == "DONE" for k, _, _ in records[:index]):
            return False, f"a {kind} record is outside START..DONE: {line[:200]}"
    elapsed = [i for i, (kind, _, _) in enumerate(records) if kind == "ELAPSED"]
    done = [i for i, (kind, _, _) in enumerate(records) if kind == "DONE"]
    if elapsed and (len(elapsed) != 1 or len(done) != 1 or elapsed[0] <= done[0]):
        return False, "ELAPSED needs one record after DONE"
    details = [line for line in record_lines if line.startswith(f"SUITE_MEMORY_DETAIL {suite} ")]
    memory = memory_problem(records, details) if not only or any(k in MEMORY for k, _, _ in records) else None
    orphan_records = [record for record in records if record[0] == "VALUE"] if suite == "filesystem" else []
    records = [record for record in records if record[0] not in LIVE + MEMORY + ("ELAPSED",)]
    if not records:
        return False, "the records do not begin with exactly one START line"
    kind, match, line = records[0]
    if kind != "START" or [r[0] for r in records].count("START") != 1:
        return False, "the records do not begin with exactly one START line"
    if suite == "breengel" and match.group(2) is not None and int(match.group(2)) > 4294967295:
        return False, "pace_ms exceeds unsigned 32-bit milliseconds"
    if int(match.group(1)) != len(cases):
        return False, f"{line} but the manifest lists {len(cases)} cases"

    ran = [(kind, match.group(1)) for kind, match, _ in records if kind in ("PASS", "FAIL", "SKIP")]
    for index, expected in enumerate(cases):
        if index >= len(ran):
            stopped = f"after {ran[-1][1]}" if ran else "before its first case"
            return False, f"the suite stopped {stopped}: no CASE line for {expected}"
        if ran[index][1] != expected:
            return False, f"CASE line {index + 1} is {ran[index][1]}; the manifest's case {index + 1} is {expected}"
    if len(ran) > len(cases):
        return False, f"{len(ran)} CASE lines for the manifest's {len(cases)} cases"

    kind, match, line = records[-1]
    if kind != "DONE" or [r[0] for r in records].count("DONE") != 1:
        return False, "the records do not end with exactly one DONE line"
    passed, failed, skipped, total = (int(match.group(i)) for i in range(1, 5))
    tally = (sum(k == "PASS" for k, _ in ran), sum(k == "FAIL" for k, _ in ran), sum(k == "SKIP" for k, _ in ran))
    if (passed, failed, skipped) != tally or total != len(cases):
        return False, f"{line} disagrees with its CASE lines ({tally[0]} passed, {tally[1]} failed, {tally[2]} skipped of {len(cases)})"
    also = f"; {memory[1]}" if memory and not memory[0] else ""
    accepted = [(kind, name) for kind, name in ran if categories is None or name.split("/", 1)[0] in categories]
    failed = sum(kind == "FAIL" for kind, _ in accepted)
    skipped = sum(kind == "SKIP" for kind, _ in accepted)
    if categories is not None:
        line = f"milestone categories={','.join(categories)} passed={sum(k == 'PASS' for k, _ in accepted)} total={len(accepted)}"
    elif hosted:
        line = f"{line}; host-run categories {','.join(hosted)} are scored on their persistent boot"
    if failed:
        failures = "; ".join(l[len(prefix):] for k, m, l in records if k == "FAIL" and (categories is None or m.group(1).split("/", 1)[0] in categories))
        return False, f"{line}: {failures[:400]}{also}"
    if skipped:
        skips = "; ".join(l[len(prefix):] for k, m, l in records if k == "SKIP" and (categories is None or m.group(1).split("/", 1)[0] in categories))
        return False, f"{line}: suite acceptance requires skipped=0 and passed=total={len(accepted)}; {skips[:400]}{also}"
    if suite == "filesystem" and ("PASS", "write/unlinked-open-file") in accepted:
        ok, detail = orphan_disk_verdict(orphan_records, disk)
        if not ok:
            return False, detail
        line += f"; {detail}"
    if memory is None:
        return True, line
    return memory[0], f"{line}; {memory[1]}" if memory[0] else f"{line}: {memory[1]}"


def orphan_disk_verdict(records, disk):
    """E24 ledger 309 C5: check the recorded inode in the stopped scratch image."""
    identity = re.compile(r"SUITE filesystem VALUE write/unlinked-open-file orphan-inode=([1-9][0-9]*)$")
    inodes = [int(m[1]) for kind, _, line in records
              if kind == "VALUE" and (m := identity.fullmatch(line))]
    if len(inodes) != 1:
        return False, "orphan reclamation needs one recorded inode"
    ino = inodes[0]
    # root_fs_scratch creates this companion beside the boot's root image.
    # It is kept with that boot's artifacts, not a global or newly made fixture.
    scratch = Path(disk).parent / "breenfs-scratch.img" if disk else None
    if scratch is None or not scratch.is_file():
        return False, f"orphan inode {ino}: stopped BreenFS scratch image is missing"
    target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "tools/breenfs/target"))
    try:
        result = subprocess.run([str(target / "release/breenfs-extract"), str(scratch), "dump"],
                                capture_output=True, timeout=30, check=False)
        if result.returncode:
            return False, f"orphan inode {ino}: scratch dump failed"
        rows = result.stdout.decode("ascii").splitlines()
        if not rows or not re.fullmatch(r"superblock generation=[1-9][0-9]* uuid=[0-9a-f]{32} total_blocks=[0-9]+ free_blocks=[0-9]+", rows[0]):
            return False, f"orphan inode {ino}: missing scratch superblock"
        root_inode = False
        for row in rows[1:]:
            item = re.fullmatch(r"fs root=([0-9]+) object=([0-9]+) type=([0-9a-f]{2}) offset=([0-9]+) data=[0-9a-f]*", row)
            if not item:
                if row.startswith("space "):
                    continue
                return False, f"orphan inode {ino}: malformed scratch dump"
            root, obj, kind, offset = int(item[1]), int(item[2]), int(item[3], 16), int(item[4])
            if root != 1:
                continue
            root_inode |= obj == 2 and kind == 0x01 and offset == 0
            if (obj == ino and kind == 0x01) or (kind == 0x40 and offset == ino):
                return False, f"orphan inode {ino}: retained {'ORPHAN' if kind == 0x40 else 'inode'} item"
        if not root_inode:
            return False, f"orphan inode {ino}: scratch root inode is missing"
    except (OSError, UnicodeError, subprocess.TimeoutExpired) as error:
        return False, f"orphan inode {ino}: scratch read failed: {error}"
    return True, f"orphan inode {ino}: no ORPHAN or inode item in stopped scratch"


def memory_reclaim_allowance_pages():
    """Read the runner's canonical allowance, including in a retained definition tree."""
    source = REPO / 'libs/libbreenix/src/suite_memory.rs'
    values = re.findall(r'^pub const MEMORY_RECLAIM_ALLOWANCE_PAGES: u64 = (\d+);$',
                        source.read_text(), re.M)
    if len(values) != 1:
        raise ValueError('memory allowance source must define MEMORY_RECLAIM_ALLOWANCE_PAGES once')
    return int(values[0])


def span_slack_growth_limit_pages():
    """The runner's per-arena slack growth bound (DEV-144(2))."""
    source = REPO / 'libs/libbreenix/src/suite_memory.rs'
    values = re.findall(r'^pub const SPAN_SLACK_GROWTH_LIMIT_PAGES: u64 = (\d+);$', source.read_text(), re.M)
    if len(values) != 1:
        raise ValueError('memory source must define SPAN_SLACK_GROWTH_LIMIT_PAGES once')
    return int(values[0])


SPAN_PAGES = 512


def span_slack_check(suite, before_line, after_line, details):
    """(credit, problem) for the span arenas' slack between two MEMORY lines (DEV-144(2)).

    Each line's `span_slack` is its side's total; `details` are the serial's
    `SUITE_MEMORY_DETAIL <suite> <side> slack arena=<name> spans=<n> used_bytes=<b> slack=<p>`
    rows (`memory_details`). Lines without `span_slack` predate the count and credit 0.
    `credit` is the pages that come off the free count's shortfall, the runner's
    `span_credit`: the net span pages mapped less the live pages counted. Live growth
    counts page for page; a free inside a span that stays mapped offsets only live
    growth in the spans (a block moved between arenas), not a frame kept outside
    them; a free whose span is given back counts, down to that span's pages, since
    its frames came back. So a span one arena gives back funds no slack credit in
    another (the review of a3160cb0c). `problem` is a string that fails the reading: rows missing or
    inconsistent, or an arena whose slack grew by more than the runner's bound,
    which it names. A caller that gives no rows (details None) for lines that carry
    `span_slack` gets a problem: the totals alone cannot apply the per-arena credit
    or bound (the review of e2542277f)."""
    totals = [re.search(r' span_slack=(\d+)(?: |$)', line) for line in (before_line, after_line)]
    if not any(totals):
        return 0, None
    if not all(totals):
        return 0, "only one of MEMORY before and after carries span_slack"
    before_total, after_total = (int(match.group(1)) for match in totals)
    if details is None:
        return 0, "the MEMORY lines carry span_slack but the scorer was given no span slack rows"
    prefix = f"SUITE_MEMORY_DETAIL {suite} "
    shape = re.compile(rf"^SUITE_MEMORY_DETAIL {re.escape(suite)} (before|after) slack arena=(\S+)"
                       r" spans=(\d+) used_bytes=(\d+) slack=(\d+)$")
    sides = {"before": {}, "after": {}}
    for line in details:
        if not re.match(rf"{re.escape(prefix)}(?:before|after) slack ", line):
            continue
        match = shape.match(line)
        if not match:
            return 0, f"a span slack row is malformed: {line[:200]}"
        side, name, spans, used, slack = match.group(1), match.group(2), *map(int, match.groups()[2:])
        if name in sides[side]:
            return 0, f"span arena {name} has two {side} slack rows"
        if slack != spans * SPAN_PAGES - -(-used // 4096):
            return 0, f"span arena {name}'s {side} slack {slack} is not its spans' pages less its used pages"
        sides[side][name] = (spans, slack)
    for side, total in (("before", before_total), ("after", after_total)):
        if not sides[side]:
            return 0, f"the {side} reading has no span slack rows"
        if sum(slack for _, slack in sides[side].values()) != total:
            return 0, f"the {side} span slack rows do not sum to its span_slack={total}"
    if list(sides["before"]) != list(sides["after"]):
        return 0, "the span arenas differ between the readings"
    mapped = grown = returned = 0
    for name, (old_spans, old_slack) in sides["before"].items():
        new_spans, new_slack = sides["after"][name]
        spans = (new_spans - old_spans) * SPAN_PAGES
        live = spans - (new_slack - old_slack)
        back = max(min(live, 0), spans) if spans < 0 else 0
        mapped, grown, returned = mapped + spans, grown + live - back, returned + back
    credit = mapped - max(grown, 0) - returned
    try:
        limit = span_slack_growth_limit_pages()
    except (OSError, ValueError) as error:
        return credit, f"cannot read the span slack bound: {error}"
    grown = [f"span arena {name} slack grew {sides['after'][name][1] - old} pages ({old} to {sides['after'][name][1]}), "
             f"more than one span ({limit})"
             for name, (_, old) in sides["before"].items() if sides["after"][name][1] - old > limit]
    return credit, "; ".join(grown) or None


def slab_slack_growth_limit_pages():
    """The runner's per-class slab slack growth bound (DEV-158(2)(a))."""
    source = REPO / 'libs/libbreenix/src/suite_memory.rs'
    values = re.findall(r'^pub const SLAB_SLACK_GROWTH_LIMIT_PAGES: u64 = (\d+);$', source.read_text(), re.M)
    if len(values) != 1:
        raise ValueError('memory source must define SLAB_SLACK_GROWTH_LIMIT_PAGES once')
    return int(values[0])


def slab_slack_check(suite, before_line, after_line, details):
    """(credit, problem) for the slab size classes between two MEMORY lines (DEV-158(2), DEV-162(3)(a)).

    Each line's `slab_slack` is its side's total; `details` are the serial's
    `SUITE_MEMORY_DETAIL <suite> <side> slab class=<size> slabs=<n> live=<objects> empty=<n> slack=<p>`
    rows (`memory_details`). Lines without `slab_slack` predate the count and credit 0, so
    their slab pages count whole. `credit` is the pages that come off the free count's
    shortfall, one aggregate over the classes, the runner's `slab_credit`: S, the classes'
    net change in slabs, less max(L, 0), L their net change in live objects as pages (an
    object gained takes 1 / (4096 // size) of a slab, one freed gives back size / 4096 of a
    page), at most the classes' count times the runner's per-class bound, rounded down. So
    the count is at least the pages kept outside the slab layer plus max(L, 0), and slack
    past the cap counts as pages. `problem` is a string that fails the reading: rows missing
    or inconsistent, or class sets that differ. Lines that carry `slab_slack` with no rows
    given get a problem."""
    totals = [re.search(r' slab_slack=(\d+)(?: |$)', line) for line in (before_line, after_line)]
    if not any(totals):
        return 0, None
    if not all(totals):
        return 0, "only one of MEMORY before and after carries slab_slack"
    before_total, after_total = (int(match.group(1)) for match in totals)
    if details is None:
        return 0, "the MEMORY lines carry slab_slack but the scorer was given no slab class rows"
    shape = re.compile(rf"^SUITE_MEMORY_DETAIL {re.escape(suite)} (before|after) slab class=(\d+)"
                       r" slabs=(\d+) live=(\d+) empty=(\d+) slack=(\d+)$")
    sides = {"before": {}, "after": {}}
    for line in details:
        if not re.match(rf"SUITE_MEMORY_DETAIL {re.escape(suite)} (?:before|after) slab ", line):
            continue
        match = shape.match(line)
        if not match:
            return 0, f"a slab class row is malformed: {line[:200]}"
        side = match.group(1)
        size, slabs, live, _empty, slack = map(int, match.groups()[1:])
        if size in sides[side]:
            return 0, f"slab class {size} has two {side} rows"
        if not 0 < size <= 4096:
            return 0, f"slab class {size} is not a size a slab holds"
        # Each live object takes 1 / (4096 // size) of a slab, the slab's tail included
        # (the runner's `class_slack`).
        per_slab = 4096 // size
        if slack != slabs - -(-live // per_slab) or slack < 0:
            return 0, f"slab class {size}'s {side} slack {slack} is not its slabs less its live pages"
        sides[side][size] = (slabs, slack, live)
    for side, total in (("before", before_total), ("after", after_total)):
        if not sides[side]:
            return 0, f"the {side} reading has no slab class rows"
        if sum(slack for _, slack, _ in sides[side].values()) != total:
            return 0, f"the {side} slab class rows do not sum to its slab_slack={total}"
    if list(sides["before"]) != list(sides["after"]):
        return 0, "the slab classes differ between the readings"
    try:
        limit = slab_slack_growth_limit_pages()
    except (OSError, ValueError) as error:
        return 0, f"cannot read the slab slack bound: {error}"
    # One aggregate, exact in pages as fractions; only the credit is rounded, down, as the
    # runner's `slab_credit` does (DEV-162(3)(a)).
    slabs_net = sum(sides["after"][size][0] - old_slabs for size, (old_slabs, _, _) in sides["before"].items())
    live_net = Fraction(0)
    for size, (_, _, old_live) in sides["before"].items():
        gained = sides["after"][size][2] - old_live
        live_net += Fraction(gained, 4096 // size) if gained > 0 else Fraction(gained * size, 4096)
    cap = len(sides["before"]) * limit
    return math.floor(min(slabs_net - max(live_net, 0), cap)), None


def memory_credit(suite, before_line, after_line, details):
    """(span credit, slab credit, problem) between two MEMORY lines: `span_slack_check` and
    `slab_slack_check` together, their problems joined. The counted shortfall is the free
    count's fall less both credits."""
    span, span_problem = span_slack_check(suite, before_line, after_line, details)
    slab, slab_problem = slab_slack_check(suite, before_line, after_line, details)
    return span, slab, "; ".join(problem for problem in (span_problem, slab_problem) if problem) or None


def cache_worker_stack_pages():
    """One cache worker's stack on a suite boot, from the retained runner source."""
    source = REPO / 'libs/libbreenix/src/suite_memory.rs'
    values = re.findall(r'^const CACHE_WORKER_STACK_PAGES: u64 = ([1-9]\d*);$', source.read_text(), re.M)
    if len(values) != 1:
        raise ValueError('memory source must define CACHE_WORKER_STACK_PAGES once')
    return int(values[0])


def cache_residency_credit(suite, before_line, after_line, details):
    """Cap positive cache residency credit at each frame owner's net growth."""
    prefix = f"SUITE_MEMORY_DETAIL {suite} "
    rows = [line[len(prefix):] for line in details or ()
            if line.startswith(prefix) and re.match(r"(before|after) cache\b", line[len(prefix):])]
    if not rows:
        return 0, None
    counts = {}
    for row in rows:
        match = re.fullmatch(r"(before|after) cache kva_tables=(\d+) pagedaemon=(\d+) readahead=(\d+)", row)
        if not match or match[1] in counts:
            return 0, "malformed or duplicate cache residency row"
        counts[match[1]] = tuple(map(int, match.groups()[1:]))
    if counts.keys() != {"before", "after"}:
        return 0, "cache residency requires both reading stamps"
    try:
        stack_pages = cache_worker_stack_pages()
    except (OSError, ValueError) as error:
        return 0, f"cannot read the cache worker stack bound: {error}"
    owners = {"before": {}, "after": {}}
    for side, line in (("before", before_line), ("after", after_line)):
        tables, daemon, ahead = counts[side]
        for worker, pages in (("pagedaemon", daemon), ("readahead", ahead)):
            if pages not in (0, stack_pages):
                return 0, f"{side} {worker} must be zero or one kernel stack ({stack_pages} pages)"
        for owner, credited in (("page_tables", tables), ("kernel_stacks", daemon + ahead)):
            values = re.findall(rf" {owner}=(\d+)(?: |$)", line)
            if len(values) != 1 or credited > int(values[0]):
                return 0, f"{side} cache residency exceeds {owner} ownership"
            owners[side][owner] = int(values[0])
    table_cap, stack_growth = (max(0, owners["after"][owner] - owners["before"][owner])
                               for owner in ("page_tables", "kernel_stacks"))
    stack_cap = stack_growth - stack_growth % stack_pages
    old_tables, old_daemon, old_ahead = counts["before"]
    new_tables, new_daemon, new_ahead = counts["after"]
    tables = new_tables - old_tables
    stacks = new_daemon + new_ahead - old_daemon - old_ahead
    return min(tables, table_cap) + min(stacks, stack_cap), None


def memory_details(text, suite):
    """The serial's SUITE_MEMORY_DETAIL lines for `suite`, which carry its span slack
    rows, for `memory_problem`."""
    return [line for line in text.splitlines() if line.startswith(f"SUITE_MEMORY_DETAIL {suite} ")]


def memory_problem(records, details=None):
    """(reclaimed, detail) for a full run's memory record, in serial order among its other records.

    `details` are the serial's SUITE_MEMORY_DETAIL lines for the suite (`memory_details`),
    which carry the span arenas' slack rows (span_slack_check). A record whose MEMORY
    lines carry `span_slack` fails without them."""
    kinds = [kind for kind, _, _ in records]
    lines = {kind: [(index, match, line) for index, (k, match, line) in enumerate(records) if k == kind]
             for kind in ("MEMORY", "RECLAIMED")}
    before = [entry for entry in lines["MEMORY"] if entry[1].group(1) == "before"]
    after = [entry for entry in lines["MEMORY"] if entry[1].group(1) == "after"]
    if len(before) != 1 or len(after) != 1 or len(lines["RECLAIMED"]) != 1:
        return False, (f"the memory record needs one MEMORY before, one MEMORY after and one MEMORY reclaimed line; "
                       f"found {len(before)}, {len(after)} and {len(lines['RECLAIMED'])}")
    (b_at, b, _), (a_at, a, _), (r_at, r, reclaimed) = before[0], after[0], lines["RECLAIMED"][0]
    start = kinds.index("START") if "START" in kinds else len(kinds)
    first = next((i for i, k in enumerate(kinds) if k in ("PASS", "FAIL", "SKIP", "DONE")), len(kinds))
    done = kinds.index("DONE") if "DONE" in kinds else len(kinds)
    if not start < b_at < first:
        return False, "MEMORY before is not between START and the first CASE"
    if not done < a_at < r_at:
        return False, "MEMORY after and MEMORY reclaimed do not follow DONE in that order"
    passed, free_before, free_after, allowance = r.group(1) == "PASS", *(int(r.group(i)) for i in (2, 3, 4))
    try:
        expected_allowance = memory_reclaim_allowance_pages()
    except (OSError, ValueError) as error:
        return False, f"cannot read memory allowance: {error}"
    if allowance != expected_allowance:
        return False, f"memory allowance {allowance} differs from MEMORY_RECLAIM_ALLOWANCE_PAGES={expected_allowance}"
    if (free_before, free_after) != (int(b.group(2)), int(a.group(2))):
        return False, f"{reclaimed[len('SUITE '):]} does not repeat the free counts of its MEMORY before and after lines"
    suite = b.string.split()[1]
    credit, slab_credit, problem = memory_credit(suite, b.string, a.string, details)
    cache_credit, cache_problem = cache_residency_credit(suite, b.string, a.string, details)
    problem = "; ".join(p for p in (problem, cache_problem) if p) or None
    counted = free_before - free_after - credit - slab_credit - cache_credit
    totals_pass = counted <= allowance
    if passed and (problem or not totals_pass):
        return False, (f"{reclaimed[len('SUITE '):]} contradicts its own figures"
                       + (f": {problem}" if problem else ""))
    if not passed and totals_pass and not problem:
        return False, f"{reclaimed[len('SUITE '):]} contradicts its own figures"
    if not passed:
        slack = (f", span credit {credit} pages" if credit or " span_slack=" in a.string else "") + (
            f", slab credit {slab_credit} pages" if slab_credit or " slab_slack=" in a.string else "")
        if cache_credit:
            slack += f", cache residency credit {cache_credit} pages"
        slack += f", {counted} counted" if slack else ""
        return False, (f"memory not reclaimed: {free_before - free_after} pages short after the reap{slack}, "
                       f"allowance {allowance}" + (f"; {problem}" if problem else "") + f": {a.string[len('SUITE '):]}")
    return True, reclaimed[len("SUITE "):]


def disk_verdict(checks, disk):
    report = disk_readback_report(checks, disk, complete=False)
    return report["passed"], report["detail"]


def disk_readback_report(checks, disk, *, complete=True, root_fs=None):
    """Score the cold image independently of serial, retaining the result of each check."""
    results = [dict(path=check["path"], status="not-run") for check in checks]
    report = dict(passed=False, detail="", diskChecks=results, breenfsCheckExit=None)

    def verify_files(read_file):
        for index, (check, row) in enumerate(zip(checks, results)):
            path = check["path"]
            try:
                actual = read_file(index, path)
                if actual is None:
                    problem = f"raw disk file is missing: {path}"
                elif actual != bytes([check["byte"]]) * check["length"]:
                    problem = f"raw disk bytes differ: {path}"
                else:
                    row["status"] = "pass"
                    continue
            except (OSError, subprocess.TimeoutExpired) as error:
                problem = f"raw disk read failed: {error}"
            row.update(status="fail", detail=problem)
            if not report["detail"]:
                report["detail"] = problem
            if not complete:
                return

    if not checks:
        return dict(report, passed=True)
    if not disk:
        return dict(report, detail="the manifest requires --disk for raw writeback checks")
    breenfs = root_fs == "breenfs"
    if root_fs is None:
        try:
            with open(disk, "rb") as image:
                size = image.seek(0, 2)
                if size >= 24 * 4096 and size % 4096 == 0:
                    for block in (*range(16, 20), *range(size // 4096 - 4, size // 4096)):
                        image.seek(block * 4096)
                        if image.read(8) == b"BREENFSS":
                            breenfs = True
                            break
        except OSError as error:
            return dict(report, detail=f"raw disk read failed: {error}")
    if breenfs:
        target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "tools/breenfs/target"))
        extract = target / "release/breenfs-extract"
        checker = target / "release/breenfs-check"
        try:
            result = subprocess.run([str(checker), "--full", str(disk)],
                                    capture_output=True, timeout=60, check=False)
            report["breenfsCheckExit"] = result.returncode
            if result.returncode:
                report["detail"] = f"breenfs-check --full failed (exit {result.returncode})"
        except (OSError, subprocess.TimeoutExpired) as error:
            report["detail"] = f"breenfs-check --full failed: {error}"
        if report["detail"] and not complete:
            return report

        def read_breenfs(_, path):
            result = subprocess.run([str(extract), str(disk), "cat", path],
                                    capture_output=True, timeout=30, check=False)
            return None if result.returncode else result.stdout

        verify_files(read_breenfs)
    else:
        debugfs = next((shutil.which(path) for path in (
            "debugfs", "/usr/sbin/debugfs", "/sbin/debugfs",
            "/opt/homebrew/opt/e2fsprogs/sbin/debugfs",
            "/usr/local/opt/e2fsprogs/sbin/debugfs",
        ) if shutil.which(path)), None)
        if not debugfs:
            return dict(report, detail="raw disk checks require debugfs (e2fsprogs)")
        with tempfile.TemporaryDirectory(prefix="suite-disk-") as directory:
            def read_ext2(index, path):
                output = Path(directory) / str(index)
                result = subprocess.run(
                    [debugfs, "-R", f"dump {path} {output}", str(disk)],
                    capture_output=True, timeout=30, check=False,
                )
                return None if result.returncode or not output.exists() else output.read_bytes()

            verify_files(read_ext2)
    if not report["detail"]:
        prefix = "breenfs-check --full passed; " if breenfs else ""
        report.update(passed=True, detail=f"{prefix}raw disk checks passed={len(checks)}")
    return report


def emit_disk_report(checks, disk, root_fs=None):
    report = disk_readback_report(checks, disk, root_fs=root_fs)
    print("METAL_DISK_VERDICT " + json.dumps(report), file=sys.stderr)
    return report["passed"], report["detail"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest")
    parser.add_argument("logs", nargs="+")
    parser.add_argument("--arch", choices=("aarch64", "x86_64"), default="x86_64")
    parser.add_argument("--disk", help="stopped VM's raw image for diskChecks and disk-only UI bundles")
    parser.add_argument("--disk-report", action="store_true", help="emit independent disk check results on stderr")
    parser.add_argument("--disk-root-fs", choices=("ext2", "breenfs"), help="filesystem staged for the disk report")
    parser.add_argument("--uploads", help="receiver evidence directory for UI upload verification")
    parser.add_argument("--milestone", help="effort/milestone whose category set this full boot must pass")
    args = parser.parse_args()
    manifest = json.loads(Path(args.manifest).read_text())
    try:
        categories = milestone_categories(json.loads((REPO / "docs/efforts/path.json").read_text()),
                                          args.milestone, manifest["id"]) if args.milestone else None
    except ValueError as error:
        parser.error(str(error))
    checks = manifest.get("diskChecks", [])
    disk_result = emit_disk_report(checks, args.disk, args.disk_root_fs) if args.disk_report else None
    ok, reason = verdict(manifest, args.logs[0], args.logs, categories=categories, disk=args.disk,
                         uploads=args.uploads, arch=args.arch)
    if ok:
        ok, disk_reason = disk_result if disk_result is not None else disk_verdict(checks, args.disk)
        if disk_reason:
            reason = f"{reason}; {disk_reason}"
    print(f"{'PASS' if ok else 'FAIL'}: {reason}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
