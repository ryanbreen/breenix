//! Which (command, option) pairs the batteries exercise, counted against the
//! options inventory (tools/breplay/options.tsv): `battery --coverage`.
//!
//! Each step's option words are read as the command would parse them. A long
//! option is matched whole or by a unique prefix, a word such as `-type=MX`
//! or `-nv` is tried whole, and anything else starting with one dash is a
//! cluster of short options, ending at the first one that takes an argument.
use crate::script::Script;
use std::collections::{BTreeMap, BTreeSet};

/// One inventory row: the names it covers, its option groups (each a list of
/// spellings), and the spellings in its daily column.
struct Row {
    groups: Vec<(Vec<String>, bool)>,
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
                let argument = g.ends_with(':') || g.ends_with('?');
                let spellings = g
                    .split(',')
                    .map(|s| s.trim_end_matches([':', '?']).to_owned())
                    .collect();
                (spellings, argument)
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
    fn find(&self, spelling: &str) -> Option<usize> {
        self.groups.iter().position(|(s, _)| s.iter().any(|x| x == spelling))
    }

    /// The groups a word selects; an unmatched part comes back as `?PART`.
    fn groups_of(&self, word: &str) -> Vec<Result<usize, String>> {
        let key = word.split_once('=').map_or(word, |(k, _)| k);
        if let Some(index) = self.find(key) {
            return vec![Ok(index)];
        }
        // dig's +noFLAG clears +FLAG.
        if let Some(flag) = key.strip_prefix("+no") {
            return vec![self.find(&format!("+{flag}")).ok_or(key.to_owned())];
        }
        // head -5, pr -2: the inventory's @-NUM group.
        if key.len() > 1 && key.starts_with('-') && key[1..].bytes().all(|b| b.is_ascii_digit()) {
            if let Some(index) = self.find("@-NUM") {
                return vec![Ok(index)];
            }
        }
        // A single-dash word with a value (-port=53) is one option, not a cluster.
        if key.len() != word.len() && !key.starts_with("--") {
            return vec![Err(key.to_owned())];
        }
        if key.starts_with("--") {
            let matches: Vec<usize> = (0..self.groups.len())
                .filter(|&i| self.groups[i].0.iter().any(|s| s.starts_with("--") && s.starts_with(key)))
                .collect();
            return vec![match matches.as_slice() {
                [one] => Ok(*one),
                _ => Err(key.to_owned()),
            }];
        }
        if !key.starts_with('-') {
            return vec![Err(key.to_owned())];
        }
        let mut out = Vec::new();
        for c in word[1..].chars() {
            match self.find(&format!("-{c}")) {
                Some(index) => {
                    out.push(Ok(index));
                    if self.groups[index].1 {
                        break;
                    }
                }
                None => {
                    out.push(Err(format!("-{c}")));
                    break;
                }
            }
        }
        out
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
                let Some(row) = rows.get(&name) else {
                    for word in words {
                        entry.entry(format!("?{word}")).or_default().insert(script.name.clone());
                    }
                    continue;
                };
                let total = totals.entry(name.clone()).or_insert_with(|| {
                    let daily = row.groups.iter().filter(|(s, _)| s.iter().any(|x| row.daily.contains(x))).count();
                    (BTreeSet::new(), 0, row.groups.len(), daily)
                });
                for word in words {
                    for group in row.groups_of(&word) {
                        let label = match group {
                            Ok(index) => {
                                total.0.insert(index);
                                row.groups[index].0[0].clone()
                            }
                            Err(part) => format!("?{part}"),
                        };
                        entry.entry(label).or_default().insert(script.name.clone());
                    }
                }
                total.1 = total.0.iter().filter(|&&i| row.groups[i].0.iter().any(|x| row.daily.contains(x))).count();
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
}
