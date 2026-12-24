// Breenix's own programs, which Wonderland's crates/bu-versions table leaves out.
#[rustfmt::skip]
const COMMANDS: &[Row] = &[
    ("bbench", "bbench", system!(::bbench::main)),
    ("btest", "btest", system!(::btest::main)),
    ("init", "init", native!(::init::main)),
    ("setconsole", "setconsole", native!(::setconsole::main)),
    ("setlogcons", "setlogcons", native!(::setlogcons::main)),
];
