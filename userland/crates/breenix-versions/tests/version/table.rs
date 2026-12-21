// Breenix's overlay version table: Breenix's own programs, which Wonderland's
// crates/bu-versions table leaves out. tests/userland_workspace_test.py checks that each
// Breenix program has a row here.
#[rustfmt::skip]
const COMMANDS: &[Row] = &[
    ("bbench", "bbench", system!(::bbench::main)),
    ("bsshd", "bsshd", None),
    ("btest", "btest", system!(::btest::main)),
    ("init", "init", native!(::init::main)),
    ("setconsole", "setconsole", native!(::setconsole::main)),
    ("setlogcons", "setlogcons", native!(::setlogcons::main)),
];
