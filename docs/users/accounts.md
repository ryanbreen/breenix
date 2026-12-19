# Account databases and administration

The accounts milestone implements section 3 of [the users design](design.md).
`libbreenix::accounts::parse` contains allocation-free borrowed passwd, group
and shadow parsers, shared with libc's getpw* and getgr* functions. Invalid
lines do not invalidate their neighbours. Names follow
`[a-z_][a-z0-9_-]{0,31}`, IDs are unsigned 32-bit values except the reserved
all-ones value, and homes and shells are absolute paths without dot components.
Authentication must refuse an empty password, `!` locks password authentication,
`*` has no password, and account expiration is separate from password locking.
The login milestone connects the login and SSH consumers to these policies.

`libbreenix::accounts` supplies the database and update operations to the Rust
administration tools. On a v2 persistent install `/etc` is already the kernel's
binding of `/.breenix-shared/etc`; the library writes that live database, with
no duplicate store and no generation pointer of its own. Generation factory
files remain defaults. Factory reconciliation adds missing required entries
through this library and retains existing lines.

Each update holds an exclusive POSIX record lock on `/etc/.pwd.lock` (0600,
root:root) before reading the databases, and holds it through publication.
A process-local mutex also serializes library writers in one process, because
POSIX record locks belong to the process. libc's lckpwdf and ulckpwdf lock the
same inode, with a bounded 15-second wait for lckpwdf. Closing the descriptor
or exiting releases the lock; there is no stale lock-file removal protocol.

Wonderland's account tools use this same lock for offline roots. They check
the kind, ownership, mode, and link count of each database. A prefix owned
by the caller can be edited without privilege. Offline edits refuse mismatched
real and effective IDs. Each database or configuration file is limited to
1 MiB, each process status to 64 KiB, and skeleton traversal to 64 levels.

Changed databases are published in shadow, gshadow (when present), group,
and passwd order. For each,
the writer creates `<file>+` with `create_new(true)`, sets the final owner and mode, writes
the buffer with `write_all`, and fsyncs the file. All scratch files must succeed
before the first rename. The writer syncs `/etc` after each rename. If either
step fails, it attempts to restore the original bytes in reverse order and
reports any restoration failure. The commands block catchable termination
signals while editing. Before locking, a writer forks a cleanup process
that waits on a pipe. The writer signals completion only after releasing
the lock. On premature EOF the helper takes the lock, removes abandoned
scratch files, and syncs the directory. If both processes are lost, an
abandoned scratch file is unlinked under the lock before the next attempt.
The next attempt does not open it for writing. Databases and the lock must have their
specified owner and mode and be regular files with one link. Each file is old
or new after an interrupted operation. The file set is not one atomic
transaction. In particular a new passwd entry cannot precede its shadow entry.
This protocol addresses operation boundaries. Torn writes on ext2 remain outside its model.

The administration tools in `/usr/sbin` are `useradd`, `userdel`, `usermod`,
`groupadd`, `groupdel`, `groupmod`, `pwck`, and `grpck`. The commands
`chage` and `mkpasswd` live in `/usr/bin`. The layout specifies mode 0755. Editing
the live database requires root. Without `-g`, useradd normally
creates a private group. Regular UID and GID allocation starts at 1000 by default
and advances past the largest ID in range. The default home is `/home/<name>` and the shell is `/bin/bsh`.
`-m` leaves an existing directory intact. Otherwise it creates the home
0700 and copies regular files and directories from `/etc/skel`, preserving
ordinary permission bits and setting ownership to the account. Skeleton links
and special files are refused. Automatic home operations require trusted,
root-owned parents. userdel -r additionally requires the account to own the
home. userdel protects UID zero and requires an explicit force
option for an account with running processes. Group deletion refuses
a group used as a primary group. A group ID change also updates the
primary group fields that contain the old ID. Existing gshadow records
retain their passwords and track membership and administrator renames.

The portable `mkpasswd` supports the SHA-256 and SHA-512 settings from
[crypt(5)](https://manpages.debian.org/bookworm/libcrypt-dev/crypt.5.en.html)
and [Drepper's SHA-crypt specification](https://www.akkadia.org/drepper/SHA-crypt.txt).
It accepts passwords up to 1024 bytes. The password tools on the live
system continue to use their existing SHA-512 policy.

The passwd library operation reads the real caller ID from the kernel, requires
effective root, checks the old password for a non-root caller changing their
own password, and refuses changes to another account. New passwords contain
8 to 1024 bytes and use SHA-512-crypt with a random 16-character salt and
100000 rounds. The set-ID commands determine authority from the real UID.
They check the database again under the lock after interactive input.
The standalone programs carry the modes in [the design](design.md).
The multi-call binary has no privilege. The ordinary sg executable passes
its command to the installed newgrp, which checks membership or a group
password and verifies the real, effective, and saved IDs before exec.

The profile, password, group, editor, and adduser commands take the shared
record lock and link a PID file into the four database lock names on
publication. They remove only links to that inode. The editor holds the locks
throughout the edit and works on 0600 copies in a private directory.
The cleanup child removes that directory on premature EOF. When gshadow
is absent, the first protected group edit initializes a locked mirror.
BreenFS refuses to remove a directory that another process has open. The
writer then leaves its private directory empty, and a later writer removes it.

vipw edits passwd and shadow as one change, and vigr does the same for group
and gshadow. After a change to the first file it offers the other. It waits to
publish until each entry is in both files, and it names an entry that is in
only one. A refused pair can be edited again from the same copies. A group edit
may keep the name of a user who has no account, and may not add one.

Two separate runs, vipw and then vipw -s, cannot add, delete, or rename an
entry. The first would leave an account that the other commands refuse.

Before these commands publish, they copy the four files and the new contents
into the private directory, and a `publishing` file there then marks the set as
incomplete. If the writer dies before it removes that file, the cleanup child
puts the original bytes back. If another command or the boot-time merge of
factory accounts gets the record lock first, it does the same before it reads
the files. `Lock` in libbreenix runs the undo, so it covers the account functions
there too. The writer's process ID does not matter for this. A dead writer may
not be reaped yet, and its number may belong to another process by now. A failed
undo keeps the copies and the locks, and the next command tries again.

The undo writes only the files that the lost edit replaced. An editor that
ignores the record lock, or a C program that takes it with `lckpwdf`, can change
one of them before the undo. The undo then leaves the databases alone. Account
commands fail and name that file and the private directory, which keeps the
journal and the `original-` copies. To go back to the files from before the lost edit, copy
`original-` over the named file and run any account command. To keep the present
files, first make the pair consistent, and then remove one of the four lock
files. The copies then count as out of date, and the next command deletes them.

If the power fails between two renames, each file is still old or new, but the
two can disagree.
The Debian-style service account default uses the local name for GID 65534
when nogroup is absent. The image provides /usr/sbin/nologin via /bin/nologin.

deluser, addgroup, and delgroup use the same locks and one publication for
the four files. Their exit values are those of Debian's adduser and deluser
manuals. deluser removes a home only with --remove-home, and only after the
account files have changed. It refuses --backup and --remove-all-files.

The batch input limit for chpasswd is 1 MiB. It rejects SHA256 requests
and imports because session authentication requires SHA512. Existing
SHA256 records survive unrelated edits.
The host fixture in `userland/crates/bu-shadow/tests/account_commands.py`
takes the directory of standalone binaries and checks publication, lock
contention, and cleanup when the editor's parent is killed. `paired_edits.py`
in the same directory adds, deletes, and renames entries with vipw and vigr,
and ends them with a signal at each prompt and editor. The bu-shadow unit tests
kill a publication at each of its steps, and check that a change made after a
lost edit survives the undo.
Account tools and password changes append sanitized records to the 0640
authentication log, fsync it, and send the record to the root-only `/dev/kmsg`
audit sink. Records contain action and result fields, omitting passwords and hashes.

The users suite's accounts category exercises installed tool results, home
metadata and skeleton bytes, refusal without database changes, deletion with
live processes and with a foreign-owned home, supplementary groups, password
locks and expiry, group operations, two concurrent useradds, libc lock
interoperability, abrupt process exits at publication boundaries and recovery,
passwd library authorization and fresh hashes, libc identity output and audit records.
The password cases call the library in-process; malformed-line isolation parses
strings in memory. The blocked-process observation in `lock-serializes` does not
distinguish a record-lock wait from another kernel wait.
The suite uses disposable roots. Persistent acceptance separately creates an
account in a running install and verifies it after an install-persistent upgrade.

R240 acceptance at runtime commit `b5be44d5` is retained in boot
`20261021T154156Z-metal`: accounts 18/18, layout 5/5, kernel checks 54/54,
and reclamation within the unchanged 48-page allowance. The later admin
`su/setuid-set` case failed because its executable belongs to that milestone;
this record is accounts acceptance rather than a complete users-suite result.
Private boot records `20261021T160751Z-metal` and `20261021T161800Z-metal`
contain the account-created and preservation markers. The intervening install
reinstalled the same commit. The version change was the restoration to main
`2af2ebe7`, followed by `20261021T162738Z-metal`, which retained the account
and operator/key comparisons. Raw records remain in the private boot store.
