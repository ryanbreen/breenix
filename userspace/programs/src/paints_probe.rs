//! Measurements of `PAINT` on this system's device, which are too long for `suite-paints`:
//!
//! - `paints-probe pixels [SIDE]`: what a pixel of each pipeline and of each paint takes beside one of `SOLID`
//! - `paints-probe costliest [SIDE [NAME]]`: the costliest streams that the limits let through
//! - `paints-probe strangers COUNT SEED [GROUP NEAR FEW]`: random streams. With a `GROUP` of 0 only the kernel's answers are
//!   compared. Otherwise the pixels are too, after each `GROUP` streams, and `FEW` of 10,000 may be off by more than `NEAR`.

#[path = "../../../breengel/crates/system/tests/costs.rs"]
#[allow(dead_code, unexpected_cfgs)]
mod costs;
#[path = "../../../breengel/crates/system/tests/streams.rs"]
#[allow(dead_code, unexpected_cfgs)]
mod streams;

use breengel_system::gpu::abi::stream;

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    println!("this device {} PAINT", if breengel_system::gpu::paints() { "takes" } else { "does not take" });
    let number = |i: usize, or: u64| words.get(i).map_or(or, |w| w.parse().expect("a number"));
    match words.first().map(String::as_str) {
        Some("pixels") => {
            costs::pipelines(number(1, 2048) as u32);
            costs::painted(number(1, 2048) as u32);
        }
        Some("first") => costs::first(),
        Some("costliest") => { costs::costliest(number(1, 2048) as u32, words.get(2).map(String::as_str)); }
        Some("strangers") => {
            let check = |words: &[u32], world: &streams::World| stream::validate_paints(words, world).map(drop);
            let all = streams::Strangers { count: number(1, 1_000), seed: number(2, 1), group: number(3, 0), near: number(4, 1).into(), few: number(5, 10) as usize, check };
            println!("{}", streams::strangers(all));
        }
        _ => {
            eprintln!("usage: paints-probe pixels|first|costliest|strangers ...");
            std::process::exit(2);
        }
    }
}
