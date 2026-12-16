//! hwclock(8), "The Adjtime File" and "The Adjust Function".
//! Rates are corrections in seconds per day. Predictions invert the
//! correction, whereas --get and --hctosys add it.
use bu_time::Timestamp;
use std::{ffi::OsString, fs, io::ErrorKind, path::Path};

// POSIX seconds per day and nanoseconds per second (time(7)).
const DAY: f64 = 86400.;
const NS: f64 = 1_000_000_000.;
#[derive(Default)]
pub struct Adj {
    rate: f64,
    last: i64,
    calibration: i64,
    pub local: bool,
}
impl Adj {
    pub fn load(path: Option<&Path>) -> Result<Self, OsString> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let data = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("--adjfile: {e}").into()),
        };
        let bad = "invalid --adjfile";
        let mut words = data.split_whitespace();
        let mut next = || words.next().ok_or(bad);
        let rate: f64 = next()?.parse().map_err(|_| bad)?;
        let last = next()?.parse().map_err(|_| bad)?;
        let _reserved: f64 = next()?.parse().map_err(|_| bad)?;
        let calibration = next()?.parse().map_err(|_| bad)?;
        let local = match next()? {
            "UTC" => false,
            "LOCAL" => true,
            _ => return Err(bad.into()),
        };
        if !rate.is_finite() || last < 0 || calibration < 0 {
            return Err(bad.into());
        }
        Ok(Self {
            rate,
            last,
            calibration,
            local,
        })
    }
    pub fn correction(&self, t: Timestamp) -> f64 {
        if self.last == 0 {
            0.
        } else {
            self.rate * ((t.seconds() as f64 - self.last as f64) / DAY)
        }
    }
    pub fn apply(&self, t: Timestamp, predict: bool) -> Result<Timestamp, OsString> {
        let delta = self.correction(t) * if predict { -1. } else { 1. };
        if !delta.is_finite() {
            return Err("drift out of range".into());
        }
        let ns = i64::from(t.nanoseconds()) + (delta.fract() * NS).round() as i64;
        let sec = t
            .seconds()
            .checked_add(delta as i64)
            .and_then(|v| v.checked_add(ns.div_euclid(NS as i64)))
            .ok_or("drift out of range")?;
        Timestamp::new(sec, ns.rem_euclid(NS as i64) as u32)
            .map_err(|_| "drift out of range".into())
    }
    pub fn set(&mut self, target: Timestamp, measured: Option<Timestamp>) -> Result<(), OsString> {
        if let Some(rtc) = measured {
            let elapsed = target.seconds() as f64 - self.calibration as f64;
            // hwclock(8) --update-drift requires four hours between calibrations.
            if self.calibration > 0 && elapsed >= DAY / 6. {
                let corrected = self.apply(rtc, false)?;
                self.rate += ((target.seconds() - corrected.seconds()) as f64
                    + (f64::from(target.nanoseconds()) - f64::from(corrected.nanoseconds())) / NS)
                    * DAY
                    / elapsed;
            }
        }
        self.calibration = target.seconds();
        self.last = self.calibration;
        Ok(())
    }
    pub fn save(
        &self,
        path: &Path,
        written: Option<Timestamp>,
        dry: bool,
        out: &mut bu_diag::Reports,
    ) -> Result<(), OsString> {
        let scale = if self.local { "LOCAL" } else { "UTC" };
        let data = format!(
            "{:.6} {} 0.000000\n{}\n{scale}\n",
            self.rate,
            written.map_or(self.last, Timestamp::seconds),
            self.calibration
        );
        if dry {
            out.line(format_args!("hwclock: would write adjtime"));
            out.bytes(&[data.as_bytes()]);
            return Ok(());
        }
        fs::write(path, data).map_err(|e| format!("--adjfile: {e}").into())
    }
}

#[test]
fn calibration_across_adjustment() {
    let stamp = |t| Timestamp::new(t, 0).unwrap();
    let mut adj = Adj {
        last: 86400,
        calibration: 86400,
        rate: 2.,
        local: false,
    };
    // One day later the clock has lost another second beyond its estimated drift.
    adj.set(stamp(172800), Some(stamp(172797))).unwrap();
    assert!((adj.rate - 3.).abs() < 0.001);
    assert_eq!(adj.apply(stamp(172800), false).unwrap(), stamp(172800));
    assert_eq!(adj.apply(stamp(259200), true).unwrap().seconds(), 259196);
}
