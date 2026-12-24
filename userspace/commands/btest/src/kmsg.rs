//! Root-only dmesg fixture. The second write is ordered by the child's
//! first output, so an ordinary non-following snapshot cannot pass.
use bu_case::Case;
use bu_machine::klog::{self, Control};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    process::Child,
};

const PRINTK: &str = "/proc/sys/kernel/printk";

fn write(path: &str, data: &[u8]) -> io::Result<()> {
    OpenOptions::new().write(true).open(path)?.write_all(data)
}

fn level() -> io::Result<u8> {
    fs::read_to_string(PRINTK)?
        .split_ascii_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("invalid console level"))
}

fn marker_present() -> io::Result<bool> {
    Ok(klog::snapshot(false, None)?
        .split(|&c| c == b'\n')
        .any(|line| line.ends_with(b"] btest-clear")))
}

#[derive(Default)]
pub struct Log {
    saved: Option<u8>,
    check_clear: bool,
    follow: bool,
    sent: bool,
}

impl Log {
    pub fn prepare(case: &Case) -> io::Result<Self> {
        let mut log = Self::default();
        let Some(mode) = case.env.get("BTEST_KMSG") else {
            return Ok(log);
        };
        if case.env.get("BTEST_ROOT").is_none_or(|s| s != "1") {
            return Err(io::Error::other("BTEST_KMSG requires the privileged suite"));
        }
        // PRI 190 is local7.info (RFC 5424 section 6.2.1). Isolate
        // retained markers from earlier runs using K6's clear cursor.
        match mode.to_str() {
            Some("console") => {
                log.saved = Some(level()?);
                klog::control(Control::ConsoleLevel(8))?;
                if level()? != 8 {
                    return Err(io::Error::other("console setup failed"));
                }
            }
            Some("clear" | "read-clear") => {
                klog::control(Control::Clear)?;
                write("/dev/kmsg", b"<190>btest-clear")?;
                if !marker_present()? {
                    return Err(io::Error::other("missing clear marker"));
                }
                log.check_clear = true;
            }
            Some("follow") => {
                klog::control(Control::Clear)?;
                write("/dev/kmsg", b"<190>btest-before")?;
                log.follow = true;
            }
            Some("cleared") => {
                if marker_present()? {
                    return Err(io::Error::other("read-clear retained marker"));
                }
            }
            _ => return Err(io::Error::other("invalid BTEST_KMSG mode")),
        }
        Ok(log)
    }

    pub fn observe(&mut self, out: &[u8], child: &mut Child) -> io::Result<()> {
        if !self.follow {
            return Ok(());
        }
        if !self.sent && out == b"btest-before\n" {
            write("/dev/kmsg", b"<190>btest-after")?;
            self.sent = true;
        } else if self.sent && out == b"btest-before\nbtest-after\n" {
            child.kill()?;
            self.follow = false;
        }
        Ok(())
    }

    pub fn finish(&self) -> io::Result<()> {
        if self.follow {
            return Err(io::Error::other(
                "follower stopped before supervisor signal",
            ));
        }
        if self.check_clear && marker_present()? {
            return Err(io::Error::other("clear retained marker"));
        }
        // dmesg(1) -n err includes LOG_ERR (3), hence exclusive limit 4.
        if self.saved.is_some() && level()? != 4 {
            return Err(io::Error::other("wrong console level after -n err"));
        }
        Ok(())
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if let Some(saved) = self.saved.take() {
            write(PRINTK, saved.to_string().as_bytes())?;
            if level()? != saved {
                return Err(io::Error::other("console level restoration failed"));
            }
        }
        Ok(())
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if self.saved.is_some() {
            if let Err(e) = self.restore() {
                eprintln!("btest: restore console: {e}");
            }
        }
    }
}
