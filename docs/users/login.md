# Logins and administration

The login and admin milestones implement section 3 of [the users design](design.md) from "Identity, PAM-free"
onward: any account logs in on the console and over SSH through the accounts library, terminals change owner for
a session and are revoked from the last session's descriptors at logout, `ROOT_LOGIN` governs root's remote logins,
and su, sudo and passwd are the set-user-ID administration path, with each attempt recorded in the authentication log.

## One session path

`libbreenix::accounts::session` holds the steps login, su, sudo and sshd share:

1. `validate`: a strict passwd entry (the accounts library's parser), a shadow line, no expired account
   (`expire` before today), and a login shell listed in `/etc/shells`. A password method also needs a
   hash that [the commands can check](layout.md) and that has not aged out; `!` locks only the password, `*` and an empty hash do not match.
2. `grant_terminal`: the session's terminal becomes the account's, group tty (5), mode 0620. The system console
   (`/dev/console`) stays root's 0600.
3. `take_identity`: supplementary groups, then setresgid, then setresuid, each read back. For a target other
   than root, `setuid(0)` must then fail.
4. The umask from `/etc/login.defs` (`UMASK`, default 022). In sessions of login and su, an account with a group
   of its own gives that group its own bits, so 022 becomes 002 (`USERGROUPS_ENAB`, on by default). The shipped
   file names no `UMASK`, so su and sudo keep a stricter one that their caller had, as on Debian.
5. `exec_shell`: a clean environment (HOME, USER, LOGNAME, SHELL, PATH, a printable TERM), the home (or `/`
   with a message when it is unavailable), and the shell as a login shell (`argv[0]` is `-` and its name).

`/etc/login.defs` is read strictly: a malformed value keeps the secure default. `ROOT_LOGIN` governs remote
logins only (ruling S14), and only where [/etc/pam.d](#the-rules-in-etcpamd) is missing: root logs in with its own password (S9) on the local console and the virtual terminals
whatever it says, and on any other line (a pseudo-terminal) login accepts uid 0 only under `ROOT_LOGIN yes`. The
shipped file says `ROOT_LOGIN no`, so root logs in on the console only. sshd goes by `PermitRootLogin` in
`/etc/ssh/sshd_config`, and the shipped file says `no` (D4). `FAIL_DELAY` (default 2 seconds) is a
fixed wait after each refused authentication, whatever the reason.

`login` and `su` use the cost stored in the account's hash. When the account
is missing or locked, they perform a decoy calculation with yescrypt at its
usual cost, which is that of a new password. An older SHA-512-crypt hash can
take a different time to check than the decoy. Renewing an expired password writes a
fresh salt and uses the current default. The shadow file stays root-owned
at mode 0600.

## Programs

| Program | Behaviour |
|---|---|
| `agetty LINE [BAUD] [TERM]`, `getty [LINE]` | Serves the console, a virtual terminal or a pseudo-terminal line. Before the prompt it returns a line that the previous session left owned by an account to root (0620, group tty) and records the logout, so that account cannot open the line again; then it revokes the line from the descriptors still open on it (`vhangup`) and opens it again, so a process left from the previous session cannot read the next login's input or write to its screen. |
| `/bin/login [-p] [-h HOST] [[-f] NAME]` | Root only. Reads the password with echo off, validates the account, refuses root on a line that `/etc/securetty` does not name, such as a pseudo-terminal, prints `Login incorrect` after the failure delay for each refusal, and records the attempt with its reason. A session then follows the steps above. The kernel's console input-provenance report runs on the console and the virtual terminals only. |
| `/bin/su [-] [-c command] [name]` | 4755 root. A command from `-c` runs in a new session, so it cannot push input into the caller's terminal. The target is root unless named. A caller other than root types the target's password on `/dev/tty`, whatever groups the caller is in. `-` gives the target's login environment, umask and home; without it the caller's environment and directory stay, with HOME, SHELL, USER, and LOGNAME set to the target's and PATH reset for root. |
| `/sbin/runuser [-u user] [command]` | 0755. Root only, and asks for no password. It shares su's code, and it is not set-user-ID. When the target is root, USER and LOGNAME stay the caller's, as runuser(1) specifies. `-u` sets HOME, USER, and LOGNAME by that rule, and keeps the caller's SHELL and PATH. |
| `/sbin/sulogin [-e] [tty]` | 0755. Root only. Asks for root's password before a maintenance shell. A locked or unreadable root account gets a shell with `-e` only. |
| `/usr/bin/vlock [-a]` | 0755, with no privilege of its own. Locks the terminal until su accepts the caller's password. Root checks the password itself, and `-a` (root only) turns off console switching with `VT_LOCKSWITCH` for as long as the lock lasts. |
| `/usr/bin/sudo [options] [command]` | 4755 root. Each invocation reads `/etc/sudoers`. The command resolves to an absolute path, through `secure_path` when it has no `/`, before the policy check. When a password is required, sudo asks for the caller's own password, three times at most, and remembers a successful authentication for 5 minutes for that session and terminal under `/run/sudo/ts/<uid>/`. Use `-n` to disable prompting. The command gets the target's groups and IDs, a reset environment, and the caller's umask with 022 added. `-i` runs the target's login shell in the target's home, and `-s` runs the caller's shell. A command after either one goes to the shell's `-c`, and the policy judges the shell. sudo(8) lists the options. |
| `/usr/sbin/visudo [-c] [-f file]` | 0755, with no privilege of its own. Edits the policy under a lock and installs it only when it has no errors. `-c` only checks it. |
| `/usr/bin/passwd [name]` | 4755 root. Enter your current password, then the new one twice. Root may set any account's password. The command checks the caller's real user ID and writes a fresh 500,000-round hash. |
| `sshd` | Resolves the account through `session::validate`, refuses uid 0 as `/etc/ssh/sshd_config` says, reads `~/.ssh/authorized_keys` only when the file, `~/.ssh`, the home and each directory above are owned by root or the account and not writable by others, nor by a group that has anyone but the account, gives an interactive session's PTY to the account (0620, group tty) and returns it to root when the session ends, and becomes the account through `session::become_account`. |

sudoers(5) describes the policy. A rule has the form `USERS ALL=(RUNAS) [NOPASSWD:] COMMANDS`, and the last
rule that matches the caller, the target, and the command decides. The shipped rule
`%wheel ALL=(root) NOPASSWD: ALL` allows wheel to run any command as root without a password. Change it with
`sudo visudo`, and remove `NOPASSWD:` to require a password. Files in `/etc/sudoers.d` add rules. <!-- claim-lint:ok: the rule as scripts/install-layout.sh ships it. -->

Keep every policy file root:root and not writable by the group or by others. A missing, unreadable, unsafe, or
malformed file refuses every caller, root included, and the message names the file, the line, and the column.
Root repairs the policy with `visudo` from a root login, or through `su`. With a valid policy, a request without a
matching rule is refused even after password authentication. <!-- claim-lint:ok: userland/sudo/tests/policy.py test_unsafe_policies_refuse_everyone and test_who_may_not -->

## The rules in /etc/pam.d

login, su, runuser, sudo, passwd, chsh, chfn, cron, and atd go by the files in `/etc/pam.d`, one for each, as pam.d(5)
of Wonderland describes them. The image has a file for each of them, and what the files have in common is in
`common-auth`, `common-account`, `common-password`, `common-session`, and `common-login`. `other` refuses whatever has no
file of its own. Limits of a session are in `/etc/security/limits.conf`, and its variables in `/etc/environment` and
`/etc/security/pam_env.conf`. Root logs in on the terminals that `/etc/securetty` names, and `ROOT_LOGIN` in
`/etc/login.defs` counts only without these rules: who had set it to yes, for root over telnet, adds `pts/0` and so on
to `/etc/securetty`. A machine without `/etc/securetty` lets root in on every terminal, as pam_securetty(8) describes it, so an
update writes that file before the rules.

- **sshd stays with keys.** The shipped `sshd_config` has no `UsePAM`, so a login with a key does not meet these files.
- **The desktop** checks the password itself, and does not read them either.
- **An update** brings the whole folder at once to a machine that has none, and brings nothing of it while a file of the
  image's own set in `/usr/share/factory/etc/pam.d` is missing, empty, or unreadable: the console and `etc-reconcile` say so. It replaces the files that nobody has
  changed, and leaves the others alone with the new one beside them as `NAME.factory`. A machine with `/etc/pam.conf`
  and no `/etc/pam.d` keeps to its own file.
- **A mistake** refuses. A service whose file is missing goes by `other`, one whose file cannot be read lets nobody in, and an empty
  `/etc/pam.d` refuses login, su, and sudo for everybody. The ways in are then ssh with a key, the desktop, and root's
  password on tty6 or in rescue mode, where sulogin(8) asks for it and reads no rules.
- **tty6** has the login prompt of the other terminals while root is locked or its password is empty, and login refuses an
  empty password with "Login incorrect". Each start of the prompt looks again. In rescue mode Enter is enough for an empty one.

To put the shipped files back, as root:

```sh
cp /usr/share/factory/etc/pam.d/* /etc/pam.d/
```

Root needs a password for tty6 and rescue mode: `sudo passwd root` sets the first one, and `sudo svc restart getty-tty6` has
tty6 ask for it at once.

## The authentication log

Each login, logout, su, sudo, sshd session and account or password change appends one line to
`/var/log/auth.log` (0640 root:adm, append, fsync) and writes it to `/dev/kmsg`, which puts it in the kernel log
and the serial capture:

```text
2026-10-21T19:04:11Z sudo[214] user=uw target=root tty=pts/0 result=ok cmd=/usr/bin/id -u
2026-10-21T19:04:15Z login[230] user=ua target=ua tty=tty2 result=refused:auth_err cmd=
```

The reason of a refusal is the answer of the rules in `/etc/pam.d` (pam.d(5) of Wonderland names them all), or `password`,
`account-expired`, and the like where there are no rules.
Each field keeps printable ASCII without `=`, so a record stays one line. No password or hash is written.

## Login records

`userland/crates/bu-utmp` writes the files that `who`, `w`, `last`, `lastb`, and `lastlog` read:

| File | Mode | Written by |
|---|---|---|
| `/run/utmp` | 0644 | getty when it waits on a line, login when a session starts, sshd when a PTY session starts and ends |
| `/var/log/wtmp` | 0644 | login and sshd at the start of a session, and the next getty or sshd at its end |
| `/var/log/lastlog` | 0644 | login and sshd |
| `/var/log/btmp` | 0600 | login, su, sulogin, vlock, and sshd for a refused attempt |

The public files can be locked by any user, so a writer waits at most 2 seconds for a lock, and the login goes on
without that record. init does not wait, and tries again later.

su and runuser open no session of their own in utmp, as in util-linux. At login's prompt, a name that is no account
goes to btmp as `UNKNOWN`, because people type passwords there. su and sshd record the name they were given. su and login write the refusal before the failure
delay and with signals held off, so ending the program does not hide the attempt.

login reads `LOGIN_RETRIES` (default 3) from `/etc/login.defs`. The shipped file sets 1, so a wrong password
returns the line to getty. An account whose password has aged out, or whose last change is day 0, must choose a
new password at login or su. The change takes the same locks and writes the same hash as passwd.

`userland/crates/bu-login/tests/sessions.py` drives these programs on pseudoterminals as root in a container. It
replaces the account files, so it runs only there.

## Terminals

The kernel keeps an owner, group and mode for each virtual terminal (`kernel/src/fs/devfs/mod.rs`), root's and
the tty group's at 0620 until a login gives one away; fchown and fchmod on a terminal descriptor follow the rules
for any file, and open, stat and access checks read them. Pseudo-terminal slaves already
carried the same metadata.

`/dev/tty0` is always root's at 0600, group tty, as in Debian 13. A descriptor for it follows the foreground, so
one that a user could open would also reach the terminal of the next account. A user on a virtual terminal has
`/dev/tty`, and the `/dev/ttyN` that tty(1) names.

`vhangup` (root only) revokes the caller's controlling terminal from the open file descriptions on it,
the caller's own included, and takes the terminal from any other session that still names it, so their processes cannot reopen it
through `/dev/tty` (`kernel/src/tty/revoke.rs`). Each description records the open clock when it is made, and a
revocation advances the clock and stamps the terminal: a description made before then reads end of file, and a
write, a terminal control, fchown or fchmod through it fails with EIO; poll reports it hung up, a read or write
blocked on it returns, and close succeeds. `/dev/tty0` answers for the terminal in the foreground at each operation.
Descriptions opened afterwards, getty's reopened line among them, are unaffected.

stat(2) of a terminal gives the time of its last input and of its last output (`kernel/src/tty/times.rs`): a read that
takes bytes, or an end of file, from `/dev/pts/N`, `/dev/ttyN`, `/dev/console`, or `/dev/tty` moves the access time,
and a write that puts bytes moves the modification time and the status change time, which chmod and chown move too. A
write to a console that TIOCCONS redirects moves the times of the terminal that takes the bytes. The
screen keyboard's stream moves the access time of `/dev/seat0`. `w` and `who -u` count the idle time from the
access time. A terminal starts with the time it was made, or the time of the start of the kernel. The times are whole
seconds, and a read or write stores one only when the second has changed, so a busy terminal does one load and one
compare for each read, and two of each for each write.

## Locale and time zone

A session writes dates, numbers, and the order of names as US English does: `/etc/default/locale` holds
`LANG=en_US.UTF-8`, and login, su, sshd, and bdm give each session the variables of that file, a `NAME=VALUE` on each
line, as Debian does. The last line for a name counts. They take the place of what the caller or an SSH client has.
sudo and runuser leave the caller's. `date` then writes `Fri Dec 25 04:20:05 PM EST 2026`, `sort` and `ls` order `a B c`, and `printf "%'d"` groups
digits with commas. `ls -l` keeps 24 hours, as Debian's does.

- To change it for everyone, edit the file: `LANG=C.UTF-8` gives 24 hours and code point order. For one account, set
  `LANG` or `LC_ALL` in `~/.profile`, and for one command, `LC_ALL=C date`. The desktop's switch for 24 hours sets only
  the desktop's own clocks.
- init gives a service no `LANG`, so services keep the C locale, as do cron's jobs, builds, and the suites.
- The compiled locale is `/usr/lib/locale/en_US.utf8`, which `scripts/locales.sh` makes from
  `userspace/programs/share/locales`. C, POSIX, and C.UTF-8 are built in, and `localedef` adds others.
- The C library has the values of `en_US.UTF-8` built in: `setlocale(LC_ALL, "")` takes it, and `strftime`, `strptime`,
  `localeconv`, `nl_langinfo`, and the `'` flag of `printf` follow it. `strcoll` and `strxfrm` order by code point in each
  locale, so a C program does not order text as `sort` does. A C program has the library of the SDK that built it:
  [the SDK reference](../sdk/reference.md#locales) says what an older one does.
- In a pattern such as `[a-z]`, letters go by code point. Debian's `grep`, `sed`, and `find` also take an accented letter there.

`/etc/localtime` is the time zone of each program; the image ships US Eastern time. Without it, the variables also have `TZ` with the zone in
`/etc/desktop-zone`, when that is not UTC, so `date` in a login, over SSH, and on the desktop agree
(`docs/gui/breengel.md` section 9.4).

## Desktop logins

`/usr/sbin/bdm` is a desktop's one root process. It holds `/dev/seat0` and gives the seat to `greeter` whenever no
session runs. Assigning the seat takes back the five rights its previous owner held through it
(`kernel/src/fs/devfs/seat.rs`): the compositor claim, the display, the input readers it had open (they then read
end of file), the sound stream, and the Mac's clipboard ([shared-clipboard.md](../gui/shared-clipboard.md)).
For a session, bdm
checks the account as login does (a strict passwd entry, a shadow line, not expired, and a listed shell), refuses
root, and gives the seat to the account. It makes `/run/bwm` the account's (0700), takes the account's runtime folder as login and sshd do, and forks
the session leader. The leader starts a new session, closes the descriptors above the standard three, takes the
account's groups and IDs, login.defs' umask, and the home directory, puts `/dev/null` on its input and
`session.log` in the runtime directory (0600, opened as the account) on its output, and runs `/usr/bin/bsession`
with login's environment plus `MAIL`, `BREENIX_SESSION=desktop`, `BREENIX_RUNTIME_DIR`, and the variables of
[Locale and time zone](#locale-and-time-zone). bdm records the session in utmp,
wtmp, and lastlog on the line `seat0`, and writes an authentication log line (`bdm[pid] ... tty=seat0`).

bsession runs as the account. It starts bwm with the write end of a pipe at descriptor 3, named by
`BREENIX_READY_FD`, and waits up to 5 seconds for the one byte bwm writes there once its first desktop is
presented and its sockets are open. The kernel's compositor status answers only root, the compositor, and
owners of registered windows, so bsession cannot read it. Then bsession starts each program in
`~/.config/breenix/autostart`, or in `/etc/session-autostart` when the account has no list of its own: one
absolute path and its arguments per line, with `#` starting a comment. It restarts bwm when bwm fails, and it
ends the session when bwm exits with the log out status (10) or fails three times within 5 seconds of starting.

In a session (`BREENIX_SESSION=desktop`), the taskbar's name opens a menu below it whose Log out item ends bwm with
that status. bsession then sends SIGTERM to its process group and exits. bdm first gives the seat back to
`greeter`, so a process left of the session loses the display, the compositor, input, and sound. bdm is the session's
subreaper, so the session is exactly bdm's descendants, and each of them holds the session's login-session tag
(below). bdm sends SIGTERM to the tag and to its descendants, and after 5 seconds it sends SIGKILL to the tag and
to what each new look at the process table finds, for up to 5 seconds more. Both waits are bounded by the clock
alone. The tag's SIGKILL reaches a process forked while it runs, so a chain of processes that each fork and exit
faster than one look at the table cannot outlast it; bdm names anything left, which holds no right to the seat.
A bdm that starts after an earlier one crashed sends SIGTERM and then SIGKILL to the tag, which finds the old
session's processes although they are no longer its children. One bdm runs at a time: it holds an exclusive
`flock` on `/run/bdm.lock`, and a second bdm exits before it takes the seat or signals by the tag. bdm also
clears any tag it inherited, so a bdm started from inside a session does not end itself. It then closes the utmp and wtmp records, and clears `/run/bwm`.

The runtime folder `/run/user/<uid>` is a tmpfs of its own, and `bu_login::runtime` counts who uses it: each session of login, sshd, and
bdm holds a shared lock on `/run/user-sessions/<uid>`. The one that ends last unmounts the folder, so an ssh session
keeps it when the desktop ends, and the other way around. When bdm cannot have the folder, the session starts with
`/run/bwm` in its place.

A directory an account owned is first renamed aside in `/run`, which only root may
change, and then emptied by a child running as that account for at most 2 seconds.

A bwm that does not run as root composes, lists, and focuses only root's windows and its own account's. It uses an
existing `/run/bwm` only when the directory is its own. A bterm whose `SHELL` is an absolute path starts that
shell as a login shell (`-` before its name). bdm's SIGTERM ends a running session the same way and then bdm.

### The login screen

init desktop starts bdm as the desktop's one service (`[bdm]` in the service table, give-up 5 failures in 10
seconds); init itself starts no client. While no session runs, bdm shows the login screen: `bwm --greeter` and
`/usr/bin/bgreet`, both forked by bdm as `greeter` (101) with that account's groups and login environment, in a new
session, with `/dev/null` on input, the core-file limit at 0, and `/` as their directory. bwm's display settings
(`BREENIX_UI_CLOCK`, `BREENIX_INPUT_DEVICES`, `BREENIX_CONFIG_ROOT`, `BREENIX_UI_SEED`, `BREENIX_UI_MODE`, and
`BREENIX_STARTUP_TRACE_DIR`) pass through from bdm's environment, as init gives them. `/run/bwm` is `greeter`'s
(0700) while the login screen runs. bwm in greeter mode loads no hotkeys and opens no clipboard, so the login screen
has no key that starts a program; it composes `greeter`'s windows and root's. bdm starts bgreet once bwm reports its
first desktop presented, and gives bgreet one end of a socket pair at descriptor 3. Each writes to its own pipe,
which bdm copies to its own output, writing about 256 KiB a second at most (one read past the budget is
finished): bwm's `[bwm]` and `VALUE bwm-` lines and bgreet's `[bgreet]` lines as they are (init forwards bwm's
receipts to the console), any other line marked `[greeter]`, control characters other than tab (C0, DEL, and
C1, as a lone byte or as UTF-8) written as `\xNN` per byte, and a backslash doubled. Printable characters pass
unchanged, so the escaping protects a console that decodes UTF-8; a console in an 8-bit mode can still read a
byte inside a printable character as C1. bdm gives each child 10 seconds to reach exec and kills one that does
not. When either exits, bdm ends both and starts them again; five in a row that each end within 60 seconds of
starting end bdm, and init then restarts it.

The login screen covers the display (ruling DEV-657): the splash's field and mark, the time at the top right, and one
card in the middle that is as tall as what it holds. bwm in greeter mode uses its `login` look, which has no taskbar
and no app bar and paints the splash's field, whatever look is configured, and bgreet's window has the display's size
and no frame or controls. It is still a window of that bwm; showing the login screen without a window manager is later
work.

The card lists the people first, the account at uid 1000 at the top and chosen. The accounts that the test image's
record `/etc/breenix/test-fixtures` names come last, behind "Other accounts". Five rows of each group show at a time;
the arrow keys, the wheel, and a press beside the rows, above or below the thumb, move through the rest. Choosing a person, or typing, brings
their password field with the keyboard in it; with one person the card starts there. A refusal shows "Incorrect
password" under the field and keeps the person. A form's button is the width of its fields and cannot be pressed until
the entries are ready; Return submits, or moves to the field that needs attention. "Show" shows the characters typed,
until another account is chosen or Escape clears them.
"Caps Lock is on" counts presses of the key since the login screen started, because bwm does not report the lock's
state; bwm types the same letters either way.

The socket carries frames of a 16-bit little-endian length and a body (`userspace/programs/src/bgreet/protocol.rs`).
bdm's first frame, HELLO, names what to show and the accounts to list: those with a uid from 1000 to 65533, a
portable name of at most 32 characters, a login shell listed in `/etc/shells`, and a name `/etc/passwd` does not
repeat, each with its full name (the comment field before its first comma, or the login name). bgreet sends LOGIN
(an account and a password), SETUP, RENEW, or CANCEL; bdm answers REFUSED, ACCEPTED, or CHANGE. bgreet keeps a
password in one fixed buffer, wipes it with volatile writes once the frame is sent, and its UI tree reports a
password field's length and not its text. It ignores a request to close its window.

bdm checks a LOGIN as su does, as root: the account must be one it lists, with a password it can check,
not expired, and a listed shell. bdm records a refusal in the authentication log, as a `bdm[pid] user=... tty=seat0` line, and
in btmp, then waits out login.defs' `FAIL_DELAY` (2 seconds) before it answers; the login screen shows one message, "Incorrect
password", whatever the reason. A password that aged out (`PasswordAge::ChangeRequired`) brings a new-password form; bdm keeps the old
password until RENEW sets the new one through `bu_shadow::renew`. When a login succeeds, bdm ends the login screen,
starts the account's session as above, and shows the login screen again when the session ends.

### First boot

The box account is the listed account at uid 1000 (`docs/users/layout.md`). When its shadow password field is
empty or exactly `!`, the lock useradd and an install leave, and a login would accept the account (it has not
expired and its shell is listed), the login screen shows the first-boot form before anything else: a new password and its confirmation, at least 8 characters (Unicode scalar values; bytes that are
not UTF-8 count one each), at most 1,024 bytes, and no NUL. The form states the length rule before any mistake and
says under the second field, as it is typed, whether the two match; bgreet sends neither a mismatch nor a short password.
bdm checks the length again and re-reads the shadow field for each SETUP; yescrypt takes at most 511 bytes, so a longer password is refused there. `bu_shadow::first_password` writes a
yescrypt hash and today's change day, and only over an empty field or `!`, under the account
database's lock, so a SETUP that races an administrator's change is refused. bdm writes
`cmd=first-boot-password` to the authentication log and starts the account's session. An account an administrator
locked (`!` in front of a hash, from `passwd -l` or Preferences) is not offered the form: the login screen shows
"The account ... is locked" and lists it like any other account, and so does a box account that expired or whose
shell is not listed. `passwd -l` on an account with no hash leaves exactly `!`, which this rule reads as the
install lock: the shadow field alone cannot tell an administrator's lock of a hashless account from a fresh install.

The ARM64 dev VM's operator account is reset to `!` once by `scripts/devvm.sh provision` (a marker in the VM's base
directory records it), and provision then restarts bdm, so the first-boot form appears and the operator chooses that
password there. A dev VM build stages the site's password hash. An upgrade keeps the account's shadow line: the
password that the operator chose, or `!` when the form has not been used.
R240 test roots keep staging their passwords.

### The test switch

bdm also starts a session through the test switch `/run/breenix/test-login`, before it first shows the login
screen. bdm honours it only in a suite boot (the kernel's test-control latch), when it is a regular file owned by
root:root with mode 0600 or stricter and one link, and when the one account name it holds has a `passwd` record in
`/etc/breenix/test-fixtures`. Otherwise bdm prints the reason (`[bdm] test-login ignored: ...`) and shows the login
screen. The window-manager suite's `session` category tests the switch, the logout, the window filter, the login
screen, a wrong password, the first-boot form, an administrator's lock, the password's absence from the UI trees,
and `init desktop`, as the fixture account `ud` and a box account `uf` it makes at uid 1000.

## The login-session tag

The kernel keeps a 64-bit login-session tag on each process (0 when it has no tag), set with `prctl(2)` options in the C
library's reserved Breenix range:

- `PR_SET_LOGIN_TAG` (`0x4252000b`, tag): root only (EPERM); sets the tag of the caller's thread group. bdm's
  session leader sets `bdmseat0` (the eight bytes as a big-endian number) while it is still root, before
  `setsid` and before it takes the account's IDs.
- `PR_GET_LOGIN_TAG` (`0x4252000c`, pointer to a 64-bit value): the caller's own tag, for any process.
- `PR_KILL_LOGIN_TAG` (`0x4252000d`, tag, signal): root only (EPERM); sends the signal to each process holding the
  tag with kill(2)'s results: 0 when one was sent it, ESRCH when no process holds it (signal 0 asks only that), and
  EINVAL for tag 0 or an invalid signal.

fork, clone, and spawn copy the tag, and exec, `setsid`, and a change of IDs keep it, so a session's processes
cannot leave it. One `PR_KILL_LOGIN_TAG` with SIGKILL also reaches a process forked while it runs: the kernel
visits holders in ascending process ID, process IDs only increase, so a new process gets a higher ID than any existing one, and a
fork or spawn by a process the SIGKILL has already reached is refused. `/proc/<pid>/status` shows the tag on its
`LoginTag:` line. The users suite's `proc-dev/login-tag` and `proc-dev/login-tag-chain` cases test it.
<!-- claim-lint:ok: tests/login_tag_structure.rs and userspace/programs/src/suite_sched_needs.rs -->

## Test accounts

Test images carry the users suite's fixture accounts `ua` (2001, in `ug` 2100), `ub` (2002), `uw` (2003, in
wheel), and `ud` (2004), with locked passwords and homes under `/etc/breenix/test-users`. The image builder records each account
record the fixtures add, verbatim, in `/etc/breenix/test-fixtures`, with the test key's `sshtest` and `uw`'s
wheel membership (`scripts/install-layout.sh`). `persistent-install` leaves out exactly those records, a membership
only together with its account's own record, from the generation's factory defaults and the machine store, and
leaves the homes and the record file behind. A record the machine made or changed differs from the fixture's and
stays, whatever its name.

On the R240's test roots, console and default boots stage the private console password for root (su's target, and
the console's own login) and for `uw`, keeping the image's other shadow lines. The automated console challenge logs in as `uw`, is refused once
with a wrong password, computes at the bsh prompt, and reads the root-only `/proc/fbcon/check` through
`sudo`. Images from before this milestone carry no `uw`, and the challenge logs in as root on them. An operator
console session on a test root logs in as `uw` with the console password and uses sudo or `su -`.

## The users suite's categories

`login` (9 cases), `ssh` (7), `su` (7) and `sudo` (10) measure the login and admin milestones. Each case makes its
accounts through the accounts library (useradd -m and a random password set as root) with
`/usr/libexec/breenix/users-login-probe_test` as the login shell; the probe prints one line describing the session
it was given (IDs, groups, umask, working directory, `argv[0]`, the terminal's owner and mode, and the environment).
Logins run `getty pts/N` and login on a fresh pseudo-terminal line the suite holds; su, sudo and passwd are typed
into a terminal as the caller's account. Each refusal case also shows the same step succeeding once its one condition
is lifted.

The `ssh` category's acceptance on the R240 is the boot host's OpenSSH (design section 6). Its `openssh-operator` and
`openssh-root-refused` cases make an account named for the operator from the fields the boot loop stages in
`/etc/breenix/test-ssh/operator-account`, authorize the operator's public key, start sshd on port 22 and print a
HOSTSSH record with the machine's address and its host key's fingerprint. `scripts/metal/users-hostssh`, run on the
boot host beside the boot, pins that fingerprint (the scanned key must match it) with strict host-key checking and
logs in with the operator's key: first a deliberately wrong pinned key must fail verification, or root, also listed
with that key, must be refused; then it logs in as the account and runs `report <what it saw>`, and the case checks
the session's identity, home and that statement. A target without the staged fields fails these two cases until the
catch-up gives it a host client. Beside them, five cases run sshd on a loopback port and ssh with the
image's test key on each target. The console suite's `getty/root-login-on-vt` shows root logging in on a virtual
terminal under the shipped `ROOT_LOGIN no`.
