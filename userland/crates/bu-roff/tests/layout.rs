use bu_roff::render;

#[test]
fn hanging_tags_insets_and_preformatted_lines() {
    let page = br#".SH OPTIONS
.TP 5
.B \-n
one two three
.TP
.B \-\-number
four
.PP
.RS 2
.EX
 x   y
.EE
.RE
.BR man (1)
"#;
    assert_eq!(render(page, 20, true), b"OPTIONS\n       -n   one two\n            three\n\n       --number\n            four\n\n          x   y\n       man(1)\n");
}

#[test]
fn columns_and_console_glyphs() {
    let input = b"ab \xe7\x95\x8c \xffz \\(em\n.br\n\\fBbold\\fP \\(bu \\(lqtext\\(rq\n";
    assert_eq!(
        render(input, 15, true),
        b"       ab \xe7\x95\x8c \xffz\n       --\n       bold *\n       \"text\"\n"
    );
    assert_eq!(
        render(b"foo \\(em bar", 20, false),
        "       foo — bar\n".as_bytes()
    );
}
