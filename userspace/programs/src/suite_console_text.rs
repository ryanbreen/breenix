//! Text console fixture (docs/console/contract.md sections 1 and 4).
//! Use the production uinput ABI and read the retained grids via vcs.
use super::*;
use libbreenix::kd;
use libbreenix::input::{key, kind, Batch, Capability, Injector};

// Debian buster ioctl_list(2), TIOCCONS(2const), Breenix subcodes in console contract 4.1.
pub(super) const TIOCCONS: u64 = 0x541d;
const TIOCLINUX: u64 = 0x541c;
pub(super) const VT_DISALLOCATE: u64 = 0x5608;

fn log_request(tty: &Term, code: u8, target: u8) -> Verdict<u8> {
    let bytes = [code, target];
    tty.ok("TIOCLINUX", TIOCLINUX, bytes.as_ptr() as u64).map(|n| n as u8)
}

struct Restore {
    foreground: usize,
    log: u8,
    control: Term,
}

impl Restore {
    fn save() -> Verdict<Self> {
        let control = tty0()?;
        let foreground = foreground()?;
        require(log_request(&control, 12, 0)? as usize == foreground, "TIOCLINUX foreground")?;
        Ok(Self { foreground, log: log_request(&control, 17, 0)?, control })
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = log_request(&self.control, 11, self.log);
        let _ = switch_to(self.foreground);
    }
}

struct Keyboard(Injector);

impl Keyboard {
    fn new() -> Verdict<Self> {
        let caps = [key::A, key::B, key::ENTER, key::F1].map(|code| Capability {
            kind: kind::KEY, code, minimum: 0, maximum: 1,
        });
        Injector::create(&caps, false).map(Self).map_err(|e| format!("uinput keyboard: {e}"))
    }

    fn type_bytes(&self, bytes: &[u8]) -> Verdict {
        let mut storage = [0; 4096];
        for part in bytes.chunks(60) {
            let mut batch = Batch::new(&mut storage);
            for byte in part {
                let code = match byte {
                    b'a' => key::A,
                    b'b' => key::B,
                    b'1' => key::F1,
                    b'\n' => key::ENTER,
                    _ => return Err("unknown fixture key".into()),
                };
                for value in [1, 0] {
                    batch.event(kind::KEY, code, value, 0).map_err(|e| e.to_string())?;
                }
            }
            batch.finish(0).map_err(|e| e.to_string())?;
            self.0.inject(&batch).map_err(|e| format!("uinput device {}: {e}", self.0.id()))?;
        }
        Ok(())
    }
}

// The parent owns the saved attributes. A stuck read dies with the child
// before the fixture restores the terminal. Keyboard changes are restored by the calling parent.
fn input_case(n: usize, run: impl FnOnce(&Term, &Keyboard) -> Verdict) -> Verdict {
    let _restore = Restore::save()?;
    let term = Term::vt(n)?;
    let attrs = term.termios()?;
    let result = (|| {
        switch_to(n)?;
        term.raw_mode()?;
        let keyboard = Keyboard::new()?;
        Child::spawn(|| run(&term, &keyboard))?.finish(6000)
    })();
    term.ok("TCFLSH", TCFLSH, 0)?;
    term.set_termios(&attrs)?;
    result
}

fn pending(term: &Term, want: usize) -> Verdict {
    if within(1000, || term.available() == want as i32) { return Ok(()); }
    Err(format!("uinput sent {want} bytes to {}, foreground {:?}, FIONREAD {}",
        term.name, foreground(), term.available()))
}

pub fn text_raw() -> CaseResult {
    measured(|| input_case(2, |term, keys| {
        let mut attrs = term.termios()?;
        attrs.cc[VMIN] = 0;
        term.set_termios(&attrs)?;
        let mut out = [0; 8];
        require(io::read(term.fd, &mut out).map_err(|e| e.to_string())? == 0, "poll returned data")?;
        attrs.cc[VMIN] = 2;
        term.set_termios(&attrs)?;
        keys.type_bytes(b"a")?;
        pending(term, 1)?;
        let mut reader = Child::spawn(|| {
            let n = io::read(term.fd, &mut out).map_err(|e| e.to_string())?;
            require(&out[..n] == b"ab", "MIN read did not return ab")
        })?;
        sleep(50);
        require(reader.running(), "VMIN=2 returned on one byte")?;
        keys.type_bytes(b"b")?;
        reader.finish(1500)
    }))
}

pub fn text_vtime() -> CaseResult {
    measured(|| input_case(1, |term, keys| {
        let mut attrs = term.termios()?;
        attrs.cc[VTIME] = 1;
        for min in [0, 2] {
            attrs.cc[VMIN] = min;
            term.set_termios(&attrs)?;
            if min != 0 {
                keys.type_bytes(b"a")?;
                pending(term, 1)?;
            }
            let mut out = [0; 4];
            let start = now_ms();
            let n = io::read(term.fd, &mut out).map_err(|e| e.to_string())?;
            let elapsed = now_ms() - start;
            require((100..2000).contains(&elapsed), &format!("MIN={min} TIME=1 took {elapsed} ms"))?;
            require(if min == 0 { n == 0 } else { &out[..n] == b"a" }, "VTIME payload")?;
        }
        Ok(())
    }))
}

pub fn text_paste() -> CaseResult {
    measured(|| input_case(1, |term, keys| {
        let mut attrs = term.termios()?;
        attrs.lflag |= ICANON;
        term.set_termios(&attrs)?;
        let mut paste = b"abba".repeat(900);
        paste.extend_from_slice(b"\nb\n");
        keys.type_bytes(&paste)?;
        pending(term, paste.len())?;
        let mut out = vec![0; 4096];
        for want in paste.split_inclusive(|b| *b == b'\n') {
            let n = io::read(term.fd, &mut out).map_err(|e| e.to_string())?;
            require(&out[..n] == want, &format!("paste read {n}, expected {} bytes", want.len()))?;
        }
        Ok(())
    }))
}

pub fn redirect_root() -> CaseResult {
    measured(|| {
        let console = Term::open("/dev/console")?;
        let alias = tty0()?;
        let target = Term::vt(5)?;
        let original = foreground()?;
        require(original != 5, "tty5 already foreground")?;
        target.ok("redirect", TIOCCONS, 0)?;
        Term::vt(4)?.fails("second redirect", TIOCCONS, 0, EBUSY)?;
        for (source, label) in [(&console, "KA-console-copy"), (&alias, "KA-tty0-copy")] {
            let marker = mark(label);
            source.write(format!("\r\n{marker}\r\n").as_bytes())?;
            require(vcs_has(5, &marker)? && !vcs_has(original, &marker)?, "redirect screen mismatch")?;
        }
        let private = mark("private-tty1");
        Term::vt(1)?.write(format!("\r\n{private}\r\n").as_bytes())?;
        require(!vcs_has(5, &private)? && vcs_has(1, &private)?, "captured direct tty output")?;
        alias.ok("reset redirect", TIOCCONS, 0)?;
        target.ok("redirect again", TIOCCONS, 0)?;
        drop(target);
        let after = mark("after-close");
        console.write(format!("\r\n{after}\r\n").as_bytes())?;
        require(vcs_has(1, &after)? && !vcs_has(5, &after)?, "redirect survived last close")
    })
}

pub fn redirect_user() -> CaseResult {
    measured(|| {
        let target = Term::vt(5)?;
        let alias = tty0()?;
        Child::spawn(|| {
            // SAFETY: UID is passed by value on both architectures.
            require(unsafe { raw::syscall1(nr::SETUID, 1000) } as i64 == 0, "setuid")?;
            target.fails("unprivileged redirect", TIOCCONS, 0, EPERM)?;
            alias.fails("unprivileged reset", TIOCCONS, 0, EPERM)?;
            let set = [11u8, 5];
            alias.fails("unprivileged setlogcons", TIOCLINUX, set.as_ptr() as u64, EPERM)
        })?.finish(2000)
    })
}

fn audit(label: &str) -> Verdict<String> {
    use std::io::Write;
    let marker = mark(label);
    let mut file = std::fs::OpenOptions::new().write(true).open("/dev/kmsg").map_err(|e| e.to_string())?;
    file.write_all(format!("<3>{marker}\n").as_bytes()).map_err(|e| e.to_string())?;
    require(kmsg()?.contains(&marker), "missing kernel log copy")?;
    Ok(marker)
}

pub fn log_console() -> CaseResult {
    measured(|| {
        let saved = Restore::save()?;
        log_request(&saved.control, 11, 4)?;
        require(log_request(&saved.control, 17, 0)? == 4, "log target is not tty4")?;
        let marker = audit("KA-log-moved")?;
        require(vcs_has(4, &marker)? && !vcs_has(1, &marker)?, "kernel message did not move")?;
        Child::spawn(|| {
            libbreenix::process::setsid().map_err(|e| e.to_string())?;
            let term = Term::vt(4)?;
            term.ok("hold tty4", TIOCSCTTY, 0)?;
            let held = audit("KA-log-held")?;
            require(!vcs_has(4, &held)?, "record on session's screen")
        })?.finish(2500)?;
        log_request(&saved.control, 11, 0)?;
        switch_to(3)?;
        let marker = audit("KA-log-active")?;
        require(vcs_has(3, &marker)? && !vcs_has(4, &marker)?, "kernel log did not follow foreground")
    })
}

// Contract 4.1, rights fixture. Keep both endpoints until after the busy
// checks. Closing the receiver discards its undelivered description.
fn queue_spare(fd: Fd) -> Verdict<[libbreenix::types::OwnedFd; 2]> {
    use libbreenix::{socket, types::OwnedFd};
    #[repr(C)]
    struct Vector { base: *const u8, len: usize }
    #[repr(C)]
    struct Rights { len: usize, level: i32, kind: i32, fd: i32, pad: i32 }
    #[repr(C)]
    struct Message {
        name: *const u8, name_len: u32, vector: *const Vector, count: usize,
        control: *const Rights, control_len: usize, flags: i32,
    }
    let (tx, rx) = socket::socketpair(socket::AF_UNIX, socket::SOCK_STREAM, 0)
        .map_err(|e| format!("socketpair: {e}"))?;
    let sockets = [OwnedFd::new(tx), OwnedFd::new(rx)];
    let vector = Vector { base: b"F".as_ptr(), len: 1 };
    let rights = Rights { len: 20, level: 1, kind: 1, fd: fd.raw() as i32, pad: 0 };
    let msg = Message {
        name: core::ptr::null(), name_len: 0, vector: &vector, count: 1,
        control: &rights, control_len: size_of::<Rights>(), flags: 0,
    };
    // SAFETY: the message, its payload and control data live through sendmsg.
    let sent = unsafe { raw::syscall3(nr::SENDMSG, tx.raw(), &msg as *const Message as u64, 0) } as i64;
    require(sent == 1, &format!("SCM_RIGHTS send returned {sent}"))?;
    Ok(sockets)
}

pub fn spare_revoke() -> CaseResult {
    measured(|| {
        let saved = Restore::save()?;
        let control = &saved.control;
        let _login = (1..=6).map(Term::vt).collect::<Verdict<Vec<_>>>()?;
        let spare = Term::vt(7)?;
        spare.raw_mode()?;
        let rights = queue_spare(spare.fd)?;
        drop(spare);
        let mut free = 0i32;
        control.ok("query queued spare", VT_OPENQRY, &mut free as *mut i32 as u64)?;
        require(free == 8 && control.state()?[2] & (1 << 7) != 0, "queued tty7 offered for reuse")?;
        control.fails("queued rights", VT_DISALLOCATE, 7, EBUSY)?;
        drop(rights);
        log_request(control, 11, 7)?;
        control.fails("log destination", VT_DISALLOCATE, 7, EBUSY)?;
        control.ok("release unused", VT_DISALLOCATE, 0)?;
        require(log_request(control, 17, 0)? == 7, "release-all reset log destination")?;
        log_request(control, 11, saved.log)?;

        // tty0 does not keep tty7 open. A sleeping read must end at free,
        // before any input or allocation can wake it on the next session.
        switch_to(7)?;
        let alias = tty0()?;
        let started = Gate::new()?;
        let mut reader = Child::spawn(|| {
            started.open();
            let n = io::read(alias.fd, &mut [0]).map_err(|e| e.to_string())?;
            require(n == 0, "old tty0 reader received input")
        })?;
        started.wait(1000, "tty0 reader")?;
        sleep(50);
        require(reader.running(), "tty0 read returned before release")?;
        switch_to(saved.foreground)?;
        control.ok("retire tty7", VT_DISALLOCATE, 7)?;
        reader.finish(1500)?;

        let next = Term::vt(7)?;
        next.raw_mode()?;
        switch_to(7)?;
        let keys = Keyboard::new()?;
        keys.type_bytes(b"b")?;
        pending(&next, 1)?;
        let mut byte = [0];
        require(io::read(alias.fd, &mut byte).map_err(|e| e.to_string())? == 0, "stale reader consumed new key")?;
        require(io::read(next.fd, &mut byte).map_err(|e| e.to_string())? == 1 && byte == *b"b",
            "new tty7 did not receive its key")?;
        switch_to(saved.foreground)?;
        drop(next);
        control.ok("release new tty7", VT_DISALLOCATE, 7).map(drop)
    })
}

pub fn spare_lifetime() -> CaseResult {
    measured(|| {
        let saved = Restore::save()?;
        let tty = &saved.control;
        let _login = (1..=6).map(Term::vt).collect::<Verdict<Vec<_>>>()?;
        let query = |want: i32| -> Verdict {
            let mut n = 0i32;
            tty.ok("VT_OPENQRY", VT_OPENQRY, &mut n as *mut i32 as u64)?;
            require(n == want, &format!("VT_OPENQRY {n}, expected {want}"))
        };
        query(7)?;
        let a = Term::vt(7)?;
        query(8)?;
        let b = Term::vt(8)?;
        query(-1)?;
        for (n, term) in [(7, a), (8, b)] {
            require(!vcs_has(n, "login:")?, "spare has a login prompt")?;
            tty.fails("open spare", VT_DISALLOCATE, n as u64, EBUSY)?;
            switch_to(n)?;
            drop(term);
            tty.fails("foreground spare", VT_DISALLOCATE, n as u64, EBUSY)?;
            switch_to(saved.foreground)?;
            tty.ok("free spare", VT_DISALLOCATE, n as u64)?;
            tty.fails("unallocated spare", VT_ACTIVATE, n as u64, ENXIO)?;
        }
        query(7)
    })
}


// Contract §9.3. The parent saves the objects the child can change, then
// restores and reads it back even when input_case has to reap a stuck child.
fn object<T>(tty: &Term, request: u64, data: &mut T) -> Verdict {
    tty.ok("keyboard ioctl", request, data as *mut T as u64).map(drop)
}

fn restore_object<T: Copy + Eq>(tty: &Term, get: u64, set: u64, mut saved: T) -> Verdict {
    let mut check = saved;
    object(tty, set, &mut saved)?;
    object(tty, get, &mut check)?;
    require(check == saved, "keyboard restoration mismatch")
}

fn expect_key(term: &Term, keys: &Keyboard, presses: &[u8], want: &[u8]) -> Verdict {
    keys.type_bytes(presses)?;
    pending(term, want.len())?;
    let mut bytes = [0; 32];
    let n = io::read(term.fd, &mut bytes).map_err(|e| e.to_string())?;
    require(&bytes[..n] == want, &format!("keyboard received {:?}, expected {want:?}", &bytes[..n]))
}

pub fn loaded_key() -> CaseResult {
    measured(|| {
        let tty = Term::vt(2)?;
        let mut a = kd::KbEntry { table: 0, index: key::A as u8, value: 0 };
        object(&tty, kd::KDGKBENT, &mut a)?;
        let result = input_case(2, |term, keys| {
            let mut entry = kd::KbEntry { value: b'z'.into(), ..a };
            object(term, kd::KDSKBENT, &mut entry)?;
            entry.value = 0;
            object(term, kd::KDGKBENT, &mut entry)?;
            require(entry.value == b'z'.into(), "key did not dump as z")?;
            expect_key(term, keys, b"a", b"z")
        });
        restore_object(&tty, kd::KDGKBENT, kd::KDSKBENT, a)?;
        result
    })
}

fn restore_mode(tty: &Term, mode: i32) -> Verdict {
    tty.ok("restore mode", kd::KDSKBMODE, mode as u64)?;
    let mut restored = -1i32;
    object(tty, kd::KDGKBMODE, &mut restored)?;
    require(restored == mode, "keyboard mode restoration mismatch")
}

pub fn keyboard_mode() -> CaseResult {
    measured(|| {
        let tty = Term::vt(2)?;
        let mut mode = 0i32;
        object(&tty, kd::KDGKBMODE, &mut mode)?;
        let result = input_case(2, |term, keys| {
            term.ok("K_MEDIUMRAW", kd::KDSKBMODE, kd::K_MEDIUMRAW.into())?;
            expect_key(term, keys, b"a", &[key::A as u8, key::A as u8 | 0x80])
        });
        restore_mode(&tty, mode)?;
        result
    })
}

pub fn function_string() -> CaseResult {
    measured(|| {
        let tty = Term::vt(2)?;
        let mut saved = kd::KbString { function: 0, string: [0; 512] };
        object(&tty, kd::KDGKBSENT, &mut saved)?;
        let result = input_case(2, |term, keys| {
            let mut f1 = kd::KbString { function: 0, string: [0; 512] };
            let want = b"function-one-string";
            f1.string[..want.len()].copy_from_slice(want);
            object(term, kd::KDSKBSENT, &mut f1)?;
            expect_key(term, keys, b"1", want)
        });
        restore_object(&tty, kd::KDGKBSENT, kd::KDSKBSENT, saved)?;
        result
    })
}

pub fn dead_accent() -> CaseResult {
    measured(|| {
        let tty = Term::vt(2)?;
        let mut saved = kd::Accents { count: 0, triples: [[0; 3]; 256] };
        let mut b = kd::KbEntry { table: 0, index: key::B as u8, value: 0 };
        object(&tty, kd::KDGKBENT, &mut b)?;
        object(&tty, kd::KDGKBDIACR, &mut saved)?;
        let mut mode = 0i32;
        object(&tty, kd::KDGKBMODE, &mut mode)?;
        let result = input_case(2, |term, keys| {
            term.ok("K_UNICODE", kd::KDSKBMODE, kd::K_UNICODE.into())?;
            let mut accent = kd::Accents { count: 1, triples: [[0; 3]; 256] };
            accent.triples[0] = [b'^', b'a', 0xe2];
            object(term, kd::KDSKBDIACR, &mut accent)?;
            let mut dead = kd::KbEntry { value: kd::DEAD + u16::from(b'^'), ..b };
            object(term, kd::KDSKBENT, &mut dead)?;
            expect_key(term, keys, b"ba", "â".as_bytes())
        });
        let key = restore_object(&tty, kd::KDGKBENT, kd::KDSKBENT, b);
        let accents = restore_object(&tty, kd::KDGKBDIACR, kd::KDSKBDIACR, saved);
        restore_mode(&tty, mode)?;
        key.and(accents).and(result)
    })
}
