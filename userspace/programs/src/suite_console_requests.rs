//! The keyboard and display requests (DEV-618 K56 to K60 and K71): contract
//! §§1.5, 4.1 and 8. Each case restores what it changes, and checks that a
//! process neither root nor on the terminal is refused the changing request.
use super::super::{marker, oracle, shown_display, tty_write, wait_for_row};
use super::*;
use libbreenix::console_ioctl::*;

/// Run `body` as a process with no controlling terminal and user ID 1000,
/// holding a descriptor for tty2 opened before it dropped root.
fn unprivileged(body: impl FnOnce(&Term) -> Verdict) -> Verdict {
    Child::spawn(|| {
        libbreenix::process::setsid().map_err(|e| e.to_string())?;
        let tty = Term::vt(2)?;
        // SAFETY: SETUID takes the numeric ID by value.
        require(unsafe { raw::syscall1(nr::SETUID, 1000) } == 0, "setuid")?;
        body(&tty)
    })?
    .finish(5000)
}

fn lights(tty: &Term) -> Verdict<u8> {
    let mut lights = 0xffu8;
    tty.ok("KDGETLED", KDGETLED, &mut lights as *mut u8 as u64)?;
    Ok(lights)
}

/// K56: `KDSETLED` sets one terminal's lights until a value above 0x07
/// returns them to its lock flags; `KDGETLED` reads them.
pub fn kd_lights() -> CaseResult {
    measured(|| {
        let (tty, tty2) = (Term::vt(1)?, Term::vt(2)?);
        let flags = (lights(&tty)?, lights(&tty2)?);
        require((flags.0 | flags.1) & !0x07 == 0, &format!("KDGETLED {flags:x?} sets a bit outside the LEDs"))?;
        let result = (|| {
            for set in [LED_CAP | LED_SCR, 0, LED_NUM] {
                tty.ok("KDSETLED", KDSETLED, u64::from(set))?;
                require(lights(&tty)? == set, &format!("KDSETLED {set:#x} read back {:#x}", lights(&tty)?))?;
            }
            // Each terminal keeps its own lights.
            tty.ok("KDSETLED tty1", KDSETLED, u64::from(LED_CAP | LED_SCR))?;
            tty2.ok("KDSETLED tty2", KDSETLED, u64::from(LED_NUM))?;
            let both = (lights(&tty)?, lights(&tty2)?);
            require(both == (LED_CAP | LED_SCR, LED_NUM), &format!("tty1 and tty2 read back {both:x?}"))?;
            unprivileged(|tty2| {
                lights(tty2)?;
                tty2.fails("KDSETLED without authority", KDSETLED, 0, EPERM)
            })
        })();
        tty.ok("KDSETLED follow", KDSETLED, 0xff)?;
        tty2.ok("KDSETLED follow tty2", KDSETLED, 0xff)?;
        require((lights(&tty)?, lights(&tty2)?) == flags, "KDSETLED 0xff did not return to the lock flags")?;
        result
    })
}

fn repeat(tty: &Term, delay: i32, period: i32) -> Verdict<(i32, i32)> {
    let mut rate = KbdRepeat { delay, period };
    tty.ok("KDKBDREP", KDKBDREP, &mut rate as *mut KbdRepeat as u64)?;
    Ok((rate.delay, rate.period))
}

/// K57: `KDKBDREP` asks with -1, sets in milliseconds, keeps a negative
/// field, and turns repeating off with a period of 0.
pub fn kd_repeat() -> CaseResult {
    measured(|| {
        let tty = Term::vt(1)?;
        let saved = repeat(&tty, -1, -1)?;
        require(saved == (500, 33), &format!("default repeat {saved:?}, contract 500 ms and 33 ms"))?;
        let result = (|| {
            require(repeat(&tty, 250, 100)? == (250, 100), "set 250 ms and 100 ms")?;
            require(repeat(&tty, -1, -1)? == (250, 100), "asking after the set")?;
            require(repeat(&tty, -1, 0)? == (250, 0), "a zero period keeps the delay")?;
            unprivileged(|tty2| {
                require(repeat(tty2, -1, -1)? == (250, 0), "asking without root")?;
                let mut rate = KbdRepeat { delay: 500, period: -1 };
                tty2.fails("KDKBDREP set without root", KDKBDREP, &mut rate as *mut KbdRepeat as u64, EPERM)
            })
        })();
        require(repeat(&tty, saved.0, saved.1)? == saved, "repeat restore")?;
        result
    })
}

/// Contract §5.2's palette at boot, as `GIO_CMAP` returns it.
const BOOT_PALETTE: [u8; CMAP_BYTES] = [
    15, 20, 35, 205, 70, 70, 70, 200, 120, 215, 180, 70, 70, 120, 215, 175, 95, 200, 60, 175, 185, 205, 215, 235,
    90, 100, 125, 245, 110, 110, 120, 230, 160, 245, 215, 110, 120, 165, 245, 215, 140, 240, 110, 215, 225, 245, 248, 255,
];

fn colour_map(tty: &Term) -> Verdict<[u8; CMAP_BYTES]> {
    let mut map = [0u8; CMAP_BYTES];
    tty.ok("GIO_CMAP", GIO_CMAP, map.as_mut_ptr() as u64)?;
    Ok(map)
}

fn palette_line(map: &[u8]) -> String {
    let hex: String = map.iter().map(|b| format!("{b:02x}")).collect();
    format!("console palette: {hex}")
}

/// The screen drawn and checked in `map`, showing `marker`.
fn drawn_in(map: &[u8], marker: &str) -> Verdict {
    tty_write(&format!("\r\n{marker}\r\n"))?;
    let text = wait_for_row(marker)?;
    require(text.lines().any(|line| line == palette_line(map)), "the frame's palette is not the loaded one")?;
    oracle(&text)
}

/// K58: `PIO_CMAP` loads the colours the terminals are drawn in, and the
/// read-back oracle checks the frame in them.
pub fn kd_colour_map() -> CaseResult {
    measured(|| {
        let tty = Term::vt(1)?;
        require(colour_map(&tty)? == BOOT_PALETTE, "GIO_CMAP is not the boot palette")?;
        let inverted = BOOT_PALETTE.map(|b| 255 - b);
        let result = (|| {
            tty.ok("PIO_CMAP", PIO_CMAP, inverted.as_ptr() as u64)?;
            require(colour_map(&tty)? == inverted, "GIO_CMAP after PIO_CMAP")?;
            drawn_in(&inverted, &marker("cmap")?)?;
            unprivileged(|tty2| {
                colour_map(tty2)?;
                tty2.fails("PIO_CMAP without root", PIO_CMAP, BOOT_PALETTE.as_ptr() as u64, EPERM)
            })
        })();
        tty.ok("PIO_CMAP restore", PIO_CMAP, BOOT_PALETTE.as_ptr() as u64)?;
        drawn_in(&BOOT_PALETTE, &marker("cmap-restored")?)?;
        result
    })
}

fn screen_map(tty: &Term) -> Verdict<[u8; E_TABSZ]> {
    let mut map = [0u8; E_TABSZ];
    tty.ok("GIO_SCRNMAP", GIO_SCRNMAP, map.as_mut_ptr() as u64)?;
    Ok(map)
}

/// K59: the user-defined screen map is stored and read back, and the UTF-8
/// console does not translate text with it (console_codes(4)).
pub fn kd_screen_map() -> CaseResult {
    measured(|| {
        let tty = Term::vt(1)?;
        let identity: [u8; E_TABSZ] = core::array::from_fn(|i| i as u8);
        require(screen_map(&tty)? == identity, "GIO_SCRNMAP is not the identity at boot")?;
        let reversed = identity.map(|b| 255 - b);
        let result = (|| {
            tty.ok("PIO_SCRNMAP", PIO_SCRNMAP, reversed.as_ptr() as u64)?;
            require(screen_map(&tty)? == reversed, "GIO_SCRNMAP after PIO_SCRNMAP")?;
            let marker = marker("scrnmap")?;
            tty_write(&format!("\r\n{marker}\r\n"))?;
            oracle(&wait_for_row(&marker)?)?;
            require(vcs_has(1, &marker)?, "vcs1 lost the marker")?;
            unprivileged(|tty2| {
                screen_map(tty2)?;
                tty2.fails("PIO_SCRNMAP without root", PIO_SCRNMAP, identity.as_ptr() as u64, EPERM)
            })
        })();
        tty.ok("PIO_SCRNMAP restore", PIO_SCRNMAP, identity.as_ptr() as u64)?;
        require(screen_map(&tty)? == identity, "screen map restore")?;
        result
    })
}

fn resizex(tty: &Term, size: VtConsize) -> i64 {
    tty.ioctl(VT_RESIZEX, &size as *const VtConsize as u64)
}

/// The grid TIOCGWINSZ and the read-back both report, checked by the oracle.
fn grid_is(tty: &Term, (cols, rows): (u16, u16)) -> Verdict {
    let [r, c, ..] = tty.winsize()?;
    require((c, r) == (cols, rows), &format!("TIOCGWINSZ {c}x{r}, expected {cols}x{rows}"))?;
    require(Term::vt(2)?.winsize()?[..2] == [rows, cols], "tty2 kept another grid")?;
    let marker = marker("resize")?;
    tty_write(&format!("\r\n{marker}\r\n"))?;
    let text = wait_for_row(&marker)?;
    require(shown_display(&text)?.grid == (usize::from(cols), usize::from(rows)), "the check's grid")?;
    oracle(&text)
}

/// K60: `VT_RESIZE` and `VT_RESIZEX` set a smaller grid at the current font,
/// refuse sizes the font or display cannot give, and the full grid restores.
pub fn vt_resize() -> CaseResult {
    measured(|| {
        let tty = Term::vt(1)?;
        let [rows, cols, x, y] = tty.winsize()?;
        require(rows > 4 && cols > 20, "grid too small to resize")?;
        let cell = (x / cols, y / rows);
        let result = (|| {
            let sizes = VtSizes { v_rows: rows - 2, v_cols: cols - 10, v_scrollsize: 0 };
            tty.ok("VT_RESIZE", VT_RESIZE, &sizes as *const VtSizes as u64)?;
            grid_is(&tty, (cols - 10, rows - 2))?;
            let pixels = VtConsize {
                v_vcol: (cols - 4) * cell.0, v_vlin: (rows - 1) * cell.1, v_ccol: cell.0, v_clin: cell.1,
                ..Default::default()
            };
            require(resizex(&tty, pixels) == 0, "VT_RESIZEX by pixels")?;
            grid_is(&tty, (cols - 4, rows - 1))?;
            for (what, size) in [
                ("another cell width", VtConsize { v_ccol: cell.0 + 1, ..Default::default() }),
                ("more columns than the display holds", VtConsize { v_cols: cols + 1, ..Default::default() }),
                ("a count the pixels disagree with", VtConsize { v_cols: cols - 10, v_vcol: (cols - 9) * cell.0, ..Default::default() }),
            ] {
                require(resizex(&tty, size) == -EINVAL, &format!("VT_RESIZEX with {what}"))?;
            }
            grid_is(&tty, (cols - 4, rows - 1))?;
            unprivileged(|tty2| tty2.fails("VT_RESIZE without root", VT_RESIZE, &sizes as *const VtSizes as u64, EPERM))
        })();
        let full = VtSizes { v_rows: rows, v_cols: cols, v_scrollsize: 0 };
        tty.ok("VT_RESIZE restore", VT_RESIZE, &full as *const VtSizes as u64)?;
        require(tty.winsize()? == [rows, cols, x, y], "grid restore")?;
        result
    })
}

fn tioclinux(tty: &Term, subcode: u8) -> Verdict<i64> {
    let mut bytes = [subcode, 0];
    tty.ok(&format!("TIOCLINUX {subcode}"), TIOCLINUX, bytes.as_mut_ptr() as u64)
}

/// The check's count of grid pixels read back in a colour other than colour 0.
fn ink(text: &str) -> Verdict<usize> {
    text.lines().find_map(|line| line.strip_prefix("console ink: "))
        .and_then(|n| n.trim().parse().ok())
        .ok_or_else(|| String::from("the check has no ink line"))
}

/// The read-back of a blanked screen: identical, no rows, no ink, the text kept.
fn blanked(marker: &str) -> Verdict {
    let text = screen_check()?;
    identical(&text)?;
    require(!text.lines().any(|line| line.starts_with("console row: ")), "a blanked screen shows rows")?;
    let ink = ink(&text)?;
    require(ink == 0, &format!("a blanked screen reads back {ink} inked pixels"))?;
    require(vcs_has(1, marker)?, "blanking lost the terminal's text")
}

/// The terminal shows `marker` again, in ink, after an unblank.
fn unblanked(marker: &str) -> Verdict {
    let text = wait_for_row(marker)?;
    require(ink(&text)? > 0, "an unblanked screen reads back no ink")
}

/// K71: `TIOCLINUX` 14 blanks the foreground terminal, 15 names it, and 4 or
/// a switch unblanks it. A graphics-mode foreground is not blanked (EBUSY),
/// and a change of mode ends a blank.
pub fn kd_blank() -> CaseResult {
    measured(|| {
        let _back = BackToTty1;
        let tty = Term::vt(1)?;
        require(tioclinux(&tty, TIOCL_BLANKEDSCREEN)? == 0, "a screen is blanked at the start")?;
        let marker = marker("blank")?;
        tty_write(&format!("\r\n{marker}\r\n"))?;
        wait_for_row(&marker)?;
        let result = (|| {
            tioclinux(&tty, TIOCL_BLANKSCREEN)?;
            require(tioclinux(&tty, TIOCL_BLANKEDSCREEN)? == 1, "15 does not name tty1")?;
            within(2000, || blanked(&marker).is_ok());
            blanked(&marker)?;
            tty_write("output while blanked\r\n")?;
            blanked("output while blanked")?;
            unprivileged(|tty2| {
                require(tioclinux(tty2, TIOCL_BLANKEDSCREEN)? == 1, "15 without authority")?;
                tty2.fails("TIOCLINUX 4 without authority", TIOCLINUX, [TIOCL_UNBLANKSCREEN, 0].as_ptr() as u64, EPERM)
            })?;
            tioclinux(&tty, TIOCL_UNBLANKSCREEN)?;
            require(tioclinux(&tty, TIOCL_BLANKEDSCREEN)? == 0, "4 did not unblank")?;
            unblanked(&marker)?;
            tioclinux(&tty, TIOCL_BLANKSCREEN)?;
            switch_to(2)?;
            require(tioclinux(&tty, TIOCL_BLANKEDSCREEN)? == 0, "a switch did not unblank")?;
            switch_to(1)?;
            unblanked(&marker)?;
            graphics_mode_is_not_blanked()
        })();
        tioclinux(&tty, TIOCL_UNBLANKSCREEN)?;
        result
    })
}

/// On tty3 in the foreground: 14 over `KD_GRAPHICS` fails with EBUSY and 15
/// stays 0; a blank in text mode ends when the terminal enters graphics mode,
/// and `KD_TEXT` brings the text back drawn.
fn graphics_mode_is_not_blanked() -> Verdict {
    switch_to(3)?;
    let tty3 = Term::vt(3)?;
    let label = marker("blank-kd")?;
    tty3.write(format!("\r\n{label}\r\n").as_bytes())?;
    wait_for_row(&label)?;
    let result = (|| {
        tty3.ok("KDSETMODE(KD_GRAPHICS)", KDSETMODE, KD_GRAPHICS)?;
        tty3.fails("TIOCLINUX 14 over KD_GRAPHICS", TIOCLINUX, [TIOCL_BLANKSCREEN, 0].as_ptr() as u64, EBUSY)?;
        require(tioclinux(&tty3, TIOCL_BLANKEDSCREEN)? == 0, "15 names a graphics-mode terminal")?;
        tty3.ok("KDSETMODE(KD_TEXT)", KDSETMODE, KD_TEXT)?;
        unblanked(&label)?;
        tioclinux(&tty3, TIOCL_BLANKSCREEN)?;
        require(tioclinux(&tty3, TIOCL_BLANKEDSCREEN)? == 3, "15 does not name tty3")?;
        tty3.ok("KDSETMODE(KD_GRAPHICS)", KDSETMODE, KD_GRAPHICS)?;
        require(tioclinux(&tty3, TIOCL_BLANKEDSCREEN)? == 0, "a blank outlived KD_GRAPHICS")?;
        tty3.ok("KDSETMODE(KD_TEXT)", KDSETMODE, KD_TEXT)?;
        require(tioclinux(&tty3, TIOCL_BLANKEDSCREEN)? == 0, "KD_TEXT restored a blank")?;
        unblanked(&label)
    })();
    let _ = tty3.ioctl(KDSETMODE, KD_TEXT);
    result
}
