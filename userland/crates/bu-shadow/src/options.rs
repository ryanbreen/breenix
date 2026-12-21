use bu_opt::{Arg, Spec};

const USERADD_HELP: &str = r#"Usage: useradd [OPTIONS] LOGIN
Create a locked account.
  -m, --create-home  Populate a private home from the skeleton.
  -s, --shell PATH  Set the login shell.
  -G, --groups LIST  Set comma-separated supplementary groups.
  -u, --uid ID  Select an unused user ID.
  -d, --home-dir PATH  Set the home path.
  -r, --system  Allocate in the system ID range.
  -c, --comment TEXT  Set the account comment.
  -g, --gid GROUP  Select a primary group.
  -e, --expiredate DATE  Set the expiry day or clear with -1.
  -M, --no-create-home  Leave the filesystem unchanged.
  -P, --prefix DIR  Edit a caller-owned offline database.
  -U, --user-group  Create a same-named private group.
  -R, --root DIR  Resolve account paths under DIR.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const USERADD: &[Spec] = &[
    Spec::new("create-home", Some('m'), Arg::Flag),
    Spec::new("shell", Some('s'), Arg::Required),
    Spec::new("groups", Some('G'), Arg::Required),
    Spec::new("uid", Some('u'), Arg::Required),
    Spec::new("home-dir", Some('d'), Arg::Required),
    Spec::new("system", Some('r'), Arg::Flag),
    Spec::new("comment", Some('c'), Arg::Required),
    Spec::new("gid", Some('g'), Arg::Required),
    Spec::new("expiredate", Some('e'), Arg::Required),
    Spec::new("no-create-home", Some('M'), Arg::Flag),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("user-group", Some('U'), Arg::Flag),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const USERDEL_HELP: &str = r#"Usage: userdel [OPTIONS] LOGIN
Remove an account and its memberships.
  -r, --remove  Remove the owned home and mail spool.
  -f, --force  Allow removal despite running processes.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const USERDEL: &[Spec] = &[
    Spec::new("remove", Some('r'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const USERMOD_HELP: &str = r#"Usage: usermod [OPTIONS] LOGIN
Change an account.
  -a, --append  Add groups without removing existing memberships.
  -G, --groups LIST  Set comma-separated supplementary groups.
  -s, --shell PATH  Set the login shell.
  -l, --login NAME  Rename the login and update memberships.
  -L, --lock  Disable password authentication.
  -U, --unlock  Remove one password lock without creating an empty password.
  -d, --home PATH  Set the home path.
  -m, --move-home  Move the owned home to the new path.
  -c, --comment TEXT  Set the account comment.
  -g, --gid GROUP  Select a primary group.
  -e, --expiredate DATE  Set the expiry day or clear with -1.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const USERMOD: &[Spec] = &[
    Spec::new("append", Some('a'), Arg::Flag),
    Spec::new("groups", Some('G'), Arg::Required),
    Spec::new("shell", Some('s'), Arg::Required),
    Spec::new("login", Some('l'), Arg::Required),
    Spec::new("lock", Some('L'), Arg::Flag),
    Spec::new("unlock", Some('U'), Arg::Flag),
    Spec::new("home", Some('d'), Arg::Required),
    Spec::new("move-home", Some('m'), Arg::Flag),
    Spec::new("comment", Some('c'), Arg::Required),
    Spec::new("gid", Some('g'), Arg::Required),
    Spec::new("expiredate", Some('e'), Arg::Required),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const GROUPADD_HELP: &str = r#"Usage: groupadd [OPTIONS] GROUP
Allocate a group.
  -g, --gid ID  Select an unused group ID.
  -r, --system  Allocate in the system ID range.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
  -f, --force  Accept an existing name or allocate if the ID is taken.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const GROUPADD: &[Spec] = &[
    Spec::new("gid", Some('g'), Arg::Required),
    Spec::new("system", Some('r'), Arg::Flag),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const GROUPDEL_HELP: &str = r#"Usage: groupdel [OPTIONS] GROUP
Remove a group without primary users.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const GROUPDEL: &[Spec] = &[
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const GROUPMOD_HELP: &str = r#"Usage: groupmod [OPTIONS] GROUP
Rename a group or change its numeric id.
  -n, --new-name NAME  Set the new group name.
  -g, --gid ID  Select an unused group ID.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const GROUPMOD: &[Spec] = &[
    Spec::new("new-name", Some('n'), Arg::Required),
    Spec::new("gid", Some('g'), Arg::Required),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const PWCK_HELP: &str = r#"Usage: pwck [OPTIONS] [PASSWD SHADOW]
Check account records or sort by user id.
  -r, --read-only  Report problems without modifying records.
  -s, --sort  Sort both files by numeric ID.
  -R, --root DIR  Resolve account paths under DIR.
  -q, --quiet  Suppress warnings.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const PWCK: &[Spec] = &[
    Spec::new("read-only", Some('r'), Arg::Flag),
    Spec::new("sort", Some('s'), Arg::Flag),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const GRPCK_HELP: &str = r#"Usage: grpck [OPTIONS] [GROUP GSHADOW]
Check group records or sort by group id.
  -r, --read-only  Report problems without modifying records.
  -s, --sort  Sort both files by numeric ID.
  -R, --root DIR  Resolve account paths under DIR.
  -S, --silence-warnings  Suppress warnings.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const GRPCK: &[Spec] = &[
    Spec::new("read-only", Some('r'), Arg::Flag),
    Spec::new("sort", Some('s'), Arg::Flag),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("silence-warnings", Some('S'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const CHAGE_HELP: &str = r#"Usage: chage [OPTIONS] LOGIN
Display or set account aging dates.
  -l, --list  Show the current dates and intervals.
  -M, --maxdays N  Set the maximum password age.
  -E, --expiredate DATE  Set the expiry day or clear with -1.
  -d, --lastday DATE  Set the password change day or use 0 to require a change.
  -i, --iso8601  Display dates as YYYY-MM-DD.
  -m, --mindays N  Set the minimum password age.
  -I, --inactive N  Set the grace period after password expiry.
  -W, --warndays N  Set the expiration warning interval.
  -R, --root DIR  Resolve account paths under DIR.
  -P, --prefix DIR  Edit a caller-owned offline database.
      --version  Print the program version.
  -h, --help  Show usage.
"#;
const CHAGE: &[Spec] = &[
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("maxdays", Some('M'), Arg::Required),
    Spec::new("expiredate", Some('E'), Arg::Required),
    Spec::new("lastday", Some('d'), Arg::Required),
    Spec::new("iso8601", Some('i'), Arg::Flag),
    Spec::new("mindays", Some('m'), Arg::Required),
    Spec::new("inactive", Some('I'), Arg::Required),
    Spec::new("warndays", Some('W'), Arg::Required),
    Spec::new("root", Some('R'), Arg::Required),
    Spec::new("prefix", Some('P'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn options(tool: &str) -> (&'static str, &'static [Spec]) {
    match tool {
        "useradd" => (USERADD_HELP, USERADD),
        "userdel" => (USERDEL_HELP, USERDEL),
        "usermod" => (USERMOD_HELP, USERMOD),
        "groupadd" => (GROUPADD_HELP, GROUPADD),
        "groupdel" => (GROUPDEL_HELP, GROUPDEL),
        "groupmod" => (GROUPMOD_HELP, GROUPMOD),
        "pwck" => (PWCK_HELP, PWCK),
        "grpck" => (GRPCK_HELP, GRPCK),
        "chage" => (CHAGE_HELP, CHAGE),
        _ => unreachable!(),
    }
}
