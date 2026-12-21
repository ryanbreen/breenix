"""The command plan: the rows, read from the shared table, and their tiers and owners."""
from dataclasses import dataclass, fields

TIERS = (
    "grep cat ls cp mv rm mkdir find xargs sed awk sort uniq wc head tail cut tr tee diff sha256sum tar gzip du",
    "cmp md5sum xz bzip2 stat touch chmod ln seq date paste",
    "join base64 od ps df",
)
TOP = {tool: i for i, line in enumerate(TIERS, 1) for tool in line.split()}
# The crate whose code a workload spends its time in, read from the sources and
# checked against user-mode samples. A command owns the loops it keeps itself. A row
# that leaves the command's usual path names its owner in the table.
OWNERS = {
    "grep": "bu-regex", "cp": "bu-copy", "mv": "bu-copy", "awk": "gawk",
    "sha256sum": "bu-hash", "md5sum": "bu-hash", "tar": "bu-archive", "gzip": "bu-flate",
    "xz": "bu-xz", "bzip2": "bu-bzip2", "du": "bu-walk", "chmod": "chown",
    "date": "bu-time", "base64": "basenc",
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


OPTIONS = {field.name for field in fields(Row)} - {"tool", "data", "args"}


def load_rows(path):
    """The rows of the table at path, in its order. Each line is name, tool, data, the
    options (`-`, or key=value pairs that differ from Row's defaults), and the arguments."""
    rows = {}
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        name, tool, data, options, *args = line.split("\t")
        values = {}
        for option in options.split() if options != "-" else ():
            key, _, value = option.partition("=")
            if key not in OPTIONS or key in values or not value:
                raise ValueError(f"{path.name}:{number}: bad option {option!r}")
            values[key] = value
        if "status" in values:
            values["status"] = int(values["status"])
        if "decode" in values:
            if values["decode"] != "true":
                raise ValueError(f"{path.name}:{number}: decode is true or absent")
            values["decode"] = True
        if name in rows or not name or not tool or "" in args:
            raise ValueError(f"{path.name}:{number}: a repeated or empty name, tool, or argument")
        rows[name] = Row(tool, data, tuple(args), **values)
    return rows
