//! Terminal: a shell or a command to a tab. A tab runs its program on a PTY, feeds what it
//! writes through libvt, and sends it the keys. `bterm/screen.rs` draws the window.
//!
//! Keyboard shortcuts (Command; Control chords go to the program):
//!   Command C / V      — copy the selection / paste
//!   Command K          — clear the history and the screen
//!   Command T / N      — open a new tab / a new window
//!   Command W / Q      — close the active tab (the window with its last) / quit
//!   Command + / - / 0  — larger, smaller, and default font size
//!   Control Tab        — next tab, and with Shift the one before
//!   Shift+PgUp/PgDn    — scroll history by a page; the wheel scrolls three rows, and the bar
//!                        beside the grid shows how far back the view is
//!
//! On the alternate screen, which has no history, Shift+PgUp and PgDn go to the program, and the
//! wheel is arrow keys. A program that asks for the mouse gets it, and with Shift it stays ours:
//! to select text, for the menu, and to scroll.
//!
//! The right button opens a menu with Copy, Paste, and the other tab commands. A shell tab also
//! closes when its shell exits, and the last one closes the window. A `-e` tab keeps its
//! command's exit row until it is closed.

#[path = "bterm/bell.rs"]
mod bell;
#[path = "bterm/cells.rs"]
mod cells;
#[path = "bterm/clear.rs"]
mod clear;
#[path = "bterm/exit_row.rs"]
mod exit_row;
#[path = "bterm/faces.rs"]
mod faces;
#[path = "bterm/grid.rs"]
mod grid;
#[path = "bterm/input.rs"]
mod input;
#[path = "bterm/keys.rs"]
mod keys;
#[path = "bterm/mouse.rs"]
mod mouse;
#[path = "bterm/paint.rs"]
mod paint;
#[path = "bterm/paste.rs"]
mod paste;
#[path = "bterm/readback.rs"]
mod readback;
#[path = "bterm/screen.rs"]
mod screen;
#[path = "bterm/selection.rs"]
mod selection;
#[path = "bterm/session.rs"]
mod session;
#[path = "bterm/shortcuts.rs"]
mod shortcuts;
#[path = "bterm/terminal_node.rs"]
mod terminal_node;

use std::collections::VecDeque;
use std::process;
use std::time::{Duration, Instant};

use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{buttons, Handled, Surface, Theme};
use libbreenix::audio::Output;
use libbreenix::errno::Errno;
use libbreenix::error::Error;
use libbreenix::io::{poll_events, PollFd};
use libbreenix::process::{execv, fork, pidfd_open, setsid, ForkResult};
use libbreenix::types::{Fd, OwnedFd, Pid};
use libbreenix::window::abi::frame_stage;
use libbreenix::{fs, io, pty, termios};
use libbui::widget::tab_bar::TabEvent;
use libbui::{InputState, Key, KeyInput};

use grid::TermEmu;
use mouse::Mouse;
use screen::{tab_name, Fit, Screen, HEIGHT, WIDTH};
use selection::Selection;
use session::{Closing, Posix};
use shortcuts::Action;

/// The least time from one read with output to the next, so that a program which writes little by
/// little is not drawn at every piece.
const PACE: Duration = Duration::from_millis(1);
/// The most a tab reads of its PTY at a time, so a program that goes on writing does not keep
/// the window from its events.
const MOST: usize = 64 * 1024;
/// How often a tab looks at which program its terminal has in front, how long what blinks is
/// there, and how long it is not. Everything else waits for a descriptor.
const BEAT: Duration = Duration::from_millis(500);
/// The timer for a press held on the scroll bar's track.
const SCROLL: u64 = 1;
/// The bell, in Hertz and in milliseconds, and the least time from one to the next, so that a
/// flood of them is a few a second.
const BELL: (u32, u16) = (660, 60);
const BELL_REST: Duration = Duration::from_millis(250);

// ─── Tab ────────────────────────────────────────────────────────────────────

struct Tab {
    emu: TermEmu,
    master_fd: Fd,
    /// What waits to go to the program: keys, pastes, and the terminal's answers, in their order.
    /// An answer inside a paste could make the mark that ends it.
    pending_input: VecDeque<u8>,
    /// No program has the terminal open. Its descriptor is ready all the time then, so it is read
    /// only at each beat.
    hung: bool,
    bell: bell::Listener,
    mouse: Mouse,
    /// It has the keyboard, as its program knows if it asked.
    focused: bool,
    /// Its program has rung the bell since the last poll.
    rang: bool,
    child_pid: i64,
    session_pid: i64,
    show_exit: bool,
    /// The program in front, which names the tab, and the one seen there at the last look.
    program: String,
    seen: String,
}

fn winsize(fit: Fit) -> termios::Winsize {
    termios::Winsize { ws_row: fit.rows as u16, ws_col: fit.cols as u16, ws_xpixel: fit.width as u16, ws_ypixel: fit.height as u16 }
}

/// The name a program goes by: the end of its path.
fn base_name(program: &[u8]) -> String {
    String::from_utf8_lossy(program.rsplit(|&b| b == b'/').next().unwrap_or(program)).into_owned()
}

impl Tab {
    fn shell(fit: Fit) -> Self {
        let (program, argv0) = tab_shell(std::env::var_os("SHELL"));
        Self::start(fit, &program, &[&argv0], false)
    }

    /// Run `program`. With `show_exit` the tab stays after it, and says how it ended.
    fn start(fit: Fit, program: &[u8], args: &[&[u8]], show_exit: bool) -> Self {
        let (master_fd, child_pid) = spawn_child(program, args, &winsize(fit));
        let _ = io::fcntl_setfl(master_fd, io::status_flags::O_NONBLOCK);
        let name = base_name(program);
        Self {
            emu: TermEmu::new(fit.cols, fit.rows),
            master_fd,
            pending_input: VecDeque::new(),
            hung: false,
            bell: bell::Listener::default(),
            mouse: Mouse::default(),
            focused: false,
            rang: false,
            child_pid,
            session_pid: child_pid,
            show_exit,
            program: name.clone(),
            seen: name,
        }
    }

    /// Hang up its session, which is then waited for.
    fn close(self) -> Option<Closing> {
        if self.session_pid <= 1 {
            let _ = io::close(self.master_fd);
            return None;
        }
        let child = (self.child_pid > 0).then_some(self.child_pid as i32);
        Some(Closing::start(&mut Posix, self.session_pid as i32, child, self.master_fd.raw() as i32))
    }

    fn send_input(&mut self, bytes: &[u8]) {
        self.pending_input.extend(bytes);
        self.flush_input();
    }

    fn flush_input(&mut self) {
        input::flush(&mut self.pending_input, |piece| io::write(self.master_fd, piece).ok());
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.rang |= self.bell.hear(bytes);
        self.emu.feed(bytes);
        self.answer();
    }

    /// Send what the terminal has to say, if not too much waits: an answer, a move of the mouse, or
    /// a turn of its wheel.
    fn answer(&mut self) {
        input::answer(&mut self.pending_input, &mut self.emu.vt.replies);
        self.flush_input();
    }

    /// Send what the program has to know however much waits: that a button of the mouse went down
    /// or came up, or that the terminal got or lost the keyboard.
    fn tell(&mut self) {
        self.pending_input.append(&mut self.emu.vt.replies);
        self.flush_input();
    }

    /// The mouse is no longer the program's: the buttons that are down for it come up.
    fn let_go(&mut self) {
        if self.mouse.let_go(&mut self.emu.vt) {
            self.tell();
        }
    }

    fn paste(&mut self, data: &[u8]) {
        self.send_input(&paste::keys(data, self.emu.vt.bracketed_paste()));
    }

    fn resize(&mut self, fit: Fit) {
        self.emu.resize(fit.cols, fit.rows);
        if let Err(error) = termios::set_winsize(self.master_fd, &winsize(fit)) {
            eprintln!("[bterm] PTY resize failed: {error}");
        }
    }

    /// Read what the program wrote, up to `most` bytes. Whether there was any.
    fn read(&mut self, most: usize) -> bool {
        let mut buffer = [0u8; 4096];
        let mut taken = 0;
        while taken < most {
            let result = io::read(self.master_fd, &mut buffer);
            self.hung = matches!(result, Err(Error::Os(Errno::EIO)));
            match result {
                // No more now, or an error the child's exit explains.
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    self.feed(&buffer[..n]);
                    taken += n;
                }
            }
        }
        taken != 0
    }

    /// What to wait for on its PTY.
    fn wants(&self) -> Option<PollFd> {
        let room = if self.pending_input.is_empty() { 0 } else { poll_events::POLLOUT };
        (!self.hung).then(|| PollFd::new(self.master_fd, poll_events::POLLIN | room))
    }

    /// Collect the child if it exited. Whether the tab closes with it: a tab that shows how its
    /// command ended stays.
    fn exited(&mut self) -> bool {
        let Some(status) = reap(self.child_pid as i32) else { return false };
        self.child_pid = -1;
        if self.show_exit {
            // The child can write and exit between the last read and now.
            self.read(usize::MAX);
            self.feed(format!("\r\n{}", exit_row::exit_row(status)).as_bytes());
        }
        !self.show_exit
    }

    /// Name the tab after the program in front, once it has been there for two looks: a
    /// command that is soon done does not make the name flicker.
    fn look(&mut self) {
        let Ok(group) = termios::tcgetpgrp(self.master_fd) else { return };
        let Ok(name) = std::fs::read_to_string(format!("/proc/{group}/comm")) else { return };
        let before = std::mem::replace(&mut self.seen, name.trim().into());
        if self.seen == before && !before.is_empty() {
            self.program = before;
        }
    }
}

/// The wait status of child `pid`, if it has exited.
fn reap(pid: i32) -> Option<i32> {
    let mut status = 0;
    if pid <= 0 {
        return None;
    }
    match libbreenix::process::waitpid(pid, &mut status, libbreenix::process::WNOHANG) {
        Ok(done) if done.raw() != 0 => Some(status),
        _ => None,
    }
}

// ─── Process Spawning ───────────────────────────────────────────────────────

fn spawn_child(program: &[u8], args: &[&[u8]], size: &termios::Winsize) -> (Fd, i64) {
    let strings: Vec<std::ffi::CString> = args.iter().map(|s| std::ffi::CString::new(*s).expect("argument contains NUL")).collect();
    let mut argv: Vec<*const u8> = strings.iter().map(|s| s.as_ptr().cast()).collect();
    argv.push(core::ptr::null());
    let program = std::ffi::CString::new(program).expect("program path contains NUL");
    let path = program.as_bytes_with_nul();
    let (master_fd, slave_name) = match pty::openpty() {
        Ok((m, s)) => (m, s),
        Err(_) => {
            print!("[bterm] openpty failed\n");
            return (Fd::from_raw(u64::MAX), -1);
        }
    };

    // Initialize the PTY before fork, so even a child that runs first sees its grid.
    if let Err(error) = termios::set_winsize(master_fd, size) {
        eprintln!("[bterm] initial PTY size: {error}");
    }
    // This window shows and sends UTF-8, so ERASE takes a whole character.
    let mut attrs: termios::Termios = termios::IoctlTermios::default().into();
    let utf8 = termios::tcgetattr(master_fd, &mut attrs).and_then(|()| {
        attrs.c_iflag |= termios::iflag::IUTF8;
        termios::tcsetattr(master_fd, termios::TCSANOW, &attrs)
    });
    if let Err(error) = utf8 {
        eprintln!("[bterm] UTF-8 input: {error}");
    }

    // Build slave path on the STACK (not heap) to avoid CoW corruption after fork.
    // slave_name is [u8; 32] containing e.g. "/dev/pts/0\0..."
    let mut slave_path: [u8; 33] = [0; 33];
    let len = slave_name.iter().position(|&b| b == 0).unwrap_or(slave_name.len()).min(32);
    slave_path[..len].copy_from_slice(&slave_name[..len]);
    slave_path[len] = 0; // null terminator
    let slave_path_str = core::str::from_utf8(&slave_path[..=len]).unwrap_or("/dev/pts/0\0");

    match fork() {
        Ok(ForkResult::Child) => {
            let _ = io::close(master_fd);
            let _ = setsid();
            // exec keeps an ignored signal ignored. A new tab session must receive HUP
            // even when another tab still holds its master FD, and PIPE, which Rust's
            // runtime ignores here, ends a command whose reader went away.
            for number in [libbreenix::signal::SIGHUP, libbreenix::signal::SIGPIPE] {
                if libbreenix::signal::sigaction(number,
                    Some(&libbreenix::signal::Sigaction::default_action()), None).is_err() {
                    libbreenix::process::exit(126);
                }
            }
            let slave_fd = match fs::open(slave_path_str, fs::O_RDWR) {
                Ok(fd) => fd,
                Err(_) => { libbreenix::process::exit(126); }
            };
            let _ = libbreenix::termios::set_controlling_terminal(slave_fd);
            let _ = io::dup2(slave_fd, Fd::from_raw(0));
            let _ = io::dup2(slave_fd, Fd::from_raw(1));
            let _ = io::dup2(slave_fd, Fd::from_raw(2));
            if slave_fd.raw() > 2 { let _ = io::close(slave_fd); }
            let _ = execv(path, argv.as_ptr());
            libbreenix::process::exit(127);
        }
        Ok(ForkResult::Parent(child_pid)) => {
            print!("[bterm] spawned child pid={}\n", child_pid.raw());
            (master_fd, child_pid.raw() as i64)
        }
        Err(_) => {
            print!("[bterm] fork failed\n");
            let _ = io::close(master_fd);
            (Fd::from_raw(u64::MAX), -1)
        }
    }
}

/// A tab's shell: in a login session (SHELL names an absolute path) the account's shell
/// as a login shell, `argv[0]` being `-` and its name, so it has the account's profile and
/// `~/bin` on PATH; otherwise `/bin/bsh`, as root's desktop ran it before sessions.
fn tab_shell(shell: Option<std::ffi::OsString>) -> (Vec<u8>, Vec<u8>) {
    use std::os::unix::ffi::OsStrExt;
    match shell.filter(|s| s.as_bytes().starts_with(b"/") && !s.as_bytes().contains(&0)) {
        Some(shell) => {
            let path = shell.as_bytes().to_vec();
            let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
            let login = [b"-".as_slice(), name].concat();
            (path, login)
        }
        None => (b"/bin/bsh".to_vec(), b"/bin/bsh".to_vec()),
    }
}

// ─── The window ─────────────────────────────────────────────────────────────

struct Terminal {
    screen: Screen,
    tabs: Vec<Tab>,
    /// What `-e` asks for, until the first tab runs it.
    command: Option<Vec<String>>,
    fit: Fit,
    /// Windows opened with Command N, reaped when they close.
    windows: Vec<i32>,
    /// The sessions of closed tabs, until they have ended.
    closing: Vec<Closing>,
    /// A descriptor for each child that is waited for: a tab's, a window's, or a closed tab's.
    children: Vec<(i32, OwnedFd)>,
    /// The pointer's last place in the window: a drag that leaves it selects to there.
    pointer: (i32, i32),
    /// The window has the keyboard.
    focused: bool,
    /// The last poll read some output.
    wrote: bool,
    /// Where the bell sounds, once it has rung, and when it last did.
    speaker: Option<Output>,
    rang: Option<Instant>,
    beat: Instant,
    read_back: bool,
    window: u64,
    frame: u64,
}

impl Terminal {
    fn new(command: Option<Vec<String>>) -> Self {
        let name = match &command {
            Some(command) => base_name(command[0].as_bytes()),
            None => base_name(&tab_shell(std::env::var_os("SHELL")).0),
        };
        Self {
            screen: Screen::new(&name),
            tabs: Vec::new(),
            command,
            fit: Fit::default(),
            windows: Vec::new(),
            closing: Vec::new(),
            children: Vec::new(),
            pointer: (0, 0),
            focused: false,
            wrote: false,
            speaker: None,
            rang: None,
            beat: Instant::now(),
            read_back: false,
            window: 0,
            frame: 0,
        }
    }

    /// The selected tab. The first `Layout` opens one, and the last to close ends the app.
    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.screen.bar.selected()]
    }

    /// Give the tabs the grid's size, and repaint.
    fn refit(&mut self) {
        let before = std::mem::replace(&mut self.fit, self.screen.fit());
        for tab in &mut self.tabs {
            if before == self.fit { tab.emu.invalidate() } else { tab.resize(self.fit) }
        }
    }

    fn layout(&mut self, ui: &mut Ui) {
        let mono = &mut self.screen.mono;
        ui.put_mono_font(mono.font.take());
        mono.font = ui.take_mono_font();
        mono.size = ui.mono_size();
        mono.path = ui.mono_path().into();
        self.screen.layout(ui.size(), ui.scale());
        self.refit();
        if self.tabs.is_empty() {
            self.window = ui.window();
            ui.poll_every(Some(PACE));
            println!("[bterm] config: mono_size={} font_path={}", ui.mono_size(), ui.mono_path());
            self.tabs.push(match self.command.take() {
                Some(command) => {
                    let argv: Vec<&[u8]> = command.iter().map(|word| word.as_bytes()).collect();
                    Tab::start(self.fit, argv[0], &argv, true)
                }
                None => Tab::shell(self.fit),
            });
        }
    }

    /// Close a tab, or with the last one the window.
    fn close_tab(&mut self, index: usize, ui: &mut Ui) {
        if self.tabs.len() == 1 {
            return ui.quit();
        }
        self.closing.extend(self.tabs.remove(index).close());
        self.screen.remove_tab(index);
        self.tab().emu.invalidate();
    }

    fn act(&mut self, action: Action, ui: &mut Ui) {
        match action {
            Action::Copy => {
                let emu = &self.tab().emu;
                if let Some(text) = emu.selection.text(&emu.vt) {
                    let _ = libclipboard::set(ui.window(), text.as_bytes());
                }
            }
            Action::Paste => {
                if let Ok(data) = libclipboard::get(ui.window()) {
                    self.tab().paste(&data);
                }
            }
            Action::Clear => {
                let emu = &mut self.tab().emu;
                clear::clear_history(&mut emu.vt);
                emu.selection.clear();
                emu.invalidate();
            }
            Action::NewTab => {
                let tab = Tab::shell(self.fit);
                let index = self.screen.bar.add_tab(&tab.program);
                self.tabs.push(tab);
                self.screen.bar.set_selected(index);
            }
            Action::NewWindow => {
                match libbreenix::process::spawnv(b"/usr/bin/bterm\0", [b"bterm\0".as_ptr(), core::ptr::null()].as_ptr()) {
                    Ok(pid) => self.windows.push(pid.raw() as i32),
                    Err(error) => eprintln!("[bterm] new window: {error}"),
                }
            }
            Action::CloseTab => self.close_tab(self.screen.bar.selected(), ui),
            Action::Quit => ui.quit(),
            Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => {
                self.screen.zoom(action);
                self.refit();
            }
        }
    }

    fn tab_event(&mut self, event: TabEvent, ui: &mut Ui) -> bool {
        match event {
            TabEvent::Selected(_) => self.tab().emu.invalidate(),
            TabEvent::Close(index) => self.close_tab(index, ui),
            TabEvent::Add => self.act(Action::NewTab, ui),
            TabEvent::None | TabEvent::Moved { .. } => return self.screen.bar.last_update_redraw(),
        }
        true
    }

    /// An input for the menu, if one is open. Whether the window changed.
    fn menu(&mut self, taken: Option<(bool, Option<Action>)>, ui: &mut Ui) -> Option<bool> {
        let (changed, action) = taken?;
        if let Some(action) = action {
            self.act(action, ui);
        }
        Some(changed)
    }

    fn pointer(&mut self, input: &InputState, ui: &mut Ui) -> bool {
        let taken = self.screen.menu_input(|menu| menu.update(input));
        if let Some(changed) = self.menu(taken, ui) {
            return changed;
        }
        let event = self.screen.bar.update(input);
        let strip = self.tab_event(event, ui);
        let (taken, scrolled) = self.screen.scroll_input(input, &mut self.tabs[self.screen.bar.selected()].emu);
        if taken {
            return scrolled || strip;
        }
        if (input.mouse_x, input.mouse_y) != (-1, -1) {
            self.pointer = (input.mouse_x, input.mouse_y);
        }
        self.program_pointer(input, ui) || self.select(input, ui.scale() as i32) || strip || scrolled
    }

    /// Whether what the mouse does here is for the program.
    fn programs_mouse(&self, ui: &Ui) -> bool {
        self.pointer.1 >= Theme::active().strip.height && !ui.modifiers().shift
            && self.tabs[self.screen.bar.selected()].emu.vt.takes_mouse()
    }

    /// The pointer's cell in the grid, or the nearest one.
    fn pointer_cell(&mut self, ui: &Ui) -> (usize, usize) {
        let scale = ui.scale() as i32;
        Selection::cell(self.pointer.0 * scale, self.pointer.1 * scale, self.screen.cells(), self.tab().emu.vt.size())
    }

    /// A button went down on the program's part of the window, or came up. Whether the window changed.
    fn program_button(&mut self, button: u8, pressed: bool, ui: &Ui) -> bool {
        let at = self.pointer_cell(ui);
        let tab = self.tab();
        tab.mouse.button(&mut tab.emu.vt, button, pressed, mouse_modifiers(ui), at);
        tab.tell();
        let emu = &mut tab.emu;
        let selected = pressed && emu.selection.bounds().is_some();
        if selected {
            emu.selection.clear();
            emu.dirty = true;
        }
        selected
    }

    /// The pointer moved, or the left button changed, for the program. Whether the window changed.
    fn program_pointer(&mut self, input: &InputState, ui: &Ui) -> bool {
        if input.mouse_pressed && self.programs_mouse(ui) {
            return self.program_button(mouse::LEFT, true, ui);
        }
        if input.mouse_released && self.tab().mouse.holds(mouse::LEFT) {
            return self.program_button(mouse::LEFT, false, ui);
        }
        // A move with a button is the program's if the button is, and one without a button if it is
        // there. While text is being selected, it is not.
        let without = !input.mouse_down && !input.mouse_released && input.mouse_x >= 0 && self.programs_mouse(ui);
        if without || self.tab().mouse.holds_any() {
            let at = self.pointer_cell(ui);
            let tab = self.tab();
            tab.mouse.moved(&mut tab.emu.vt, mouse_modifiers(ui), at);
            tab.answer();
        }
        false
    }

    /// The right or the middle button changed. The right one opens the menu, unless the program
    /// has the mouse. Whether the window changed.
    fn other_button(&mut self, button: u32, pressed: bool, at: (i32, i32), ui: &Ui) -> bool {
        let number = match button { buttons::MIDDLE => mouse::MIDDLE, buttons::RIGHT => mouse::RIGHT, _ => return false };
        // A press that the desktop took away ends where the pointer last was.
        if at != (-1, -1) {
            self.pointer = at;
        }
        if !pressed {
            return self.tab().mouse.holds(number) && self.program_button(number, false, ui);
        }
        if self.programs_mouse(ui) {
            let closed = self.screen.close_menu();
            return self.program_button(number, true, ui) || closed;
        }
        if button != buttons::RIGHT || at.1 < Theme::active().strip.height {
            return false;
        }
        // The menu takes what the mouse does next.
        self.tab().let_go();
        let selected = self.tab().emu.selection.bounds().is_some();
        self.screen.open_menu(at, selected);
        true
    }

    /// Select text as the pointer drags over the grid. Whether another part is selected.
    fn select(&mut self, input: &InputState, scale: i32) -> bool {
        if self.tab().mouse.holds(mouse::LEFT) {
            return false;
        }
        let (x, y) = (self.pointer.0 * scale, self.pointer.1 * scale);
        let cells = self.screen.cells();
        let on_grid = self.pointer.1 >= Theme::active().strip.height;
        let emu = &mut self.tab().emu;
        let (before, size) = (emu.selection.bounds(), emu.vt.size());
        if input.mouse_pressed && on_grid {
            emu.selection.press(x, y, cells, size);
        } else if input.mouse_down {
            emu.selection.update(x, y, cells, size);
        } else if input.mouse_released {
            emu.selection.release(x, y, cells, size);
        }
        if on_grid && (input.mouse_down || !emu.vt.takes_mouse()) {
            libbui::pointer::want(libbui::pointer::Shape::Text);
        }
        let changed = emu.selection.bounds() != before;
        emu.dirty |= changed;
        changed
    }

    /// Show earlier rows of the history, or later ones for a negative count.
    fn scroll(&mut self, rows: isize) -> bool {
        self.tab().emu.scroll(rows);
        true
    }

    fn wheel(&mut self, steps: i32, right: i32, ui: &mut Ui) -> bool {
        let taken = self.screen.menu_input(|menu| {
            menu.scroll_by(-steps);
            libbui::widget::menu_panel::MenuEvent::None
        });
        if let Some(changed) = self.menu(taken, ui) {
            return changed;
        }
        if ui.pointer().1 < Theme::active().strip.height {
            self.screen.bar.scroll_by(-steps);
            return self.screen.bar.last_update_redraw();
        }
        if !ui.modifiers().shift {
            let (scale, cells) = (ui.scale() as i32, self.screen.cells());
            let (x, y) = ui.pointer();
            let tab = self.tab();
            let (x, y) = Selection::cell(x * scale, y * scale, cells, tab.emu.vt.size());
            if tab.emu.vt.wheel(steps, right, mouse_modifiers(ui), x, y) {
                tab.answer();
                return false;
            }
        }
        steps != 0 && self.scroll((steps as isize).saturating_mul(3))
    }

    fn key(&mut self, key: &KeyInput<'_>, ui: &mut Ui) -> bool {
        let taken = self.screen.menu_input(|menu| menu.key(key));
        if let Some(changed) = self.menu(taken, ui) {
            return changed;
        }
        if let Some(pages) = shortcuts::pages(key).filter(|_| !self.tab().emu.vt.alternate_screen()) {
            let rows = self.tab().emu.vt.size().1 as isize;
            return self.scroll(pages * rows);
        }
        // Command is the terminal's shortcut key (shortcuts::route); Control chords go to the
        // program, and Command chords stop here.
        if let Some(action) = shortcuts::route(key) {
            if let Some(action) = action {
                self.act(action, ui);
            }
            return action.is_some();
        }
        if key.ctrl && key.key == Key::Tab {
            let event = self.screen.bar.key(key);
            return self.tab_event(event, ui);
        }
        let tab = self.tab();
        let vt = &tab.emu.vt;
        let codes = key.pad.is_some_and(|pad| vt.keypad_codes(pad.num_lock));
        let bytes = keys::encode(key, vt.application_cursor_keys(), codes);
        if !bytes.is_empty() {
            tab.send_input(&bytes);
        }
        // The window changes when the program answers.
        false
    }

    /// Tell the programs which of them has the keyboard, if that changed. The buttons that are down
    /// for one whose tab is no longer selected come up.
    fn settle_focus(&mut self) {
        let (selected, window) = (self.screen.bar.selected(), self.focused);
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let focused = window && index == selected;
            if index != selected {
                tab.let_go();
            }
            if std::mem::replace(&mut tab.focused, focused) != focused {
                tab.emu.vt.focus(focused);
                tab.tell();
            }
        }
    }

    /// Ring the bell, unless it has just rung. The device plays the tone by itself, so this does
    /// not wait, and a machine without sound stays quiet.
    fn ring(&mut self) {
        if self.rang.is_some_and(|rang| rang.elapsed() < BELL_REST) {
            return;
        }
        self.rang = Some(Instant::now());
        self.speaker = self.speaker.take().or_else(|| Output::open_nonblocking().ok())
            .filter(|speaker| speaker.tone(BELL.0, BELL.1).is_ok());
    }

    /// Read what the tabs' programs wrote, and see which of them ended. Whether the window
    /// changed.
    fn poll(&mut self, ui: &mut Ui) -> bool {
        if !std::mem::replace(&mut self.read_back, true) {
            let capture = |pixels: &mut [u8]| libbreenix::window::capture(ui.window(), pixels, None).map(|_| ());
            println!("[bterm] {}", readback::tab_strip(ui.size(), ui.scale() as i32, capture));
        }
        // The interval began a moment before the last beat was noted.
        let beat = self.beat.elapsed() + PACE >= BEAT;
        if beat {
            self.beat = Instant::now();
        }
        let (mut wrote, mut renamed, mut rang, mut exited) = (false, false, false, Vec::new());
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.flush_input();
            wrote |= tab.read(MOST);
            rang |= std::mem::take(&mut tab.rang);
            if tab.exited() {
                exited.push(index);
            } else if beat {
                tab.look();
            }
            renamed |= self.screen.bar.set_label(index, tab_name(tab.emu.vt.title(), &tab.program));
        }
        if rang {
            self.ring();
        }
        self.windows.retain(|&pid| reap(pid).is_none());
        session::step_all(&mut self.closing);
        // The highest first, so the ones below keep their places.
        for &index in exited.iter().rev() {
            self.close_tab(index, ui);
        }
        self.wrote = wrote;
        if beat {
            self.tab().emu.blink();
        }
        ui.poll_every(Some(if wrote { PACE } else { BEAT.saturating_sub(self.beat.elapsed()) }));
        self.tab().emu.dirty || renamed || !exited.is_empty()
    }

    /// Wait for output and for room for input, and for the end of each child.
    fn watch(&mut self, ui: &mut Ui) {
        let tabs = self.tabs.iter().map(|tab| tab.child_pid as i32);
        let closing = self.closing.iter().filter_map(Closing::child);
        let pids: Vec<i32> = tabs.chain(closing).chain(self.windows.iter().copied()).filter(|&pid| pid > 0).collect();
        self.children.retain(|(pid, _)| pids.contains(pid));
        for pid in pids {
            if !self.children.iter().any(|(known, _)| *known == pid) {
                // Without one, the end is seen at the next beat.
                self.children.extend(pidfd_open(Pid::from_raw(pid as u64)).ok().map(|fd| (pid, fd)));
            }
        }
        let ends = self.children.iter().map(|(_, fd)| PollFd::new(fd.fd(), poll_events::POLLIN));
        let ptys = self.tabs.iter().filter(|_| !self.wrote).filter_map(Tab::wants);
        ui.poll_on(ends.chain(ptys).collect());
        if let Some(delay_ms) = self.screen.scroll_wake() {
            ui.timer(SCROLL, delay_ms, 0);
        }
    }

    fn trace(&self, stage: u32) {
        let _ = libbreenix::window::frame_stage(self.window, self.frame, stage);
    }
}

/// The window is gone. End what its tabs run, all at once, before the terminal ends too.
impl Drop for Terminal {
    fn drop(&mut self) {
        self.closing.extend(self.tabs.drain(..).filter_map(Tab::close));
        loop {
            session::step_all(&mut self.closing);
            if self.closing.is_empty() {
                return;
            }
            std::thread::sleep(PACE);
        }
    }
}

impl App for Terminal {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                self.layout(ui);
                true
            }
            UiEvent::Poll => self.poll(ui),
            UiEvent::Pointer(input) => self.pointer(input, ui),
            UiEvent::SecondaryPress { x, y } => self.other_button(buttons::RIGHT, true, (*x, *y), ui),
            UiEvent::OtherButton { button, pressed, x, y } => self.other_button(*button, *pressed, (*x, *y), ui),
            UiEvent::Wheel { dx, dy } => self.wheel(*dy, *dx, ui),
            UiEvent::Key(key) => self.key(key, ui),
            UiEvent::Timer { id: SCROLL, .. } => {
                let selected = self.screen.bar.selected();
                self.screen.scroll_tick(ui.now_ms(), &mut self.tabs[selected].emu)
            }
            UiEvent::WindowFocus(focused) => {
                self.focused = *focused;
                !focused && self.screen.close_menu()
            }
            _ => false,
        };
        self.settle_focus();
        self.watch(ui);
        if changed { Handled::Redraw } else { Handled::NoChange }
    }

    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.frame += 1;
        self.trace(frame_stage::ACQUIRED);
        self.screen.draw_tabs(fb, theme);
        self.trace(frame_stage::TABS);
        self.screen.draw_grid(fb, &mut self.tabs[self.screen.bar.selected()].emu);
        self.screen.draw_menu(fb, theme);
        self.trace(frame_stage::TERMINAL);
    }

    fn tree(&self) -> Tree {
        let tree = self.screen.tree(&self.tabs[self.screen.bar.selected()].emu);
        self.trace(frame_stage::TREE);
        tree
    }

    /// Command W closes a tab, and Control W and Control Q are the program's.
    fn close_keys(&self) -> bool {
        false
    }
}

/// Option and Control as a report of the mouse has them. With Shift there is none.
fn mouse_modifiers(ui: &Ui) -> u8 {
    8 * u8::from(ui.modifiers().alt) + 16 * u8::from(ui.modifiers().ctrl)
}

/// The command `-e` names, found on PATH. A normal window starts at a shell.
fn command() -> Option<Vec<String>> {
    let mut args = std::env::args().skip(1);
    if args.next()? != "-e" {
        return None;
    }
    let mut command: Vec<String> = args.collect();
    if command.is_empty() {
        eprintln!("bterm: -e requires a program");
        process::exit(2);
    }
    if !command[0].contains('/') {
        let path = std::env::var_os("PATH").unwrap_or_default();
        if let Some(found) = std::env::split_paths(&path).map(|dir| dir.join(&command[0])).find(|p| p.is_file()) {
            command[0] = found.to_string_lossy().into_owned();
        }
    }
    Some(command)
}

fn main() -> Result<(), AppError> {
    println!("[bterm] starting");
    // Every system knows this one, also at the other end of ssh, and libvt does what it says.
    std::env::set_var("TERM", "xterm-256color");
    let mut terminal = Terminal::new(command());
    run("Terminal", (WIDTH, HEIGHT), &mut terminal)
}
