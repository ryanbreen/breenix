//! TTY Line Discipline Implementation
//!
//! The line discipline is responsible for processing input characters according
//! to the terminal settings (termios). It implements:
//!
//! - **Canonical mode**: Line-by-line input with line editing support
//! - **Raw mode**: Characters passed through immediately
//! - **Signal generation**: Ctrl+C, Ctrl+\, Ctrl+Z generate signals
//! - **Echo handling**: Characters echoed back to the terminal
//!
//! This is the N_TTY line discipline, the default for Unix-like systems.

// Allow dead code for now - this is infrastructure for Phase 3+ TTY driver
#![allow(dead_code)]

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use alloc::vec::Vec;

use super::termios::{Termios, ECHO, ECHOCTL, ECHOE, ECHOK, ECHOKE, ECHOPRT, ICRNL, IUTF8, ISIG, VWERASE, ECHONL, IGNCR, INLCR, ISTRIP, IEXTEN, NOFLSH, VEOL, VEOL2, VLNEXT, VREPRINT, IXON, IXANY, ONLCR, ONLRET, VSTART, VSTOP};

// Signal numbers from kernel/src/signal/constants.rs
const SIGINT: u32 = 2;
const SIGQUIT: u32 = 3;
const SIGTSTP: u32 = 20;

/// Maximum line buffer size for canonical mode
pub const MAX_CANON: usize = 4096;
pub const MAX_INPUT: usize = MAX_CANON - 1;

/// Special marker returned when EOF is detected on empty line
pub const EOF_MARKER: i32 = -1;

/// Per read(2), shared by PTY slaves and text terminals. termios(3),
/// canonical and noncanonical mode. Times are absolute monotonic nanoseconds.
#[derive(Default)]
pub(crate) struct ReadState {
    configuration: Option<(bool, usize, u64)>,
    seen: usize,
    pub(crate) deadline: Option<u64>,
}

impl ReadState {
    pub(crate) fn ready(&mut self, attrs: &Termios, count: usize, available: usize, record: bool, now: u64) -> bool {
        let minimum = usize::from(attrs.vmin()).min(count);
        let timeout = u64::from(attrs.vtime()) * 100_000_000;
        let config = (attrs.is_canonical(), minimum, timeout);
        if self.configuration != Some(config) {
            self.configuration = Some(config);
            self.seen = 0;
            self.deadline = None;
        }
        if count == 0 || config.0 {
            return count == 0 || record;
        }
        if minimum == 0 {
            if timeout == 0 || available != 0 { return true; }
            self.deadline.get_or_insert(now.saturating_add(timeout));
        } else {
            if available >= minimum { return true; }
            if available == 0 {
                self.deadline = None;
            } else if timeout != 0 && available > self.seen {
                self.deadline = Some(now.saturating_add(timeout));
            }
        }
        self.seen = available;
        self.deadline.is_some_and(|at| now >= at)
    }
}

/// Line discipline for TTY devices
///
/// Processes input characters according to termios settings, handling:
/// - Line editing in canonical mode (backspace, kill line, etc.)
/// - Signal generation (Ctrl+C, Ctrl+\, Ctrl+Z)
/// - Echo (including control character representation as ^X)
/// - Raw mode passthrough
pub struct LineDiscipline {
    /// Terminal attributes controlling behavior
    termios: Termios,

    /// Line buffer for canonical mode editing
    /// Characters accumulate here until newline or EOF
    line_buffer: Vec<u8>,

    /// Completed lines ready for reading (canonical mode)
    cooked_queue: VecDeque<u8>,

    /// Remaining bytes in each completed line; zero is an out-of-band EOF.
    line_records: VecDeque<usize>,
    /// EOF records consume input capacity without carrying a byte.
    eof_records: usize,

    /// Queue for raw mode (characters available immediately)
    raw_queue: VecDeque<u8>,

    /// Input/settings mutation sequence for lock-free waitqueue rechecks.
    input_epoch: Arc<AtomicU64>,

    /// The cursor's column, which echo and the terminal's output move.
    column: usize,
    /// The column where the line being typed starts: a tab in it erases back
    /// to where it was typed.
    line_column: usize,

    /// LNEXT was typed: the next character is ordinary input, whatever it is.
    literal: bool,
    /// ECHOPRT: `\` is on the screen, and the `/` that ends the erased characters is not.
    erasing: bool,

    /// Output flow controlled by received START/STOP characters.
    flow_stopped: bool,
}

impl LineDiscipline {
    /// Create a new line discipline with default termios settings
    pub fn new() -> Self {
        Self::try_new().expect("boot console line discipline allocation")
    }

    /// Reserve every input queue before the discipline can reach an IRQ.
    /// User-created terminals propagate allocation failure as ENOMEM.
    pub fn try_new() -> Result<Self, i32> {
        let mut line_buffer = Vec::new();
        let mut cooked_queue = VecDeque::new();
        let mut line_records = VecDeque::new();
        let mut raw_queue = VecDeque::new();
        line_buffer.try_reserve_exact(MAX_CANON).map_err(|_| 12)?;
        cooked_queue.try_reserve_exact(MAX_CANON).map_err(|_| 12)?;
        line_records.try_reserve_exact(MAX_CANON).map_err(|_| 12)?;
        raw_queue.try_reserve_exact(MAX_CANON).map_err(|_| 12)?;
        Ok(Self {
            termios: Termios::default(), line_buffer, cooked_queue,
            line_records, raw_queue, eof_records: 0,
            input_epoch: Arc::try_new(AtomicU64::new(0)).map_err(|_| 12)?,
            column: 0, line_column: 0, literal: false, erasing: false, flow_stopped: false,
        })
    }

    pub fn with_termios(termios: Termios) -> Self {
        let mut discipline = Self::new();
        discipline.set_termios(termios);
        discipline
    }

    fn input_used(&self) -> usize {
        self.line_buffer.len() + self.cooked_queue.len() + self.raw_queue.len()
            + self.eof_records
    }

    /// Whether ordinary input is accepted. Unread input fills the queue at
    /// MAX_INPUT bytes. A canonical line that fills it alone still accepts input,
    /// which `process_canonical` discards with a BEL: no reader can make room
    /// until the line ends (`docs/console/contract.md` 5.6).
    pub fn input_room(&self) -> bool {
        self.input_used() < MAX_INPUT || (self.termios.is_canonical() && self.line_records.is_empty())
    }

    /// Flow and editing controls can make progress without storing a byte,
    /// even at capacity; otherwise a full input queue could prevent START.
    pub fn can_receive(&self, c: u8) -> bool {
        if self.input_room() { return true; }
        if self.literal { return false; }
        let mut c = if self.termios.c_iflag & ISTRIP != 0 { c & 0x7f } else { c };
        if c == b'\r' {
            if self.termios.c_iflag & IGNCR != 0 { return true; }
            if self.termios.c_iflag & ICRNL != 0 { c = b'\n'; }
        } else if c == b'\n' && self.termios.c_iflag & INLCR != 0 { c = b'\r'; }
        if c != 0 {
            if self.termios.c_iflag & IXON != 0
                && (c == self.termios.c_cc[VSTART] || c == self.termios.c_cc[VSTOP]) { return true; }
            if self.termios.c_lflag & ISIG != 0
                && [self.termios.intr_char(), self.termios.quit_char(), self.termios.susp_char()].contains(&c) { return true; }
            if self.termios.is_canonical()
                && (c == self.termios.erase_char() || c == self.termios.kill_char()
                    || (self.termios.c_lflag & IEXTEN != 0
                        && ([VWERASE, VLNEXT].iter().any(|&key| c == self.termios.c_cc[key])
                            || self.reprints(c)))
                    || (c == self.termios.eof_char() && !self.line_buffer.is_empty())) { return true; }
        }
        self.termios.is_canonical() && self.input_used() < MAX_CANON
            && (c == b'\n' || (c != 0 && (c == self.termios.c_cc[VEOL]
                || (self.termios.c_lflag & IEXTEN != 0 && c == self.termios.c_cc[VEOL2]))))
    }

    pub fn flow_stopped(&self) -> bool { self.flow_stopped }

    /// Capture this discipline's sequence while holding its object lock. A
    /// waiter compares it after registration without taking that lock again.
    pub(super) fn input_epoch(&self) -> Arc<AtomicU64> {
        self.input_epoch.clone()
    }

    /// Get a reference to the current termios settings
    pub fn termios(&self) -> &Termios {
        &self.termios
    }

    /// Get a mutable reference to the termios settings
    pub fn termios_mut(&mut self) -> &mut Termios {
        self.input_epoch.fetch_add(1, Ordering::Release);
        &mut self.termios
    }

    /// Set new termios settings. POSIX leaves open what a change of ICANON does
    /// to input already received (11.1.6). Here it stays readable: all of it as
    /// bytes in noncanonical mode, where an end-of-file mark has no meaning, and
    /// as one completed record in canonical mode. The queues are never fuller
    /// together than each one's capacity, so nothing here allocates.
    pub fn set_termios(&mut self, termios: Termios) {
        self.input_epoch.fetch_add(1, Ordering::Release);
        let was_canonical = self.termios.is_canonical();
        self.termios = termios;
        if was_canonical != termios.is_canonical() {
            (self.literal, self.erasing) = (false, false);
        }
        if was_canonical && !termios.is_canonical() {
            self.raw_queue.append(&mut self.cooked_queue);
            self.raw_queue.extend(self.line_buffer.drain(..));
            self.line_records.clear();
            self.eof_records = 0;
        } else if !was_canonical && termios.is_canonical() && !self.raw_queue.is_empty() {
            self.line_records.push_back(self.raw_queue.len());
            self.cooked_queue.append(&mut self.raw_queue);
        }
        // Without IXON no START character could resume the output.
        if termios.c_iflag & IXON == 0 {
            self.flow_stopped = false;
        }
    }

    /// Process an input character
    ///
    /// This is the main entry point for input processing. The character is
    /// processed according to the current termios settings.
    ///
    /// # Arguments
    /// * `c` - The input character to process
    /// * `echo_fn` - Callback function for echoing characters back to terminal
    ///
    /// # Returns
    /// * `Some(signal)` - If the character generated a signal (SIGINT, SIGQUIT, SIGTSTP)
    /// * `None` - If no signal was generated
    pub fn input_char(&mut self, c: u8, echo_fn: &mut dyn FnMut(u8)) -> Option<u32> {
        self.input_epoch.fetch_add(1, Ordering::Release);
        let mut c = if self.termios.c_iflag & ISTRIP != 0 { c & 0x7f } else { c };
        if core::mem::take(&mut self.literal) {
            self.type_char(c, echo_fn);
            return None;
        }
        if c == b'\r' {
            if self.termios.c_iflag & IGNCR != 0 { return None; }
            if self.termios.c_iflag & ICRNL != 0 { c = b'\n'; }
        } else if c == b'\n' && self.termios.c_iflag & INLCR != 0 {
            c = b'\r';
        }

        if self.termios.c_iflag & IXON != 0 {
            if c != 0 && c == self.termios.c_cc[VSTOP] {
                self.flow_stopped = true;
                return None;
            }
            if c != 0 && c == self.termios.c_cc[VSTART] {
                self.flow_stopped = false;
                return None;
            }
            if self.termios.c_iflag & IXANY != 0 { self.flow_stopped = false; }
        }

        // Check for signal characters first (if ISIG enabled). The echo is ^X
        // alone (termios(3) ISIG and ECHO): a program that wants a new line
        // after it writes one (docs/console/contract.md 5.6).
        if (self.termios.c_lflag & ISIG) != 0 {
            if c != 0 && c == self.termios.intr_char() {
                // Ctrl+C -> SIGINT
                self.echo_typed(c, echo_fn);
                if self.termios.c_lflag & NOFLSH == 0 { self.flush_input(); }
                return Some(SIGINT);
            } else if c != 0 && c == self.termios.quit_char() {
                // Ctrl+\ -> SIGQUIT
                self.echo_typed(c, echo_fn);
                if self.termios.c_lflag & NOFLSH == 0 { self.flush_input(); }
                return Some(SIGQUIT);
            } else if c != 0 && c == self.termios.susp_char() {
                // Ctrl+Z -> SIGTSTP
                self.echo_typed(c, echo_fn);
                if self.termios.c_lflag & NOFLSH == 0 { self.flush_input(); }
                return Some(SIGTSTP);
            }
        }

        // Process character based on canonical/raw mode
        if self.termios.is_canonical() {
            self.process_canonical(c, echo_fn);
        } else {
            self.process_raw(c, echo_fn);
        }

        None
    }

    /// Process character in canonical (cooked) mode
    ///
    /// In canonical mode:
    /// - Input is line-buffered
    /// - Line editing characters (ERASE, KILL, WERASE, LNEXT, REPRINT) are interpreted
    /// - Lines are completed on newline or EOF
    fn process_canonical(&mut self, c: u8, echo_fn: &mut dyn FnMut(u8)) {
        // A disabled (NUL) control character is ordinary input.
        if c != 0 && c == self.termios.erase_char() {
            self.handle_erase(echo_fn);
            return;
        }

        // Handle KILL (erase entire line)
        if c != 0 && c == self.termios.kill_char() {
            self.handle_kill(echo_fn);
            return;
        }

        // Handle WERASE (word erase, Ctrl+W)
        if c != 0 && self.termios.c_lflag & IEXTEN != 0 && c == self.termios.c_cc[VWERASE] {
            self.handle_word_erase(echo_fn);
            return;
        }

        // LNEXT (Ctrl+V). Its echo is a ^ that the next character's covers.
        if c != 0 && self.termios.c_lflag & IEXTEN != 0 && c == self.termios.c_cc[VLNEXT] {
            self.literal = true;
            self.end_erasing(echo_fn);
            if self.shows(ECHOCTL) {
                echo_fn(b'^');
                echo_fn(0x08);
            }
            return;
        }

        if c != 0 && self.reprints(c) {
            self.handle_reprint(echo_fn);
            return;
        }

        // Handle EOF (Ctrl+D)
        if c != 0 && c == self.termios.eof_char() {
            self.handle_eof();
            return;
        }

        // Handle newline - complete the line
        if c == b'\n' || (c != 0 && (c == self.termios.c_cc[VEOL]
            || (self.termios.c_lflag & IEXTEN != 0 && c == self.termios.c_cc[VEOL2]))) {
            // Add delimiter to buffer and move to cooked queue
            if self.input_used() < MAX_CANON && self.line_records.len() < MAX_CANON {
                self.line_buffer.push(c);
                self.complete_line();
            }

            // Echo newline
            if self.termios.c_lflag & ECHO != 0
                || (c == b'\n' && self.termios.c_lflag & ECHONL != 0) {
                echo_fn(c);
                self.advance(c);
            }
            return;
        }

        self.type_char(c, echo_fn);
    }

    /// Add an ordinary character to the line.
    fn type_char(&mut self, c: u8, echo_fn: &mut dyn FnMut(u8)) {
        if self.input_used() < MAX_INPUT {
            self.end_erasing(echo_fn);
            if self.line_buffer.is_empty() {
                self.line_column = self.column;
            }
            self.line_buffer.push(c);
            self.echo_typed(c, echo_fn);
        } else {
            // Rejected canonical input must be distinguishable from a stall,
            // including when normal echo is disabled.
            echo_fn(0x07);
        }
    }

    /// Process character in raw (non-canonical) mode
    ///
    /// In raw mode, characters are passed through immediately without
    /// any special processing.
    fn process_raw(&mut self, c: u8, echo_fn: &mut dyn FnMut(u8)) {
        // Add to raw queue immediately
        if self.input_used() >= MAX_INPUT { return; }
        self.raw_queue.push_back(c);

        if matches!(c, b'\n' | b'\r') {
            if self.termios.c_lflag & ECHO != 0 {
                echo_fn(c);
                self.advance(c);
            }
        } else {
            self.echo_typed(c, echo_fn);
        }
    }

    /// Take the last character off the line: its first byte, and where it was.
    /// With IUTF8 a character is a byte and the continuation bytes after it, and
    /// continuation bytes that follow none are not erased (black-box runs).
    fn last_char(&self) -> Option<(u8, usize)> {
        let utf8 = self.termios.c_iflag & IUTF8 != 0;
        self.line_buffer.iter().enumerate().rev().find(|(_, &c)| !(utf8 && c & 0xc0 == 0x80)).map(|(at, &c)| (c, at))
    }

    /// Take the line's last character off, and off the screen when `show` is set.
    fn erase_last(&mut self, show: bool, echo_fn: &mut dyn FnMut(u8)) {
        let Some((c, at)) = self.last_char() else { return };
        if self.shows(ECHOPRT) {
            if !core::mem::replace(&mut self.erasing, true) {
                echo_fn(b'\\');
                self.advance(b'\\');
            }
            for index in at..self.line_buffer.len() {
                self.echo_typed(self.line_buffer[index], echo_fn);
            }
            self.line_buffer.truncate(at);
            if at == 0 {
                self.end_erasing(echo_fn);
            }
            return;
        }
        self.line_buffer.truncate(at);
        if !show {
            return;
        }
        if c == b'\t' {
            // Back to where the tab was typed, counted from the tab before it.
            // Nothing was drawn between.
            let (mut before, from) = match self.line_buffer.iter().rposition(|&c| c == b'\t') {
                Some(tab) => (0, tab + 1),
                None => (self.line_column, 0),
            };
            for &c in &self.line_buffer[from..] {
                before = self.column_after(before, c);
            }
            for _ in before % 8..8 {
                echo_fn(0x08);
                self.column = self.column.saturating_sub(1);
            }
            return;
        }
        for _ in 0..self.column_after(0, c) {
            for c in [0x08, b' ', 0x08] {
                echo_fn(c);
            }
            self.column = self.column.saturating_sub(1);
        }
    }

    /// ECHOPRT: end the erased characters on the screen with a `/`. Without ECHO that waits for the first
    /// character that shows again (black-box runs).
    fn end_erasing(&mut self, echo_fn: &mut dyn FnMut(u8)) {
        if self.shows(0) && core::mem::take(&mut self.erasing) {
            echo_fn(b'/');
            self.advance(b'/');
        }
    }

    /// Whether erasing shows: `flags` and ECHO are set.
    fn shows(&self, flags: u32) -> bool {
        self.termios.c_lflag & (ECHO | flags) == ECHO | flags
    }

    /// Whether `c` is REPRINT (Ctrl+R). Without ECHO it is ordinary input (black-box runs).
    fn reprints(&self, c: u8) -> bool {
        self.shows(IEXTEN) && c == self.termios.c_cc[VREPRINT]
    }

    /// Handle REPRINT (Ctrl+R): the line again, on a line of its own.
    fn handle_reprint(&mut self, echo_fn: &mut dyn FnMut(u8)) {
        self.end_erasing(echo_fn);
        self.echo_typed(self.termios.c_cc[VREPRINT], echo_fn);
        echo_fn(b'\n');
        self.advance(b'\n');
        self.line_column = self.column;
        for index in 0..self.line_buffer.len() {
            self.echo_typed(self.line_buffer[index], echo_fn);
        }
    }

    /// Handle ERASE (backspace or DEL). Without ECHOE and ECHOPRT it is echoed instead.
    fn handle_erase(&mut self, echo_fn: &mut dyn FnMut(u8)) {
        if self.line_buffer.is_empty() {
            return;
        }
        let show = self.shows(ECHOE) || self.shows(ECHOPRT);
        self.erase_last(show, echo_fn);
        if !show {
            self.echo_typed(self.termios.erase_char(), echo_fn);
        }
    }

    /// Handle KILL (Ctrl+U), which takes the whole line. ECHOKE, with ECHOK and
    /// ECHOE, erases it from the screen. Otherwise the character is echoed, and
    /// with ECHOK a newline after it (termios(3), and black-box runs).
    fn handle_kill(&mut self, echo_fn: &mut dyn FnMut(u8)) {
        if self.line_buffer.is_empty() {
            return;
        }
        if self.shows(ECHOKE | ECHOK | ECHOE) {
            // Each step takes a byte at least, or finds no character.
            while self.last_char().is_some() {
                self.erase_last(true, echo_fn);
            }
            self.line_buffer.clear();
            return;
        }
        self.line_buffer.clear();
        self.end_erasing(echo_fn);
        self.echo_typed(self.termios.kill_char(), echo_fn);
        if self.shows(ECHOK) {
            echo_fn(b'\n');
            self.advance(b'\n');
        }
    }

    /// Handle WERASE (Ctrl+W): the characters after the last word, and the word.
    /// Letters, digits, and `_` make a word, as on Linux.
    fn handle_word_erase(&mut self, echo_fn: &mut dyn FnMut(u8)) {
        // Latin-1's letters are the start bytes of UTF-8 too, but for two.
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || (c >= 0xc0 && !matches!(c, 0xd7 | 0xf7));
        let show = self.shows(0);
        for in_word in [false, true] {
            while self.last_char().is_some_and(|(c, _)| word(c) == in_word) {
                self.erase_last(show, echo_fn);
            }
        }
    }

    /// Handle EOF character (Ctrl+D)
    fn handle_eof(&mut self) {
        if self.line_buffer.is_empty() {
            // Empty line with EOF - signal end of input
            // Keep EOF distinct from every possible input byte.
            if self.input_used() < MAX_INPUT && self.line_records.len() < MAX_CANON {
                self.line_records.push_back(0);
                self.eof_records += 1;
            }
        } else {
            // Non-empty line - complete it without adding newline
            self.complete_line();
        }
    }

    /// Move the line buffer contents to the cooked queue
    fn complete_line(&mut self) {
        self.line_records.push_back(self.line_buffer.len());
        for byte in self.line_buffer.drain(..) {
            self.cooked_queue.push_back(byte);
        }
    }

    /// Whether `c` is echoed as ^X.
    fn caret(&self, c: u8) -> bool {
        self.termios.c_lflag & ECHOCTL != 0 && (c < 0x20 && c != b'\t' || c == 0x7f)
    }

    /// Echo a character of the input, a control character as ^X with ECHOCTL.
    fn echo_typed(&mut self, c: u8, echo_fn: &mut dyn FnMut(u8)) {
        if self.termios.c_lflag & ECHO == 0 {
            return;
        }
        if self.caret(c) {
            echo_fn(b'^');
            echo_fn(c ^ 0x40);
        } else {
            echo_fn(c);
            // A newline or a return that LNEXT made ordinary moves the cursor.
            if matches!(c, b'\n' | b'\r') { return self.advance(c); }
        }
        self.column = self.column_after(self.column, c);
    }

    /// The column after the echo of `c` at `column`.
    fn column_after(&self, column: usize, c: u8) -> usize {
        match c {
            b'\t' => (column + 8) & !7,
            _ if self.caret(c) => column + 2,
            0..=0x1f | 0x7f => column,
            0x80..=0xbf if self.termios.c_iflag & IUTF8 != 0 => column,
            _ => column + 1,
        }
    }

    /// Whether the cursor returns to the first column at `c`: at a newline only
    /// when output processing sends a CR before it, or the terminal does it.
    fn returns(&self, c: u8) -> bool {
        let newline = self.termios.is_opost() && self.termios.c_oflag & (ONLCR | ONLRET) != 0;
        c == b'\r' || c == b'\n' && newline
    }

    /// Move the cursor's column by one byte that the terminal shows.
    fn advance(&mut self, c: u8) {
        self.column = match c {
            _ if self.returns(c) => 0,
            0x08 => self.column.saturating_sub(1),
            b'\t' => (self.column + 8) & !7,
            0..=0x1f | 0x7f => self.column,
            0x80..=0xbf if self.termios.c_iflag & IUTF8 != 0 => self.column,
            _ => self.column + 1,
        };
    }

    /// A program wrote `data` to the terminal: what it leaves on the last line,
    /// a prompt, is where the next line typed starts. Escape sequences count as
    /// their characters do, as on Linux.
    pub fn wrote(&mut self, data: &[u8]) {
        let line = data.iter().rposition(|&c| self.returns(c)).unwrap_or(0);
        for &c in &data[line..] {
            self.advance(c);
        }
    }

    /// Keep the record boundary across the console ring's short transfers.
    pub(crate) fn record_len(&self) -> Option<usize> {
        self.line_records.front().copied()
    }

    /// Read data from the line discipline
    ///
    /// In canonical mode, reads from the cooked queue (completed lines).
    /// In raw mode, reads from the raw queue.
    ///
    /// # Arguments
    /// * `buf` - Buffer to read data into
    ///
    /// # Returns
    /// * `Ok(n)` - Number of bytes read
    /// * `Err(-1)` - EOF (Ctrl+D on empty line)
    /// * `Err(errno)` - Error code
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
        self.input_epoch.fetch_add(1, Ordering::Release);
        if buf.is_empty() {
            return Ok(0);
        }

        if self.termios.is_canonical() {
            let Some(remaining) = self.line_records.front_mut() else { return Ok(0); };
            if *remaining == 0 {
                self.line_records.pop_front();
                self.eof_records -= 1;
                return Err(EOF_MARKER);
            }
            let count = buf.len().min(*remaining);
            for byte in &mut buf[..count] {
                *byte = self.cooked_queue.pop_front().expect("canonical record length");
            }
            *remaining -= count;
            if *remaining == 0 { self.line_records.pop_front(); }
            Ok(count)
        } else {
            let count = buf.len().min(self.raw_queue.len());
            for byte in &mut buf[..count] {
                *byte = self.raw_queue.pop_front().expect("raw queue length");
            }
            Ok(count)
        }
    }

    /// The most bytes `read` can return now: what is left of the first completed
    /// line, or in noncanonical mode all the input.
    pub fn next_read(&self) -> usize {
        if self.termios.is_canonical() {
            self.record_len().unwrap_or(0)
        } else {
            self.raw_queue.len()
        }
    }

    /// Check if there is data available for reading
    pub fn has_data(&self) -> bool {
        if self.termios.is_canonical() {
            !self.line_records.is_empty()
        } else {
            !self.raw_queue.is_empty()
        }
    }

    /// Flush all input queues
    pub fn flush_input(&mut self) {
        self.input_epoch.fetch_add(1, Ordering::Release);
        self.line_buffer.clear();
        self.cooked_queue.clear();
        self.line_records.clear();
        self.eof_records = 0;
        self.raw_queue.clear();
        (self.literal, self.erasing) = (false, false);
    }

    /// Bytes held in the canonical edit buffer, before the line is complete.
    ///
    /// Boot-test only: the #821 oracle needs a reading that an injected byte
    /// reached the line discipline, and `bytes_available()` reports the cooked
    /// queue, which stays empty in canonical mode until a newline arrives.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn pending_line_bytes(&self) -> usize {
        self.line_buffer.len()
    }

    /// Get the number of bytes available for reading
    pub fn bytes_available(&self) -> usize {
        if self.termios.is_canonical() {
            self.cooked_queue.len()
        } else {
            self.raw_queue.len()
        }
    }

    /// Get current column position
    pub fn column(&self) -> usize {
        self.column
    }
}

impl Default for LineDiscipline {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::termios::OPOST;

    fn null_echo(_c: u8) {}

    #[test]
    fn test_canonical_mode_basic() {
        let mut ld = LineDiscipline::new();

        // Type "hello\n"
        for c in b"hello\n" {
            ld.input_char(*c, &mut null_echo);
        }

        assert!(ld.has_data());

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 6);
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn test_signal_generation() {
        let mut ld = LineDiscipline::new();

        // Ctrl+C should generate SIGINT
        let sig = ld.input_char(0x03, &mut null_echo);
        assert_eq!(sig, Some(SIGINT));

        // Ctrl+\ should generate SIGQUIT
        let sig = ld.input_char(0x1C, &mut null_echo);
        assert_eq!(sig, Some(SIGQUIT));

        // Ctrl+Z should generate SIGTSTP
        let sig = ld.input_char(0x1A, &mut null_echo);
        assert_eq!(sig, Some(SIGTSTP));
    }

    /// A program chooses its control characters with tcsetattr.
    #[test]
    fn any_byte_can_be_the_interrupt_character() {
        for (c, echo) in [(0x03, &b"^C"[..]), (0x7f, b"^?"), (b'J', b"J"), (0x8a, &[0x8a]), (0xc0, &[0xc0])] {
            let mut ld = LineDiscipline::new();
            ld.termios_mut().c_cc[super::super::termios::VINTR] = c;
            let mut echoed = Vec::new();
            assert_eq!(ld.input_char(c, &mut |c| echoed.push(c)), Some(SIGINT));
            assert_eq!(echoed, echo);
        }
    }

    #[test]
    fn test_signal_disabled() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag &= !ISIG;

        // With ISIG disabled, Ctrl+C should not generate signal
        let sig = ld.input_char(0x03, &mut null_echo);
        assert_eq!(sig, None);
    }

    #[test]
    fn test_backspace() {
        let mut ld = LineDiscipline::new();

        // Type "helX", erase twice, then "llo\n"
        for c in b"helX" {
            ld.input_char(*c, &mut null_echo);
        }
        ld.input_char(0x7F, &mut null_echo); // DEL (erase)
        ld.input_char(0x7F, &mut null_echo); // DEL (erase)
        for c in b"llo\n" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn test_kill_line() {
        let mut ld = LineDiscipline::new();

        // Type "wrong", Ctrl+U, "right\n"
        for c in b"wrong" {
            ld.input_char(*c, &mut null_echo);
        }
        ld.input_char(0x15, &mut null_echo); // Ctrl+U (kill)
        for c in b"right\n" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"right\n");
    }

    #[test]
    fn test_raw_mode() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().set_raw();

        // In raw mode, each character is immediately available
        ld.input_char(b'a', &mut null_echo);
        assert!(ld.has_data());

        let mut buf = [0u8; 1];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 1);
        assert_eq!(buf[0], b'a');
    }

    #[test]
    fn test_cr_to_nl_mapping() {
        let mut ld = LineDiscipline::new();

        // Type "hello\r" - CR should be mapped to NL
        for c in b"hello\r" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 6);
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn test_eof_on_empty_line() {
        let mut ld = LineDiscipline::new();

        // Ctrl+D on empty line should return EOF
        ld.input_char(0x04, &mut null_echo);

        let mut buf = [0u8; 32];
        let result = ld.read(&mut buf);
        assert_eq!(result, Err(EOF_MARKER));
    }

    #[test]
    fn test_eof_completes_line() {
        let mut ld = LineDiscipline::new();

        // Type "hello" then Ctrl+D - should complete line without newline
        for c in b"hello" {
            ld.input_char(*c, &mut null_echo);
        }
        ld.input_char(0x04, &mut null_echo); // Ctrl+D

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf[..n], b"hello");
    }

    #[test]
    fn test_word_erase() {
        let mut ld = LineDiscipline::new();

        // Type "hello world", Ctrl+W, "\n"
        for c in b"hello world" {
            ld.input_char(*c, &mut null_echo);
        }
        ld.input_char(0x17, &mut null_echo); // Ctrl+W (word erase)
        ld.input_char(b'\n', &mut null_echo);

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello \n");
    }

    #[test]
    fn test_echo() {
        let mut ld = LineDiscipline::new();
        let mut echoed = Vec::new();

        // Type 'a' with echo enabled
        ld.input_char(b'a', &mut |c| echoed.push(c));
        assert_eq!(echoed, vec![b'a']);
    }

    /// termios(3): ISIG turns INTR, QUIT and SUSP into signals, and ECHO echoes
    /// them as ^X. Neither adds a newline. NOFLSH decides only about the input.
    #[test]
    fn test_signal_char_echo_adds_no_newline() {
        for (c, letter, signal) in [(0x03, b'C', SIGINT), (0x1c, b'\\', SIGQUIT), (0x1a, b'Z', SIGTSTP)] {
            for noflsh in [0, NOFLSH] {
                for echo in [ECHO, 0] {
                    let mut ld = LineDiscipline::new();
                    let t = ld.termios_mut();
                    t.c_lflag = (t.c_lflag & !(ECHO | NOFLSH)) | echo | noflsh;
                    ld.input_char(b'a', &mut null_echo);
                    let mut echoed = Vec::new();
                    assert_eq!(ld.input_char(c, &mut |c| echoed.push(c)), Some(signal));
                    let want = if echo != 0 { vec![b'^', letter] } else { vec![] };
                    assert_eq!(echoed, want, "signal {signal}, NOFLSH {}", noflsh != 0);
                    ld.input_char(b'\n', &mut null_echo);
                    let mut line = [0u8; 4];
                    let n = ld.read(&mut line).unwrap();
                    assert_eq!(&line[..n], if noflsh != 0 { &b"a\n"[..] } else { b"\n" });
                }
            }
        }
    }

    #[test]
    fn test_flush_input() {
        let mut ld = LineDiscipline::new();

        // Add some data
        for c in b"hello" {
            ld.input_char(*c, &mut null_echo);
        }

        ld.flush_input();

        assert!(!ld.has_data());
        assert_eq!(ld.bytes_available(), 0);
    }

    #[test]
    fn test_canonical_mode_buffers_until_newline() {
        let mut ld = LineDiscipline::new();

        // Type characters without newline - should not be available yet
        for c in b"hello" {
            ld.input_char(*c, &mut null_echo);
        }

        // Data should NOT be available until newline
        assert!(!ld.has_data());
        assert_eq!(ld.bytes_available(), 0);

        // Now add newline
        ld.input_char(b'\n', &mut null_echo);

        // Now data should be available
        assert!(ld.has_data());
        assert_eq!(ld.bytes_available(), 6); // "hello\n"
    }

    #[test]
    fn test_backspace_removes_last_char() {
        let mut ld = LineDiscipline::new();

        // Type "abc"
        for c in b"abc" {
            ld.input_char(*c, &mut null_echo);
        }

        // Delete 'c'
        ld.input_char(0x7F, &mut null_echo);

        // Type 'x' and newline
        ld.input_char(b'x', &mut null_echo);
        ld.input_char(b'\n', &mut null_echo);

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"abx\n");
    }

    #[test]
    fn test_backspace_on_empty_buffer() {
        let mut ld = LineDiscipline::new();

        // Backspace on empty buffer should do nothing
        ld.input_char(0x7F, &mut null_echo);
        ld.input_char(0x7F, &mut null_echo);

        // Type "hello\n"
        for c in b"hello\n" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn test_kill_line_clears_entire_line() {
        let mut ld = LineDiscipline::new();

        // Type "this is a long line"
        for c in b"this is a long line" {
            ld.input_char(*c, &mut null_echo);
        }

        // Kill entire line with Ctrl+U
        ld.input_char(0x15, &mut null_echo);

        // Type "new\n"
        for c in b"new\n" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"new\n");
    }

    #[test]
    fn test_kill_line_on_empty_buffer() {
        let mut ld = LineDiscipline::new();

        // Ctrl+U on empty buffer should do nothing
        ld.input_char(0x15, &mut null_echo);

        // Type "hello\n"
        for c in b"hello\n" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn test_word_erase_removes_last_word() {
        let mut ld = LineDiscipline::new();

        // Type "one two three"
        for c in b"one two three" {
            ld.input_char(*c, &mut null_echo);
        }

        // Ctrl+W erases "three"
        ld.input_char(0x17, &mut null_echo);

        // Complete the line
        ld.input_char(b'\n', &mut null_echo);

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"one two \n");
    }

    #[test]
    fn test_word_erase_skips_trailing_whitespace() {
        let mut ld = LineDiscipline::new();

        // Type "hello   " (with trailing spaces)
        for c in b"hello   " {
            ld.input_char(*c, &mut null_echo);
        }

        // Ctrl+W should erase the spaces AND "hello"
        ld.input_char(0x17, &mut null_echo);

        // Complete with newline
        ld.input_char(b'\n', &mut null_echo);

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        // Should just be newline after erasing "hello   "
        assert_eq!(&buf[..n], b"\n");
    }

    #[test]
    fn test_raw_mode_no_line_editing() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().set_raw();

        // Type "abc" then backspace
        for c in b"abc" {
            ld.input_char(*c, &mut null_echo);
        }
        ld.input_char(0x7F, &mut null_echo); // This should NOT erase - just add DEL to queue

        let mut buf = [0u8; 8];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 4);
        // In raw mode: a, b, c, DEL (0x7F)
        assert_eq!(buf[0], b'a');
        assert_eq!(buf[1], b'b');
        assert_eq!(buf[2], b'c');
        assert_eq!(buf[3], 0x7F);
    }

    #[test]
    fn test_raw_mode_no_signals() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().set_raw();

        // Ctrl+C in raw mode should NOT generate signal (ISIG is cleared)
        let sig = ld.input_char(0x03, &mut null_echo);
        assert_eq!(sig, None);

        // The Ctrl+C should be in the raw queue as a regular character
        assert!(ld.has_data());
        let mut buf = [0u8; 1];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 1);
        assert_eq!(buf[0], 0x03);
    }

    #[test]
    fn test_signal_ctrl_c_is_sigint() {
        let mut ld = LineDiscipline::new();

        let sig = ld.input_char(0x03, &mut null_echo);
        assert_eq!(sig, Some(SIGINT));
    }

    #[test]
    fn test_signal_ctrl_backslash_is_sigquit() {
        let mut ld = LineDiscipline::new();

        let sig = ld.input_char(0x1C, &mut null_echo);
        assert_eq!(sig, Some(SIGQUIT));
    }

    #[test]
    fn test_signal_ctrl_z_is_sigtstp() {
        let mut ld = LineDiscipline::new();

        let sig = ld.input_char(0x1A, &mut null_echo);
        assert_eq!(sig, Some(SIGTSTP));
    }

    #[test]
    fn test_cr_to_nl_mapping_with_icrnl_enabled() {
        let mut ld = LineDiscipline::new();
        // ICRNL is enabled by default

        // Type "hi" followed by CR
        for c in b"hi\r" {
            ld.input_char(*c, &mut null_echo);
        }

        let mut buf = [0u8; 8];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 3);
        // CR should have been mapped to NL
        assert_eq!(&buf[..n], b"hi\n");
    }

    #[test]
    fn test_cr_not_mapped_when_icrnl_disabled() {
        let mut ld = LineDiscipline::new();
        // Disable ICRNL
        ld.termios_mut().c_iflag &= !ICRNL;

        // We need to complete the line somehow. In this test, CR won't be mapped to NL,
        // so we need to send an actual NL to complete the line.
        for c in b"hi\r" {
            ld.input_char(*c, &mut null_echo);
        }
        // Line buffer now has "hi\r" but no newline, so not complete yet
        assert!(!ld.has_data());

        // Add actual newline to complete
        ld.input_char(b'\n', &mut null_echo);

        let mut buf = [0u8; 8];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 4);
        // CR should NOT have been mapped
        assert_eq!(&buf[..n], b"hi\r\n");
    }

    #[test]
    fn test_echo_regular_char() {
        let mut ld = LineDiscipline::new();
        let mut echoed = Vec::new();

        ld.input_char(b'x', &mut |c| echoed.push(c));
        assert_eq!(echoed, vec![b'x']);
    }

    #[test]
    fn test_echo_newline() {
        let mut ld = LineDiscipline::new();
        let mut echoed = Vec::new();

        // Type "hi\n"
        for c in b"hi\n" {
            ld.input_char(*c, &mut |c| echoed.push(c));
        }

        // Should echo 'h', 'i', '\n'
        assert_eq!(echoed, vec![b'h', b'i', b'\n']);
    }

    #[test]
    fn test_echo_control_char_as_caret() {
        let mut ld = LineDiscipline::new();
        let mut echoed = Vec::new();

        // Ctrl+A (0x01) should echo as ^A
        // But since ISIG is enabled and Ctrl+C generates SIGINT, let's use Ctrl+A
        // Actually, only INTR (Ctrl+C), QUIT (Ctrl+\), SUSP (Ctrl+Z) are signal chars
        // Ctrl+A (0x01) is not a signal char, so it goes to the line buffer
        ld.input_char(0x01, &mut |c| echoed.push(c));

        // Should echo as ^A
        assert_eq!(echoed, vec![b'^', b'A']);
    }

    #[test]
    fn test_no_echo_when_echo_disabled() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag &= !ECHO;
        let mut echoed = Vec::new();

        // Type "hello\n" with echo disabled
        for c in b"hello\n" {
            ld.input_char(*c, &mut |c| echoed.push(c));
        }

        // Nothing should be echoed
        assert!(echoed.is_empty());
    }

    #[test]
    fn test_multiple_lines() {
        let mut ld = LineDiscipline::new();

        // Type two complete lines
        for c in b"line1\nline2\n" {
            ld.input_char(*c, &mut null_echo);
        }

        // Read first line
        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"line1\n");

        // Read second line
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"line2\n");
    }

    #[test]
    fn test_read_empty_buffer() {
        let mut ld = LineDiscipline::new();

        let mut buf = [0u8; 32];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn test_read_with_zero_length_buffer() {
        let mut ld = LineDiscipline::new();

        // Add some data
        for c in b"hello\n" {
            ld.input_char(*c, &mut null_echo);
        }

        // Read with empty buffer
        let mut buf = [];
        let n = ld.read(&mut buf).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn test_termios_accessors() {
        let mut ld = LineDiscipline::new();

        // Get termios reference
        let termios = ld.termios();
        assert!(termios.is_canonical());

        // Get mutable termios and modify
        ld.termios_mut().set_raw();
        assert!(!ld.termios().is_canonical());

        // Set new termios
        let new_termios = super::super::termios::Termios::default();
        ld.set_termios(new_termios);
        assert!(ld.termios().is_canonical());
    }

    #[test]
    fn test_column_tracking() {
        let mut ld = LineDiscipline::new();

        // Start at column 0
        assert_eq!(ld.column(), 0);

        // Type characters
        for c in b"hello" {
            ld.input_char(*c, &mut null_echo);
        }

        // Column should be 5
        assert_eq!(ld.column(), 5);
    }

    #[test]
    fn test_with_termios_constructor() {
        let mut custom_termios = super::super::termios::Termios::default();
        custom_termios.set_raw();

        let ld = LineDiscipline::with_termios(custom_termios);

        // Should have raw mode settings
        assert!(!ld.termios().is_canonical());
        assert!(!ld.termios().is_echo());
    }

    #[test]
    fn test_default_line_discipline() {
        let ld = LineDiscipline::default();

        // Should be equivalent to LineDiscipline::new()
        assert!(ld.termios().is_canonical());
        assert!(ld.termios().is_echo());
        assert!(!ld.has_data());
    }

    #[test]
    fn test_flush_clears_all_queues() {
        let mut ld = LineDiscipline::new();

        // Add data to line buffer (incomplete line)
        for c in b"incomplete" {
            ld.input_char(*c, &mut null_echo);
        }

        // Add data to cooked queue (complete line)
        for c in b"complete\n" {
            ld.input_char(*c, &mut null_echo);
        }

        // Flush everything
        ld.flush_input();

        // Nothing should be available
        assert!(!ld.has_data());
        assert_eq!(ld.bytes_available(), 0);
        assert_eq!(ld.column(), 0);
    }
    #[test]
    fn eof_records_preserve_ff_and_partial_lines() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag &= !ECHO;
        for c in [0xff, b'x', 4, 4, b'y', b'\n'] { ld.input_char(c, &mut null_echo); }
        let mut buf = [0; 8];
        assert_eq!(ld.read(&mut buf[..1]), Ok(1));
        assert_eq!(buf[0], 0xff);
        assert_eq!(ld.read(&mut buf), Ok(1));
        assert_eq!(buf[0], b'x');
        assert!(ld.has_data());
        assert_eq!(ld.read(&mut buf), Err(EOF_MARKER));
        assert_eq!(ld.read(&mut buf), Ok(2));
        assert_eq!(&buf[..2], b"y\n");
    }

    #[test]
    fn eol2_requires_iexten_and_echonl_only_echoes_newline() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag = super::super::termios::ICANON | ECHONL;
        ld.termios_mut().c_cc[VEOL2] = b'!';
        let mut echo = Vec::new();
        for c in b"a!" { ld.input_char(*c, &mut |c| echo.push(c)); }
        assert!(!ld.has_data());
        ld.termios_mut().c_lflag |= IEXTEN;
        ld.input_char(b'!', &mut |c| echo.push(c));
        let mut buf = [0; 8];
        assert_eq!(ld.read(&mut buf), Ok(3));
        assert_eq!(&buf[..3], b"a!!");
        assert!(echo.is_empty());
        ld.input_char(b'\n', &mut |c| echo.push(c));
        assert_eq!(echo, b"\n");
    }

    #[test]
    fn input_transform_order_and_signal_flush() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_iflag = ISTRIP | IGNCR | ICRNL | INLCR;
        for c in [0xc1, b'\r', b'\n'] { ld.input_char(c, &mut null_echo); }
        assert!(!ld.has_data());
        ld.termios_mut().c_cc[VEOL] = b'!';
        ld.input_char(b'!', &mut null_echo);
        let mut buf = [0; 8];
        assert_eq!(ld.read(&mut buf), Ok(3));
        assert_eq!(&buf[..3], b"A\r!");
        for c in b"old!pending" { ld.input_char(*c, &mut null_echo); }
        assert_eq!(ld.input_char(3, &mut null_echo), Some(SIGINT));
        assert!(!ld.has_data());
        assert!(ld.line_buffer.is_empty());
        ld.termios_mut().c_lflag |= NOFLSH;
        for c in b"kept!" { ld.input_char(*c, &mut null_echo); }
        assert_eq!(ld.input_char(3, &mut null_echo), Some(SIGINT));
        assert_eq!(ld.read(&mut buf), Ok(5));
        assert_eq!(&buf[..5], b"kept!");
    }

    #[test]
    fn canonical_transitions_preserve_queued_and_unfinished_input() {
        let mut ld = LineDiscipline::new();
        for c in b"one\nunfinished" { ld.input_char(*c, &mut null_echo); }
        let mut attrs = *ld.termios();
        attrs.set_raw();
        ld.set_termios(attrs);
        let mut buf = [0; 32];
        assert_eq!(ld.read(&mut buf), Ok(14));
        assert_eq!(&buf[..14], b"one\nunfinished");
        for c in b"raw\ndata" { ld.input_char(*c, &mut null_echo); }
        attrs.set_canonical(true);
        ld.set_termios(attrs);
        assert!(ld.has_data());
        assert_eq!(ld.read(&mut buf[..2]), Ok(2));
        assert_eq!(&buf[..2], b"ra");
        assert_eq!(ld.read(&mut buf), Ok(6));
        assert_eq!(&buf[..6], b"w\ndata");
        assert!(!ld.has_data());
    }

    #[test]
    fn signal_characters_do_not_echo_when_echo_is_disabled() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag &= !ECHO;
        let mut echo = Vec::new();
        for c in [3, 28, 26] {
            assert!(ld.input_char(c, &mut |c| echo.push(c)).is_some());
        }
        assert!(echo.is_empty());
    }

    #[test]
    fn input_change_sequence_covers_settings_input_reads_and_flushes() {
        let mut ld = LineDiscipline::new();
        let epoch = ld.input_epoch();
        let mut previous = epoch.load(Ordering::Acquire);
        ld.set_termios(Termios::default());
        assert_ne!(epoch.load(Ordering::Acquire), previous);
        previous = epoch.load(Ordering::Acquire);
        ld.input_char(4, &mut null_echo);
        assert_ne!(epoch.load(Ordering::Acquire), previous);
        previous = epoch.load(Ordering::Acquire);
        assert_eq!(ld.read(&mut [0; 1]), Err(EOF_MARKER));
        assert_ne!(epoch.load(Ordering::Acquire), previous);
        previous = epoch.load(Ordering::Acquire);
        ld.flush_input();
        assert_ne!(epoch.load(Ordering::Acquire), previous);
    }

    #[test]
    fn input_storage_stays_bounded_and_reserves_the_canonical_delimiter() {
        let mut ld = LineDiscipline::new();
        let capacities = (ld.line_buffer.capacity(), ld.cooked_queue.capacity(), ld.raw_queue.capacity(), ld.line_records.capacity());
        for _ in 0..MAX_CANON * 3 { ld.input_char(b'x', &mut null_echo); }
        assert_eq!(ld.line_buffer.len(), MAX_INPUT);
        ld.input_char(b'\n', &mut null_echo);
        let mut data = vec![0; MAX_CANON];
        assert_eq!(ld.read(&mut data), Ok(MAX_CANON));
        assert_eq!(data[MAX_INPUT], b'\n');
        for _ in 0..MAX_CANON * 3 { ld.input_char(4, &mut null_echo); }
        assert!(ld.line_records.len() <= MAX_INPUT);
        ld.flush_input();
        let mut attrs = *ld.termios();
        attrs.set_raw();
        ld.set_termios(attrs);
        for _ in 0..MAX_CANON * 3 { ld.input_char(b'r', &mut null_echo); }
        assert_eq!(ld.bytes_available(), MAX_INPUT);
        assert!(!ld.input_room());
        attrs.set_canonical(true);
        ld.set_termios(attrs);
        attrs.set_raw();
        ld.set_termios(attrs);
        assert_eq!(capacities, (ld.line_buffer.capacity(), ld.cooked_queue.capacity(), ld.raw_queue.capacity(), ld.line_records.capacity()));
    }

    /// What each line echoes on a Linux terminal, from black-box runs of a
    /// pseudo-terminal. `$ ` is output before the input.
    #[test]
    fn erasing_takes_the_columns_that_the_echo_took() {
        fn echo(prompt: &[u8], typed: &[u8], off: u32, iflag: u32) -> Vec<u8> {
            let mut ld = LineDiscipline::new();
            ld.termios_mut().c_lflag &= !off;
            ld.termios_mut().c_iflag |= iflag;
            ld.wrote(prompt);
            let mut echo = Vec::new();
            for &c in typed { ld.input_char(c, &mut |c| echo.push(c)); }
            echo
        }
        // `n` columns are erased after `shown`.
        let erased = |shown: &[u8], n: usize| [shown, &b"\x08 \x08".repeat(n)].concat();
        for (typed, shown, n) in [
            (&b"ab\x15"[..], &b"ab"[..], 2), (b"a\x01b\x15", b"a^Ab", 4), (b"\x1b[A\x15", b"^[[A", 4),
            (b"\x1b[A\x7f\x7f\x7f", b"^[[A", 4), (b"a b\x17", b"a b", 1), (b"\x1b[A\x17", b"^[[A", 1),
            (b"a\x01\x17", b"a^A", 3), (b"a \x01\x17", b"a ^A", 4), (b"ab.cd  \x17", b"ab.cd  ", 4),
            (b"foo (bar)\x17", b"foo (bar)", 4), (b"ab/cd-ef_g\x17", b"ab/cd-ef_g", 4), (b"\x7f\x15\x17", b"", 0),
        ] {
            assert_eq!(echo(b"$ ", typed, 0, 0), erased(shown, n), "{}", typed.escape_ascii());
        }
        // A tab goes back to where it was typed, which the prompt moves.
        for (prompt, columns) in [(&b""[..], 7), (b"$ ", 5), (b"abcdef$ ", 7), (b"x\n$ ", 5), (b"x\r", 7),
            (b"1234567", 8), (b"ab\x08", 6), (b"\x1b[1m$ ", 2)] {
            assert_eq!(echo(prompt, b"a\t\x7f", 0, 0), [b"a\t".as_slice(), &vec![8; columns]].concat(), "{}", prompt.escape_ascii());
        }
        // A newline without a CR leaves the column.
        for (oflag, output, columns) in [
            (OPOST, &b"abc\n"[..], 5), (OPOST, b"abc\r", 8), (OPOST, b"x\nabc", 4), (OPOST, b"abc", 5),
            (OPOST | ONLRET, b"abc\n", 8), (OPOST | ONLCR, b"abc\n", 8), (OPOST | ONLCR, b"x\nabc", 5),
        ] {
            let mut ld = LineDiscipline::new();
            ld.termios_mut().c_oflag = oflag;
            ld.wrote(output);
            let mut echo = Vec::new();
            for &c in b"\t\x7f" { ld.input_char(c, &mut |c| echo.push(c)); }
            assert_eq!(echo, [b"\t".as_slice(), &vec![8; columns]].concat(), "{oflag:o} {}", output.escape_ascii());
        }
        assert_eq!(echo(b"", b"a\tb\x15", 0, 0), b"a\tb\x08 \x08\x08\x08\x08\x08\x08\x08\x08\x08 \x08");
        // Without a flag of the three, KILL is echoed; ECHOK adds the newline.
        for (off, end) in [(ECHOKE, &b"a^Ab^U\n"[..]), (ECHOE, b"a^Ab^U\n"), (ECHOK, b"a^Ab^U"), (ECHOKE | ECHOK, b"a^Ab^U")] {
            assert_eq!(echo(b"", b"a\x01b\x15", off, 0), end);
        }
        assert_eq!(echo(b"", b"ab\x7f", ECHOE, 0), b"ab^?");
        // Without ECHOCTL a control character takes no column.
        assert_eq!(echo(b"", b"a\x01b\x7f\x7f\x7f", ECHOCTL, 0), erased(b"a\x01b", 2));
        // IUTF8: a character, not a byte.
        let e = "\u{e9}".as_bytes();
        assert_eq!(echo(b"", &[e, b"x\x15"].concat(), 0, IUTF8), erased(&[e, b"x"].concat(), 2));
        assert_eq!(echo(b"", &[e, b"x\x15"].concat(), 0, 0), erased(&[e, b"x"].concat(), 3));
        assert_eq!(echo(b"", &[b"a ", e, b"\x17"].concat(), 0, IUTF8), erased(&[b"a ", e].concat(), 1));
        assert_eq!(echo(b"", &[e, b"\t\x7f"].concat(), 0, IUTF8), [e, b"\t", &[8; 7]].concat());
        assert_eq!(echo(b"", b"\xa9\xa9\x7f", 0, IUTF8), b"\xa9\xa9");
    }

    #[test]
    fn erase_kill_and_word_erase_do_not_echo_without_echo() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().c_lflag &= !ECHO;
        let mut echo = Vec::new();
        for &c in b"abc\x7fdef\x17ghi\x15\n" { ld.input_char(c, &mut |c| echo.push(c)); }
        assert!(echo.is_empty());
        assert_eq!(ld.read(&mut [0; 8]), Ok(1));
    }

    #[test]
    fn xon_xoff_consumes_control_characters_and_ixany_resumes() {
        let mut ld = LineDiscipline::new();
        ld.termios_mut().set_raw();
        ld.termios_mut().c_iflag |= IXON;
        for c in [19, b'x'] { ld.input_char(c, &mut null_echo); }
        assert!(ld.flow_stopped());
        ld.input_char(17, &mut null_echo);
        assert!(!ld.flow_stopped());
        let mut buf = [0; 8];
        assert_eq!(ld.read(&mut buf), Ok(1));
        assert_eq!(buf[0], b'x');
        ld.termios_mut().c_iflag |= IXANY;
        ld.input_char(19, &mut null_echo);
        ld.input_char(b'y', &mut null_echo);
        assert!(!ld.flow_stopped());
        assert_eq!(ld.read(&mut buf), Ok(1));
        assert_eq!(buf[0], b'y');
    }
}
