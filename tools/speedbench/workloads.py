"""The command plan in execution order within each family."""
from dataclasses import dataclass

TIERS = (
    "grep cat ls cp mv rm mkdir find xargs sed awk sort uniq wc head tail cut tr tee diff sha256sum tar gzip du",
    "cmp md5sum xz bzip2 stat touch chmod ln seq date paste",
    "join base64 od ps df",
)
TOP = {tool: i for i, line in enumerate(TIERS, 1) for tool in line.split()}
# The crate whose code a workload spends its time in, read from the sources and
# checked against user-mode samples. A command owns the loops it keeps itself.
OWNERS = {
    "grep": "bu-regex", "cp": "bu-copy", "mv": "bu-copy", "awk": "gawk",
    "sha256sum": "bu-hash", "md5sum": "bu-hash", "tar": "bu-archive", "gzip": "bu-flate",
    "xz": "bu-xz", "bzip2": "bu-bzip2", "du": "bu-walk", "chmod": "chown",
    "date": "bu-time", "base64": "basenc",
}
# Rows that leave the command's usual path.
ROW_OWNERS = {
    # The literal set and the per-file scan are grep's own.
    "grep-patterns": "grep", "grep-tree": "grep",
    "sed-replace": "bu-regex", "sed-swap": "bu-regex", "sed-inplace": "bu-regex",
    # Splitting on blanks runs the regex matcher. A single byte does not.
    "awk-sum": "bu-regex", "awk-length": "bu-regex", "awk-fields": "bu-regex",
    "awk-report": "bu-regex",
    "diff-pair": "bu-diff", "diff-unified": "bu-diff",
    "tar-compress": "bu-flate",
}
# A startup sample is the command's own main. These crates only name it.
MAINS = {"awk": "gawk", "mv": "cp"}


@dataclass(frozen=True)
class Row:
    tool: str
    data: str
    args: tuple
    mode: str = "args"
    verify: str = "exact"
    locale: str = "C"
    names: str = ""
    setup: str = ""
    status: int = 0
    threads: str = "default"
    decode: bool = False
    owner: str = ""

    def __post_init__(self):
        if not self.owner:
            owners = MAINS if self.mode == "startup" else OWNERS
            object.__setattr__(self, "owner", owners.get(self.tool, self.tool))

    @property
    def tier(self):
        return TOP.get(self.tool, 1)


def add_commands(rows):
    def add(name, data, *args, mode="args", both=False, twin=False, **kwargs):
        tool = name.split("-")[0]
        kwargs.setdefault("owner", ROW_OWNERS.get(name, ""))
        for locale in (["C", "C.UTF-8"] if both else ["C"]):
            key = name if locale == "C" else name + ".utf8"
            rows[key] = Row(tool, data, args, mode, locale=locale, **kwargs)
            if twin:
                rows[key + ".single"] = Row(tool, data, ("--parallel=1", *args), mode,
                                           locale=locale, threads="single", **kwargs)

    def tree(name, data, *args, **kwargs):
        add(name, data, *args, mode="tree", verify="tree-digest", **kwargs)

    add("grep-tree", "tree", "-r", "value", "tree", verify="sorted")
    add("grep-patterns", "patterns source", "-F", "-f", "patterns", "source")
    add("grep-unicode", "utf8", "-i", "a", mode="filter", both=True)
    add("cat-big", "big", "big")
    add("cat-many", "tree", names="largest")
    add("cat-number", "source", "-n", "source")
    add("cat-visible", "source", "-A", "source")
    add("ls-tree", "tree", "-R", "tree", both=True)
    add("ls-wide", "wide", "-l", "wide", both=True)
    add("ls-medium", "medium", "-la", "medium", both=True)
    tree("cp-big", "big", "big", "dst")
    tree("cp-tree", "tree", "-r", "tree", "dst")
    tree("cp-archive", "tree", "-a", "tree", "dst", setup="archive")
    tree("mv-cross", "tree", "tree", "/other/dst", setup="cross")
    tree("rm-tree", "tree", "-r", "tree")
    tree("rm-wide", "wide", "-r", "wide")
    tree("mkdir-many", "", "-p", names="nested")
    add("find-all", "tree", "tree", verify="sorted")
    add("find-name", "tree", "tree", "-name", "*.rs", verify="sorted")
    add("find-newer", "tree", "tree", "-type", "f", "-size", "+8k", "-newer", "REF",
        setup="older", verify="sorted")
    add("find-wide", "wide", "wide", "-print0", verify="sorted")
    # Each child prints its name, and the worker counts the new processes.
    add("xargs-fork", "fork", "-0", "-n", "1", "/bin/echo", mode="filter", setup="fork")
    # wc prints a total per child, so the default batch boundaries must agree.
    add("xargs-batch", "paths tree", "-0", "/usr/bin/wc", "-c", mode="filter")
    add("sed-replace", "source", "s/a/b/g", mode="filter")
    add("sed-select", "source", "-n", "/re/p", mode="filter")
    add("sed-swap", "log", "-E", r"s/^([^ ]+) (.*)$/\2 \1/", mode="filter")
    add("sed-step", "source", "1~3d", mode="filter")
    tree("sed-inplace", "tree", "-i", "s/value/result/g", names="first")
    add("awk-sum", "log", "{s+=$10} END {print s}", "log")
    add("awk-count", "csv", "-F,", "{a[$4]++} END {for (k in a) print k,a[k]}", "csv",
        verify="sorted")
    add("awk-length", "source", "length > 80", "source")
    add("awk-fields", "log", "{print $1, $7}", "log")
    add("awk-report", "log", r'{printf "%s %06d\n", $1, $10}', "log")
    add("sort-words", "words", "words", both=True, twin=True)
    add("sort-numeric", "nums", "-n", "nums", both=True, twin=True)
    add("sort-fields", "csv", "-t,", "-k3,3", "-k1,1n", "csv", both=True, twin=True)
    add("sort-unique", "words", "-u", "words", both=True, twin=True)
    add("uniq-count", "words.sorted", "-c", "words.sorted")
    add("uniq-duplicates", "words.sorted", "-d", "words.sorted")
    add("wc-source", "source", "source")
    add("wc-lines", "log", "-l", "log")
    add("wc-chars", "utf8", "-m", "utf8", both=True)
    add("wc-bytes", "big", "-c", "big")
    add("head-lines", "log", "-n", "1000000", "log")
    add("head-bytes", "big", "-c", "100M", "big")
    add("tail-lines", "log", "-n", "100", "log")
    add("tail-csv", "csv", "-n", "+2", "csv")
    add("tail-bytes", "big", "-c", "1M", "big")
    add("cut-csv", "csv", "-d,", "-f2,5", "csv", both=True)
    add("cut-chars", "log", "-c1-20", "log", both=True)
    add("cut-field", "log", "-f1", "-d ", "log", both=True)
    add("tr-upper", "source", "a-z", "A-Z", mode="filter", both=True)
    add("tr-delete", "source", "-d", r"\r", mode="filter", both=True)
    add("tr-squeeze", "source", "-s", " ", mode="filter", both=True)
    add("tr-alnum", "source", "-cd", r"[:alnum:]\n", mode="filter", both=True)
    add("tee-big", "big", "out1", "out2", mode="filter", setup="tee")
    add("diff-pair", "source pair", "source", "pair", status=1)
    add("diff-unified", "source pair", "-u", "source", "pair", status=1)
    add("diff-tree", "tree tree.b", "-r", "tree", "tree.b", status=1)
    add("sha256sum-big", "big", "big")
    add("sha256sum-many", "tree", names="paths")
    add("sha256sum-check", "tree checks", "-c", "checks")
    add("tar-create", "tree", "cf", "-", "tree", verify="roundtrip")
    add("tar-compress", "tree", "czf", "-", "tree", verify="roundtrip")
    tree("tar-extract", "tree.tar", "xf", "tree.tar")
    tree("tar-decompress", "tree.tar.gz", "xzf", "tree.tar.gz")
    add("tar-list", "tree.tar", "tf", "tree.tar")
    add("du-tree", "tree", "-s", "tree")
    add("du-all", "tree", "-ah", "tree", verify="sorted")
    add("du-wide", "wide", "-s", "wide")
    # Equal files print no evidence. A difference in the last byte needs a full read.
    add("cmp-last", "big", "big", "big.copy", setup="copy", status=1)
    add("cmp-list", "source pair", "-l", "source", "pair", status=1)
    add("md5sum-big", "big", "big")
    add("stat-many", "tree", "-c", "%n %s %Y", names="paths")
    add("stat-default", "tree", names="first", verify="live")
    tree("touch-create", "", names="new", setup="create")
    tree("touch-update", "tree", "-t", "202001010000", names="paths", setup="update")
    tree("chmod-tree", "tree", "-R", "u+w,go-w", "tree")
    tree("ln-many", "tree", "-s", "-t", "dst", names="paths", setup="destination")
    add("seq-many", "", "10000000")
    add("seq-decimal", "", "-f", "%.3f", "0", "0.001", "1000")
    add("seq-padded", "", "-w", "1", "1000000")
    add("date-many", "dates", "-f", "dates")
    add("paste-columns", "left right", "left", "right")
    add("paste-serial", "nums", "-sd,", "nums")
    add("join-columns", "left right", "-t,", "left", "right")
    add("base64-encode", "raw", "raw")
    add("base64-decode", "encoded", "-d", "encoded")
    add("od-hex", "random", "-An", "-tx1", "-v", "random")
    for name, args in {
        "basename": ("dir/file",), "dirname": ("dir/file",), "true": (), "echo": ("hello",),
        "printf": ("%s", "hello"), "mkdir": ("-p",), "mktemp": ("temp.XXXXXXXXXX",),
        "date": ("+%s",), "uname": ("-a",), "env": ("-u", "_"), "id": (), "ls": (),
        "cat": ("tiny",), "wc": ("tiny",), "sort": ("tiny",), "sed": ("p", "tiny"),
        "awk": ("BEGIN{print 42}",), "ps": ("-ef",), "df": ("-P", "/dev/shm"), "mv": (),
    }.items():
        verify = {"ps": "structural", "date": "structural", "mktemp": "structural",
                  "mkdir": "tree-digest", "mv": "tree-digest"}.get(name, "exact")
        add(name + "-startup", "tiny", *args, mode="startup", setup=name, verify=verify)
