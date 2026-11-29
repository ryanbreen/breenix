#![feature(allocator_api)]

extern crate alloc;

#[path = "../../../kernel/src/gpu/gk208/clock.rs"]
mod clock;
#[path = "../../../libs/libbreenix/src/crypto/sha256.rs"]
pub mod sha256;
#[path = "../../../kernel/src/gpu/text.rs"]
pub(crate) mod text;

mod block {
    pub mod install {
        pub use crate::sha256;
    }
}

mod gpu {
    pub(crate) use crate::text;
}

use std::collections::BTreeMap;
fn registers() -> BTreeMap<u32, u32> {
    BTreeMap::from([
        (0x101000, 0x400000), // 27000 kHz crystal, device/base.c
        (0x137100, 1),
        (0x137000, 1),
        (0x137004, 0x00021e01),
        (0x137120, 0),
        (0x137140, 0),
        (0x137250, 0x80000200),
        (0x1373f4, 2),
        (0x132000, 1),
        (0x132004, 0x10000201),
        (0x132020, 1),
        (0x132024, 0x00011401),
        (0x132030, 0xf0000000),
        (0x137320, 0),
        (0x137330, 0),
        (0x22400, 0x800),
        (0x21000, 1),
        (0x212a8, 1),
        (0x20400, 47),
    ])
}
fn exercise_decoder() {
    let mut r = registers();
    let s = clock::sample(|a| *r.get(&a).unwrap_or(&0));
    assert_eq!(s.gpc_khz, Ok(202500)); // 27000*30/2 * 2/(2+2)
    assert_eq!(s.memory_khz, Ok(540000)); // 27000*20 * 2/2
    assert_eq!(s.host_khz, Ok(100000)); // gk104_clk_read href
    assert_eq!(s.temperature_c, Ok(47));
    assert!(s.raw.contains(&(0x212a8, 1)));
    assert!(s.raw.contains(&(0x20400, 47)));
    r.insert(0x132030, 0); // fN=0 => 4096/8192 extra reference
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).memory_khz,
        Ok(553500)
    );
    r.insert(0x132030, 0xefff0000); // u16 wrapping fN+4096 = 65535
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).memory_khz,
        Ok(755996)
    );
    r = registers();
    r.insert(0x137100, 0);
    r.insert(0x137160, 3);
    r.insert(0xe800, 1);
    r.insert(0xe804, 0x00003201);
    r.insert(0x1371d0, 0x80000002);
    r.insert(0x137250, 0x80000003);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Ok(270000)
    );
    r.insert(0x137160, 0x103);
    r.insert(0xe820, 1);
    r.insert(0xe824, 0x00002801);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Ok(216000)
    );
    r.insert(0x137160, 0x30000);
    r.insert(0x137250, 0);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Ok(108000)
    );
    r.insert(0x137160, 2);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Ok(100000)
    );
    r.insert(0x137160, 1);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Err("unknown-divider-source")
    );
    r = registers();
    r.insert(0x1373f4, 0);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).memory_khz,
        Err("unknown-memory-mode")
    );
    r = registers();
    r.insert(0x137004, 0x21e00);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Err("zero-pll-divisor")
    );
    r = registers();
    r.insert(0x137000, 0);
    assert_eq!(
        clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
        Err("pll-disabled")
    );
    for strap in [0, 0x40, 0x400000, 0x400040] {
        r = registers();
        r.insert(0x101000, strap);
        r.insert(0x137100, 0);
        r.insert(0x137250, 0x80000002);
        let expected = match strap {
            0 => 13500,
            0x40 => 14318,
            0x400000 => 27000,
            _ => 25000,
        };
        assert_eq!(
            clock::sample(|a| *r.get(&a).unwrap_or(&0)).gpc_khz,
            Ok(expected * 2 / 4)
        );
    }
    for gate in [0x22400, 0x21000] {
        r = registers();
        r.insert(gate, 0);
        let s = clock::sample(|a| {
            assert!(a != 0x212a8 && a != 0x20400);
            *r.get(&a).unwrap_or(&0)
        });
        assert_eq!(s.temperature_c, Err("fuse-access-disabled"));
    }
    r = registers();
    r.insert(0x212a8, 0);
    assert_eq!(
        clock::sample(|a| {
            assert_ne!(a, 0x20400);
            *r.get(&a).unwrap_or(&0)
        })
        .temperature_c,
        Err("sensor-unavailable")
    );
}

fn main() {
    exercise_decoder();
    assert!(clock::export().is_none());
    assert!(clock::observe().unwrap().is_none());
    let mut bar = vec![0u32; 0x1000000 / 4];
    for (a, v) in [
        (0x101000, 0x400000),
        (0x137100, 1),
        (0x137000, 1),
        (0x137004, 0x21e01),
        (0x137250, 0x80000200),
        (0x1373f4, 1),
        (0x132020, 1),
        (0x132024, 0x11401),
        (0x132030, 0xf0000000),
        (0x22400, 0x800),
        (0x21000, 1),
        (0x212a8, 1),
        (0x20400, 47),
    ] {
        bar[a / 4] = v;
    }
    let before = bar.clone();
    clock::initialize(bar.as_ptr() as usize);
    let rom = std::fs::read(std::env::args_os().nth(1).expect("synthetic VBIOS fixture")).unwrap();
    let original = rom.clone();
    clock::initialize_performance(&rom);
    assert_eq!(rom, original);
    assert_eq!(clock::gpc_reference(|a| bar[a as usize / 4]), Ok(27000));
    assert_eq!(
        clock::perf::decode(&rom).unwrap().levels[0].voltage_id,
        0x12
    );
    for _ in 0..2 {
        let (row, anchor) = clock::export().unwrap();
        println!("{}\n{}", row, anchor);
    }
    assert!(clock::export().is_none());
    // A live observer still works after the bounded boot uploads are consumed.
    let live = clock::observe().unwrap().unwrap();
    assert!(live.starts_with("GT710_CLOCK_SAMPLE_V1 "));
    assert!(live.contains("\"phase\":\"live\""));
    bar[0x137004 / 4] ^= 1 << 8;
    let changed = clock::observe().unwrap().unwrap();
    assert_ne!(
        changed, live,
        "live observation reused a stale clock sample"
    );
    bar[0x137004 / 4] ^= 1 << 8;
    assert!(
        clock::export().is_none(),
        "live reads reset the bounded export slots"
    );
    assert_eq!(bar, before);
}
