//! This repository is public: no tracked file may hold a home LAN address or a
//! management-controller credential.
//!
//! Site values live in the untracked site file the metal scripts read
//! (`docs/metal/README.md`, "Files"). QEMU's user network (10.0.2.0/24) and the
//! documentation ranges (RFC 5737) are generic and allowed.

use std::process::Command;

/// The home network's first three octets, spelled so this source does not match.
const HOME_PREFIX: &str = concat!("10.0.", "1.");

/// The controller vendor's default password, spelled the same way.
const DEFAULT_PASSWORD: &str = concat!("cal", "vin");

/// The values the redaction fixture and the metal tools' tests invent. They are
/// allowed by value, not by file, so a real value in those files still fails.
const INVENTED: [&str; 6] = [
    "192.0.2.66",
    "fixtureauto",
    "Fx9kQ2mPz7Lr4Wt8Vb3N",
    "private-fixture",
    "u",
    "p",
];

/// The prefix followed by a host number, `x` or `*`, and not itself the tail of
/// a longer dotted number.
fn holds_home_address(line: &str) -> bool {
    line.match_indices(HOME_PREFIX).any(|(at, _)| {
        !line[..at].ends_with(|c: char| c.is_ascii_digit() || c == '.')
            && line[at + HOME_PREFIX.len()..]
                .starts_with(|c: char| c.is_ascii_digit() || "xX*".contains(c))
    })
}

/// A literal controller address, account or password: a site-file key given a
/// value in shell, JSON, YAML or Python spelling, a vendor tool given a password
/// on its command line, or the vendor's default login.
fn holds_controller_credential(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    for prefix in ["IDRAC_", "IPMI_", "BMC_"] {
        for field in ["HOST", "USER", "PASSWORD"] {
            let name = format!("{prefix}{field}");
            if upper
                .match_indices(&name)
                .any(|(at, _)| assigns_literal(&line[at + name.len()..]))
            {
                return true;
            }
        }
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    for (tool, flag) in [("racadm", "-p"), ("ipmitool", "-P")] {
        if words.iter().any(|word| word.ends_with(tool))
            && words.windows(2).any(|pair| {
                pair[0] == flag
                    && !pair[1]
                        .trim_start_matches(['"', '\''])
                        .starts_with(['$', '<'])
            })
        {
            return true;
        }
    }
    let default = DEFAULT_PASSWORD.to_ascii_uppercase();
    ["/", ":", " / "]
        .iter()
        .any(|between| upper.contains(&format!("ROOT{between}{default}")))
}

/// Whether the text after a name assigns it a literal that is not invented: a
/// quoted value, or a bare word. A variable (`"$NAME"`) or an expression
/// (`site['NAME']`) is a lookup.
fn assigns_literal(after: &str) -> bool {
    let rest = after.trim_start_matches(['"', '\'']).trim_start();
    let Some(value) = rest.strip_prefix(['=', ':']) else {
        return false;
    };
    let value = value.trim_start().trim_start_matches('\\');
    let literal = match value.chars().next() {
        Some(quote @ ('"' | '\'')) => value[1..].split(quote).next().unwrap_or(""),
        _ => {
            let word = value
                .split(|c: char| c.is_whitespace() || ",\"'".contains(c))
                .next()
                .unwrap_or("");
            if word.contains(['[', '(', '{']) {
                return false;
            }
            word
        }
    };
    !literal.is_empty() && !literal.starts_with(['$', '<', '`']) && !INVENTED.contains(&literal)
}

/// The tracked lines that could hold one of the two, as `(path, line number, text)`.
/// `git grep` reads the tracked files, binary ones included; the rules above decide.
fn candidate_lines() -> Vec<(String, String, String)> {
    let output = Command::new("git")
        .args(["grep", "--text", "-n", "-z", "-i", "-F"])
        .args(["-e", HOME_PREFIX, "-e", DEFAULT_PASSWORD])
        .args(["-e", "idrac_", "-e", "ipmi_", "-e", "bmc_"])
        .args(["-e", "racadm", "-e", "ipmitool"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("search the tracked files");
    assert!(output.status.success(), "git grep failed or found no line");
    output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|record| !record.is_empty())
        .map(|record| {
            let text = String::from_utf8_lossy(record);
            let mut fields = text.splitn(3, '\0').map(str::to_string);
            let mut next = || fields.next().expect("path, line number and text");
            (next(), next(), next())
        })
        .collect()
}

#[test]
fn tracked_files_hold_no_home_address_or_controller_credential() {
    let lines = candidate_lines();
    assert!(
        lines
            .iter()
            .any(|(path, _, _)| path == "scripts/metal/metal-machine"),
        "the search missed the metal tools' site lookups, so it proves nothing"
    );
    // The report names the place and the kind, and leaves the value out.
    let mut violations = Vec::new();
    for (path, number, text) in &lines {
        if holds_home_address(text) {
            violations.push(format!("{path}:{number}: home LAN address"));
        }
        if holds_controller_credential(text) {
            violations.push(format!("{path}:{number}: controller credential"));
        }
    }
    assert!(
        violations.is_empty(),
        "private site values in tracked files (move them to the untracked site file):\n{}",
        violations.join("\n")
    );
}

#[test]
fn a_home_address_is_found_and_generic_addresses_are_not() {
    for text in [
        format!("ssh {HOME_PREFIX}7"),
        format!("{HOME_PREFIX}0/24"),
        format!("host=\"{HOME_PREFIX}x\""),
        format!("10.0.2.2 then {HOME_PREFIX}44:80"),
    ] {
        assert!(holds_home_address(&text), "missed {text}");
    }
    for text in [
        "10.0.2.15".to_string(),
        "192.0.2.66".to_string(),
        "version 10.0.1".to_string(),
        format!("1{HOME_PREFIX}7"),
        format!("3.{HOME_PREFIX}7"),
        format!("{HOME_PREFIX} end"),
    ] {
        assert!(!holds_home_address(&text), "flagged {text}");
    }
}

#[test]
fn a_literal_credential_is_found_and_a_site_lookup_is_not() {
    let password = concat!("IDRAC_", "PASSWORD");
    let host = concat!("BMC_", "HOST");
    for text in [
        format!("{password}=example1"),
        format!("export {password}=\"#example1\""),
        format!("'{password}': 'example1'"),
        format!("{host}: 198.51.100.7"),
        format!("racadm -r 192.0.2.66 -u admin {} example1 getsysinfo", "-p"),
        format!("ipmitool -H 192.0.2.66 {} 'example1' power status", "-P"),
        format!("log in as root/{DEFAULT_PASSWORD}"),
    ] {
        assert!(holds_controller_credential(&text), "missed {text}");
    }
    for text in [
        "IPMI_PASSWORD=\"$IDRAC_PASSWORD\"",
        "environment = dict(os.environ, IPMI_PASSWORD=self.site['IDRAC_PASSWORD'])",
        "self.base = 'https://' + site['IDRAC_HOST']",
        "for value in (self.site['IDRAC_PASSWORD'], 'fixturehost'):",
        "IDRAC_USER=fixtureauto",
        "ipmitool -H \"$IDRAC_HOST\" -U \"$IDRAC_USER\" -E sol activate",
    ] {
        assert!(!holds_controller_credential(text), "flagged {text}");
    }
}
