//! Which (command, option) pairs the batteries exercise, counted against the
//! options inventory (tools/breplay/options.tsv): `battery --coverage`.
//!
//! Each step's option words are read as the command would parse them. A long
//! option is matched whole or by a unique prefix, a word such as `-type=MX`
//! or `-nv` is tried whole, and anything else starting with one dash is a
//! cluster of short options, ending at the first one that takes an argument.
//! An option whose required argument is not attached takes the next word as
//! that argument, before the word after it is read. A word such as `-2` that
//! names no option is a negative number (`seq 10 -2 1`), not an option.
use crate::script::{option_word, Script};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq)]
enum Argument {
    None,
    Required,
    Optional,
}

/// One inventory row: the names it covers, its option groups (each a list of
/// spellings, with the argument each spelling takes), and the spellings in
/// its daily column.
struct Row {
    groups: Vec<Vec<(String, Argument)>>,
    daily: BTreeSet<String>,
}

fn parse_inventory(text: &str) -> BTreeMap<String, Row> {
    let mut rows = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let (Some(names), Some(daily), Some(full)) = (fields.first(), fields.get(1), fields.get(2)) else {
            continue;
        };
        let groups = full
            .split(' ')
            .filter(|g| !g.is_empty())
            .map(|g| {
                g.split(',')
                    .map(|s| {
                        let argument = match s.as_bytes().last() {
                            Some(b':') => Argument::Required,
                            Some(b'?') => Argument::Optional,
                            _ => Argument::None,
                        };
                        (s.trim_end_matches([':', '?']).to_owned(), argument)
                    })
                    .collect()
            })
            .collect::<Vec<_>>();
        let daily = daily.split(' ').filter(|d| !d.is_empty()).map(str::to_owned).collect::<BTreeSet<_>>();
        for name in names.split(',') {
            rows.insert(
                name.to_owned(),
                Row {
                    groups: groups.clone(),
                    daily: daily.clone(),
                },
            );
        }
    }
    rows
}

impl Row {
    /// The group with SPELLING, and the argument that spelling takes.
    fn find(&self, spelling: &str) -> Option<(usize, Argument)> {
        self.groups.iter().enumerate().find_map(|(i, g)| g.iter().find(|(s, _)| s == spelling).map(|&(_, a)| (i, a)))
    }

    /// The groups a word selects (an unmatched part comes back as `?PART`),
    /// and whether the next word is the last option's argument.
    fn groups_of(&self, word: &str) -> (Vec<Result<usize, String>>, bool) {
        let key = word.split_once('=').map_or(word, |(k, _)| k);
        // The next word is the argument of an option that requires one, unless
        // the word gave it after `=`; dig's +FLAG=VALUE never takes the next.
        let next = |argument| argument == Argument::Required && key.len() == word.len() && !key.starts_with('+');
        if let Some((index, argument)) = self.find(key) {
            return (vec![Ok(index)], next(argument));
        }
        // dig's +noFLAG clears +FLAG.
        if let Some(flag) = key.strip_prefix("+no") {
            return (vec![self.find(&format!("+{flag}")).map(|(i, _)| i).ok_or(key.to_owned())], false);
        }
        let digits = key.len() > 1 && key.starts_with('-') && key.as_bytes()[1].is_ascii_digit();
        // head -5, pr -2: the inventory's @-NUM group.
        if digits && key[1..].bytes().all(|b| b.is_ascii_digit()) {
            if let Some((index, _)) = self.find("@-NUM") {
                return (vec![Ok(index)], false);
            }
        }
        // seq 10 -2 1: a negative number where no option starts with the digit.
        if digits
            && key[1..].bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && self.find(&key[..2]).is_none()
        {
            return (Vec::new(), false);
        }
        // A single-dash word with a value (-port=53) is one option, not a cluster.
        if key.len() != word.len() && !key.starts_with("--") {
            return (vec![Err(key.to_owned())], false);
        }
        if key.starts_with("--") {
            let matches: Vec<(usize, Argument)> = self
                .groups
                .iter()
                .enumerate()
                .filter_map(|(i, g)| g.iter().find(|(s, _)| s.starts_with("--") && s.starts_with(key)).map(|&(_, a)| (i, a)))
                .collect();
            return match matches.as_slice() {
                [(index, argument)] => (vec![Ok(*index)], next(*argument)),
                _ => (vec![Err(key.to_owned())], false),
            };
        }
        if !key.starts_with('-') {
            return (vec![Err(key.to_owned())], false);
        }
        let mut out = Vec::new();
        for (at, c) in word.char_indices().skip(1) {
            match self.find(&format!("-{c}")) {
                Some((index, argument)) => {
                    out.push(Ok(index));
                    if argument != Argument::None {
                        // The rest of the word is the argument; with none left,
                        // a required argument is the next word.
                        let last = at + c.len_utf8() == word.len();
                        return (out, last && argument == Argument::Required);
                    }
                }
                None => {
                    out.push(Err(format!("-{c}")));
                    break;
                }
            }
        }
        (out, false)
    }
}

/// The coverage table for BATTERIES, as `coverage.tsv`.
pub fn table(inventory: &str, batteries: &[Script]) -> Result<String, String> {
    let rows = parse_inventory(inventory);
    // command -> option label -> batteries
    let mut seen: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    let mut totals: BTreeMap<String, (BTreeSet<usize>, usize, usize, usize)> = BTreeMap::new();
    for script in batteries {
        for (number, step) in &script.steps {
            for (name, words) in script.step_commands(step).map_err(|e| format!("{}: line {number}: {e}", script.name))? {
                let entry = seen.entry(name.clone()).or_default();
                entry.entry("-".into()).or_default().insert(script.name.clone());
                let option = |word: &String| option_word(&name, word.as_bytes()).ok().flatten();
                let Some(row) = rows.get(&name) else {
                    for word in words.iter().filter_map(option) {
                        entry.entry(format!("?{word}")).or_default().insert(script.name.clone());
                    }
                    continue;
                };
                let daily_group = |g: &Vec<(String, Argument)>| g.iter().any(|(s, _)| row.daily.contains(s));
                let total = totals.entry(name.clone()).or_insert_with(|| {
                    (BTreeSet::new(), 0, row.groups.len(), row.groups.iter().filter(|g| daily_group(g)).count())
                });
                let mut words = words.iter();
                while let Some(word) = words.next() {
                    if option(word).is_none() {
                        continue;
                    }
                    let (groups, argument) = row.groups_of(word);
                    for group in groups {
                        let label = match group {
                            Ok(index) => {
                                total.0.insert(index);
                                row.groups[index][0].0.clone()
                            }
                            Err(part) => format!("?{part}"),
                        };
                        entry.entry(label).or_default().insert(script.name.clone());
                    }
                    if argument {
                        words.next();
                    }
                }
                total.1 = total.0.iter().filter(|&&i| daily_group(&row.groups[i])).count();
            }
        }
    }
    let mut out = String::from(
        "# Generated by `battery --coverage=tools/breplay/options.tsv userland/batteries/*/`; do not edit.\n\
         # Each command the batteries run, each inventory option group they use (named by its first\n\
         # spelling; `-` is the command itself, `?WORD` a word the inventory does not list), and the\n\
         # batteries that use it. The `#total` rows count groups covered against the inventory row.\n\
         command\toption\tbatteries\n",
    );
    for (name, options) in &seen {
        for (option, users) in options {
            let users: Vec<&str> = users.iter().map(String::as_str).collect();
            out.push_str(&format!("{name}\t{option}\t{}\n", users.join(",")));
        }
    }
    let (mut covered, mut all, mut daily_covered, mut daily_all) = (0, 0, 0, 0);
    for (name, (groups, daily, total, daily_total)) in &totals {
        out.push_str(&format!(
            "#total\t{name}\tfull {}/{total}\tdaily {daily}/{daily_total}\n",
            groups.len()
        ));
        covered += groups.len();
        all += total;
        daily_covered += daily;
        daily_all += daily_total;
    }
    out.push_str(&format!(
        "#total\tall {} commands\tfull {covered}/{all}\tdaily {daily_covered}/{daily_all}\n",
        totals.len()
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVENTORY: &str = "# comment\n\
        sort\t-n -k\t-n,--numeric-sort -k:,--key: -r,--reverse -t:,--field-separator:\n\
        curl\t-s -S\t-s,--silent -S,--show-error -w:,--write-out: -T:,--upload-file:\n\
        nslookup\t-type\t-type:,-querytype:\n\
        head\t-n\t-n:,--lines: @-NUM\n\
        dig\t+short\t+short +all\n";

    fn script(name: &str, steps: &[&str]) -> Script {
        Script {
            name: name.into(),
            steps: steps.iter().enumerate().map(|(i, s)| (i + 1, s.as_bytes().to_vec())).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn words_map_to_inventory_groups() {
        let a = script(
            "a",
            &["sort -rn -t, -k2 x | sort --numeric x", "curl -sS -w '%{x}' u", "nslookup -type=MX -port=5 n"],
        );
        let b = script("b", &["sort -z x", "rev x", "head -5 x", "dig +noall +short x"]);
        let table = table(INVENTORY, &[a, b]).unwrap();
        let rows: Vec<&str> = table.lines().filter(|l| !l.starts_with('#')).skip(1).collect();
        assert_eq!(
            rows,
            [
                "curl\t-\ta",
                "curl\t-S\ta",
                "curl\t-s\ta",
                "curl\t-w\ta",
                "dig\t+all\tb",
                "dig\t+short\tb",
                "dig\t-\tb",
                "head\t-\tb",
                "head\t@-NUM\tb",
                "nslookup\t-\ta",
                "nslookup\t-type\ta",
                "nslookup\t?-port\ta",
                "rev\t-\tb",
                "sort\t-\ta,b",
                "sort\t-k\ta",
                "sort\t-n\ta",
                "sort\t-r\ta",
                "sort\t-t\ta",
                "sort\t?-z\tb",
            ]
        );
        assert!(table.contains("#total\tsort\tfull 4/4\tdaily 2/2\n"), "{table}");
        assert!(table.contains("#total\tcurl\tfull 3/4\tdaily 2/2\n"), "{table}");
        assert!(table.contains("#total\thead\tfull 1/2\tdaily 0/1\n"), "{table}");
        assert!(table.ends_with("#total\tall 5 commands\tfull 11/13\tdaily 6/7\n"), "{table}");
    }

    /// An option's argument is never read as an option, and a negative
    /// number is an operand unless an option starts with its digit.
    #[test]
    fn arguments_are_not_options() {
        const INVENTORY: &str = "head\t-n\t-c:,--bytes: -n:,--lines: -v @-NUM\n\
            seq\t-s\t-s:,--separator: -w\n\
            comm\t-1\t-1 -2 -3\n\
            xargs\t-n\t-e?,-E: -n: -r\n\
            find\t-name\t-name: -perm: -print\n";
        let a = script(
            "a",
            &[
                "head -c -200 x",
                "head --lines -3 x",
                "head --bytes=-4 -v x",
                "head -n-1 -v x",
                "seq 10 -2 1",
                "seq -s -1 3",
                "comm -12 x y",
                "xargs -E -n -r < x",
                "xargs -e-r -n 1 < x",
                "find . -perm -u+x -name -print -print",
            ],
        );
        let table = table(INVENTORY, &[a]).unwrap();
        let rows: Vec<&str> = table.lines().filter(|l| !l.starts_with('#')).skip(1).collect();
        assert_eq!(
            rows,
            [
                "comm\t-\ta",
                "comm\t-1\ta",
                "comm\t-2\ta",
                "echo\t-\ta",
                "find\t-\ta",
                "find\t-name\ta",
                "find\t-perm\ta",
                "find\t-print\ta",
                "head\t-\ta",
                "head\t-c\ta",
                "head\t-n\ta",
                "head\t-v\ta",
                "seq\t-\ta",
                "seq\t-s\ta",
                "xargs\t-\ta",
                "xargs\t-e\ta",
                "xargs\t-n\ta",
                "xargs\t-r\ta",
            ]
        );
    }
}
