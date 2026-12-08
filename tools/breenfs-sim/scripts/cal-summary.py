"""Print a calibration.json's rows, counters and suite totals, one line each."""
import json
import sys

d = json.load(open(sys.argv[1]))
for row in d["rows"]:
    verdict = row["pass"] if "pass" in row else "not gated"
    print(f"row {row['row']}: sim {row['sim']} rig {row['rig']} error {row['error_pct']:+.1f}% pass {verdict}")
for c in d["counters"]:
    print(f"counter {c['name']}: sim {c['sim']} rig {c['rig']} pass {c['pass']}")
for name, c in d.get("sequential_write", {}).get("counters", {}).items():
    print(f"sequential-write {name}: sim {c['sim']} rig {c['rig']} pass {c['pass']}")
crash = d.get("crash", {})
print(f"crash {crash.get('run')} run, {crash.get('failed')} failed")
enospc = d.get("enospc", {})
for key, value in enospc.items():
    if isinstance(value, dict) and "failed" in value:
        print(f"{key}: failed {value['failed']}")
print("pass", d["pass"])
