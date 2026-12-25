//! Privileged adjtimex fixture for a Breenix machine. The supervisor
//! owns the snapshot so a failed, timed-out or killed command cannot skip cleanup.
use bu_case::{Case, Suite};
use bu_machine::timex::{adjust, published_rate, Request, State};
use bu_sys::klog::{adjtimex, Timex};
use std::{
    ffi::OsString,
    io,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

// adjtimex(2): the usual tick in microseconds, for a USER_HZ of 100.
// Its frequencies and the shared page rate use 2^-16 ppm.
const NOMINAL: i64 = 10_000;
const PPM: i64 = 65536;
// At 500 ppm (libbreenix/src/clock_slew.rs) this outlasts the 5 s case budget.
const SLEW_US: i64 = -10000;

pub struct Clock {
    saved: State,
    record: Timex,
    rate: i64,
    trial: State,
}

impl Clock {
    pub fn start(suite: &Suite, privileged: bool) -> io::Result<Option<Self>> {
        if suite.program != "adjtimex" {
            return Ok(None);
        }
        if !privileged || !cfg!(target_os = "breenix") {
            return Err(io::Error::other("requires root on a Breenix machine"));
        }
        let saved = adjust(Request::Read)?;
        let mut record = Timex::default();
        adjtimex(&mut record)?;
        if saved.offset != 0 {
            return Err(io::Error::other(
                "refusing to interrupt an active clock slew",
            ));
        }
        let rate = published_rate()?;
        let trial = State {
            frequency: if saved.frequency == -PPM { PPM } else { -PPM },
            tick: if saved.tick == NOMINAL + 1 {
                NOMINAL - 1
            } else {
                NOMINAL + 1
            },
            ..saved
        };
        Ok(Some(Self {
            saved,
            record,
            rate,
            trial,
        }))
    }

    pub fn expand(&self, args: &mut [OsString], out: &mut Vec<u8>) {
        for arg in args {
            let number = match arg.to_str() {
                Some("{frequency}") => self.trial.frequency,
                Some("{tick}") => self.trial.tick,
                Some("{offset}") => SLEW_US,
                _ => continue,
            };
            *arg = number.to_string().into();
        }
        if let Ok(text) = std::str::from_utf8(out) {
            *out = text
                .replace("{saved_frequency}", &self.saved.frequency.to_string())
                .replace("{saved_tick}", &self.saved.tick.to_string())
                .into_bytes();
        }
    }

    fn verify(&self, case: &str) -> io::Result<()> {
        let state = adjust(Request::Read)?;
        let rate = published_rate()?;
        let matches = match case {
            "rate" => {
                // Discipline::rate in kernel/src/time/discipline.rs.
                let ppm = (self.trial.tick - NOMINAL) * (1_000_000 / NOMINAL);
                state == self.trial && rate == self.trial.frequency + ppm * PPM && rate != self.rate
            }
            "slew" => {
                (SLEW_US..0).contains(&state.offset)
                    && State { offset: 0, ..state } == self.saved
                    && rate == self.rate
            }
            _ => state == self.saved && rate == self.rate,
        };
        if !matches {
            return Err(io::Error::other(format!(
                "clock after {case}: {state:?}, rate {rate}, saved {:?}, rate {}",
                self.saved, self.rate
            )));
        }
        Ok(())
    }

    pub fn run<T>(&self, case: &Case, execute: impl FnOnce() -> T) -> io::Result<T> {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let start = Instant::now();
        let result = execute();
        let check = self.verify(&case.id);
        if matches!(case.id.as_str(), "rate" | "slew") || check.is_err() {
            let reset = adjust(Request::Rate {
                frequency: Some(self.saved.frequency),
                tick: Some(self.saved.tick),
            });
            // CLOCK_REALTIME (clock_settime(2)) also cancels the finite slew.
            // Advance from the pre-case wall sample at the original rate, as in
            // libbreenix/src/clock_slew.rs. Both restoration calls precede errors.
            let ns = start.elapsed().as_nanos() as i128;
            let now = wall.as_nanos() as i128 + ns + ns * i128::from(self.rate) / 65_536_000_000;
            let stamp = bu_sys::Timespec {
                tv_sec: (now / 1_000_000_000) as i64,
                tv_nsec: (now % 1_000_000_000) as i64,
            };
            let restored = bu_sys::set_clock_time(0, &stamp);
            reset?;
            restored.map_err(|e| io::Error::other(format!("restore wall clock: {e:?}")))?;
            // Setting the clock also ended what the kernel was told of its error.
            adjtimex(&mut Timex {
                modes: Timex::STATUS | Timex::MAX_ERROR | Timex::ESTIMATED_ERROR,
                ..self.record
            })?;
            self.verify("restore")?;
        }
        check?;
        Ok(result)
    }
}
