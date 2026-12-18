//! Suite probe for sort, wc and the fixed character classes.
#![forbid(unsafe_code)]
use bu_locale::{collate, wcwidth, Class::*};
fn main() {
    match std::env::args().nth(1).unwrap().as_str() {
        "-s" => {
            let mut lines = std::io::stdin()
                .lines()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            lines.sort_by(|a, b| collate(a, b));
            for s in lines {
                println!("{s}");
            }
        }
        "-L" => println!(
            "{}",
            std::io::stdin()
                .lines()
                .map(|s| s
                    .unwrap()
                    .chars()
                    .map(|c| wcwidth(c).max(0) as usize)
                    .sum::<usize>())
                .max()
                .unwrap_or(0)
        ),
        "classes" => {
            assert!(Alpha.matches('界') && Lower.matches('é') && Upper.matches('Ω'));
            assert!(Blank.matches('\t') && Space.matches('\n') && !Blank.matches('\n'));
            assert!(Digit.matches('2') && !Digit.matches('２') && Xdigit.matches('F'));
            assert!(Punct.matches('!') && !Graph.matches(' ') && Print.matches(' '));
            assert_eq!(
                ['\0', '\n', '\u{200d}', '\u{301}', '界', '😀', 'Ω'].map(wcwidth),
                [0, -1, 0, 0, 2, 2, 1]
            );
            println!("ok");
        }
        _ => unreachable!(),
    }
}
