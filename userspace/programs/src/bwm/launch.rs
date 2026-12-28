use super::*;
use std::cell::RefCell;
use children::LaunchError;
use libbreenix::window::{self, abi, abi::Plain};
use panel::Panel;

/// The dialog that says why a program did not open, and what it says. A later failure takes its
/// place; the log has them all.
struct Failure {
    panel: Panel,
    name: String,
    reason: String,
}

thread_local! { static FAILURE: RefCell<Option<Failure>> = const { RefCell::new(None) }; }

fn show_error(path: &[u8], error: LaunchError) {
    let path = String::from_utf8_lossy(path);
    let reason = error.reason(&path);
    eprintln!("[bwm] launch failed: {reason}");
    let name = path.rsplit('/').next().filter(|name| !name.is_empty()).unwrap_or("this program");
    show(name.into(), reason);
}

fn show(name: String, reason: String) {
    let opened = Panel::open(b"Launch Error", |theme| question::Question::failed(&name, &reason, theme), libbreenix::ui_clock::now_ns());
    match opened {
        Ok(panel) => FAILURE.set(Some(Failure { panel, name, reason })),
        Err(error) => eprintln!("[bwm] cannot show a launch error: {error}"),
    }
}

/// Put a dialog just opened in the middle of the screen, and return its window.
pub(super) fn place_error(windows: &mut [Window]) -> Option<u64> {
    let work = ui().layout.work;
    let over = [work.x, work.y, work.x + work.width as i32, work.y + work.height as i32];
    FAILURE.with_borrow_mut(|failure| failure.as_mut()?.panel.place(windows, over))
}

/// Take the dialog's events, and close it once it is answered.
pub(super) fn service_error() {
    let outgrown = FAILURE.with_borrow_mut(|failure| {
        let old = failure.take_if(|f| f.panel.outgrown());
        if failure.as_mut().is_some_and(|f| f.panel.service(libbreenix::ui_clock::now_ns()).is_some()) { *failure = None; }
        old
    });
    // The display changed scale: say it again at the new one.
    if let Some(Failure { name, reason, .. }) = outgrown { show(name, reason); }
}

pub(super) fn error_deadline() -> Option<u64> {
    FAILURE.with_borrow(|failure| failure.as_ref()?.panel.deadline())
}

// ─── Hotkey Action Execution ─────────────────────────────────────────────────

/// Run `action`'s program. The launcher's hotkey closes one already open: its index is returned.
pub(super) fn execute_hotkey_action(action: &HotkeyAction, windows: &[Window], children: &mut children::Children) -> Option<usize> {
    match action {
        HotkeyAction::Exec(path) => {
            // For blauncher, toggle: if already open, close it; otherwise spawn
            if path == b"/usr/bin/blauncher" {
                let launcher_idx = windows.iter().position(|w|
                    w.chromeless && w.title_len > 1 && w.title[0] == 1
                );
                if launcher_idx.is_some() { return launcher_idx; }
            }
            if path.is_empty() || path.contains(&0) {
                show_error(path, children::LaunchError::from_errno(22)); // EINVAL
                return None;
            }
            let mut executable = path.to_vec();
            executable.push(0);
            match libbreenix::process::spawn(&executable) {
                Ok(pid) => children.track(pid.raw() as u32, path),
                Err(libbreenix::error::Error::Os(errno)) => show_error(path, children::LaunchError::from_errno(errno as i32)),
            }
        }
        HotkeyAction::Close | HotkeyAction::FocusNext | HotkeyAction::FocusPrev => {
            // The main loop handles these: a close goes through its `Closer`, and focus
            // cycling needs mutable access to the stack and redraw state.
        }
    }
    None
}

/// Drain exited children without blocking the compositor, and say which launches failed.
pub(super) fn reap(children: &mut children::Children) {
    let failed = children.reap(|| {
        let mut status = 0;
        match libbreenix::process::waitpid(-1, &mut status, libbreenix::process::WNOHANG) {
            Ok(pid) if pid.raw() != 0 => children::Wait::Exited(pid.raw() as u32, status),
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::EINTR)) => children::Wait::Interrupted,
            _ => children::Wait::Empty,
        }
    });
    for (path, error) in failed { show_error(&path, error); }
}

/// Match the completed frame to the current LIST, independent of newer commits.
pub(super) fn acknowledge(children: &mut children::Children, windows: &[Window], serial: u64) {
    if serial == 0 || !children.awaits(windows.iter().map(|w| w.owner_pid)) { return; }
    #[repr(C)]
    struct Record { header: abi::CompositeRecordHeader, entries: [abi::CompositeEntry; abi::limits::RECORD_WINDOWS] }
    let mut record = Record { header: abi::CompositeRecordHeader::default(), entries: [abi::CompositeEntry::default(); abi::limits::RECORD_WINDOWS] };
    let mut query = abi::RecordQuery::ZERO;
    query.serial = serial;
    query.ptr = (&mut record as *mut Record) as u64;
    query.len = core::mem::size_of::<Record>() as u32;
    if window::call(abi::op::COMPOSITE_RECORD, &mut query).is_err() || record.header.flags != 0 { return; }
    let mut infos = vec![abi::WinInfo::ZERO; 32];
    loop {
        let Ok(count) = window::list(&mut infos) else { return; };
        if count <= infos.len() { infos.truncate(count); break; }
        infos.resize(count + 8, abi::WinInfo::ZERO);
    }
    let listed: Vec<_> = infos.iter().map(|w| children::Listed { id: w.id, owner: w.owner, commit: w.commit_id }).collect();
    let frame: Vec<_> = record.entries[..(record.header.count as usize).min(record.entries.len())].iter()
        .map(|e| children::Composed { id: e.id, commit: e.commit_id, pixels: e.pixel_gen }).collect();
    for pid in children.acknowledge(&listed, &frame) { record_ack(pid); }
}

/// Retain launch receipts when the suite redirects the readiness pipe.
pub(super) fn record_ack(pid: u32) {
    let record = format!("[bwm] launch ack pid={pid}\n");
    print!("{record}");
    if let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") {
        use std::io::Write;
        let _ = evidence.write_all(record.as_bytes());
    }
}
