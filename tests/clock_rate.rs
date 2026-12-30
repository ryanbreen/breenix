//! The time client's judgment of a server's answers, against the clock of the kernel.
#[path = "../userspace/programs/src/clock_rate.rs"]
mod clock_rate;
#[path = "../kernel/src/time/discipline.rs"]
#[allow(dead_code)]
mod discipline;
#[path = "../libs/libbreenix/src/clock_slew.rs"]
mod slew;
use clock_rate::*;
use discipline::Discipline;

const SECOND: u64 = 1_000_000_000;
const HOUR: u64 = 3600 * SECOND;

/// A machine whose counter loses `loses` ppm, and its client. The time is the true one since the boot.
struct Machine {
    clock: Discipline,
    client: Rate,
    loses: f64,
    now: u64,
    /// The time that the counter stood still for.
    stood: u64,
    answers: i64,
    first: bool,
}

impl Machine {
    /// A boot, with what the last one left in the client's file.
    fn boot(loses: f64, saved: Option<f64>) -> Self {
        let mut clock = Discipline::new();
        if let Some(ppm) = saved {
            Self::set(&mut clock, 2, ppm * 65536.0, 0);
        }
        // The battery clock counts seconds, so it is wrong by a part of one.
        clock.base_ns = -i128::from(300_000_000u64);
        Self { clock, client: Rate::new(saved, saved.unwrap_or(0.0)), loses, now: 0, stood: 0, answers: 0, first: true }
    }

    fn set(clock: &mut Discipline, mode: i64, value: f64, raw: u64) {
        let mut tx = [0; 26];
        tx[0] = mode;
        tx[if mode == 2 { 2 } else { 1 }] = value as i64;
        clock.adjust(&mut tx, true, raw).unwrap();
    }

    fn raw(&self) -> u64 {
        ((self.now - self.stood) as f64 * (1.0 - self.loses / 1e6)) as u64
    }

    /// How far the clock is behind true time, in nanoseconds.
    fn behind(&self) -> i64 {
        let raw = self.raw();
        (i128::from(self.now) - self.clock.base_ns - i128::from(raw) - i128::from(self.clock.correction(raw))) as i64
    }

    /// Ask a server whose time is `wild` ahead of the true one, after `wait`.
    fn ask(&mut self, wait: u64, wild: i64) -> Option<Correction> {
        self.now += wait;
        self.answers += 1;
        // What the way to the server adds is within its bound: here at most 300 us of 500.
        let noise = (self.answers * 7919 % 601 - 300) * 1000;
        let (raw, offset) = (self.raw(), self.behind() + noise + wild);
        let answer = Answer {
            raw,
            lead: i128::from(self.now) + i128::from(noise + wild) - i128::from(raw),
            offset,
            server: "192.0.2.1".parse().unwrap(),
            path: 500_000,
            distance: 5_000_000,
        };
        let correction = self.client.judge(answer, self.first)?;
        match correction {
            Correction::Step => {
                let wall = i128::from(self.now) + i128::from(noise + wild);
                self.clock.set(wall, raw);
            }
            Correction::Slew => Self::set(&mut self.clock, 0x8001, (offset / 1000) as f64, raw),
        }
        Self::set(&mut self.clock, 2, self.client.ppm() * 65536.0, raw);
        self.first = false;
        Some(correction)
    }

    /// Hourly answers. The most that the clock was behind, or ahead, when each came.
    fn hours(&mut self, count: u32) -> i64 {
        (0..count).map(|_| {
            self.now += HOUR;
            let behind = self.behind().abs();
            // While the rate is not known, one answer that says so is not enough.
            let known = self.client.is_known();
            let correction = self.ask(0, 0).or_else(|| if known { None } else { self.ask(17 * SECOND, 0) });
            assert_eq!(correction, Some(Correction::Slew));
            behind
        }).max().unwrap()
    }

    fn rate(&self) -> f64 {
        self.clock.rate() as f64 / 65536.0
    }
}

#[test]
fn a_clock_that_loses_71_ppm_is_right_after_an_hour() {
    let mut machine = Machine::boot(71.0, None);
    assert_eq!(machine.ask(20 * SECOND, 0), Some(Correction::Step));
    assert!(!machine.client.is_known());
    // 71 ppm of an hour are 0.26 s. The next answers find them, and with them the rate.
    assert!(machine.hours(1) > 250_000_000);
    assert!((machine.rate() - 71.0).abs() < 0.5, "{} ppm", machine.rate());
    assert!(machine.client.is_known());
    let most = machine.hours(48);
    assert!(most < 2_000_000, "{most} ns off");
    assert!((machine.rate() - 71.0).abs() < 0.3, "{} ppm", machine.rate());

    // The next boot starts with the rate, and its first hour loses nothing.
    let saved = from_file(&to_file(machine.client.ppm(), None), None);
    let mut machine = Machine::boot(71.0, saved);
    assert_eq!(machine.ask(20 * SECOND, 0), Some(Correction::Step));
    assert!((machine.rate() - 71.0).abs() < 0.3);
    let most = machine.hours(24);
    assert!(most < 3_000_000, "{most} ns off");
}

#[test]
fn one_wild_answer_changes_nothing() {
    for wild in [-80_000_000i64, 900_000_000, 86_400_000_000_000, -86_400_000_000_000] {
        let mut machine = Machine::boot(71.0, None);
        // Not even the first one of a boot, if the battery clock says something else.
        if wild.abs() > 2_000_000_000 {
            assert_eq!(machine.ask(SECOND, wild), None);
        }
        assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Step));
        machine.hours(3);
        let rate = machine.rate();
        assert_eq!(machine.ask(HOUR, wild), None, "{wild}");
        assert_eq!(machine.rate(), rate);
        // The server is asked again. The right answer is the one that fits.
        assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Slew));
        assert!(machine.hours(3) < 3_000_000);
        assert!((machine.rate() - 71.0).abs() < 0.5, "{} ppm", machine.rate());
    }
}

#[test]
fn a_jump_that_a_second_answer_confirms_is_no_change_of_the_rate() {
    let mut machine = Machine::boot(71.0, None);
    machine.ask(20 * SECOND, 0);
    machine.hours(3);
    // As when a virtual machine stood still for a minute.
    machine.stood = 60 * SECOND;
    assert_eq!(machine.ask(HOUR, 0), None);
    assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Step));
    assert!((machine.rate() - 71.0).abs() < 0.5, "{} ppm", machine.rate());
    // Somebody sets the clock by hand. The next answer sets it back.
    let mut machine = Machine::boot(71.0, None);
    machine.ask(20 * SECOND, 0);
    machine.hours(3);
    machine.clock.base_ns += i128::from(5 * SECOND);
    assert_eq!(machine.ask(HOUR, 0), Some(Correction::Step));
    assert!(machine.behind().abs() < 1_000_000);
    assert!((machine.rate() - 71.0).abs() < 0.5, "{} ppm", machine.rate());
}

#[test]
fn the_kernels_own_repair_of_its_counter_is_not_added_twice() {
    // The last boot counted with 2250 MHz and lost 71 ppm. This one's kernel measured the
    // counter better, and says so: it counts with 2249.84 MHz, and is right.
    let file = to_file(71.0, Some(2250.0));
    let ppm = from_file(&file, Some(2250.0 * (1.0 - 71e-6))).unwrap();
    assert!(ppm.abs() < 1.0, "{ppm}");
    assert_eq!(from_file(&file, Some(2250.0)), Some(71.0));
    assert_eq!(from_file(&file, None), Some(71.0));
    // A kernel that does not say so has the old rate for an hour, and then the right one.
    let mut machine = Machine::boot(0.0, Some(71.0));
    machine.ask(20 * SECOND, 0);
    // The answer does not fit the rate, so another one has to say the same.
    assert_eq!(machine.ask(HOUR, 0), None);
    assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Slew));
    assert_eq!(machine.ask(HOUR, 0).or_else(|| machine.ask(17 * SECOND, 0)), Some(Correction::Slew));
    assert!(machine.rate().abs() < 1.0, "{} ppm", machine.rate());
    assert!(machine.hours(5) < 3_000_000);
}

#[test]
fn a_rate_far_from_the_saved_one_is_learned_in_the_second_hour() {
    for (saved, loses) in [(300.0, -300.0), (-500.0, 500.0)] {
        let mut machine = Machine::boot(loses, Some(saved));
        machine.ask(20 * SECOND, 0);
        for _ in 0..2 {
            assert_eq!(machine.ask(HOUR, 0), None);
            assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Step));
        }
        assert!((machine.rate() - loses).abs() < 0.5, "{} ppm", machine.rate());
        assert!(machine.client.is_known());
        let most = machine.hours(24);
        assert!(most < 3_000_000, "{most} ns off");
    }
    // Two pauses of a virtual machine in two hours are no rate.
    let mut machine = Machine::boot(71.0, None);
    machine.ask(20 * SECOND, 0);
    machine.hours(3);
    for pause in [10, 8] {
        machine.stood += pause * SECOND;
        assert_eq!(machine.ask(HOUR, 0), None);
        assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Step));
        assert!((machine.rate() - 71.0).abs() < 0.5, "{} ppm", machine.rate());
    }
}

#[test]
fn a_counter_that_is_more_wrong_than_the_kernel_can_correct_still_synchronizes() {
    // How many answers it takes until two agree, while nothing is known of the rate.
    for (loses, answers) in [(900.0, 2), (-900.0, 2), (3000.0, 4)] {
        let mut machine = Machine::boot(loses, None);
        assert_eq!(machine.ask(20 * SECOND, 0), Some(Correction::Step));
        for _ in 0..2 {
            assert_eq!(machine.ask(HOUR, 0), None);
            for _ in 2..answers {
                assert_eq!(machine.ask(17 * SECOND, 0), None);
            }
            assert_eq!(machine.ask(17 * SECOND, 0), Some(Correction::Step));
        }
        // The kernel corrects what it can, and each hour's answer the rest, at once.
        assert_eq!(machine.rate(), 500f64.copysign(loses));
        for _ in 0..4 {
            assert_eq!(machine.ask(HOUR, 0), Some(Correction::Step));
            assert!(machine.behind().abs() < 1_000_000);
        }
    }
}

#[test]
fn only_somebody_else_moves_the_clock_further_than_a_correction() {
    // The most that the kernel corrects: a rate of 500 ppm, and a slew of nearly a step.
    let mut machine = Machine::boot(500.0, Some(500.0));
    machine.ask(20 * SECOND, 0);
    machine.ask(HOUR, i64::from(STEP as i32 - 1_000_000));
    let look = |machine: &Machine| {
        let raw = machine.raw();
        Seen { ahead: machine.clock.base_ns + i128::from(machine.clock.correction(raw)), raw }
    };
    let mut last = look(&machine);
    for wait in [10, 10, 600, 3600, 86_400] {
        machine.now += wait * SECOND;
        let now = look(&machine);
        assert!(!last.was_set(&now) && !last.was_set(&last), "{wait} s");
        for jump in [-7200, -1, 1, 4000] {
            let set = Seen { ahead: now.ahead + jump * i128::from(SECOND), ..now };
            // After a longer time a small jump could be a correction. What an hour has is less than 4 s.
            assert!(wait > 600 && jump.abs() < 60 || last.was_set(&set), "{jump} s after {wait} s");
        }
        last = now;
    }
}

#[test]
fn a_broken_file_gives_no_rate() {
    for text in ["", "fast\n", "nan\n", "501\n", "-1e9 2250\n"] {
        assert_eq!(from_file(text, Some(2250.0)), None, "{text:?}");
    }
    // The file of an ntpd has the rate alone.
    assert_eq!(from_file("-12.345\n", Some(2250.0)), Some(-12.345));
}
