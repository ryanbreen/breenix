//! The tables util-linux's listing commands print: aligned columns, raw
//! words, NAME="value" pairs, and JSON, with an optional tree.
//!
//! The layout is util-linux 2.41.5's, observed as a black box through lsmem,
//! lsns, and losetup.
#![forbid(unsafe_code)]
use bu_locale::{units, wcwidth};
use std::io::{self, Write};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    /// JSON shows it without quotes, and a table aligns it to the right.
    Number,
    /// JSON shows `true` for the cell `1` or `yes`, and `false` for any other.
    Flag,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Column {
    pub name: &'static str,
    pub kind: Kind,
    /// Align it to the right in a table.
    pub right: bool,
    /// The least width of its cells. A heading wider than every cell sets the
    /// width alone.
    pub least: usize,
}

impl Column {
    pub const fn text(name: &'static str) -> Self {
        Self { name, kind: Kind::Text, right: false, least: 0 }
    }
    pub const fn number(name: &'static str, least: usize) -> Self {
        Self { name, kind: Kind::Number, right: true, least }
    }
    pub const fn flag(name: &'static str) -> Self {
        Self { name, kind: Kind::Flag, right: true, least: 1 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Format {
    #[default]
    Table,
    Raw,
    Pairs,
    Json,
}

/// Which row each row hangs from, and the column that shows it.
pub struct Tree {
    pub column: usize,
    pub parents: Vec<Option<usize>>,
    pub ascii: bool,
}

/// Whether the locale cannot show line-drawing characters.
pub fn ascii_only() -> bool {
    !["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .is_some_and(|value| value.to_ascii_lowercase().contains("utf"))
}

/// A row's cells, one for each column. An empty cell has no value. A newline
/// starts another line of the same cell.
pub type Row = Vec<Vec<u8>>;

#[derive(Default)]
pub struct Table {
    /// The name of the list in JSON.
    pub name: &'static str,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub tree: Option<Tree>,
}

/// The columns a comma-separated list names. An error holds the message, or
/// None for an empty list, which the reference refuses in silence.
pub fn list<T>(text: &[u8], find: impl Fn(&[u8]) -> Option<T>) -> Result<Vec<T>, Option<String>> {
    if text.is_empty() {
        return Err(None);
    }
    let mut found = Vec::new();
    let mut start = 0;
    for word in text.split(|&b| b == b',') {
        // The message names the rest of the list from the bad word on.
        found.push(find(word).ok_or_else(|| Some(format!("unknown column: {}", String::from_utf8_lossy(&escape(&text[start..], b"")))))?);
        start += word.len() + 1;
    }
    Ok(found)
}

/// Replace what could move the cursor with `\xHH`. The raw forms name their
/// separators in `special`, and keep only ASCII.
fn escape(text: &[u8], special: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for (c, bytes) in units(text) {
        let malformed = c == char::REPLACEMENT_CHARACTER && bytes.len() == 1;
        let raw = !special.is_empty() && (!c.is_ascii() || special.contains(&bytes[0]));
        if malformed || c.is_control() || raw {
            out.extend(bytes.iter().flat_map(|b| format!("\\x{b:02x}").into_bytes()));
        } else {
            out.extend(bytes);
        }
    }
    out
}

/// A string for JSON (RFC 8259). A malformed byte becomes U+FFFD.
fn json_string(text: &[u8]) -> String {
    let mut out = String::from("\"");
    for c in String::from_utf8_lossy(text).chars() {
        match c {
            '"' => out += "\\\"",
            '\\' => out += "\\\\",
            c if (c as u32) < 0x20 => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

fn width(text: &[u8]) -> usize {
    units(text).map(|(c, _)| wcwidth(c).max(0) as usize).sum()
}

impl Table {
    /// The rows in the order to print, each with its branch of the tree. A
    /// tree too deep to draw, or one with a cycle, prints as a plain list.
    fn order(&self) -> Vec<(usize, String)> {
        self.tree
            .as_ref()
            .and_then(|tree| bu_mount::columns::order(&tree.parents, tree.ascii).ok())
            .unwrap_or_else(|| (0..self.rows.len()).map(|i| (i, String::new())).collect())
    }

    fn branch<'a>(&self, column: usize, art: &'a str) -> &'a [u8] {
        match &self.tree {
            Some(tree) if tree.column == column => art.as_bytes(),
            _ => b"",
        }
    }

    pub fn print(&self, out: &mut dyn Write, format: Format, headings: bool) -> io::Result<()> {
        let names = || self.columns.iter().map(|column| column.name);
        match format {
            Format::Json => self.json(out),
            Format::Table => self.aligned(out, headings),
            Format::Raw => {
                if headings && !self.rows.is_empty() {
                    writeln!(out, "{}", names().collect::<Vec<_>>().join(" "))?;
                }
                for (i, art) in self.order() {
                    let words = self.rows[i].iter().enumerate().map(|(j, cell)| {
                        escape(&[self.branch(j, &art), &one_line(cell)].concat(), b" \\\"")
                    });
                    line(out, &words.collect::<Vec<_>>().join(&b' '))?;
                }
                Ok(())
            }
            Format::Pairs => {
                for (i, _) in self.order() {
                    let words = names().zip(&self.rows[i]).map(|(name, cell)| {
                        [name.as_bytes(), b"=\"", &escape(&one_line(cell), b"\\\""), b"\""].concat()
                    });
                    line(out, &words.collect::<Vec<_>>().join(&b' '))?;
                }
                Ok(())
            }
        }
    }

    fn aligned(&self, out: &mut dyn Write, headings: bool) -> io::Result<()> {
        // Each row is a list of cells, and each cell a list of lines.
        let mut lines: Vec<Vec<Vec<u8>>> = Vec::new();
        for (i, art) in self.order() {
            let cells: Vec<Vec<Vec<u8>>> = self.rows[i]
                .iter()
                .enumerate()
                .map(|(j, cell)| {
                    let first = self.branch(j, &art);
                    // Below a branch, only the lines to later rows go on.
                    let below = String::from_utf8_lossy(first).replace("|-", "| ").replace("├─", "│ ");
                    let below = below.replace("`-", "  ").replace("└─", "  ");
                    cell.split(|&b| b == b'\n')
                        .enumerate()
                        .map(|(n, text)| [if n == 0 { first } else { below.as_bytes() }, &escape(text, b"")].concat())
                        .collect()
                })
                .collect();
            for n in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
                lines.push(cells.iter().map(|cell| cell.get(n).cloned().unwrap_or_default()).collect());
            }
        }
        let widths: Vec<usize> = self
            .columns
            .iter()
            .enumerate()
            .map(|(j, column)| {
                let data = lines.iter().map(|cells| width(&cells[j])).max().unwrap_or(0);
                let heading = if headings { column.name.len() } else { 0 };
                if data < heading { heading } else { data.max(column.least) }
            })
            .collect();
        if headings && !lines.is_empty() {
            lines.insert(0, self.columns.iter().map(|column| column.name.into()).collect());
        }
        for cells in lines {
            let mut text = Vec::new();
            for (j, cell) in cells.iter().enumerate() {
                let last = j + 1 == cells.len();
                let pad = vec![b' '; widths[j].saturating_sub(width(cell))];
                if j > 0 {
                    text.push(b' ');
                }
                // A column that shows the tree starts at its left edge.
                let right = self.columns[j].right && self.tree.as_ref().is_none_or(|tree| tree.column != j);
                if right && !(last && cell.is_empty()) {
                    text.extend(&pad);
                }
                text.extend(cell);
                if !right && !last {
                    text.extend(&pad);
                }
            }
            line(out, &text)?;
        }
        Ok(())
    }

    fn json(&self, out: &mut dyn Write) -> io::Result<()> {
        let order = self.order();
        // Only a tree that can be drawn nests, so the depth has a bound.
        let nests = order.iter().any(|(_, art)| !art.is_empty());
        let mut children = vec![Vec::new(); self.rows.len() + 1];
        for (i, _) in order {
            let parent = self.tree.as_ref().filter(|_| nests).and_then(|tree| tree.parents[i]);
            children[parent.filter(|&p| p != i).unwrap_or(self.rows.len())].push(i);
        }
        writeln!(out, "{{\n   \"{}\": [", self.name)?;
        if self.rows.is_empty() {
            writeln!(out)?;
        }
        self.objects(out, &children, self.rows.len(), 6)?;
        out.write_all(b"   ]\n}\n")
    }

    fn objects(&self, out: &mut dyn Write, children: &[Vec<usize>], of: usize, indent: usize) -> io::Result<()> {
        for (n, &i) in children[of].iter().enumerate() {
            if n == 0 {
                write!(out, "{:indent$}", "")?;
            } else {
                out.write_all(b",")?;
            }
            out.write_all(b"{\n")?;
            let inner = indent + 3;
            for (j, (column, cell)) in self.columns.iter().zip(&self.rows[i]).enumerate() {
                let value = match column.kind {
                    Kind::Flag => (cell == b"1" || cell == b"yes").to_string(),
                    _ if cell.is_empty() => "null".into(),
                    Kind::Number => String::from_utf8_lossy(cell).into_owned(),
                    Kind::Text => json_string(&one_line(cell)),
                };
                let comma = if j + 1 < self.columns.len() || !children[i].is_empty() { "," } else { "" };
                writeln!(out, "{:inner$}\"{}\": {value}{comma}", "", column.name.to_ascii_lowercase())?;
            }
            if !children[i].is_empty() {
                writeln!(out, "{:inner$}\"children\": [", "")?;
                self.objects(out, children, i, inner + 3)?;
                writeln!(out, "{:inner$}]", "")?;
            }
            write!(out, "{:indent$}}}", "")?;
            if n + 1 == children[of].len() {
                out.write_all(b"\n")?;
            }
        }
        Ok(())
    }
}

/// A cell of several lines as one, which the raw forms and JSON need.
fn one_line(cell: &[u8]) -> Vec<u8> {
    cell.iter().map(|&b| if b == b'\n' { b',' } else { b }).collect()
}

fn line(out: &mut dyn Write, text: &[u8]) -> io::Result<()> {
    out.write_all(&[text, b"\n"].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[&[&str]]) -> Table {
        Table {
            name: "things",
            columns: vec![Column::number("ID", 4), Column::text("PATH"), Column::flag("RO"), Column::text("NAME")],
            rows: rows.iter().map(|row| row.iter().map(|cell| cell.as_bytes().to_vec()).collect()).collect(),
            tree: None,
        }
    }
    fn print(table: &Table, format: Format, headings: bool) -> String {
        let mut out = Vec::new();
        table.print(&mut out, format, headings).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_heading_wider_than_every_cell_sets_the_width_alone() {
        let short = table(&[&["7", "", "1", "a"]]);
        assert_eq!(print(&short, Format::Table, true), "ID PATH RO NAME\n 7       1 a\n");
        assert_eq!(print(&short, Format::Table, false), "   7  1 a\n");
        let long = table(&[&["77", "/run/a", "0", ""]]);
        assert_eq!(print(&long, Format::Table, true), "  ID PATH   RO NAME\n  77 /run/a  0 \n");
        assert_eq!(print(&table(&[]), Format::Table, true), "");
    }

    /// A terminal must never see a control byte from a path.
    #[test]
    fn unsafe_bytes_are_escaped_in_every_form() {
        let mut sample = table(&[&["1", "a b\x1b[31m\"\\é", "0", ""]]);
        sample.rows[0][3] = b"\xff".to_vec();
        assert_eq!(print(&sample, Format::Table, false), "   1 a b\\x1b[31m\"\\é 0 \\xff\n");
        assert_eq!(print(&sample, Format::Raw, false), "1 a\\x20b\\x1b[31m\\x22\\x5c\\xc3\\xa9 0 \\xff\n");
        assert_eq!(print(&sample, Format::Pairs, false), "ID=\"1\" PATH=\"a b\\x1b[31m\\x22\\x5c\\xc3\\xa9\" RO=\"0\" NAME=\"\\xff\"\n");
        let json = print(&sample, Format::Json, true);
        assert!(json.contains("\"path\": \"a b\\u001b[31m\\\"\\\\é\",\n"), "{json}");
        assert!(json.contains("\"name\": \"\u{fffd}\"\n"), "{json}");
    }

    #[test]
    fn a_cell_can_have_several_lines() {
        let sample = table(&[&["1", "/a\n/bc", "0", "x"], &["2", "/d", "1", "y"]]);
        assert_eq!(print(&sample, Format::Table, false), "   1 /a  0 x\n     /bc   \n   2 /d  1 y\n");
        assert_eq!(print(&sample, Format::Raw, false), "1 /a,/bc 0 x\n2 /d 1 y\n");
        assert!(print(&sample, Format::Json, false).contains("\"path\": \"/a,/bc\""));
    }

    #[test]
    fn rows_hang_from_their_parents() {
        let mut sample = table(&[&["1", "", "0", "a"], &["2", "", "0", "b"], &["3", "", "0", "c"], &["4", "", "0", "d"]]);
        let tree = |parents: &[Option<usize>], ascii| Some(Tree { column: 3, parents: parents.to_vec(), ascii });
        sample.tree = tree(&[None, Some(0), Some(0), Some(1)], true);
        assert_eq!(print(&sample, Format::Raw, false), "1  0 a\n2  0 |-b\n4  0 |\\x20`-d\n3  0 `-c\n");
        sample.tree = tree(&[None, Some(0), Some(0), Some(1)], false);
        assert!(print(&sample, Format::Table, false).ends_with("   4  0 │ └─d\n   3  0 └─c\n"));
        sample.columns.truncate(1);
        sample.rows.iter_mut().for_each(|row| row.truncate(1));
        assert_eq!(
            print(&sample, Format::Json, false),
            "{
   \"things\": [
      {
         \"id\": 1,
         \"children\": [
            {
               \"id\": 2,
               \"children\": [
                  {
                     \"id\": 4
                  }
               ]
            },{
               \"id\": 3
            }
         ]
      }
   ]
}
"
        );
        // Rows that name each other as parents still print.
        sample.tree = tree(&[Some(1), Some(0), None, None], true);
        assert_eq!(print(&sample, Format::Table, false), "   1\n   2\n   3\n   4\n");
        assert_eq!(print(&sample, Format::Json, false).matches("\"id\"").count(), 4);
    }

    #[test]
    fn a_list_names_known_columns() {
        let find = |word: &[u8]| ["A", "B"].into_iter().find(|name| name.as_bytes().eq_ignore_ascii_case(word));
        assert_eq!(list(b"b,A", find), Ok(vec!["B", "A"]));
        assert_eq!(list(b"a,x,b", find), Err(Some("unknown column: x,b".into())));
        assert_eq!(list(b"", find), Err(None));
    }
}
