"""Kernel counters read from bbench receipts, for the series' provenance.

bbench snapshots /proc files before and after each workload, and /proc/stat
before and after each phase of disk and fork-exec workloads (`phases`). This module turns
those snapshots into the per-row facts the OS table needs beside its times:

- CPU over all vCPUs per phase. Linux's per-CPU lines count USER_HZ ticks (100 per
  second, proc(5)) in user, nice, system, idle, iowait, irq, softirq and steal;
  Breenix's are `cpuN <ticks> <idle ticks>` in `ms_per_tick` milliseconds.
- Page faults per sample: Linux's /proc/vmstat pgfault (all processes, as proc(5)
  describes it) and the probe's own minflt from /proc/self/stat; Breenix's
  /proc/stat mapping_faults (faults that reached the mapping step).
- The root disk's requests per sample from Linux's /proc/diskstats (field layout
  as proc(5) and the kernel's iostats documentation give it).
"""

from statistics import median

LINUX_TICK_MS = 10
LINUX_BUSY = (0, 1, 2, 5, 6, 7)  # user nice system irq softirq steal, after the name
LINUX_IDLE = (3, 4)  # idle iowait
DISK = "vda"
# /proc/diskstats fields after major, minor and name, by the counter they hold: the
# iostats fields 1 (reads completed), 3 (sectors read), 5 (writes completed),
# 7 (sectors written) and 16 (flush requests completed).
DISK_FIELDS = {"reads": 0, "sectorsRead": 2, "writes": 4, "sectorsWritten": 6, "flushes": 15}


def cpu_ms(text):
    """(busy, capacity) milliseconds summed over the per-CPU lines of a /proc/stat."""
    busy = capacity = 0
    linux_lines = []
    breenix_lines = []
    ms_per_tick = None
    for line in text.splitlines():
        if not line.split():
            continue
        name, *fields = line.split()
        if name == "ms_per_tick" and fields:
            ms_per_tick = int(fields[0])
        if not (name.startswith("cpu") and name[3:].isdigit()):
            continue
        numbers = [int(field) for field in fields]
        (linux_lines if len(numbers) >= 8 else breenix_lines).append(numbers)
    for numbers in linux_lines:
        used = sum(numbers[i] for i in LINUX_BUSY)
        busy += used * LINUX_TICK_MS
        capacity += (used + sum(numbers[i] for i in LINUX_IDLE)) * LINUX_TICK_MS
    if breenix_lines:
        if ms_per_tick is None:
            raise ValueError("Breenix /proc/stat without ms_per_tick")
        for ticks, idle, *_ in breenix_lines:
            busy += (ticks - idle) * ms_per_tick
            capacity += ticks * ms_per_tick
    return busy, capacity


def phase_cpu(receipt):
    """{phase: {"busyMs", "capacityMs"}} for one receipt's phases."""
    result = {}
    for phase, snapshots in (receipt.get("phases") or {}).items():
        if not snapshots.get("before") or not snapshots.get("after"):
            continue
        before, after = cpu_ms(snapshots["before"]), cpu_ms(snapshots["after"])
        result[phase] = {"busyMs": after[0] - before[0], "capacityMs": after[1] - before[1]}
    return result


def keyed(text, key):
    """The integer after `key` on a `key value` line, or None."""
    for line in text.splitlines():
        name, _, value = line.partition(" ")
        if name == key and value.strip().lstrip("-").isdigit():
            return int(value)
    return None


def delta(receipt, path, read):
    before, after = (receipt.get(side, {}).get(path) for side in ("before", "after"))
    if before is None or after is None:
        return None
    first, last = read(before), read(after)
    return None if first is None or last is None else last - first


def faults(receipt):
    """Page faults during the workload, by the counter each system offers."""
    result = {}
    pgfault = delta(receipt, "/proc/vmstat", lambda text: keyed(text, "pgfault"))
    if pgfault is not None:
        result["pgfault"] = pgfault
    mapping = delta(receipt, "/proc/stat", lambda text: keyed(text, "mapping_faults"))
    if mapping is not None:
        result["mappingFaults"] = mapping

    def minflt(text):
        # pid (comm) state ...: minflt is the 10th field; comm may hold spaces.
        fields = text.rpartition(")")[2].split()
        return int(fields[7]) if len(fields) > 7 else None

    own = delta(receipt, "/proc/self/stat", minflt)
    if own:
        result["minflt"] = own
    return result


def diskstats(receipt):
    """The root disk's request counters during the workload (Linux), or {}."""
    def reader(field):
        def read(text):
            for line in text.splitlines():
                parts = line.split()
                if len(parts) > 3 and parts[2] == DISK:
                    values = parts[3:]
                    return int(values[field]) if len(values) > field else None
            return None
        return read
    result = {}
    for name, field in DISK_FIELDS.items():
        value = delta(receipt, "/proc/diskstats", reader(field))
        if value is not None:
            result[name] = value
    return result


def medians(dicts):
    """Per key, the median over the dicts that have it."""
    keys = dict.fromkeys(key for item in dicts for key in item)
    return {key: median(item[key] for item in dicts if key in item) for key in keys}


def summarize(groups):
    """Per case, the medians of its successful receipts' counters: CPU per phase,
    page faults and disk requests. Cases with none of these are left out."""
    summary = {}
    for case, receipts in sorted(groups.items()):
        measured = [receipt for receipt in receipts if receipt.get("error") is None]
        entry = {}
        phases = [phase_cpu(receipt) for receipt in measured]
        names = dict.fromkeys(name for item in phases for name in item)
        if names:
            entry["phaseCpu"] = {name: medians([item[name] for item in phases if name in item])
                                 for name in names}
        for key, read in (("faults", faults), ("diskstats", diskstats)):
            values = medians([read(receipt) for receipt in measured])
            if values:
                entry[key] = values
        if entry:
            entry["samples"] = len(measured)
            summary[case] = entry
    return summary
