# Users: Unix users, permissions and the standard layout

Design, 2026-10-20, from main at 718994f6 and the ssh-doors lane (branch `metal-fix/ssh-doors`, in progress). The
`users` effort in `docs/efforts/path.json` carries out section 7, and its suite manifest is `docs/suites/users.json`.
The program this belongs to is [the server plan](../metal/server-plan.md).

**Operator decisions and rulings** (2026-10-20, ET; the server plan records the full list):

- **D5** (7:20 PM): "a normal Unix file system layout ... I log in, not as root, I log in as myself ... permissions
  built into the system and non-root users ... a first class implementation." Full kernel credentials, accounts,
  su and a sudo-style admin path, the FHS layout with owners and modes, and the operator's own account on the
  console and over SSH.
- **D4:** LAN only, keys only, an operator account for daily use, and root over SSH off once that account exists.
- **S7:** the private site file supplies the operator's account name, group and home (uid 1000, login shell `/bin/bsh`, S12).
  Examples below use `operator` as a placeholder, not a fixed account name.
- **S8** (7:45 PM): machine state that must survive upgrades (SSH host keys, accounts, shadow entries, admin policy)
  lives in `/.breenix-shared` on the system partition, outside the generation trees, and is reconciled into `/etc`
  at boot (section 4); generations keep shipping `/etc` defaults.
- **S9:** root gets its own password from a private site field (`ROOT_PASSWORD_HASH`, a hash kept out of the repository) for
  su and the console; root cannot log in over SSH. A broken `operator` account is recovered by a test-root boot, with no
  back door in the persistent install.
- **D6** (8:00 PM): the effort covers each target. x86-64 on the R240 leads, and ARM64 QEMU
  follows with its own persistent install (S10).

References: POSIX.1-2024 (XBD 4.5; XSH exec, setuid, kill, chmod, chown, utimensat, umask,
link, unlink, rename), FHS 3.0, the SHA-crypt specification, RFC 4252/4254, and the passwd(5), group(5) and
shadow(5) format descriptions. No other system's source is read.

## 1. What exists today, and the gaps

| Area | Today |
|---|---|
| Credentials | `ProcessCredentials` (`kernel/src/process/credentials.rs:19`) holds real, effective and saved uid and gid, plus a shared supplementary list. setuid, setgid, setreuid and setregid follow the saved-ID rules. Each commits to the thread group under one PM acquisition (`syscall/handlers.rs:3918`). setgroups is root-only. |
| Set-ID exec | S_ISUID, and S_ISGID with group execute, set the effective IDs; saved IDs follow; no identity is granted while the working directory is shared; AT_SECURE is reported. Both architectures check execute by class (`handlers.rs:2049`, `aarch64/syscall_entry.rs:1669`). |
| Access check | One class selection (`fs/permissions.rs:50`): owner, then group (effective or supplementary), then other, with no fall-through. Root bypasses read and write, and needs an x bit or a directory for execute. |
| Paths | Search is checked per component (`fs/namei.rs:531`) and on chdir (`fs.rs:3779`). The parent needs write and search for create, unlink, rename, link, mkdir, symlink and mknod (`fifo_policy.rs:13`). In a sticky directory, removal and rename replacement are limited to the file's owner, the directory's owner or root (`fs.rs:2019`). |
| Creation, chmod, chown | New files take the euid and the egid (or a set-GID parent's group), with `mode & ~umask`. chmod is owner or root; only root gives a file away; the owner may chgrp to a group they belong to; both clear set-ID bits on regular files (`syscall/metadata.rs:88`). |
| Signals | kill: root, or the sender's real or effective uid equals the target's real or saved uid. SIGCONT is allowed within the session (`syscall/signal.rs:295`). `may_renice` controls setpriority. |
| Other objects | SysV IPC, message queues, `/dev/shm`, FIFOs, ptys and AF_UNIX socket files check modes; device mknod is root-only. `/proc/kmsg` is root-only and `<pid>/exe` is checked (`procfs/mod.rs:1827`). ext2 stores 32-bit owners (`ext2/inode.rs:200`). |
| Suites | processes: 26 credential and set-ID cases; directories: 18 permission cases; signals: `kill-eperm`. |
| Login | login verifies sha512-crypt from `/etc/shadow` (staged 0600 by `scripts/metal/metal_root.py:182`), drops to the account and execs its shell. |
| SSH (ssh-doors, in progress) | `auth.rs` is publickey-only through an `Authorizer` trait, with Ed25519. The lane covers host keys in `/etc/ssh`, per-account `authorized_keys`, the sshd privilege drop, the `operator` account and the end of telnetd. |

**Kernel gaps:**
- **K1:** `Credentials::current` starts at euid 0 (`permissions.rs:16`), so a user thread whose process lookup
  fails is checked as root.
- **K2:** setgroups and umask change only the caller's row (`handlers.rs:4001`, `:4042`), not the thread group.
- **K3:** utimensat makes no owner or write check (`fs.rs:4563`).
- **K4:** a non-owner's write or truncate leaves S_ISUID and S_ISGID set.
- **K5:** there is no setresuid, getresuid, setresgid or getresgid, in the kernel or in libc.
- **K6:** there are no mount flags (nosuid, nodev, noexec) and no mount syscall; `/home` honours set-ID bits.
- **K7:** devfs has no owners or modes. stat reports 0666 for devices (`fs.rs:1256`), and open makes no class
  check, so a user can open `/dev/console`, the 6 VTs and `/dev/vcs*`, and read another session's screen.
- **K8:** TCP bind lacks the below-1024 rule that UDP has (`udp.rs:440`, `tcp.rs:189`). A user could take port 22
  while sshd is down.
- **K9:** I found no credential check on `/proc/<pid>/task/<tid>/kernel_output`, and `/proc/trace/*` is readable
  by any user.
- **K10:** there is no audited list of privileged operations. In the framebuffer, audio and GPU syscalls, only
  `graphics.rs` mentions euid (2 lines).
- **K11:** there was no ptrace when this was written; it has landed with the rule below ([ptrace](ptrace.md)).
- **K12:** `permits(&Ext2Inode)` and `ExecIdentity::of(&Ext2Inode)` tie the checks to ext2.

**Provenance and issues.** `credentials.rs:121` justifies a rule with a Linux kernel-internal name
(LSM_UNSAFE_SHARE). The rule should be argued from its hazard (a sharer can move the privileged program's
directory), and review should confirm the behaviour came from documentation. Issue #1089's list (parent checks,
sticky rename, exec class, chdir search) is largely present in the code above, but it is open without evidence;
the suite's `files` and `sticky` categories supply it.

**Userland and layout gaps:**
- login accepts only `root` (`login.rs:63`), loads no supplementary groups, leaves the terminal's owner and sets
  no umask.
- Images have 2 accounts, root and nobody (`create_ext2_disk.sh:233`), no `/etc/shadow` and no wheel, tty, adm or
  users group. There is no useradd, userdel, usermod, passwd, su or sudo; the `userland/` commands supply id,
  whoami, chown, chgrp, and chmod.
- `/tmp` is 0755 and not sticky (`create_ext2_disk.sh:264`). There is no `/root`, `/run`, `/var/tmp`, `/opt`,
  `/srv` or `/usr/sbin`, and test fixtures (`/test`, `/deep`) sit at the root.

**Persistent /etc is not machine state.** `persistent-install` keeps only `root` shared. It copies the new image's
other top-level directories, `etc` and `var` included, into each generation (`persistent_install.rs:13`,
`:198-205`). An upgrade therefore replaces accounts, password changes, SSH host keys and logs written on the box.
The ssh-doors brief assumes that generations keep `/etc`. Without a change, the host-key fingerprint changes at
each upgrade and strict host-key checking fails.

## 2. The kernel credential model

**Credentials.**
- Credentials stay per process. Privilege is a set of capabilities, which user ID 0 has in full until a program gives some
  up, and each check asks for one of them ([capabilities](capabilities.md)).
- A thread with no_new_privs, or root, may install [seccomp filters](seccomp.md) on its own system calls.
- setgroups and umask go through the same thread-group commit as setuid (K2). umask lives in the shared
  filesystem context, so it follows CLONE_FS like the working directory.
- Add setresuid, setresgid, getresuid and getresgid on the existing ABI numbers (K5); unprivileged, each new ID
  must be one of the current three, so su and sudo drop in one verifiable call.
- `Credentials::current` returns an error, not root, for a user thread without a process (K1). Kernel threads get
  explicit kernel credentials.
- NGROUPS_MAX is 65536.

**exec** keeps today's permission and set-ID rules and adds two: set-ID bits are ignored on a nosuid mount (and
under a [tracer](ptrace.md) without CAP_SYS_PTRACE) and under [no_new_privs](capabilities.md), and a set-ID exec with fd 0, 1 or 2 closed gets `/dev/null` there. AT_SECURE needs no loader
scrubbing because binaries are static.

**One check on neutral attributes.** `may(cred, attrs, want)` works on `{mode, uid, gid}` (K12), and the
operations below call it or the parent policy built on it:

| Operation | Rule |
|---|---|
| Path walk | Search on each directory component. |
| open | Read for O_RDONLY, write for O_WRONLY and O_TRUNC, both for O_RDWR. A new O_CREAT file needs write and search on the parent and takes its owner, group and umask as today. |
| mkdir, mknod, symlink, link | Write and search on the parent. Device mknod is root-only. Hard links to a file the caller neither owns nor can read and write are refused unless root (Breenix's documented /tmp hardening). |
| unlink, rmdir, rename | Write and search on each parent, plus the sticky rule. Moving a directory to a new parent needs write on the directory itself. |
| Symlinks in sticky world-writable directories | Followed only if the follower or the directory's owner owns the link; otherwise EACCES. |
| chmod, chown | As today. For what an O_PATH descriptor holds, a symbolic link included: fchownat, fchmodat2, and utimensat with an empty path and AT_EMPTY_PATH. fchown, fchmod, and futimens refuse one with EBADF. |
| write, truncate | A non-root caller's write or truncate clears S_ISUID and S_ISGID on a regular file (K4), and so does its shared writable mapping of one, when mmap or mprotect makes it. While stores through a mapping wait for writeback, exec of the file confers no identity. |
| utimensat, futimens | Both times UTIME_NOW: owner, write permission, or root. Explicit times: owner or root, else EPERM. Both UTIME_OMIT: no check (K3). |
| Mounts | The kernel's mount table carries `ro`, `nosuid`, `nodev` and `noexec`, shown in `/proc/mounts` and the `f_flag` of statvfs and of fstatvfs, which reports the mount the descriptor was opened through (K6). `/home` is nosuid,nodev. |
| kill, priority, affinity | kill as today. Raising priority, real-time policies and changing another user's affinity need root. |
| ptrace (K11) | The tracer's real uid and gid must equal each of the target's uids and gids, and the target must not have gained an identity at exec. Otherwise CAP_SYS_PTRACE. One function decides (`ProcessManager::may_access`, [ptrace](ptrace.md)). |
| /proc | Pid directories stay listable. `exe`, `kernel_output` and any later `fd`, `environ` or `mem` use the ptrace-read rule (K9). `kmsg` and `trace/*` are root-only. Owners shown are the process's euid and egid. |
| devfs | Real owners and modes, checked at open (K7). `null`, `zero`, `full` (device names in `kernel/src/fs/devfs/mod.rs`<!-- claim-lint:ok: kernel/src/fs/devfs/mod.rs -->), `tty` and `ptmx` 0666; `console` 0600 root; `tty1`–`tty6` 0620 root:tty, given to the user at login and returned at logout, when getty also revokes the terminal from the descriptors still open on it (vhangup); `tty0` 0600 root:tty at all times; `vcs*` 0600 root; `rtc0` 0444; `seat0`, the console seat, 0600 root:root at boot, given to an account only by root (its `SEAT_ASSIGN` ioctl, or chown and chmod). chmod, chown, and utimensat work on each device and terminal, by path and by descriptor, and hold until the next start or until the device goes; the folders and links of /dev refuse them (EOPNOTSUPP). An ext2 device inode opens its device by its own owner and mode on a mount without `nodev`, and is refused (EACCES) on a `nodev` mount such as `/home`. Making one is device mknod, which only root may do, so an account cannot mint a device (ruling S13). |
| fd passing | SCM_RIGHTS moves an open description with its access mode and no recheck, as POSIX intends. |
| Privileged operations | One list in `kernel/src/process/privilege.rs`: clock_settime, sethostname, chroot, setns, the namespace flags of unshare and clone, pivot_root ([namespaces.md](namespaces.md)), raising hard rlimits, TCP and UDP ports below 1024 (K8), device mknod, framebuffer, audio and GPU calls outside the session's devices (the display take-over, the first mode set, the compositor claim, the input event reader, sound, the [raw HID devices](../devices/hidraw.md), and the [USB readers for smart cards](../devices/usb.md) admit root and the owner of `/dev/seat0`; when root assigns the seat again, the compositor claim and the display ownership of a process that is not root end in that step, each input reader opened before the assignment reads end of file, each `/dev/sound` opened before it falls silent, and each `/dev/hidraw` and `/dev/bus/usb` node opened before it fails with ENODEV; ARM64 window authority follows `docs/gui/breengel.md` section 17.4: LIST is filtered by the owner's effective uid except for root and the compositor; event writing and geometry remain compositor-only, with owner-mediated resizing under B41/B46; x86-64 keeps the v1 framebuffer path under B42), revoking a terminal (vhangup), taking one from another session (TIOCSCTTY), reboot, and the trace controls. Refusals are EPERM, or EACCES for ports. |

**Storage.** The `fs-interface` exposes `InodeAttrs { mode, uid, gid, nlink, times }`, and the checks stay in the VFS.
BreenFS, tmpfs, and the ext2 family, where the volume has the `ext_attr` feature, also keep extended attributes, and in
two of them the lists of acl(5). One set of rules (`vfs::acl`) decides what a list does to a mode, what a new file
takes from its directory's default list, and who may change one.

## 3. Accounts

**Formats.**
- `/etc/passwd` (0644 root:root): `name:x:uid:gid:gecos:home:shell`
- `/etc/group` (0644 root:root): `name:x:gid:members`
- `/etc/shadow` (0600 root:root): `name:hash:lastchg:min:max:warn:inactive:expire:`

Rules:
- Parsing is strict, and a malformed line disables only that account.
- New hashes are yescrypt (`$y$`) at cost 5, as on Debian; sha512-crypt (`$6$`) ones stay valid.
- A leading `!` locks the password but leaves key login. `*` means no password. A past `expire` refuses each login
  method. An empty hash is refused.
- Names match `[a-z_][a-z0-9_-]{0,31}`. System IDs are 0–999 and users start at 1000.

**One library.** `libs/libbreenix/src/accounts` parses and writes these files for login, sshd, su, sudo, passwd
and the tools, and libc's getpw* and getgr* move onto it.

A change follows these steps:
1. Lock `/etc/.pwd.lock` (0600) with fcntl; libc's `lckpwdf` uses the same lock.
2. Write `/etc/<file>+` with the final owner and mode, then fsync it.
3. Rename it over the old file, then fsync `/etc`.

shadow is written before passwd under the same lock. A crash leaves each file old or new, and a passwd entry
without a shadow line cannot log in.

**Tools.** Ours, in Rust. `userland/` has id, whoami, chown, chgrp, chmod, and groups.

| Tool | Path, mode | Behaviour |
|---|---|---|
| `chage -l` | `/usr/bin`, 0755 | Listing live aging data requires root even for the caller's own account. The binary has no set-ID privilege and shadow is mode 0600. |
| `useradd [-u] [-g] [-G] [-s] [-d] [-m] name` | `/usr/sbin`, 0755 | Root only. Regular useradd and groupadd allocate above the highest ID in the configured range (minimum 1000 by default). New users get a same-named group and a locked hash; `-m` makes the home 0700 from `/etc/skel`. |
| `userdel [-r]`, `usermod [-G -a -s -L -U -e]`, `groupadd`, `groupdel` | `/usr/sbin`, 0755 | userdel refuses while the user has processes, and `-r` removes only a home the user owns. |
| `chsh`, `chfn` | `/usr/bin`, 4755 root | Authenticate the caller and restrict changes to their own profile unless root. |
| `gpasswd` | `/usr/bin`, 4755 root | Root assigns administrators. Group administrators manage individual members and the group password. |
| `newgrp` | `/usr/bin`, 4755 root | Check membership or the group password and drop all root IDs before exec. `sg` is an unprivileged front end. |
| `chpasswd`, `vipw`, `vigr`, `adduser`, `addgroup`, `deluser`, `delgroup` | `/usr/sbin`, 0755 | Only root may administer the live database. |
| `expiry [-c|-f]` | `/usr/bin`, 4755 root | Check only the real caller’s shadow record. A forced change requires the current password for non-root callers. Reject offline roots when elevated. |
| `passwd [name]` | `/usr/bin`, 4755 root | Your own password after the old one; root may set anyone's. At least 8 characters. |
| `runuser`, `sulogin`, `agetty` | `/sbin`, 0755 | Root only, with no set-ID bit. [Logins](login.md) describes them. |
| `vlock` | `/usr/bin`, 0755 | su checks the password of a caller other than root. |
| `su [-] [name]` | `/bin`, 4755 root | The target's password unless the caller is root. `-` gives a login environment. |
| `crontab [-u user]` | `/usr/bin`, 4755 root | Only root can select an account. Access the private root spool with privilege. Read files, validate tables, and run editors as the caller. |
| `sudo [options] [cmd]` | `/usr/bin`, 4755 root | The policy below. |
| `bprefs-helper OPERATION` | `/usr/libexec/breenix`, 4755 root | Preferences' account, network, and date and time changes, from a fixed list of operations (`password`, `set-password`, `add-user`, `remove-user`, `set-admin`, `interface`, `dns`, `hostname`, `zone`, `network-time`, `time`, `hours`, and `appearance`), with the operands and the caller's own password on standard input. Changing your own password is open to each account; the other twelve operations need wheel, and `hours` and `appearance`, how the desktop writes times and looks, need no password. The caller's password is checked under su's rules, and the helper runs useradd, userdel, usermod, gpasswd, chpasswd, ifdown, ifup, hostname, svc, and date with an argument vector and a cleared environment. It changes only accounts with uids 1000 to 65533, and refuses to remove the caller, or to remove or demote the last wheel member. The network operations write `/etc/network/interfaces`, `/etc/resolv.conf`, or `/etc/hostname` from checked values (see "Network settings" below), and the date and time operations `/etc/localtime`, `/etc/breenix/network-time`, or `/etc/breenix/sntp-servers` (see "Date and time settings" below). [bprefs-helper(8)](../../userspace/commands/man/man8/bprefs-helper.8). |
| `write user [tty]` | `/usr/bin`, 2755 root:tty | Send a message to a login terminal that permits messages. |
| `wall [-n] [message or file]` | `/usr/bin`, 2755 root:tty | Broadcast to writable login terminals. A non-root caller cannot read a file using the installed tty privilege. |

**sudo.** `sudo`, `visudo`, and the policy follow sudo(8), visudo(8), and sudoers(5). The man pages list the
supported options and the part of the grammar that is an error here, such as aliases and host names.

- **Policy files** `/etc/sudoers` and what it includes. Each file and include directory must belong to root:root and
  must not be writable by the group or by others. One error in any of them refuses each caller. <!-- claim-lint:ok: userland/sudo/tests/policy.py test_unsafe_policies_refuse_everyone -->
- **Rules** The last matching rule decides. The shipped rules are `root ALL=(ALL:ALL) ALL` and
  `%wheel ALL=(root) NOPASSWD: ALL`. An earlier `/etc/sudo.policy` is translated once
  ([layout](layout.md)). <!-- claim-lint:ok: the rules as scripts/install-layout.sh ships them. -->
- **Authentication:** sudo validates the non-root caller's account even with `NOPASSWD` or a cached password
  authentication. When required, the caller's own password authentication is cached for `timestamp_timeout` minutes
  (5) under `/run/sudo/ts/<uid>/` for that session and terminal. `-n` does not prompt.
- **Execution:** the command resolves to an absolute path before the policy check and runs as that path with its
  arguments as an argument vector. `-i` and `-s` run a shell, and the policy judges that shell with its arguments.
  The environment is reset: PATH is `secure_path`, HOME, USER, LOGNAME, MAIL, and SHELL are the target's, and
  SUDO_USER and the other SUDO_ names describe the caller. The umask is the caller's with 022 added, unless
  `/etc/login.defs` names a `UMASK`.

**Logging.** su, sudo, login, logout and account and password changes each append
`<ISO time> <program>[pid] user= target= tty= result=<ok|refused:reason> cmd=` to `/var/log/auth.log` (0640
root:adm, O_APPEND, fsync) and to `/dev/kmsg`. No password or hash is written.

**Identity, PAM-free.** login, su, sudo and sshd share `accounts::session::become(account, tty)`:
1. Validate the account: a shadow line, not expired, a shell listed in `/etc/shells`.
2. Give the user the tty at 0620.
3. initgroups, setresgid, setresuid.
4. For a non-root target (uid != 0), confirm `setuid(0)` fails. For a root target, skip this no-regain-root
   assertion: su and sudo have intentionally become root, so `setuid(0)` succeeds.
5. Set the umask from `/etc/login.defs`.
6. Install a clean environment and chdir to the home.
7. Exec the login shell.

`/etc/login.defs` also holds `ROOT_LOGIN no` and `FAIL_DELAY 2`. `ROOT_LOGIN` governs remote logins only (ruling
S14): login refuses uid 0 on a pseudo-terminal line unless it says `yes`, root logs in on the local console and
virtual terminals with its own password (S9), and sshd refuses uid 0 whatever it says (D4).
`CHFN_RESTRICT rwh`, Debian's value, lets users change their own room and phone numbers with chfn, and not their names.

On the ssh-doors base, sshd's `Authorizer` resolves accounts through the library. It reads `~/.ssh/authorized_keys`
only when the file, `~/.ssh` and the home are owned by the account and not group- or world-writable, calls
`become`, and gives the user the PTY. The users effort adds the library and `ROOT_LOGIN` to that lane's work.

**Network settings.** Preferences' Network pane shows each interface's IPv4 addresses (`ip -j -4 addr`), the
default route (`ip -j -4 route`), the boot's configuration and the kernel DHCP client's state (`/proc/net/pnp` and
`/proc/breenix/dhcp`), the name servers in `/etc/resolv.conf`, and the host name. It reads the state again each
second while the DHCP client is working toward a lease. An administrator's change goes through bprefs-helper:
- `interface IFACE dhcp|static ADDRESS NETMASK GATEWAY` replaces that interface's `inet` stanza in
  `/etc/network/interfaces`, marks it `auto`, and keeps the other lines (claim-lint:ok:
  tests/bprefs_netconf.rs). Then it runs `ifdown --force IFACE`, ends the interface's DHCP client, and runs
  `ifup IFACE` for a static address, or ifup alone for DHCP. An interface that ifup has on record as configured gets `ifup --state-dir` with an empty
  record, because `ifup --force` answers 0 there also when a command failed. When ifup fails, the file gets back
  what it held. The interface must be
  listed in `/proc/net/dev` and must not be `lo`. A static address must be unicast and not its network's network or broadcast address. The gateway, when given, must be on the address's
  network. Choosing DHCP asks the kernel's client to renew without taking the interface down. Where the kernel
  has no client for IPv4 (an address fixed at boot, as on ARM64 QEMU), `/proc/breenix/dhcp` says `client: no` among
  that interface's lines, and the helper refuses before it changes the file or runs ifup.
- `dns` replaces the `nameserver` lines of `/etc/resolv.conf` with up to three addresses and keeps the other lines.
- `hostname` writes `/etc/hostname` and runs `hostname NAME`. The name is at most 64 bytes of dot-separated labels
  of letters, digits, and hyphens.

Each file is published by a scratch file beside it, fsync, rename, and an fsync of its directory. On every boot,
after `/etc` is reconciled and before the services start, init runs `hostname -b -F /etc/hostname` when that file
exists and `ifup -a --no-loopback` when `/etc/network/interfaces` exists, and prints one
`[init] network settings:` line for each. Before ifup it ends the DHCP client of each port that the file marks
`auto` and gives a static address, since a lease would stand beside that address. Without those files the kernel's own boot configuration stands.
`init network-settings` runs the same step as a child. <!-- claim-lint:ok: userspace/programs/src/init_network.rs and the gui-apps preferences/network-settings case. -->

**Date and time settings.** Preferences' Date & Time pane shows the date, the time, and the zone's short name that
`date` gives in the zone the desktop shows, that zone (the one `/etc/localtime` links to, or without that
file the one in `/etc/desktop-zone`: `docs/gui/breengel.md` section 9.4), whether network time is on, the
servers `/etc/breenix/sntp-servers` lists, the `ntp` service's state from `/run/breenix/services`, and the time client's
last synchronization from `/run/breenix/ntp-state`. It reads them again each second while it shows. An
administrator's change goes through bprefs-helper:
- `zone NAME` points `/etc/localtime` at `/usr/share/zoneinfo/NAME` with a link published by rename. The name is
  letters, digits, and `_-+./`, its parts neither empty nor starting with a dot, and the file it names must stay
  inside the zone directory and begin with `TZif`. Two zones need no compiled file: `UTC`, and `America/New_York`,
  the US Eastern time an image's `/etc/desktop-zone` holds. For `UTC`, and for `America/New_York` where the
  directory lacks it, the helper writes the zone's `TZ` value to `/etc/desktop-zone` and removes `/etc/localtime`.
  The sheet lists those two and the compiled zones, starting at the present one. An image and
  `bdev sync-userland` install the zones of the IANA database (`scripts/time-zones.sh`).
- `network-time on SERVERS` replaces the server lines of `/etc/breenix/sntp-servers` with up to four host names or
  addresses (an empty list leaves the servers DHCP gives) and keeps the comments, writes `on` to `/etc/breenix/network-time`,
  and runs `svc restart ntp`. `network-time off` writes `off` and runs `svc stop ntp`. When svc fails, both files
  get back what they held, but not when a later request came instead: that one decides. ntp_client reads the flag when it starts and, when it says `off`, exits 0 without
  synchronizing, so the service stays down across boots.
- `time YYYY-MM-DD HH:MM:SS`, or the time with AM or PM after it, runs `date -s` with the local time in the zone shown, between 2000 and 2099.
  ntp_client notices by itself that somebody set the clock, by its distance from the time since the start of the system, and
  then steps it back at the next synchronization rather than slewing. The helper
  refuses it while network time is on. `date -s` sets the system clock only, so a manual time lasts until the next
  boot, and the pane and its sheet say so. <!-- claim-lint:ok: tests/bprefs_timeconf.rs, tests/bprefs_helper_request.rs, and the gui-apps preferences datetime cases. -->
- `hours 12|24` writes `clock.24-hour` in `/etc/bwm.conf` and keeps the other lines. It is the switch on the pane, and
  sets how the whole desktop and the login screen write times. It takes no password, but the caller must be an
  administrator.
- `appearance light|dark` writes `appearance` there in the same way. bwm and each open window follow it as
  [breengel.md](../gui/breengel.md) says.

## 4. The standard filesystem layout

| Path | Owner, mode | Contents |
|---|---|---|
| `/bin` | root 0755 | The commands of userland/, sh and ash (psh), bsh, getty, login, su |
| `/sbin` | root 0755 | init, persistent-install; `suite-<id>` on test roots, since the manifests name that path |
| `/usr/bin` | root 0755 | Other Breenix commands: ssh, bterm, bwm, passwd, sudo, later cc, as, ld, make |
| `/usr/sbin` | root 0755 | sshd, blogd, ntp_client, the account tools |
| `/usr/lib`, `/usr/include` | root 0755 | SDK `libc.a`, linker script, headers (the toolchain effort), and compiled locales in `locale/` |
| `/usr/libexec/breenix` | root 0755 | Test binaries (from `/usr/local/test/bin`) and the `/test` and `/deep` fixtures; `/usr/local` is left to the administrator |
| `/usr/share` | root 0755 | fonts, `factory/etc`, doc, `zoneinfo`, and Wonderland's text orders |
| `/etc` | root 0755 | `default/locale`, `shadow` 0600, `sudoers` 0440, `sudoers.d/` 0750, `ssh/` with `sshd_config` and host keys 0600, `skel/`, `shells`, `login.defs` |
| `/root` | root 0700 | |
| `/home`, `/home/<user>` | root 0755; user:user 0700 | Mounted nosuid,nodev |
| `/tmp`, `/var/tmp` | root 1777 | `/tmp` is emptied at boot |
| `/var/log` | root 0755 | `auth.log`, `kernel.log`, and `syslog` 0640 root:adm |
| `/var/log/journal` | root:adm 0750 | syslogd's journal for `journalctl`, files 0640 root:adm |
| `/var/lib`, `/var/spool`, `/var/cache` | root 0755 | Service state |
| `/var/spool/cron/crontabs` | root 0700 | Personal tables are root-owned, mode 0600, and published by rename. |
| `/var/spool/cron/atjobs` | root:daemon 1770 | The jobs of `at` and `batch`. Each file belongs to whose job it is. |
| `/var/spool/mqueue-client` | root:mail 2770 | The letters that `sendmail` could not send at once. `/etc/cron.d/sendmail` tries them again every ten minutes. |
| `/run` | root 0755 | Emptied by init before services start |
| `/opt`, `/srv` | root 0755 | Empty |
| `/dev`, `/proc` | virtual | As in section 2 |

System groups: root 0, adm 4, tty 5, wheel 10, users 100, nogroup 65534. Placement becomes one table, used by
`create_ext2_disk.sh` (replacing its name matching) and by the installer. A host test compares a built image with
the table.

**The persistent install: shared machine state.**

1. **The generation holds the OS.** `/bin`, `/sbin` and `/usr` (with `usr/share/factory/etc`) and mount points.
   Its completion record becomes `BREENIX-USERLAND 2` and names the shared directories.
2. **Shared state.** `/.breenix-shared/{etc,var,opt,srv,tmp,run}` on the system partition, beside the existing
   shared `/root`. It is not at the partition root, which a legacy flat slot still uses. The generation namespace
   (`ext2/generation.rs`) already binds `etc` and the shared root; for v2 it binds each listed name. `/home` stays
   on the home partition.
3. **The first v2 install** seeds `/.breenix-shared/etc` and `var` from the current generation, so the ssh-doors
   host keys and the accounts carry over. The install intent gains `previous-userland <id>` from the manager's
   CURRENT slot, because the installer cannot otherwise tell which tree is current. Later installs leave the
   shared tree alone.
4. **`etc-reconcile`.** init runs it at boot, before services. `/etc/.breenix-factory` records which generation's
   factory files `/etc` holds and each file's SHA-256. When the selected generation differs, then for each
   factory file:
   - missing in `/etc`: install it;
   - unmodified (hash matches the record): replace it;
   - modified locally: keep it, write `<file>.factory` beside it and log it;
   - factory-provided and gone from the new set: leave it.

   passwd, group, shadow, `ssh/*`, `sudoers`, `sudoers.d`, and `login.defs` are machine-owned: created only when absent,
   with required system accounts added through the library and existing lines left unchanged.
5. **Upgrade and rollback.** Reconciliation works in both directions. A rollback restores the old generation's
   unmodified factory files and keeps current accounts and passwords, so an old password does not come back.
   Rolling back to a v1 generation selects its frozen `/etc` without shared binds and boots as it does today;
   newer data waits in `/.breenix-shared` and `/home`. The installer's host fault-injection tests extend to
   seeding and to reconciliation interrupted at each operation.

**The ssh-doors bridge.** Until step 2 lands, an upgrade replaces `/etc/ssh`. Land ssh-doors as planned with this
stated in its PR, and finish the layout milestone before any upgrade that relies on a pinned host key.

## 5. The operator account

Example only: `operator:x:1000:1000:Operator:/home/operator:/bin/bsh` (S12), group `operator` 1000, a member of `wheel` (S7). Actual account values come from the private site file.

**Staging.**
- `install-persistent` writes the account into `/.breenix-shared/etc` from site fields: `OPERATOR_USER`,
  `OPERATOR_UID`, `OPERATOR_PASSWORD_HASH` (sha512-crypt at `rounds=100000`, computed on the boot host with the
  same helper that hashes `CONSOLE_PASSWORD`) and `OPERATOR_SSH_PUBLIC_KEY`, with optional additional keys in
  `OPERATOR_SSH_PUBLIC_KEY_2`, `_3`, and further positive numbered fields, one quoted public key per line.
  The installer validates every key and refuses a file that lacks
  any of them, a uid outside 1000–60000, or a value that is not a SHA-512-crypt hash. <!-- claim-lint:ok: scripts/metal/metal_root.py operator_account and operator_keys validate the required fields and numbered key fields. -->
- An account the store already holds keeps its line: its uid and gid must already be the site's (otherwise the
  install is refused before it writes anything), its comment and home stay, and only the login shell becomes
  `/bin/bsh` (S12). Its own group keeps its members, and `wheel` gains the account beside its other members.
- The site's hash replaces only the `!` an earlier install locked the password with, or fills a missing shadow
  line; a password set on the machine since is kept.
- Root keeps the password the first install staged from the console password (S9's private site field), which
  `su -` and the console use.
- The home partition is not mounted during the install, so the installer leaves a root-only
  `/.breenix-shared/var/lib/accounts/pending/operator`. The first persistent boot's reconcile creates `/home/operator` (0700)
  and `~/.ssh/authorized_keys` (0600) from it, or adds each missing key to an existing file whose other
  lines stay as they are, then deletes it.

**Logging in.**
- **Console:** getty and login as `operator` with its password; root logs in there with its own password (S9, S14).
- **SSH:** port 22, keys only, as `operator`. Root has no SSH login (D4): `/etc/ssh/sshd_config` says no to
  passwords and to root, and no install gives root an `authorized_keys` (the installer leaves a test image's
  `/root/.ssh` behind). The
  `operator` category's `root-ssh-refused` checks both on the persistent install.
- **Root** is available through the stock wheel `sudo` rule or `su -` with root's password.
- **Recovery:** a test-root boot through metal-run runs as root on the RAM disk and can repair
  `/.breenix-shared`.

The `console-login` challenge runs on the persistent install in the `operator` category's `console-challenge` case.
The operator logs in on the SOL console with its password, computes the answer, and reads the root-only screen check
through its passwordless wheel `sudo`. Because that rule does not prompt (#3196), the prompt path runs as a non-wheel
account that the runner gives a `<name> ALL=(root) ALL` rule and removes afterwards. That account logs in after a
refused wrong password, computes the answer, reads the screen check through `sudo` with its own password, and logs
out to a new prompt. Console-mode test-root
boots have no operator account and keep the wheel fixture `uw` ([logins and administration](login.md)). <!-- claim-lint:ok: tests/server_operator_sudo_test.py covers the rule and its removal. --> The ARM64
desktop still runs as root; a graphical login is later main-path work.

## 6. The `users` suite

`docs/suites/users.json`, `/sbin/suite-users`, running as PID 1 on the test root.
- **Fixtures:** only the tests' disk (`scripts/test_image.py`) gets `ua` 2001, `ub` 2002, `uw` 2003 (in wheel) and group `ug` 2100 (member
  `ua`), with locked passwords; the persistent install leaves them out. The login and admin cases make their own
  accounts through the library with passwords set at run time, and R240 console boots stage the private console
  password for `uw` ([logins and administration](login.md)). No password or hash is committed. The image records
  each fixture-created account record verbatim in `/etc/breenix/test-fixtures`, and the persistent install leaves
  out exactly those records, not an account matched by its name.
- **Cases:** each forks a child that becomes a fixture account through `become`, performs the operation and
  reports through a pipe.
- **Targets:** ARM64 QEMU for iteration (S2); acceptance is `metal-run boot --suite users --milestone users/<milestone-id>` on the R240. The `ssh`
  category's acceptance on the R240 is the boot host's OpenSSH (strict host key, the operator's key, root refused),
  answered by `scripts/metal/users-hostssh` beside the boot; cases with sshd and ssh over loopback run beside it on each
  target (ruling S14). The catch-up gives the VMs their host client.

| Category | Representative cases |
|---|---|
| `credentials` | `ids-after-drop`, `no-regain-root`, `saved-toggle`, `setres-rules`, `setgroups-user-eperm`, `threads-share-groups` (K2), `orphan-thread-not-root` (K1, forcing hook) |
| `files` | `other-0600-read-eacces`, `other-0600-write-eacces`, `group-0640-member`, `group-0640-nonmember`, `supplementary-access`, `root-exec-needs-x`, `search-denied`, `create-owner`, `sgid-dir-group`, `chmod-not-owner-eperm`, `chown-giveaway-eperm`, `chgrp-nonmember-eperm`, `write-clears-setid`, `utimes-explicit-nonowner-eperm` |
| `sticky` | `tmp-1777`, `unlink-other-eperm`, `rename-other-eperm`, `replace-other-eperm`, `dir-owner-may-remove`, `symlink-follow-refused`, `hardlink-other-refused` |
| `setid-exec` | `setuid-euid` (euid = owner, uid unchanged), `setuid-saved`, `setgid-egid`, `setgid-no-gx-ignored`, `nosuid-home-ignored`, `shared-fs-no-gain`, `at-secure`, `closed-stdio-opened` |
| `signals` | `kill-other-eperm`, `kill-probe-eperm`, `kill-setuid-child`, `root-kills-any`, `renice-other-eperm` |
| `proc-dev` | `proc-exe-other-eacces`, `kernel-output-other-eacces`, `kmsg-user-eacces`, `trace-user-eacces`, `vcs-user-eacces`, `tcp-low-port-eacces` |
| `umask` | `umask-file`, `umask-dir`, `umask-fork`, `umask-threads` |
| `layout` | `fhs-paths` (each table row's owner and mode), `shadow-0600`, `sudo-policy-0440`, `setuid-set` (no set-ID inode outside the design table), `run-cleared` |
| `accounts` | `useradd-entries`, `useradd-home-0700`, `useradd-duplicate-refused`, `userdel-removes`, `usermod-groups`, `lock-serializes` (two concurrent useradds keep both), `interrupted-write-intact`, `passwd-own`, `passwd-other-refused`, `id-output` |
| `su` | `setuid-set` (su, passwd, chsh, chfn, newgrp, gpasswd, sudo, crontab, and bprefs-helper set-user-ID root, plus wall and write set-group-ID tty, at, atq, atrm, and batch set-group-ID daemon, and sendmail set-group-ID mail), `su-wrong-password-refused`, `su-root-ok`, `su-nonwheel-ok`, `su-dash-env`, `su-logged` |
| `sudo` | `sudo-wheel-ok`, `sudo-nonwheel-refused`, `sudo-wrong-password`, `sudo-env-reset`, `sudo-bad-policy-mode-refused`, `sudo-last-match` (two overlapping rules, each order), `sudo-argv-no-shell`, `sudo-logged` |
| `login` | `login-user` (IDs, groups, HOME, cwd, shell), `login-root-refused`, `login-locked-refused`, `login-expired-refused`, `login-tty-owned`, `login-umask`, `logout-tty-restored`, `logout-revokes-terminal` |
| `ssh` | `openssh-operator`, `openssh-root-refused` (the boot host's OpenSSH on the R240), `ssh-identity`, `ssh-root-refused`, `ssh-groups`, `ssh-pty-owner`, `ssh-bad-key-mode-refused` |
| `operator` | Host-run against the persistent install (`scripts/metal/server-suite`): `account`, `ssh-id`, `sudo-n-refused`, `sudo-password-root`, `root-ssh-refused`, `console-challenge` |

The failure delays are fixed waits, not timing assertions. The suite is still `timingSensitive`, because each case
forks and some start threads, which the suite manifests classify as concurrency (`tests/suite_manifests.rs`).

## 7. The `users` effort

In `docs/efforts/path.json` after `server`, with targets ARM64 QEMU and x86-metal (D6). Lanes
iterate on ARM64 QEMU and are accepted on the R240. Each R240 item
below is one metal-run sequence at the lane's final head, selecting that row's milestone with `--milestone users/<milestone-id>`. The `users` suite has no cases yet: each category's cases
arrive with the lane that implements it.

| # | Milestone | Measure | On the R240 |
|---|---|---|---|
| 1 | `kernel-checks`: K1–K12 and evidence for #1089 | suite `users`: `credentials`, `files`, `sticky`, `setid-exec`, `signals`, `proc-dev`, `umask` | A users suite boot on the test root. |
| 2 | `layout`: the FHS table, shared state, `etc-reconcile` | suite `users`: `layout` | A v2 install, a rollback to the v1 slot and a return. The host-key fingerprint and the `/root` and `/home` sentinels are unchanged, and a local `/etc` edit survives with its `.factory` sibling. |
| 3 | `accounts`: the library, the write protocol, the tools | suite `users`: `accounts` | A suite boot. Then `useradd` in a persistent session, an upgrade, and the account still present. |
| 4 | `login`: `become`, any-account login, sshd on the library, tty owners, `ROOT_LOGIN` | suite `users`: `login`, `ssh` | Console login as a fixture user on the test root. |
| 5 | `admin`: su, sudo, policy, auth.log | suite `users`: `su`, `sudo` | A suite boot, with the auth.log lines in the serial capture. |
| 6 | `operator-login`: operator from the site, root login off | suite `users`: `operator` (host-driven, from the boot host's OpenSSH and the console challenge) | `install-persistent`, then OpenSSH from the boot host with strict host-key checking. `id` shows `uid=1000(operator) gid=1000(operator) groups=1000(operator),10(wheel)`; the operator's `sudo -n id -u` prints 0 under the wheel rule; for a non-wheel account with a password rule, `sudo -n true` is refused and `sudo id` with its password shows uid 0; SSH as root is refused; the console challenge passes for both accounts. |

Milestone 6 is measured by a suite category because main-path efforts resolve `bootPath` measures against
`docs/boot-path.json`, the ARM testing-kernel gate, which has no persistent modes; the persistent boot stages stay
in `docs/metal/boot-path.json` for the metal stream.

**Ordering.**
- **server:**
  - `ssh-keys` (the ssh-doors lane) goes first.
  - This effort replaces the server effort's own `users` milestone.
  - Milestones 1 and 2 can start now, alongside ssh-doors, since they touch the kernel, the image builders and the
    installer rather than sshd.
  - Milestone 2 precedes `services` and `logs`, which need shared `/var` and `/run`.
  - Milestone 6 precedes `resting-state` (S25 retires the 24-hour session) (D4: daily non-root login, root SSH off).
- **toolchain:** `deliver` uploads into `/home/operator` as operator, after milestone 4. `sdk-on-box` installs into
  `/usr/include` and `/usr/lib`, after milestone 2.
- **filesystem:**
  - `fs-interface` follows milestone 1's K12, so the trait carries `InodeAttrs`.
  - The CoW migration carries `/.breenix-shared`, and its manifest already compares owners and modes.
  - The `users` suite joins files-io and directories on the new root.

Roughly 10,000–14,500 lines: kernel 2,500–4,000, accounts and tools 3,000–4,500, layout and installer 1,500–2,500,
suite 2,500–3,500. Milestones 1 and 3 touch disjoint code and can run as parallel lanes; 4 needs 3, and 5 needs 4.
