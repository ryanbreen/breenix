//! Replay the operations in each oracle input directly against the library.
#![forbid(unsafe_code)]
use bu_num::Number;
use std::io::{self, Read};

fn n(s: &str) -> Number {
    s.parse().unwrap()
}

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    let show = |x: Number, base| println!("{}", x.bc(base, 70).unwrap());
    match input.as_str() {
        include_str!("../../suite/inputs/scale.in") => {
            println!("{}", n("-1.20").add(&n("2.0030")));
            println!("{}", n("1.20").sub(&n("2.0030")));
            println!("{}", n("-1.239").mul(&n("2.49"), 3));
            println!("{}", n("-22").div(&n("7"), 3).unwrap());
            let r = n("-22").rem(&n("7.00"), 3).unwrap();
            println!("{r}\n{}", r.scale());
            println!("{}", n("1.234").pow(3, 3).unwrap());
            println!("{}", n("-2").pow(-3, 3).unwrap());
            println!("{}", n("2").sqrt(3).unwrap());
            println!("{}", n(".04000").sqrt(3).unwrap());
            println!(
                "{}",
                u8::from(
                    n("-1000000000000000000000000000000.1") < n("-999999999999999999999999999999")
                )
            );
            for value in ["0.00", "1.00"] {
                let root = n(value).sqrt(3).unwrap();
                println!("{root}\n{}", root.scale());
            }
        }
        include_str!("../../suite/inputs/wrap.in") => {
            show(n("2").pow(1024, 0).unwrap(), 10);
            let a = n("10").pow(200, 0).unwrap().sub(&n("1"));
            let b = n("10").pow(201, 0).unwrap().add(&n("1"));
            show(a.mul(&b, 0), 10);
            show(n("2").sqrt(80).unwrap(), 10);
        }
        include_str!("../../suite/inputs/bases.in") => {
            show(n("-.125"), 2);
            show(n("255.99"), 16);
            show(n("12345.678"), 100);
            for (s, base) in [("F", 2), ("29", 2), (".11", 2), ("EE.1", 15)] {
                show(Number::from_bc(s, base).unwrap(), 10);
            }
        }
        include_str!("../../suite/inputs/stack.in") => {
            println!("{}", n("-17").div(&n("3"), 4).unwrap());
            println!("{}", n("-17").rem(&n("3"), 4).unwrap());
            println!("{}", n("2").sqrt(4).unwrap());
            println!("{}", n("2").pow(-4, 4).unwrap());
            show(n("255.50"), 16);
        }
        "" => {
            for arg in std::env::args().skip(1) {
                print!("{arg}:");
                for factor in n(&arg).factors().unwrap() {
                    print!(" {factor}");
                }
                println!();
            }
        }
        _ => panic!("unrecognized oracle input"),
    }
}
