use bu_opt::{Arg, Spec};
pub(super) fn options(tool: &str) -> Option<(&'static str, &'static [Spec])> {
    match tool {
        "passwd" => {
            const SPECS: &[Spec] = &[
                Spec::new("lock", Some('l'), Arg::Flag),
                Spec::new("unlock", Some('u'), Arg::Flag),
                Spec::new("delete", Some('d'), Arg::Flag),
                Spec::new("expire", Some('e'), Arg::Flag),
                Spec::new("status", Some('S'), Arg::Flag),
                Spec::new("all", Some('a'), Arg::Flag),
                Spec::new("mindays", Some('n'), Arg::Required),
                Spec::new("maxdays", Some('x'), Arg::Required),
                Spec::new("inactive", Some('i'), Arg::Required),
                Spec::new("warndays", Some('w'), Arg::Required),
                Spec::new("quiet", Some('q'), Arg::Flag),
                Spec::new("prefix", Some('P'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: passwd [OPTIONS] [LOGIN]
Change a password or inspect its status.
  -l, --lock  Disable password authentication.
  -u, --unlock  Remove one password lock.
  -d, --delete  Clear the stored password.
  -e, --expire  Require a change at the next login.
  -S, --status  Show the state and aging fields.
  -a, --all  With -S, report every account.
  -n, --mindays DAYS  Set the minimum age.
  -x, --maxdays DAYS  Set the maximum age.
  -i, --inactive DAYS  Set the grace period.
  -w, --warndays DAYS  Set the warning interval.
  -q, --quiet  Omit the success message.
  -P, --prefix DIR  Read and update account files below DIR.
      --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "chpasswd" => {
            const SPECS: &[Spec] = &[
                Spec::new("encrypted", Some('e'), Arg::Flag),
                Spec::new("crypt-method", Some('c'), Arg::Required),
                Spec::new("sha-rounds", Some('s'), Arg::Required),
                Spec::new("prefix", Some('P'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: chpasswd [OPTIONS]
Read login:password pairs from standard input and commit them together.
  -e, --encrypted  Import stored password fields.
  -c, --crypt-method METHOD  Choose SHA256 or SHA512 (default).
  -s, --sha-rounds N  Set the SHA iteration count (default 500000).
  -P, --prefix DIR  Read and update account files below DIR.
      --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "chsh" => {
            const SPECS: &[Spec] = &[
                Spec::new("shell", Some('s'), Arg::Required),
                Spec::new("list-shells", Some('l'), Arg::Flag),
                Spec::new("version", Some('V'), Arg::Flag),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: chsh [OPTIONS] [LOGIN]
Select a login shell.
  -s, --shell PATH  Use an absolute executable path.
  -l, --list-shells  Print the permitted shells.
  -V, --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "chfn" => {
            const SPECS: &[Spec] = &[
                Spec::new("full-name", Some('f'), Arg::Required),
                Spec::new("office", Some('o'), Arg::Required),
                Spec::new("office-phone", Some('p'), Arg::Required),
                Spec::new("home-phone", Some('h'), Arg::Required),
                Spec::new("version", Some('V'), Arg::Flag),
                Spec::new("help", Some('u'), Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("room", Some('r'), Arg::Required),
                Spec::new("work-phone", Some('w'), Arg::Required),
            ];
            Some((
                r#"Usage: chfn [OPTIONS] [LOGIN]
Change the public profile fields.
  -f, --full-name NAME  Set the display name.
  -o, --office ROOM  Set the office (also -r).
  -p, --office-phone NUMBER  Set the work number (also -w).
  -h, --home-phone NUMBER  Set the home number.
  -V, --version  Print the program version.
  -u, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "gpasswd" => {
            const SPECS: &[Spec] = &[
                Spec::new("add", Some('a'), Arg::Required),
                Spec::new("delete", Some('d'), Arg::Required),
                Spec::new("administrators", Some('A'), Arg::Required),
                Spec::new("members", Some('M'), Arg::Required),
                Spec::new("remove-password", Some('r'), Arg::Flag),
                Spec::new("restrict", Some('R'), Arg::Flag),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('Q'), Arg::Required),
            ];
            Some((
                r#"Usage: gpasswd [OPTIONS] GROUP
Maintain group access and protected group records.
  -a, --add USER  Include a member.
  -d, --delete USER  Remove a member.
  -A, --administrators LIST  Replace the comma-separated administrators.
  -M, --members LIST  Replace the comma-separated members.
  -r, --remove-password  Permit members only.
  -R, --restrict  Lock the group password.
      --version  Print the program version.
  -h, --help  Show usage.
  -Q, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "newgrp" => {
            const SPECS: &[Spec] = &[
                Spec::new("command", Some('c'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: newgrp [-] [GROUP]
Start a shell with the selected group. A dash requests a login environment.
  -c, --command TEXT  Execute TEXT with /bin/sh.
      --version  Print the program version.
  -h, --help  Show usage.
"#,
                SPECS,
            ))
        }
        "sg" => {
            const SPECS: &[Spec] = &[
                Spec::new("command", Some('c'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: sg [-] GROUP [[-c] COMMAND]
Run a command under a selected group through newgrp.
  -c, --command TEXT  Execute TEXT with /bin/sh.
      --version  Print the program version.
  -h, --help  Show usage.
"#,
                SPECS,
            ))
        }
        "vipw" => {
            const SPECS: &[Spec] = &[
                Spec::new("shadow", Some('s'), Arg::Flag),
                Spec::new("group", Some('g'), Arg::Flag),
                Spec::new("passwd", Some('p'), Arg::Flag),
                Spec::new("quiet", Some('q'), Arg::Flag),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: vipw [OPTIONS]
Edit the password database under the password lock.
  -s, --shadow  Edit the protected counterpart.
  -g, --group  Choose group records.
  -p, --passwd  Choose user records.
  -q, --quiet  Suppress the unchanged message.
      --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "vigr" => {
            const SPECS: &[Spec] = &[
                Spec::new("shadow", Some('s'), Arg::Flag),
                Spec::new("group", Some('g'), Arg::Flag),
                Spec::new("passwd", Some('p'), Arg::Flag),
                Spec::new("quiet", Some('q'), Arg::Flag),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: vigr [OPTIONS]
Edit the group database under the password lock.
  -s, --shadow  Edit the protected counterpart.
  -g, --group  Choose group records.
  -p, --passwd  Choose user records.
  -q, --quiet  Suppress the unchanged message.
      --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "adduser" => {
            const SPECS: &[Spec] = &[
                Spec::new("system", None, Arg::Flag),
                Spec::new("group", None, Arg::Flag),
                Spec::new("home", None, Arg::Required),
                Spec::new("shell", None, Arg::Required),
                Spec::new("disabled-password", None, Arg::Flag),
                Spec::new("no-create-home", None, Arg::Flag),
                Spec::new("comment", None, Arg::Required),
                Spec::new("ingroup", None, Arg::Required),
                Spec::new("uid", None, Arg::Required),
                Spec::new("gid", None, Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
            ];
            Some((
                r#"Usage: adduser [OPTIONS] NAME [GROUP]
Create a local user or group, or enroll an existing user.
  --system  Create a locked service account.
  --group  Create a group or give a service its own group.
  --home DIR  Choose a home path.
  --shell PATH  Choose the login shell.
  --disabled-password  Leave password authentication locked.
  --no-create-home  Skip directory creation.
  --comment TEXT  Set the public profile.
  --ingroup GROUP  Select an existing primary group.
  --uid ID  Choose a user ID.
  --gid ID  Choose a group ID.
      --version  Print the program version.
  -h, --help  Show usage.
  -R, --root DIR  Use an offline account tree owned by the caller.
"#,
                SPECS,
            ))
        }
        "chgpasswd" => {
            const SPECS: &[Spec] = &[
                Spec::new("crypt-method", Some('c'), Arg::Required),
                Spec::new("encrypted", Some('e'), Arg::Flag),
                Spec::new("md5", Some('m'), Arg::Flag),
                Spec::new("sha-rounds", Some('s'), Arg::Required),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: chgpasswd [OPTIONS]
Set group passwords in one batch.
  -c, --crypt-method METHOD  Select SHA512. Other methods are unavailable.
  -e, --encrypted  Import stored fields directly.
  -m, --md5  Request MD5, which the login policy rejects.
  -s, --sha-rounds COUNT  Set the SHA512 cost within the login policy.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "newusers" => {
            const SPECS: &[Spec] = &[
                Spec::new("system", Some('r'), Arg::Flag),
                Spec::new("badname", None, Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: newusers [OPTIONS] [FILE]
Create or update accounts in a batch.
  -r, --system  Allocate system IDs and omit aging limits.
  --badname  Request relaxed naming. Database safety rules still apply.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "groupmems" => {
            const SPECS: &[Spec] = &[
                Spec::new("add", Some('a'), Arg::Required),
                Spec::new("delete", Some('d'), Arg::Required),
                Spec::new("group", Some('g'), Arg::Required),
                Spec::new("list", Some('l'), Arg::Flag),
                Spec::new("purge", Some('p'), Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: groupmems [OPTIONS]
Manage a group membership list.
  -a, --add LOGIN  Add a member.
  -d, --delete LOGIN  Remove a member and their administrator entry.
  -g, --group NAME  Choose a group as administrator.
  -l, --list  Print the members.
  -p, --purge  Empty the member list.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "pwconv" => {
            const SPECS: &[Spec] = &[
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: pwconv [OPTIONS]
Move password fields into shadow.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "pwunconv" => {
            const SPECS: &[Spec] = &[
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: pwunconv [OPTIONS]
Restore password fields to passwd in an offline tree only.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "grpconv" => {
            const SPECS: &[Spec] = &[
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: grpconv [OPTIONS]
Move password fields into gshadow.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "grpunconv" => {
            const SPECS: &[Spec] = &[
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: grpunconv [OPTIONS]
Restore password fields to group.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "expiry" => {
            const SPECS: &[Spec] = &[
                Spec::new("check", Some('c'), Arg::Flag),
                Spec::new("force", Some('f'), Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: expiry [OPTIONS] -c | -f
Check the caller’s password age.
  -c, --check  Return failure if the password needs renewal.
  -f, --force  Prompt for renewal when a change is due.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "faillog" => {
            const SPECS: &[Spec] = &[
                Spec::new("all", Some('a'), Arg::Flag),
                Spec::new("lock-secs", Some('l'), Arg::Required),
                Spec::new("maximum", Some('m'), Arg::Required),
                Spec::new("reset", Some('r'), Arg::Flag),
                Spec::new("time", Some('t'), Arg::Required),
                Spec::new("user", Some('u'), Arg::Required),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: faillog [OPTIONS]
Inspect or change failed login records.
  -a, --all  Include empty records and act on unassigned IDs.
  -l, --lock-secs SECONDS  Set the lock interval.
  -m, --maximum COUNT  Set the failure limit.
  -r, --reset  Clear the failure count.
  -t, --time DAYS  Select recent failures.
  -u, --user LOGIN  Select a name, ID, or ID range.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "lslogins" => {
            const SPECS: &[Spec] = &[
                Spec::new("acc-expiration", Some('a'), Arg::Flag),
                Spec::new("btmp-file", None, Arg::Required),
                Spec::new("colon-separate", Some('c'), Arg::Flag),
                Spec::new("export", Some('e'), Arg::Flag),
                Spec::new("failed", Some('f'), Arg::Flag),
                Spec::new("supp-groups", Some('G'), Arg::Flag),
                Spec::new("groups", Some('g'), Arg::Required),
                Spec::new("last", Some('L'), Arg::Flag),
                Spec::new("logins", Some('l'), Arg::Required),
                Spec::new("newline", Some('n'), Arg::Flag),
                Spec::new("noheadings", None, Arg::Flag),
                Spec::new("notruncate", None, Arg::Flag),
                Spec::new("output", Some('o'), Arg::Required),
                Spec::new("output-all", None, Arg::Flag),
                Spec::new("pwd", Some('p'), Arg::Flag),
                Spec::new("raw", Some('r'), Arg::Flag),
                Spec::new("system-accs", Some('s'), Arg::Flag),
                Spec::new("time-format", None, Arg::Required),
                Spec::new("user-accs", Some('u'), Arg::Flag),
                Spec::new("wtmp-file", None, Arg::Required),
                Spec::new("lastlog-file", None, Arg::Required),
                Spec::new("shell", Some('y'), Arg::Flag),
                Spec::new("context", Some('Z'), Arg::Flag),
                Spec::new("print0", Some('z'), Arg::Flag),
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", Some('V'), Arg::Flag),
            ];
            Some((
                r#"Usage: lslogins [OPTIONS] [LOGIN]
List accounts and login activity.
  -a, --acc-expiration  Show password ages and account expiration.
  --btmp-file FILE  Read failed logins here.
  -c, --colon-separate  Use colons between fields.
  -e, --export  Print quoted assignments.
  -f, --failed  Include the last failed login.
  -G, --supp-groups  Include supplementary groups.
  -g, --groups LIST  Filter by explicit group membership.
  -L, --last  Include the last login.
  -l, --logins LIST  Select logins.
  -n, --newline  Print fields on separate lines.
  --noheadings  Omit the heading.
  --notruncate  Preserve full values.
  -o, --output LIST  Select columns or use + to append.
  --output-all  Show every column.
  -H, --list-columns  Unavailable in the reference release.
  -p, --pwd  Include password status.
  -r, --raw  Skip column padding.
  -J, --json  Unavailable in the reference release.
  -s, --system-accs  Select system accounts.
  --time-format FORMAT  Choose short, full, or iso dates.
  -u, --user-accs  Select regular accounts.
  --wtmp-file FILE  Read successful logins here.
  --lastlog-file FILE  Read indexed login times here.
  -y, --shell  Use shell identifiers for headings.
  -Z, --context  Include the security context when available.
  -z, --print0  End records with a zero byte.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  -V, --version  Print the program version.
"#,
                SPECS,
            ))
        }
        "logoutd" => {
            const SPECS: &[Spec] = &[
                Spec::new("root", Some('R'), Arg::Required),
                Spec::new("help", Some('h'), Arg::Flag),
                Spec::new("version", None, Arg::Flag),
            ];
            Some((
                r#"Usage: logoutd [OPTIONS]
Enforce terminal login hours.
  -R, --root DIR  Select an offline account tree owned by the caller.
  -h, --help  Display this summary.
  --version  Print the program version.
"#,
                SPECS,
            ))
        }
        _ => None,
    }
}
