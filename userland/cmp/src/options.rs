use bu_opt::{Arg, Spec};
pub const OPTIONS: &[Spec] = &[
    Spec::new("print-chars", Some('c'), Arg::Flag),
    Spec::new("print-bytes", Some('b'), Arg::Flag),
    Spec::new("ignore-initial", Some('i'), Arg::Required),
    Spec::new("verbose", Some('l'), Arg::Flag),
    Spec::new("bytes", Some('n'), Arg::Required),
    Spec::new("quiet", Some('s'), Arg::Flag),
    Spec::new("silent", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];
