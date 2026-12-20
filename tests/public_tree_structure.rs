//! This repository is public: no tracked file may hold a home LAN address, a
//! management-controller credential or a path into a developer's home directory.
//!
//! Site values live in the untracked site file the metal scripts read
//! (`docs/metal/README.md`, "Files"). QEMU's user network (10.0.2.0/24) and the
//! documentation ranges (RFC 5737) are generic and allowed.

use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Command;

/// A rule returns the offset of each violation in a text.
type Rule = fn(&str) -> Vec<usize>;

/// The home network's first three octets, spelled so this source does not match.
const HOME_PREFIX: &str = concat!("10.0.", "1.");

/// The controller vendor's default password, spelled the same way.
const DEFAULT_PASSWORD: &str = concat!("cal", "vin");

/// The values the redaction fixture and the metal tools' tests invent. They are
/// allowed by value, not by file, so a real value in those files still fails.
const INVENTED: [&str; 5] = [
    "fixtureauto",
    "Fx9kQ2mPz7Lr4Wt8Vb3N",
    "private-fixture",
    "u",
    "p",
];

/// The accounts our fixtures and redacted captures use in a home directory path.
const INVENTED_ACCOUNTS: [&str; 2] = ["someone", "builder"];

/// Where each home address starts: the prefix followed by a host number, `x` or
/// `*`, and not itself the tail of a longer dotted number.
fn home_addresses(text: &str) -> Vec<usize> {
    text.match_indices(HOME_PREFIX)
        .filter(|(at, _)| {
            let before = &text[..*at];
            let before = before.strip_suffix('.').unwrap_or(before);
            !before.ends_with(|c: char| c.is_ascii_digit())
                && text[at + HOME_PREFIX.len()..]
                    .starts_with(|c: char| c.is_ascii_digit() || "xX*".contains(c))
        })
        .map(|(at, _)| at)
        .collect()
}

/// Where each path into a named macOS home directory starts, as a path or with
/// its slashes written as dashes, the way some tools name a folder after one.
fn home_directories(text: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for separator in ['/', '-'] {
        let users = format!("{separator}Users{separator}");
        found.extend(text.match_indices(&users).filter_map(|(at, _)| {
            let name = text[at + users.len()..]
                .split(|c: char| !c.is_ascii_alphanumeric())
                .next()?;
            (!name.is_empty() && !INVENTED_ACCOUNTS.contains(&name)).then_some(at)
        }));
    }
    found
}

/// Where each literal controller address, account or password is named: a
/// site-file key given a value in shell, JSON, YAML or Python spelling, a vendor
/// tool given a password on its command line, or the vendor's default login.
fn controller_credentials(text: &str) -> Vec<usize> {
    let upper = text.to_ascii_uppercase();
    let mut found = Vec::new();
    for prefix in ["IDRAC_", "IPMI_", "BMC_"] {
        for field in ["HOST", "USER", "PASSWORD"] {
            let name = format!("{prefix}{field}");
            for (at, _) in upper.match_indices(&name) {
                let private = assigned_literal(&text[at + name.len()..]).is_some_and(|value| {
                    !INVENTED.contains(&value) && !(field == "HOST" && is_generic_address(value))
                });
                if private {
                    found.push(at);
                }
            }
        }
    }
    // Only ipmitool takes a value joined to its flag.
    for (tool, flag, joins) in [("racadm", "-p", false), ("ipmitool", "-P", true)] {
        for (at, _) in text.match_indices(tool) {
            if passes_password(&text[at + tool.len()..], flag, joins) {
                found.push(at);
            }
        }
    }
    let default = DEFAULT_PASSWORD.to_ascii_uppercase();
    for between in ["/", ":", " / "] {
        let login = format!("ROOT{between}{default}");
        found.extend(upper.match_indices(&login).map(|(at, _)| at));
    }
    found
}

/// The literal that the text after a name assigns to it, if any: a quoted value,
/// which may sit on the next line, or a bare word. A variable, an expression and
/// a `<placeholder>` are not literals. A dollar sign in single quotes is.
fn assigned_literal(after: &str) -> Option<&str> {
    let rest = after.trim_start_matches(['"', '\'', '\\']);
    let (rest, indexed) = match rest.strip_prefix(']') {
        Some(rest) => (rest.trim_start(), true),
        None => (rest.trim_start(), false),
    };
    let value = match rest.strip_prefix('=') {
        // A comparison with a literal gives the value away too.
        Some(value) => value.strip_prefix('=').unwrap_or(value),
        None if indexed => return None,
        None => rest.strip_prefix(':')?,
    };
    let start = value.trim_start();
    let gap = &value[..value.len() - start.len()];
    let start = start.trim_start_matches('\\').trim_start();
    let literal = match start.chars().next()? {
        quote @ ('"' | '\'') => {
            let body = start[1..].split(quote).next()?;
            if quote == '"' && body.starts_with(['$', '`']) {
                return None;
            }
            body
        }
        // `NAME=` at a line's end is empty, and `site['NAME'] = name` copies a variable.
        _ if gap.contains('\n') || (indexed && !gap.is_empty()) => return None,
        _ => {
            let word = start
                .split(|c: char| c.is_whitespace() || ",\"'".contains(c))
                .next()?;
            if word.contains(['[', '(', '{']) || word.starts_with(['$', '`']) {
                return None;
            }
            word
        }
    };
    (!literal.is_empty() && !literal.starts_with('<')).then_some(literal)
}

/// Whether an address, with or without a port, is in QEMU's user network or a
/// documentation range.
fn is_generic_address(value: &str) -> bool {
    let address = value.split(':').next().unwrap_or("");
    address
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse::<Ipv4Addr>()
        .is_ok_and(|address| {
            matches!(
                address.octets(),
                [10, 0, 2, _] | [192, 0, 2, _] | [198, 51, 100, _] | [203, 0, 113, _]
            )
        })
}

/// Whether the rest of a tool's command, as shell words or a list of strings,
/// gives the password flag a literal.
fn passes_password(after: &str, flag: &str, joins: bool) -> bool {
    let command = after.replace("\\\n", " ");
    let words: Vec<&str> = command
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let plain = |word: &str| {
        word.replace(['"', '\''], "")
            .trim_matches(|c| "[](),".contains(c))
            .to_string()
    };
    words.iter().enumerate().any(|(index, word)| {
        let argument = plain(word);
        let (source, value) = if argument == flag {
            let next = words.get(index + 1).copied().unwrap_or("");
            // In a list, a word without quotes is a variable.
            if word.ends_with(',') && !next.contains(['"', '\'']) {
                return false;
            }
            (next, plain(next))
        } else if let Some(value) = argument.strip_prefix(flag).filter(|_| joins) {
            (*word, value.to_string())
        } else {
            return false;
        };
        let expands = !source.starts_with('\'') && !source.contains("'$");
        !value.is_empty()
            && !value.starts_with(['<', '{'])
            && !(expands && value.starts_with(['$', '`']))
    })
}

/// The tracked files that could hold one of the three, as `(path, text)`. `git grep`
/// reads the tracked files, binary ones included; the rules above decide.
fn candidate_files() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("git")
        .args(["grep", "--text", "-l", "-z", "-i", "-F"])
        .args(["-e", HOME_PREFIX, "-e", DEFAULT_PASSWORD])
        .args(["-e", "idrac_", "-e", "ipmi_", "-e", "bmc_"])
        .args(["-e", "racadm", "-e", "ipmitool"])
        .args(["-e", "/Users/", "-e", "-Users-"])
        .current_dir(root)
        .output()
        .expect("search the tracked files");
    assert!(output.status.success(), "git grep failed or found no file");
    String::from_utf8(output.stdout)
        .expect("tracked paths are UTF-8")
        .split_terminator('\0')
        .map(|path| {
            let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
            (
                path.to_string(),
                String::from_utf8_lossy(&bytes).into_owned(),
            )
        })
        .collect()
}

#[test]
fn tracked_files_hold_no_private_site_value() {
    let files = candidate_files();
    assert!(
        files
            .iter()
            .any(|(path, _)| path == "scripts/metal/metal-machine"),
        "the search missed the metal tools' site lookups, so it proves nothing"
    );
    // The report names the place and the kind, and leaves the value out.
    let rules: [(Rule, &str); 3] = [
        (home_addresses, "home LAN address"),
        (controller_credentials, "controller credential"),
        (home_directories, "home directory path"),
    ];
    let mut violations = Vec::new();
    for (path, text) in &files {
        for (rule, kind) in rules {
            for at in rule(text) {
                let number = text[..at].matches('\n').count() + 1;
                violations.push(format!("{path}:{number}: {kind}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "private values in tracked files (redact them, or move them to the untracked site file):\n{}",
        violations.join("\n")
    );
}

/// Asserts that a rule finds each text of the first list and none of the second.
fn check_rule(rule: Rule, found: &[String], allowed: &[String]) {
    let missed: Vec<_> = found.iter().filter(|text| rule(text).is_empty()).collect();
    let flagged: Vec<_> = allowed
        .iter()
        .filter(|text| !rule(text).is_empty())
        .collect();
    assert!(
        missed.is_empty() && flagged.is_empty(),
        "missed {missed:#?}\nflagged {flagged:#?}"
    );
}

#[test]
fn a_home_address_is_found_and_generic_addresses_are_not() {
    check_rule(
        home_addresses,
        &[
            format!("ssh {HOME_PREFIX}7"),
            format!("{HOME_PREFIX}0/24"),
            format!("host=\"{HOME_PREFIX}x\""),
            format!("10.0.2.2 then {HOME_PREFIX}44:80"),
            format!("NO_PROXY=.{HOME_PREFIX}7"),
        ],
        &[
            "10.0.2.15".to_string(),
            "192.0.2.66".to_string(),
            "version 10.0.1".to_string(),
            format!("1{HOME_PREFIX}7"),
            format!("3.{HOME_PREFIX}7"),
            format!("{HOME_PREFIX} end"),
        ],
    );
}

#[test]
fn a_named_home_directory_is_found_and_a_template_is_not() {
    let path = concat!("/Us", "ers/");
    let dashed = concat!("-Us", "ers-");
    check_rule(
        home_directories,
        &[
            format!("objdump: {path}operator1/bin/llvm-objdump"),
            format!("/tmp/{dashed}operator1-code/target"),
        ],
        &[
            format!("{path}someone/code"),
            format!("/tmp/{dashed}someone-code/target"),
            format!("{path}$USER/Parallels"),
            format!("if '{path}' in contents:"),
            "docs/users/design.md".to_string(),
        ],
    );
}

#[test]
fn a_literal_credential_is_found_and_a_site_lookup_is_not() {
    let password = concat!("IDRAC_", "PASSWORD");
    let host = concat!("BMC_", "HOST");
    check_rule(
        controller_credentials,
        &[
            format!("{password}=example1"),
            format!("export {password}=\"#example1\""),
            format!("'{password}': 'example1'"),
            format!("{password}='$example1'"),
            format!("site['{password}'] = 'example1'"),
            format!("site[{password}]=example1"),
            format!("{{\"{password}\":\n  \"example1\"}}"),
            format!("{password}=\\\nexample1"),
            format!("{host}: controller7"),
            format!("{host}=10.0.2.15 {password}=example1"),
            format!("{password}=10.0.2.15"),
            format!("racadm -r 192.0.2.66 -u admin {} example1 getsysinfo", "-p"),
            format!("ipmitool -H 192.0.2.66 {} 'example1' power status", "-P"),
            format!("ipmitool '{}' example1 power status", "-P"),
            format!("ipmitool {}example1 power status", "-P"),
            format!("ipmitool {} '$example1' power status", "-P"),
            format!("ipmitool -H bmc \\\n  {} example1 power status", "-P"),
            format!("run(['ipmitool', '{}', 'example1'])", "-P"),
            format!("log in as root/{DEFAULT_PASSWORD}"),
        ],
        &[
            "IPMI_PASSWORD=\"$IDRAC_PASSWORD\"".to_string(),
            "environment = dict(os.environ, IPMI_PASSWORD=self.site['IDRAC_PASSWORD'])".to_string(),
            "self.base = 'https://' + site['IDRAC_HOST']".to_string(),
            "for value in (self.site['IDRAC_PASSWORD'], 'fixturehost'):".to_string(),
            "site['IDRAC_PASSWORD'] = password".to_string(),
            "if site['IDRAC_USER'] == user:".to_string(),
            "IDRAC_USER=fixtureauto".to_string(),
            format!("{password}=\n{host}=\n"),
            format!("{host}=10.0.2.15"),
            format!("\"{host}\": \"198.51.100.7\""),
            "ipmitool -H \"$IDRAC_HOST\" -U \"$IDRAC_USER\" -E sol activate".to_string(),
            format!("ipmitool {}\"$IDRAC_PASSWORD\" power status", "-P"),
            format!("run(['ipmitool', '{}', password])", "-P"),
        ],
    );
}
