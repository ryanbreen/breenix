//! GUI application suite.
#[path = "guiapps_suite/terminal_emulation.rs"]
mod terminal_emulation;
#[path = "guiapps_suite/bterm.rs"]
mod bterm;
#[path = "guiapps_suite/blauncher.rs"]
mod blauncher;
#[path = "guiapps_suite/blog.rs"]
mod blog;
#[path = "guiapps_suite/bfontpicker.rs"]
mod bfontpicker;
#[path = "guiapps_suite/bcheck.rs"]
mod bcheck;
#[path = "guiapps_suite/guskit.rs"]
mod guskit;
#[path = "guiapps_suite/demos.rs"]
mod demos;
#[path = "guiapps_suite/guskit_collab.rs"]
mod guskit_collab;
#[path = "guiapps_suite/desktop.rs"]
mod desktop;
#[path = "guiapps_suite/preferences.rs"]
mod preferences;
#[path = "network_time.rs"]
mod network_time;
use breenix_suite::suite::{case, category, suite, Suite};

static SUITE: Suite = suite("gui-apps", "GUI applications", &[
    category("terminal-emulation", "bterm terminal emulation", &[
        case("vt-screen", "Scripted terminal screen", terminal_emulation::vt_screen).session(libuitest::supervisor::serve),
        case("scroll-region", "Scroll region", terminal_emulation::scroll_region).session(libuitest::supervisor::serve),
        case("alt-screen", "Alternate screen", terminal_emulation::alt_screen).session(libuitest::supervisor::serve),
        case("utf8", "UTF-8 text", terminal_emulation::utf8).session(libuitest::supervisor::serve),
        case("keys", "Terminal keys", terminal_emulation::keys).session(libuitest::supervisor::serve),
    ]),
    category("bterm", "bterm", &[
        case("prompt", "Shell prompt", bterm::prompt).session(libuitest::supervisor::serve),
        case("command-output", "Command output", bterm::command_output).session(libuitest::supervisor::serve),
        case("exit-status", "Exit status", bterm::exit_status).session(libuitest::supervisor::serve),
        case("ctrl-c", "Interrupt foreground command", bterm::ctrl_c).session(libuitest::supervisor::serve),
        case("tabs", "Tabs", bterm::tabs).session(libuitest::supervisor::serve),
        case("resize", "Resize", bterm::resize).session(libuitest::supervisor::serve),
        case("scrollback", "Scrollback", bterm::scrollback).session(libuitest::supervisor::serve),
        case("exec-tab", "Execute a command in a tab", bterm::exec_tab).session(libuitest::supervisor::serve),
        case("paste", "Paste clipboard text", bterm::paste).session(libuitest::supervisor::serve),
    ]),
    category("blauncher", "blauncher", &[
        case("open", "Open launcher", blauncher::open).session(libuitest::supervisor::serve),
        case("filter", "Filter entries", blauncher::filter).session(libuitest::supervisor::serve),
        case("no-results", "No matches", blauncher::no_results).session(libuitest::supervisor::serve),
        case("keys-select", "Keyboard selection", blauncher::keys_select).session(libuitest::supervisor::serve),
        case("launch-gui", "Launch GUI app", blauncher::launch_gui).session(libuitest::supervisor::serve),
        case("launch-terminal", "Launch terminal app", blauncher::launch_terminal).session(libuitest::supervisor::serve),
        case("launch-missing", "Missing program", blauncher::launch_missing).session(libuitest::supervisor::serve),
        case("close", "Close launcher", blauncher::close).session(libuitest::supervisor::serve),
    ]),
    category("blog", "blog", &[
        case("tail", "Tail appended lines", blog::tail).session(libuitest::supervisor::serve),
        case("follow", "Follow new lines", blog::follow).session(libuitest::supervisor::serve),
        case("truncate-rotate", "Truncate and rotate", blog::truncate_rotate).session(libuitest::supervisor::serve),
        case("navigation", "Navigate log lines", blog::navigation).session(libuitest::supervisor::serve),
        case("search", "Search log lines", blog::search).session(libuitest::supervisor::serve),
        case("missing-file", "Wait for missing file", blog::missing_file).session(libuitest::supervisor::serve),
        case("blogd-records-once", "Record kernel messages once", blog::blogd_records_once).session(libuitest::supervisor::serve),
        case("blogd-restart", "Resume kernel messages after restart", blog::blogd_restart).session(libuitest::supervisor::serve),
    ]),
    category("bfontpicker", "bfontpicker", &[
        case("lists-fonts", "List fonts by metadata", bfontpicker::lists_fonts).session(libuitest::supervisor::serve),
        case("select-apply", "Select and apply a font", bfontpicker::select_apply).session(libuitest::supervisor::serve),
        case("persists", "Font selection persists", bfontpicker::persists).session(libuitest::supervisor::serve),
        case("keeps-unknown", "Unknown settings, comments and key order survive a save", bfontpicker::keeps_unknown).session(libuitest::supervisor::serve),
        case("live-bterm", "Font change reaches bterm", bfontpicker::live_bterm).session(libuitest::supervisor::serve),
        case("save-fails-cleanly", "Failed save leaves configuration intact", bfontpicker::save_fails_cleanly).session(libuitest::supervisor::serve),
    ]),
    category("bcheck", "bcheck", &[
        case("results-truthful", "Truthful results", bcheck::results_truthful).session(libuitest::supervisor::serve),
        case("hang", "Timeout and reap", bcheck::hang).session(libuitest::supervisor::serve),
        case("forged-output", "Forged output fails", bcheck::forged_output).session(libuitest::supervisor::serve),
        case("totals-exit", "Totals and exit status", bcheck::totals_exit).session(libuitest::supervisor::serve),
        case("responsive", "Scroll and close during a test", bcheck::responsive).session(libuitest::supervisor::serve),
        case("production-catalog", "Shipped catalog passes", bcheck::production_catalog).session(libuitest::supervisor::serve),
    ]),
    category("guskit", "Gus Kit", &[
        case("pencil", "Pencil stroke", guskit::pencil).session(libuitest::supervisor::serve),
        case("shapes", "Line, rectangle and circle", guskit::shapes).session(libuitest::supervisor::serve),
        case("fill", "Fill inside an outline", guskit::fill).session(libuitest::supervisor::serve),
        case("eraser-color", "Color selection and eraser", guskit::eraser_color).session(libuitest::supervisor::serve),
        case("undo-redo", "Undo and redo", guskit::undo_redo).session(libuitest::supervisor::serve),
        case("save-open", "Save, export, and reopen", guskit::save_open).session(libuitest::supervisor::serve),
        case("save-fails-cleanly", "Failed save leaves file intact", guskit::save_fails_cleanly).session(libuitest::supervisor::serve),
        case("smb-save-open", "Save and reopen over SMB", guskit::smb_save_open).session(libuitest::supervisor::serve),
        case("smb-save-fails-cleanly", "Read-only SMB save fails cleanly", guskit::smb_save_fails_cleanly).session(libuitest::supervisor::serve),
        case("smb-share-gone", "Disconnected SMB save fails cleanly", guskit::smb_share_gone).session(libuitest::supervisor::serve),
        case("open-malformed", "Malformed image leaves canvas intact", guskit::open_malformed).session(libuitest::supervisor::serve),
        case("quit-unsaved", "Confirm quitting unsaved changes", guskit::quit_unsaved).session(libuitest::supervisor::serve),
        case("shortcuts", "Tool and file shortcuts", guskit::shortcuts).session(libuitest::supervisor::serve),
    ]),
    category("demos", "Graphics demos", &[
        case("open-each", "Open and animate every demo", demos::open_each).session(libuitest::supervisor::serve),
        case("close-each", "Close every demo", demos::close_each).session(libuitest::supervisor::serve),
        case("resize", "Resize every demo", demos::resize).session(libuitest::supervisor::serve),
        case("bounce-input", "Bounce speed and sphere input", demos::bounce_input).session(libuitest::supervisor::serve),
        case("bounded", "Bounce and particles stay in bounds", demos::bounded).session(libuitest::supervisor::serve),
        case("biconkit-interact", "Icon hover click and selection", demos::biconkit_interact).session(libuitest::supervisor::serve),
    ]),
    category("guskit-collab", "Gus Kit collaboration", &[
        case("join-sync", "Join synchronizes the canvas", guskit_collab::join_sync).session(libuitest::supervisor::serve),
        case("stroke-both-ways", "Strokes travel in both directions", guskit_collab::stroke_both_ways).session(libuitest::supervisor::serve),
        case("global-order", "Overlapping strokes follow global order", guskit_collab::global_order).session(libuitest::supervisor::serve),
        case("three-peers", "Three peers converge", guskit_collab::three_peers).session(libuitest::supervisor::serve),
        case("undo-ownership", "Undo affects only its owner", guskit_collab::undo_ownership).session(libuitest::supervisor::serve),
        case("peer-leaves", "Peer and host departures are reported", guskit_collab::peer_leaves).session(libuitest::supervisor::serve),
        case("silent-host", "A join shows the own drawing until the host's is here", guskit_collab::silent_host).session(libuitest::supervisor::serve),
        case("session-dialog", "Host and join through session dialogs", guskit_collab::session_dialog).session(libuitest::supervisor::serve),
    ]),
    category("desktop", "Desktop", &[
        case("launch-each", "Launch every catalog entry", desktop::launch_each).session(libuitest::supervisor::serve),
        case("copy-paste", "Copy and paste between applications", desktop::copy_paste).session(libuitest::supervisor::serve),
        case("font-everywhere", "Font changes reach every application", desktop::font_everywhere).session(libuitest::supervisor::serve),
        case("crash-isolated", "A crashed app leaves the desktop responsive", desktop::crash_isolated).session(libuitest::supervisor::serve),
        case("close-all-baseline", "Closing apps restores the desktop baseline", desktop::close_all_baseline).session(libuitest::supervisor::serve),
    ]),
    category("preferences", "Preferences", &[
        case("about", "About shows the kernel version and memory total", preferences::about).session(libuitest::supervisor::serve),
        case("users-list", "Users lists the user accounts and administrators", preferences::users_list).session(libuitest::supervisor::serve),
        case("change-password", "A wrong old password is refused and the right one changes the hash", preferences::change_password).session(libuitest::supervisor::serve),
        case("add-admin-remove", "An administrator adds a user, sets administrator, and removes the user", preferences::add_admin_remove).session(libuitest::supervisor::serve),
        case("non-admin-refused", "A standard user's administrator request is refused before any command runs", preferences::non_admin_refused).session(libuitest::supervisor::serve),
        case("last-admin-kept", "The last administrator cannot be removed or demoted", preferences::last_admin_kept).session(libuitest::supervisor::serve),
        case("helper-set-id", "bprefs-helper is set-user-ID root and refuses malformed requests", preferences::helper_set_id).session(libuitest::supervisor::serve),
        case("network-pane", "Network shows the interface's address, the boot's configuration from /proc/net/pnp, and the DHCP client's state", preferences::network_pane).session(libuitest::supervisor::serve),
        case("network-settings", "A static address and host name apply and come back from the boot step; Use DHCP renews or is refused whole", preferences::network_settings).session(libuitest::supervisor::serve),
        case("network-refused", "A standard user's network change and malformed values are refused before any change", preferences::network_refused).session(libuitest::supervisor::serve),
        case("datetime-pane", "Date & Time shows the clock, the zone, the network time setting, and the time client's service", preferences::datetime_pane).session(libuitest::supervisor::serve),
        case("datetime-zone", "A zone change shows in date, UTC removes the zone link, and a missing or foreign zone is refused", preferences::datetime_zone).session(libuitest::supervisor::serve),
        case("datetime-hours", "An administrator's 24-hour switch writes the desktop's setting without a password", preferences::datetime_hours).session(libuitest::supervisor::serve),
        case("appearance", "An open window follows the desktop's appearance, and an administrator's switch changes it without a password", preferences::appearance).session(libuitest::supervisor::serve),
        case("network-time", "Turning network time off stops the time client, which then declines to run; turning it on starts it with the listed servers", preferences::network_time).session(libuitest::supervisor::serve),
        case("manual-time", "A manual time is refused while network time is on and applies when it is off", preferences::manual_time).session(libuitest::supervisor::serve),
        case("datetime-refused", "A standard user's date and time change and malformed values are refused before any change", preferences::datetime_refused).session(libuitest::supervisor::serve),
    ]),
]).gui().defer_display();

fn main() {
    use std::os::fd::FromRawFd;
    use libbreenix::{io, types::Fd};
    if let Ok(fd) = io::fcntl(Fd::STDOUT, io::fcntl_cmd::F_DUPFD_CLOEXEC, 3) {
        // SAFETY: fcntl returned a fresh owned descriptor.
        let _ = guskit::SMB_RESTART_OUTPUT.set(unsafe { std::fs::File::from_raw_fd(fd as i32) });
    }
    SUITE.with_evidence_upload().run()
}
