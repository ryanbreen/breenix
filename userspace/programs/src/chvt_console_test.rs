//! Run a single console case against btest's staged chvt, without boot setup.
#[path = "suite_console.rs"]
pub mod console;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [flag, id, path, cutoff] = args.as_slice() else {
        return ExitCode::from(2);
    };
    if flag != "--btest-chvt" {
        return ExitCode::from(2);
    }
    let selected = console::SUITE
        .categories
        .iter()
        .find(|c| c.id == "chvt")
        .and_then(|c| c.cases.iter().find(|case| case.id == id));
    let Some(case) = selected else {
        return ExitCode::from(2);
    };

    let Ok(deadline) = cutoff.parse::<i64>() else {
        return ExitCode::from(2);
    };
    console::STAGED_CHVT.set((path.clone(), deadline)).unwrap();
    match (case.run)() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{id}: {error:?}");
            ExitCode::FAILURE
        }
    }
}
