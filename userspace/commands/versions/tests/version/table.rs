// Breenix's own programs.
#[rustfmt::skip]
const COMMANDS: &[Row] = &[
    ("bbench", "bbench", system!(::bbench::main)),
    ("btest", "btest", system!(::btest::main)),
    ("init", "init", native!(::init::main)),
    ("setconsole", "setconsole", native!(::setconsole::main)),
    ("setlogcons", "setlogcons", native!(::setlogcons::main)),
];
