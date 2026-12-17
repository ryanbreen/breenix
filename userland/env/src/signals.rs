use bu_sys::signal::{
    sigaction, sigmask, signame, sigprocmask, Sigaction, LAST_NAMED, SIG_BLOCK, SIG_IGN,
    SIG_SETMASK,
};

#[derive(Default)]
pub struct Signals {
    block: u64,
    unblock: u64,
    ignore: u64,
    reset: u64,
    explicit: u64,
    pub list: bool,
}

fn mask(spec: &str) -> Result<u64, String> {
    let mut bits = 0;
    for item in spec.split(',').filter(|s| !s.is_empty()) {
        let name = item.to_ascii_uppercase();
        let short = name.strip_prefix("SIG").unwrap_or(&name);
        let short = match short {
            "IOT" => "ABRT",
            "CLD" => "CHLD",
            "POLL" => "IO",
            s => s,
        };
        let signal = (1..=LAST_NAMED)
            .find(|&n| &signame(n)[3..] == short)
            .or_else(|| name.parse().ok().filter(|n| (1..=64).contains(n)))
            .ok_or_else(|| format!("{}: invalid signal", super::locale(item.as_ref())))?;
        bits |= sigmask(signal);
    }
    Ok(bits)
}

impl Signals {
    pub fn change(&mut self, option: &str, value: Option<&str>) -> Result<(), String> {
        let bits = value.map(mask).transpose()?.unwrap_or(u64::MAX);
        match option {
            "block-signal" => {
                self.block |= bits;
                self.unblock &= !bits;
            }
            "ignore-signal" | "default-signal" => {
                self.explicit &= !bits;
                if value.is_some() {
                    self.explicit |= bits;
                }
                if option == "ignore-signal" {
                    self.ignore |= bits;
                    self.reset &= !bits;
                } else {
                    self.reset |= bits;
                    self.ignore &= !bits;
                    self.block &= !bits;
                    self.unblock |= bits;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    pub fn apply(&self) -> Result<(), String> {
        let mut blocked = 0;
        if self.list || self.block | self.unblock != 0 {
            sigprocmask(SIG_BLOCK, None, Some(&mut blocked)).map_err(|e| bu_sys::errno_name(&e))?;
        }
        if self.block | self.unblock != 0 {
            blocked = (blocked | self.block) & !self.unblock;
            sigprocmask(SIG_SETMASK, Some(&blocked), None).map_err(|e| bu_sys::errno_name(&e))?;
        }
        for n in 1..=64 {
            let bit = sigmask(n);
            if (self.ignore | self.reset) & bit != 0 {
                let action = if self.ignore & bit != 0 {
                    Sigaction::ignore()
                } else {
                    Sigaction::default_action()
                };
                if let Err(e) = sigaction(n, Some(&action), None) {
                    // When applying to all signals, skip immutable dispositions.
                    if self.explicit & bit != 0 {
                        let e = bu_sys::errno_name(&e);
                        return Err(format!("failed to set signal action for signal {n}: {e}"));
                    }
                }
            }
            if self.list {
                let mut current = Sigaction::default_action();
                if sigaction(n, None, Some(&mut current)).is_err() {
                    continue;
                }
                let state = match (blocked & bit != 0, current.handler == SIG_IGN) {
                    (true, true) => "BLOCK,IGNORE",
                    (true, false) => "BLOCK",
                    (false, true) => "IGNORE",
                    _ => continue,
                };
                eprintln!(
                    "{:<10} ({n:2}): {state}",
                    signame(n).trim_start_matches("SIG")
                );
            }
        }
        Ok(())
    }
}
