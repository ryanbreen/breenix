//! Each expected record is the PIO_CMAP record the reference sent for the
//! same input, and each refusal its message, observed with its requests
//! answered by a stand-in console (suite/README.md).
use super::*;

const ROW: &str = "1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16";

fn hex(record: &[u8]) -> String {
    record.iter().map(|b| format!("{b:02x}")).collect()
}

/// The record for three equal rows 1 to 16, with the first value of row 2
/// (colour 1's green) replaced.
fn ramp(green: u8) -> String {
    let mut record: Vec<u8> = (1..=16).flat_map(|v| [v, v, v]).collect();
    record[1] = green;
    hex(&record)
}

fn rows(rows: &[&str], end: &str) -> Vec<u8> {
    (rows.join("\n") + end).into_bytes()
}

#[test]
fn vga_is_the_manual_page_palette() {
    let decimal = "0,170,0,170,0,170,0,170,85,255,85,255,85,255,85,255\n\
                   0,0,170,85,0,0,170,170,85,85,255,255,85,85,255,255\n\
                   0,0,0,0,170,170,170,170,85,85,85,85,255,255,255,255\n";
    let expected = "000000aa000000aa00aa55000000aaaa00aa00aaaaaaaaaa555555ff555555ff55ffff555555ffff55ff55ffffffffff";
    assert_eq!(hex(&VGA), expected);
    assert_eq!(hex(&parse(decimal.as_bytes()).unwrap()), expected);
    let upper = "#000000\n#AA0000\n#00AA00\n#AA5500\n#0000AA\n#AA00AA\n#00AAAA\n#AAAAAA\n\
                 #555555\n#FF5555\n#55FF55\n#FFFF55\n#5555FF\n#FF55FF\n#55FFFF\n#FFFFFF\n";
    assert_eq!(hex(&parse(upper.as_bytes()).unwrap()), expected);
    assert_eq!(
        hex(&parse(upper.to_lowercase().as_bytes()).unwrap()),
        expected
    );
}

#[test]
fn decimal_values_keep_their_low_byte() {
    let ok = |text: Vec<u8>| hex(&parse(&text).unwrap());
    assert_eq!(ok(rows(&[ROW, ROW, ROW], "\n")), ramp(1));
    assert_eq!(
        ok(rows(&[ROW, &ROW.replacen('1', "-1", 1), ROW], "\n")),
        ramp(0xff)
    );
    assert_eq!(
        ok(rows(&[ROW, &ROW.replacen('1', "+1", 1), ROW], "\n")),
        ramp(1)
    );
    assert_eq!(
        ok(rows(&[ROW, &ROW.replacen('1', "4294967297", 1), ROW], "\n")),
        ramp(1)
    );
    assert_eq!(
        ok(rows(
            &[ROW, &ROW.replacen('1', "99999999999999999999", 1), ROW],
            "\n"
        )),
        ramp(0xff)
    );
    assert_eq!(
        ok(rows(&[ROW, &ROW.replacen('1', "256", 1), ROW], "\n")),
        ramp(0)
    );
    // White space before a value, blank lines between rows, and lines after
    // the third are allowed.
    assert_eq!(
        ok(rows(&[ROW, &ROW.replacen(",2", ", 2", 1), ROW], "\n")),
        ramp(1)
    );
    assert_eq!(ok(rows(&[ROW, "", ROW, ROW], "\n")), ramp(1));
    assert_eq!(ok(rows(&[ROW, ROW, ROW, ROW, "garbage"], "\n")), ramp(1));
}

#[test]
fn decimal_refusals_name_the_row() {
    let refused = |text: Vec<u8>| parse(&text).unwrap_err().message("f.rgb");
    let x5 = ROW.replacen(",5,", ",x,", 1);
    assert_eq!(
        refused(rows(&[ROW, &x5, ROW], "\n")),
        "Error: f.rgb: Invalid value in field 2 in line 5."
    );
    assert_eq!(
        refused(rows(&[&ROW.replacen("1", "x", 1), ROW, ROW], "\n")),
        "Error: f.rgb: Invalid value in field 1 in line 1."
    );
    assert_eq!(
        refused(rows(&[&ROW.replacen(",2", ",,2", 1), ROW, ROW], "\n")),
        "Error: f.rgb: Invalid value in field 1 in line 2."
    );
    assert_eq!(
        refused(rows(&[ROW, "1,2,3,4,5,6,7,8,9,10", ROW], "\n")),
        "Error: f.rgb: Insufficient number of fields in line 2."
    );
    assert_eq!(
        refused(rows(&[&ROW.replacen(",16", "", 1), ROW, ROW], "\n")),
        "Error: f.rgb: Insufficient number of fields in line 1."
    );
    assert_eq!(
        refused(rows(&[&ROW.replacen("1,", "1 ,", 1), ROW, ROW], "\n")),
        "Error: f.rgb: Insufficient number of fields in line 1."
    );
    assert_eq!(
        refused(rows(&[&ROW.replacen("1,", "0x10,", 1), ROW, ROW], "\n")),
        "Error: f.rgb: Insufficient number of fields in line 1."
    );
    assert_eq!(
        refused(rows(&[ROW, "1,2"], "")),
        "Error: f.rgb: Insufficient number of fields in line 2."
    );
    assert_eq!(
        refused(rows(&[ROW, ROW, &format!("{ROW},17")], "\n")),
        "Error: f.rgb: Line 3 is too long."
    );
    assert_eq!(
        refused(rows(&[&format!("{ROW} "), ROW, ROW], "\n")),
        "Error: f.rgb: Line 1 is too long."
    );
    assert_eq!(
        refused(format!("{ROW}\r\n{ROW}\r\n{ROW}\r\n").into_bytes()),
        "Error: f.rgb: Line 1 is too long."
    );
    assert_eq!(
        refused(rows(&[ROW, ROW, ROW], "")),
        "Error: f.rgb: Line 3 has ended unexpectedly."
    );
    assert_eq!(refused(rows(&[ROW, ROW], "\n")), "fscanf");
    assert_eq!(refused(rows(&[ROW, "1,2,"], "")), "fscanf");
    assert_eq!(refused(b"\n".to_vec()), "fscanf");
    assert_eq!(
        refused(Vec::new()),
        "Error: f.rgb: File ended unexpectedly."
    );
}

#[test]
fn hexadecimal_colours_are_read_free_form() {
    let colours = |lines: Vec<String>| parse((lines.join("\n") + "\n").as_bytes());
    let mut lines: Vec<String> = (0..16)
        .map(|i| format!("#{i:02x}{:02x}{:02x}", i * 2, i * 3))
        .collect();
    let expected: String = (0..16u8).map(|i| hex(&[i, i * 2, i * 3])).collect();
    assert_eq!(hex(&colours(lines.clone()).unwrap()), expected);
    // Without the last newline, and with lines past the 16th.
    assert_eq!(hex(&parse(lines.join("\n").as_bytes()).unwrap()), expected);
    lines.push("#123456".into());
    assert_eq!(hex(&colours(lines.clone()).unwrap()), expected);
    lines.pop();
    // %2x reads one digit before a non-digit, and leaves the rest of a long
    // colour on the line, where the 16th colour's leftovers are ignored.
    lines[15] = "#FFFFFG".into();
    assert!(hex(&colours(lines.clone()).unwrap()).ends_with("ffff0f"));
    lines[15] = "#FFFFF".into();
    assert!(hex(&colours(lines.clone()).unwrap()).ends_with("ffff0f"));
    lines[15] = "#FFFFFF00".into();
    assert!(hex(&colours(lines.clone()).unwrap()).ends_with("ffffff"));
    lines[2] = "#FFFFFG".into();
    assert_eq!(colours(lines.clone()), Err(Refusal::Colour(4)));
    lines[2] = "#11223344".into();
    assert_eq!(colours(lines.clone()), Err(Refusal::Colour(4)));
    // Two colours to a line; a 0x prefix fills the first value's width.
    let pairs: Vec<String> = (0..8)
        .map(|i| format!("#{i:02x}0000 #{i:02x}1111"))
        .collect();
    let expected: String = (0..8u8).map(|i| hex(&[i, 0, 0, i, 0x11, 0x11])).collect();
    assert_eq!(hex(&colours(pairs).unwrap()), expected);
    let prefixed = vec!["#0x1122".to_string(); 16];
    assert_eq!(hex(&colours(prefixed).unwrap()), "001122".repeat(16));
}

#[test]
fn hexadecimal_refusals() {
    let refused = |text: &str| parse(text.as_bytes()).unwrap_err().message("h.rgb");
    assert_eq!(
        refused("#zz0000\n"),
        "Error: h.rgb: Invalid value in line 1."
    );
    assert_eq!(
        refused("#000000\n000000\n"),
        "Error: h.rgb: Invalid value in line 2."
    );
    assert_eq!(
        refused("#000000\n"),
        "Error: h.rgb: Insufficient number of colors/lines: 1"
    );
    assert_eq!(
        refused("#000000\n\n#AA0000\n"),
        "Error: h.rgb: Insufficient number of colors/lines: 2"
    );
    assert_eq!(
        refused("#000000\r\n#AA0000\r\n"),
        "Error: h.rgb: Insufficient number of colors/lines: 2"
    );
    assert_eq!(
        refused("# 00000\n"),
        "Error: h.rgb: Insufficient number of colors/lines: 1"
    );
    // A first byte other than # selects the decimal form.
    assert_eq!(
        refused("000000\n"),
        "Error: h.rgb: Insufficient number of fields in line 1."
    );
}
