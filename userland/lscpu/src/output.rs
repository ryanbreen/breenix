//! lscpu(1) --json and --hierarchic. Layout and value types follow
//! bcapture --linux lscpu -J, -Je and -JC. Keep native bytes intact.
use bu_diag::Reports;
pub type Row = Vec<Vec<u8>>;
fn quote(buf: &mut Vec<u8>, s: &[u8]) {
    buf.push(b'"');
    for &b in s {
        match b {
            b'"' | b'\\' => buf.extend([b'\\', b]),
            0..=31 => buf.extend(format!("\\u{b:04x}").bytes()),
            _ => buf.push(b),
        }
    }
    buf.push(b'"')
}
fn indent(buf: &mut Vec<u8>, level: usize) {
    buf.push(b'\n');
    buf.resize(buf.len() + level * 3, b' ')
}
fn array(buf: &mut Vec<u8>, rows: &[Row], header: &Row, depth: usize) {
    buf.push(b'[');
    for (n, row) in rows.iter().enumerate() {
        if n == 0 {
            indent(buf, depth + 1)
        } else {
            buf.push(b',')
        }
        buf.push(b'{');
        for (i, (key, cell)) in header.iter().zip(row).enumerate() {
            if i > 0 {
                buf.push(b',')
            }
            indent(buf, depth + 2);
            let key = key.to_ascii_lowercase();
            quote(buf, &key);
            buf.extend(b": ");
            match key.as_slice() {
                b"cpu" | b"core" | b"socket" | b"level" if cell.iter().all(u8::is_ascii_digit) => {
                    buf.extend(cell)
                }
                b"online" => buf.extend(if cell == b"yes" {
                    b"true".as_slice()
                } else {
                    b"false"
                }),
                _ => quote(buf, cell),
            }
        }
        if let Some(children) = row.get(header.len()) {
            buf.push(b',');
            indent(buf, depth + 2);
            buf.extend(b"\"children\": ");
            buf.extend(children);
        }
        indent(buf, depth + 1);
        buf.push(b'}')
    }
    indent(buf, depth);
    buf.push(b']')
}
pub fn json(out: &mut Reports, name: &str, header: &Row, rows: &[Row]) {
    let mut buf = format!("{{\n   \"{name}\": ").into_bytes();
    array(&mut buf, rows, header, 1);
    out.bytes(&[&buf, b"\n}\n"])
}
pub fn summary(out: &mut Reports, fields: Vec<Row>, tree: bool, as_json: bool) {
    let header = vec![b"field".to_vec(), b"data".to_vec()];
    let mut groups: Vec<Row> = vec![];
    let mut children = vec![];
    let finish = |groups: &mut Vec<Row>, children: &mut Vec<Row>| {
        if !children.is_empty() {
            let mut data = vec![];
            array(&mut data, children, &header, 3);
            groups.last_mut().unwrap().push(data);
            children.clear()
        }
    };
    let is_child = |row: &Row| {
        tree && !matches!(
            row[0].as_slice(),
            b"Architecture:"
                | b"CPU(s):"
                | b"Vendor ID:"
                | b"Model name:"
                | b"Caches (sum of all):"
        )
    };
    let width = fields
        .iter()
        .map(|row| row[0].len() + 2 * usize::from(is_child(row)) + 1)
        .max()
        .unwrap_or_default();
    for row in fields {
        let child = is_child(&row);
        if !as_json {
            let mut label = if child { b"  ".to_vec() } else { vec![] };
            label.extend(&row[0]);
            label.resize(width, b' ');
            out.bytes(&[&label, &row[1], b"\n"])
        } else if child {
            children.push(row)
        } else {
            finish(&mut groups, &mut children);
            groups.push(row)
        }
    }
    if as_json {
        finish(&mut groups, &mut children);
        json(out, "lscpu", &header, &groups)
    }
}
pub fn table(out: &mut Reports, rows: &[Row], raw: bool, csv: bool) {
    let widths: Vec<_> = (0..rows[0].len())
        .map(|i| rows.iter().map(|r| r[i].len()).max().unwrap())
        .collect();
    for row in rows {
        let mut line = vec![];
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                line.push(if csv { b',' } else { b' ' })
            }
            if !csv && !raw {
                line.resize(line.len() + widths[i] - cell.len(), b' ')
            }
            line.extend(cell)
        }
        out.bytes(&[&line, b"\n"])
    }
}
