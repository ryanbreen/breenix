extern crate alloc;

#[path = "../../../kernel/src/gpu/gk208/edid.rs"]
pub mod edid;
#[path = "../../../kernel/src/gpu/gk208/modeset.rs"]
pub mod modeset;

struct Bar {
    busy_reads: usize,
    reads: usize,
    delayed_us: u64,
    writes: Vec<(usize, u32)>,
}

impl Bar {
    fn new(busy_reads: usize) -> Self {
        Self {
            busy_reads,
            reads: 0,
            delayed_us: 0,
            writes: Vec::new(),
        }
    }
}

impl modeset::Io for Bar {
    fn read(&mut self, register: usize) -> u32 {
        assert_eq!(register, 0x70000);
        self.reads += 1;
        if self.reads <= self.busy_reads {
            2
        } else {
            1
        }
    }

    fn write(&mut self, register: usize, value: u32) {
        self.writes.push((register, value));
    }

    fn delay_us(&mut self, us: u32) {
        self.delayed_us += u64::from(us);
    }
}

#[test]
fn script_clone_copies_nested_calls_in_each_slot() {
    use modeset::Op;
    let nested = Op::Call(vec![Op::Register(0x610000, 1, 2), Op::Call(vec![Op::Delay(5), Op::Resume])]);
    let scripts = [vec![nested.clone()], Vec::new(), vec![Op::Delay(7)], vec![Op::Resume, nested]];
    let copy = modeset::try_clone_scripts(&scripts).unwrap();
    assert_eq!(copy, scripts);
}

#[test]
fn bar_flush() {
    for busy_reads in [0, 1, 17] {
        let mut bar = Bar::new(busy_reads);
        modeset::bar_flush(&mut bar).unwrap();
        assert_eq!(bar.writes, [(0x70000, 1)]);
        assert_eq!(
            bar.delayed_us,
            if busy_reads == 17 { 100 } else { 0 },
            "short drains recheck before sleeping; longer drains fall back to polling"
        );
    }

    let mut stuck = Bar::new(usize::MAX);
    assert_eq!(
        modeset::bar_flush(&mut stuck),
        Err("display register wait timed out")
    );
    assert_eq!(stuck.delayed_us, 2_000_000);
    assert_eq!(stuck.writes, [(0x70000, 1)]);
}

#[test]
fn bar1_view_and_small_pages_preserve_the_relocated_table() {
    let scanout = 0x0800_1000;
    let table = 0x08a3_4000;
    let (base, displacement, pages) = modeset::bar1_view(scanout, 2 << 20, 32 << 20, 17).unwrap();
    assert_eq!((base, displacement, pages), (0x0800_0000, 4096, 17));
    let (pde, ptes) = modeset::bar1_small_pages(scanout, 2 << 20, table).unwrap();
    assert_eq!(pde, [0, (table >> 8) as u32 | 1]);
    assert_eq!(ptes[0], (scanout >> 8) | 1);
    assert_eq!(ptes[511], ((scanout + 511 * 4096) >> 8) | 1);
    assert!(ptes[512..].iter().all(|&pte| pte == 0));
}
