//! Breenix Window Manager (bwm) — Pure Compositor + Input Router
//!
//! Discovers Breengel client windows registered on the window interface (version 2,
//! `docs/gui/breengel.md` section 17), composes them with its own desktop on the GPU core
//! (`compositor`, ruling B13), and routes keyboard input by focus and pointer input by content hit test
//! as window events (section 19).
//!
//! BWM does not emulate terminals; init starts the session's programs, and bwm starts only
//! the ones its hotkeys name.

#[path = "bwm/compositor.rs"]
mod compositor;
#[path = "bwm/look.rs"]
mod look;
#[path = "bwm/startup_prepare.rs"]
mod startup_prepare;
#[path = "bwm/render_requirements.rs"]
mod render_requirements;
#[path = "bwm/placement.rs"]
mod placement;
#[path = "bwm/switch_plan.rs"]
mod switch_plan;
mod display_select;
#[path = "bwm/display_protocol.rs"]
mod display_protocol;
#[path = "bwm/display_socket.rs"]
mod display_socket;
#[path = "bwm/session.rs"]
mod session;
#[path = "bwm/input_backlog.rs"]
mod input_backlog;
#[path = "bwm/input.rs"]
mod input;
#[path = "bwm/timing.rs"]
mod timing;
#[path = "bwm/pace.rs"]
mod pace;
#[path = "bwm/input_keys.rs"]
mod input_keys;
#[path = "bwm/pointer_route.rs"]
mod pointer_route;
#[path = "bwm/viewer.rs"]
mod viewer;
#[path = "session_exit.rs"]
mod session_exit;
use input::{flush_input, send_to};
use libbreenix::input::{key, kind};

use std::process;

use compositor::{CheckError, Compositor, FrameError, Layer, Pointer};
use session::Input;
use libbreenix::window::abi::cursor_shape;

use libbreenix::fs;
use libbreenix::io;
use libbreenix::signal;

use breengel::FontConfig;
use libgfx::ttf_font::CachedFont;
use libgfx::ttf_font::Font;
use libgfx::bitmap_font;
use libgfx::ttf_font;
use libgfx::color::Color;
use libgfx::surface::{Rect as Clip, Surface};

/// How often bwm asks for a new graphics context before it gives up: about ten seconds, which
/// a device that stands still for a while needs.
const GPU_REOPENS: u32 = 16;

#[path = "bwm/config.rs"]
mod config;
use config::*;
#[path = "bwm/route.rs"]
mod route;
use route::*;
#[path = "bwm/gesture.rs"]
mod gesture;
#[path = "bwm/geometry.rs"]
mod geometry;
use geometry::*;
#[path = "bwm/adopt.rs"]
mod adopt;
#[path = "bwm/desk.rs"]
mod desk;
#[path = "bwm/desktop_tree.rs"]
mod desktop_tree;
#[path = "bwm/desktop_publish.rs"]
mod desktop_publish;
use desk::*;
#[path = "bwm/places.rs"]
mod places;
use places::*;
#[path = "bwm/stack.rs"]
mod stack;
use stack::Stack;
#[path = "bwm/menu.rs"]
mod menu;
#[path = "bwm/chrome.rs"]
mod chrome;
use chrome::*;
#[path = "bwm/children.rs"]
mod children;
#[path = "bwm/launch.rs"]
mod launch;
use launch::*;

#[path = "bwm/clipboard.rs"]
mod clipboard;
#[path = "bwm/clipboard_server.rs"]
mod clipboard_server;
#[path = "bwm/clipboard_socket.rs"]
mod clipboard_socket;
#[path = "bwm/host_clipboard.rs"]
mod host_clipboard;

#[path = "bwm/drag.rs"]
mod drag;
#[path = "bwm/drag_socket.rs"]
mod drag_socket;
#[path = "bwm/drag_desk.rs"]
mod drag_desk;

#[path = "bwm/clock.rs"]
mod clock;
#[path = "bwm/clock_wake.rs"]
mod clock_wake;
#[path = "bwm/close.rs"]
mod close;
#[path = "bwm/closer.rs"]
mod closer;
#[path = "bwm/question.rs"]
mod question;
#[path = "bwm/panel.rs"]
mod panel;
#[path = "bwm/wake.rs"]
mod wake;
#[path = "bwm/shutdown.rs"]
mod shutdown;
#[path = "bwm/signal_wake.rs"]
mod signal_wake;

/// The readiness pipe bsession handed over (`BREENIX_READY_FD`, a descriptor above
/// 2), made close-on-exec so the programs bwm starts do not inherit it. bwm writes
/// one byte to it once its first desktop is presented and its sockets are open.
fn session_ready_fd() -> Option<libbreenix::types::Fd> {
    let value = std::env::var_os("BREENIX_READY_FD")?;
    std::env::remove_var("BREENIX_READY_FD");
    let fd = value.to_str()?.parse::<u64>().ok().filter(|&fd| fd > 2)?;
    let fd = libbreenix::types::Fd::from_raw(fd);
    io::fcntl_setfd(fd, io::fd_flags::FD_CLOEXEC).ok()?;
    Some(fd)
}

/// Whether bwm runs the login screen (`bwm --greeter`, as bdm starts it for the
/// greeter account): no hotkeys, so the login screen has no key that starts a
/// program, and no clipboard, since the greeter account has no text to copy.
fn greeter_mode() -> bool {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.first().map(|a| a.as_encoded_bytes()) {
        None => false,
        Some(b"--greeter") if args.len() == 1 => true,
        Some(_) => {
            eprintln!("usage: bwm [--greeter]");
            process::exit(2);
        }
    }
}

fn main() {
    libuitest::startup::mark("compositor-exec");
    let greeter = greeter_mode();
    let session_ready = session_ready_fd();
    let paths = settings::Paths::environment();
    let loaded = settings::Settings::load(&paths.bwm);
    report_settings(&paths.bwm, &loaded);
    // A suite writes its session's file itself, so a bad line there is the suite's fault.
    if std::env::var_os("BREENIX_CONFIG_ROOT").is_some() && !loaded.warnings.is_empty() { process::exit(1); }
    if greeter {
        look::select(&look::Look::LOGIN);
    } else if let Some(name) = &loaded.look {
        match look::Look::named(name) {
            Some(chosen) => look::select(chosen),
            None => eprintln!("[bwm] settings: no look is called {name}; using current"),
        }
    } else if loaded.light {
        look::select(&look::Look::LIGHT);
    }
    // A look that the settings name, and the login screen's, are not for the appearance to change.
    let follows_appearance = !greeter && loaded.look.is_none();
    let settings_stamp = || std::fs::metadata(&paths.bwm).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    let mut settings_read = settings_stamp();
    let _ = SETTINGS.set(loaded);
    let session_root = std::env::var_os("BREENIX_CONFIG_ROOT");
    let visible = cursor::load(session_root.as_deref().map(std::path::Path::new))
        .unwrap_or_else(|e| { eprintln!("[bwm] cursor config: {e}"); process::exit(1); });
    let _ = CURSOR_VISIBLE.set(visible);
    libuitest::startup::mark("config-ready");
    print!("[bwm] settings font.size={} clock.visible={}\n", settings().font_size, settings().clock_visible);
    let signal_wake = initialize_shutdown();
    let user_desktop = !greeter && std::env::var_os("BREENIX_SESSION").is_some_and(|session| session == "desktop");
    if user_desktop { menu::enable(); }
    print!("[bwm] Breenix Window Manager starting... (v2-chromeless-skip)\n");

    if let Err(e) = libbreenix::graphics::take_over_display() {
        print!("[bwm] WARNING: take_over_display failed: {}\n", e);
    }

    // The desktop is the GPU core's display, whole: its current mode's size.
    let (mut mode_index, mut mode) = match compositor::display() {
        Ok(d) => d,
        Err(e) => {
            print!("[bwm] ERROR: GPU compositing required: {}\n", e);
            process::exit(1);
        }
    };
    if let Some(index) = configured_display(settings()) {
        let (result, report) = libbreenix::gpu::set_mode_report(index);
        if result != 0 {
            eprintln!("[bwm] display: SET_MODE {index} refused: {}", mode_refusal(result, &report));
        } else {
            (mode_index, mode) = compositor::display().unwrap_or_else(|error| {
                eprintln!("[bwm] display: {error}");
                process::exit(1);
            });
        }
    }
    let mut screen_w = mode.width as usize;
    let mut screen_h = mode.height as usize;
    replace_ui(Ui::for_scale(screen_w, screen_h, mode.scale as usize));
    print!(
        "[bwm] UI scale {}: font {} px ({}x{} cells, text grid {}x{}), taskbar {} px, app bar {} px; the GPU core's mode {} ({}x{}) publishes scale {}\n",
        ui().scale, ui().font.val(), ui().cell_w, ui().cell_h, screen_w / ui().cell_w, screen_h / ui().cell_h,
        px(look().taskbar_height), px(look().appbar_height), mode_index, mode.width, mode.height, mode.scale
    );

    // Clock state
    let mut clock = clock::Clock::new(std::env::var_os("BREENIX_UI_CLOCK").is_some());
    let mut clock_text = Vec::new();
    format_clock(clock.wall_sec(), &mut clock_text);
    // Metadata discovery does not paint clients over the verified bare desktop.
    // Prepare surviving titles in the first atlas batch alongside GPU targets.
    let mut startup_infos = Vec::new();
    if let Err(error) = session::list_windows(&mut startup_infos) {
        eprintln!("[bwm] startup title discovery unavailable: {error}");
    }
    let startup_titles: Vec<&[u8]> = startup_infos.iter()
        .filter(|w| w.flags & libbreenix::window::abi::win_flags::MINIMIZED == 0
            && !(w.title_len > 0 && w.title[0] == 1))
        .map(|w| &w.title[..(w.title_len as usize).min(w.title.len())]).collect();
    // The GPU core composes the desktop (`compositor`); there is no CPU-only fallback.
    // Font parsing and cold taskbar atlas coverage do not touch these targets.
    // Prepare the same clock snapshot that draw_taskbar will use.
    // Establish libgfx's context before reserving the compositor's next context.
    if let Err(error) = libgfx::stage::context_for(render_requirements::CHROME_PIPELINES) {
        eprintln!("[bwm] ERROR: font renderer could not be initialized: {error:?}");
        process::exit(1);
    }
    let (opened, mut ui_font, claim_epoch, scene_fd, mut desktop_tree, mut clock_wake) = std::thread::scope(|scope| {
        let font = scope.spawn(|| {
            libuitest::startup::mark("startup-font-begin");
            let config = FontConfig::load();
            print!("[bwm] fonts {config:?}\n");
            let data = std::fs::read(&config.display_path).ok();
            let parsed = data.and_then(|data| Font::parse(&data).ok());
            let mut font = parsed.map(|f| {
                    let mut font = CachedFont::new(f, 256);
                    font.observe_phases(libuitest::startup::mark);
                    font
                });
            if font.is_some() {
                print!("[bwm] display font loaded: {}\n", config.display_path);
            } else {
                print!("[bwm] no display font, using bitmap fallback\n");
            }
            if let Some(font) = font.as_mut() {
                let texts = startup_prepare::coverage(&look::CHROME_TEXT, &clock_text, &startup_titles);
                if let Err(error) = prepare_text(font, &texts, &startup_titles) {
                    eprintln!("[bwm] taskbar coverage warm-up unavailable: {error}");
                }
            }
            libuitest::startup::mark("fonts-ready");
            font
        });
        // Target storage needs no compositor context. Allocate it while the
        // claim warms the reserved renderer, then transfer that context once ready.
        let claim = scope.spawn(session::claim);
        let (opened, claim_epoch) = Compositor::open_during(
            screen_w as u32, screen_h as u32, px(look().appbar_height) as u32, ui().scale as u32,
            || match claim.join().expect("compositor claim worker panicked") {
                Ok(epoch) => {
                    print!("[bwm] compositor claim: epoch {}\n", epoch);
                    epoch
                }
                Err(e) => {
                    print!("[bwm] ERROR: GPU compositing required: the compositor claim failed: {}\n", e);
                    process::exit(1);
                }
            });
        clock.participate().expect("UI clock participant registration failed");
        let clock_wake = clock_wake::open().expect("UI clock wake setup failed");
        let scene_fd = match session::scene_fd() {
            Ok(fd) => fd,
            Err(e) => {
                print!("[bwm] ERROR: GPU compositing required: the scene descriptor failed: {}\n", e);
                process::exit(1);
            }
        };

        let desktop_tree = match desktop_publish::Publisher::new() {
            Ok(publisher) => Some(publisher),
            Err(error) => {
                eprintln!("[bwm] compositor tree mapping failed: {}", error);
                None
            }
        };
        libuitest::startup::mark("scene-ready");
        let opened = opened.and_then(|mut gpu| {
            gpu.paint_background()?;
            libuitest::startup::mark("background-ready");
            Ok(gpu)
        });
        libuitest::startup::mark("targets-ready");
        let font = font.join().expect("startup font worker panicked");
        (opened, font, claim_epoch, scene_fd, desktop_tree, clock_wake)
    });
    let mut gpu = match opened {
        Ok(c) => c,
        Err(e) => {
            print!("[bwm] ERROR: GPU compositing required: {}\n", e);
            process::exit(1);
        }
    };
    print!("[bwm] GPU compositing mode (GPU core), display: {}x{}\n", screen_w, screen_h);

    clock.begin_epoch();
    let sec = clock.update_clock().unwrap_or_else(|| clock.wall_sec());
    format_clock(sec, &mut clock_text);

    // The background was painted alongside font preparation; each repaint copies it.

    let mut windows: Vec<Window> = Vec::new();
    let mut stack = Stack::new();
    let mut stream = input::Stream::new();
    let mut timing = timing::Timing::new();
    let mut children = children::Children::default();
    let mut closer = closer::Closer::new();
    let mut clicks = timing::Clicks::new();
    let mut consumed_keys = std::collections::BTreeSet::new();
    let (mut mouse_x, mut mouse_y) = (0, 0);
    let mut active_cursor_shape = cursor_shape::ARROW;
    let mut pointer_routes = if greeter { pointer_route::Router::for_login() } else { pointer_route::Router::new() };
    let mut chrome_device = None;
    let mut dragging: Option<gesture::Drag> = None;
    let mut moved = gesture::Moved::default();
    let mut resizing: Option<gesture::Resize> = None;
    let mut pressing: Option<gesture::Press<Control>> = None;
    let mut content_dirty = false;
    // Raw startup PRESENT has no window receipt. Schedule the initial window
    // composite even when there is no client, clock tick or later scene change.
    let mut windows_dirty = true;
    let mut pacing = pace::Pacer::default();
    let mut win_defaults: [WindowDefaults; MAX_DEFAULTS] = core::array::from_fn(|_| WindowDefaults {
        title: [0; 64], x: 0, y: 0, width: 0, height: 0, valid: false,
    });

    let mut taskbar_prepare_ns = None;
    let mut clock_pace = pace::Maintenance::default();
    let mut clock_dirty = false;
    let mut next_creation_order: u32 = 0;
    // Resolve hotkeys through the same root as bwm.conf.
    let mut hotkey_mgr = HotkeyManager::new();
    if greeter {
        println!("[bwm] login screen: no hotkeys");
    } else {
        hotkey_mgr.load_config(paths.hotkeys.to_str().expect("UTF-8 hotkey path"));
    }

    // Initial composite: the desktop alone (background, taskbar and app bar), before any
    // client window is discovered. It is read back from the scanout and compared with the
    // desktop target and the pointer's bitmap (`compositor`).
    compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
    libuitest::startup::mark("chrome-ready");
    let strict_startup = std::env::var_os("BREENIX_INPUT_DEVICES").is_some()
        || std::env::var_os("BREENIX_CONFIG_ROOT").is_some();
    let mut reported_startup_error = false;
    let mut fills = startup_prepare::recover(
        check_desktop_fills(&mut gpu, screen_w, screen_h, mode_index), strict_startup, |error| {
            if !reported_startup_error {
                eprintln!("[bwm] initial presentation unavailable: {error}; recovering");
                reported_startup_error = true;
            }
            startup_retry_wait();
            if let Err(error) = gpu.reopen() {
                eprintln!("[bwm] ERROR: GPU compositor could not be reopened: {error}");
                process::exit(1);
            }
            paint_background(&mut gpu.background);
            compose_full_redraw(&mut gpu, &[], &stack, &clock_text, &mut ui_font);
            check_desktop_fills(&mut gpu, screen_w, screen_h, mode_index)
        }).unwrap_or_else(|error| {
            eprintln!("[bwm] initial presentation FAILED: {error}");
            process::exit(1);
        });
    if let Err(error) = &fills {
        eprintln!("[bwm] desktop fill check FAILED: {error}");
        if strict_startup { process::exit(1); }
    }
    libuitest::startup::mark("fills-ready");
    // Discover metadata while the bare desktop remains unchanged. Coverage
    // preparation writes only the font atlas, independently of the pixel check.
    let initial_windows = discover_windows(&mut windows, screen_w, screen_h, &mut next_creation_order, &mut win_defaults);
    if initial_windows { reconcile_stack(&windows, &mut stack, true); }
    libuitest::startup::mark("initial-windows-ready");
    let first_pointer = Pointer { x: mouse_x, y: mouse_y, shape: active_cursor_shape };
    let (prepared, presented) = startup_prepare::during(|| {
        libuitest::startup::mark("title-plan-begin");
        let result = if let Some(font) = ui_font.as_mut() {
            let titles: Vec<&[u8]> = ordered_windows(&windows, &stack)
                .filter(|win| !stack.minimized(win.window_id) && !win.chromeless)
                .map(|win| &win.title[..win.title_len]).collect();
            prepare_text(font, &titles, &titles)
                .map_err(|error| format!("initial title coverage: {error:?}"))
        } else { Ok(()) };
        libuitest::startup::mark("title-plan-return");
        result
    }, || {
        // The fill check already presented this exact bare desktop. With no
        // cursor there are no new pixels to present; retain the full pixel comparison.
        let presented = if cursor_pointer(first_pointer).is_some() {
            gpu.present_startup_desktop(cursor_pointer(first_pointer))
        } else { Ok(()) };
        let checked = presented
            .map(|()| {
                libuitest::startup::mark("pointer-presented");
                measure_check(|| gpu.check(0, &[], cursor_pointer(first_pointer)))
            });
        checked
    });
    if let Err(error) = prepared {
        eprintln!("[bwm] title coverage warm-up unavailable: {error}");
    }
    // Use the normal fresh-context recovery before composing clients, then
    // perform the same whole-frame and fill checks on the recovered desktop.
    let first = startup_prepare::recover(presented, strict_startup, |error| {
        if !reported_startup_error {
            eprintln!("[bwm] initial presentation unavailable: {error}; recovering");
            reported_startup_error = true;
        }
        startup_retry_wait();
        if let Err(error) = gpu.reopen() {
            eprintln!("[bwm] ERROR: GPU compositor could not be reopened: {error}");
            process::exit(1);
        }
        paint_background(&mut gpu.background);
        compose_full_redraw(&mut gpu, &[], &stack, &clock_text, &mut ui_font);
        fills = match check_desktop_fills(&mut gpu, screen_w, screen_h, mode_index) {
            Ok(checked) => checked,
            Err(error) => return Err(error),
        };
        if let Err(error) = &fills {
            eprintln!("[bwm] desktop fill check FAILED: {error}");
            if strict_startup { process::exit(1); }
        }
        gpu.present_startup_desktop(cursor_pointer(first_pointer)).map(|()| {
            measure_check(|| gpu.check(0, &[], cursor_pointer(first_pointer)))
        })
    }).unwrap_or_else(|error| {
        eprintln!("[bwm] initial presentation FAILED: {error}");
        process::exit(1);
    });
    libuitest::startup::mark("checks-ready");
    match first {
        Ok(pixels) => print!("[bwm] first frame read back: {} pixels exact\n", pixels),
        Err(CheckError::Moved(e)) | Err(CheckError::Failed(e)) => {
            print!("[bwm] first frame check FAILED: {}\n", e);
            if strict_startup { process::exit(1); }
        },
    }
    match fills {
        Ok(line) => print!("[bwm] desktop fills the scanout: {}\n", line),
        Err(e) => {
            print!("[bwm] desktop fill check FAILED: {}\n", e);
            if strict_startup { process::exit(1); }
        },
    }
    libuitest::startup::mark("desktop-ready");
    let mut frame_failed = false;
    let mut gpu_pace = breengel::pace::Pace::default();
    // Another process holds the display: bwm composes again when it has it back.
    let mut display_lost = false;
    // The pointer the last composed frame drew, so a move repaints where it was.
    let mut drawn_pointer = cursor_pointer(first_pointer);
    let mut full_redraw = false;
    let mut validation: ValidationQueue<PresentedScene> = ValidationQueue::new();
    let mut prompt_watchers = chrome::prompt_watch::Watchers::default();
    // The login screen and the suites' desktops check their clients' frames against the screen.
    // A user's desktop does not: each check reads the screen back, and one that a client's next
    // frame interrupts starts again, for as long as anything animates.
    let check_clients = !user_desktop;
    let skip_prompt = strict_startup || user_desktop;
    request_first_terminal(&mut prompt_watchers, &mut validation, &windows, 0, skip_prompt);
    let mut working_scene = PresentedScene { layers: Vec::new(), pointer: first_pointer };

    // The desktop outlives a clipboard that cannot open; clipboard clients then see ENOENT.
    let mut clipboard = if greeter { None } else {
        clipboard_socket::Server::open().map_err(|e| eprintln!("[bwm] clipboard socket: {e}")).ok()
    };
    let mut display_server = display_socket::Server::open().map_err(|e| eprintln!("[bwm] display socket: {e}")).ok();
    let mut drags = drag_desk::DragDesk::open(greeter);
    let mut poll_fds = vec![
        io::PollFd { fd: stream.fd(), events: io::poll_events::POLLIN as i16, revents: 0 },
        io::PollFd { fd: scene_fd, events: io::poll_events::POLLIN as i16, revents: 0 },
    ];

    // The complete bare-desktop comparison and title preparation have both
    // finished before a client can receive its first COMPOSITE receipt.
    if initial_windows {
        compose_initial_windows(&mut gpu, &windows, &stack, &mut ui_font);
        full_redraw = true;
    }
    libuitest::startup::mark("client-chrome-ready");
    if let Some(fd) = session_ready {
        if let Err(e) = io::write(fd, b"r") {
            eprintln!("[bwm] session readiness: {e:?}");
        }
        let _ = io::close(fd);
    }

    loop {
        flush_input();
        // ── 0. Sleep until input or a scene change ──
        clock.begin_epoch();
        let now = libbreenix::ui_clock::now_ns();
        let monotonic_ns = pacing_ns();
        let wall = clock.acknowledgment(claim_epoch).next_deadline_ns;
        let shown = validation.scene().map(|scene| gpu.shown_clients(&scene.layers, cursor_pointer(scene.pointer)))
            .unwrap_or_default();
        refresh_pacing(&mut pacing);
        let hold = match pacing.decision(pacing_ns()) {
            pace::Decision::WaitUntil(deadline) => Some(deadline),
            pace::Decision::Compose => None,
        };
        let timeout = wake::timeout(
            (full_redraw || content_dirty || windows_dirty) && hold.is_none(), display_lost, now, monotonic_ns,
            wake::Deadlines {
                presentation: hold,
                closing: closer.deadline().into_iter().chain(drags.deadline()).min(),
                clipboard: clipboard.as_ref().and_then(|c| c.deadline()).into_iter().chain(display_server.as_ref().and_then(|s| s.deadline())).min(),
                repeat: timing.deadline(),
                launch: launch::error_deadline(),
                check_after_ms: if resizing.is_none() && dragging.is_none() && !drags.active() {
                    windows.iter().filter(|w| (validation.pending(w.window_id)
                        || validation.prompt_ready(w.window_id, gpu.sampled_commit(w.window_id)))
                        && shown.iter().any(|(id, _)| *id == w.window_id))
                        .map(|w| w.check_after_ms).min()
                } else { None }.into_iter().chain(validation.prompt_deadline_ms()).min(),
                wall: (wall != 0).then_some(wall),
            });
        let hold = if display_lost { None } else { hold };
        let clock_hold = hold.into_iter().chain(clock_pace.deadline()).min();
        let timeout = wake::wait_ns(timeout, pacing_ns(), clock_hold);
        poll_fds.truncate(2);
        if let Some(wake) = &clock_wake {
            poll_fds.push(io::PollFd { fd: wake.fd(), events: io::poll_events::POLLIN as i16, revents: 0 });
        }
        poll_fds.push(io::PollFd { fd: signal_wake.fd(), events: io::poll_events::POLLIN as i16, revents: 0 });
        if let Some(clipboard) = &clipboard { clipboard.append_poll(&mut poll_fds); }
        if let Some(server) = &display_server { server.append_poll(&mut poll_fds); }
        drags.append_poll(&mut poll_fds);
        for fd in poll_fds.iter_mut() {
            fd.revents = 0;
        }
        let mut wait = ShutdownWait { fds: &mut poll_fds, timeout, failed: false };
        if shutdown::boundary(&mut wait).is_none() { return; }
        // A verdict timeout must run even while input, animation or resize is busy.
        expire_prompt_checks(&mut validation, monotonic_ms().unwrap_or(0));
        prompt_watchers.retain(|id| validation.prompt_pending(id));
        signal_wake.drain();
        if let Some(clipboard) = &mut clipboard { clipboard.service(&poll_fds, libbreenix::ui_clock::now_ns()); }
        drags.service(&poll_fds, &mut pointer_routes, &ui_font);
        let mut switched = false;
        if let Some(server) = &mut display_server {
            server.service(&poll_fds, libbreenix::ui_clock::now_ns(), |command| {
                let (result, modes) = libbreenix::gpu::modes();
                if result != 0 { return Err(format!("MODES errno {}", -result)); }
                let current = modes.current_mode().ok_or("no current mode")?;
                let current_monitor = (current.width / current.scale, current.height / current.scale);
                let (mode, scale) = match command {
                    display_protocol::Command::Mode(w, h) => ((w, h), current.scale),
                    display_protocol::Command::Scale(s) => (current_monitor, s),
                };
                let entries: Vec<_> = modes.mode_list().map(|(_, m)| (m.width, m.height, m.scale)).collect();
                let index = match display_select::select(&entries, Some(mode), Some(scale)) {
                    Some(Ok(index)) => index as u32, _ => return Err("unsupported mode or scale".into()),
                };
                let text = match std::fs::read_to_string(&paths.bwm) {
                    Ok(text) => text, Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(e) => return Err(format!("read settings: {e}")),
                };
                let temp = paths.bwm.with_extension("conf.tmp");
                std::fs::write(&temp, settings::with_display(&text, mode, scale)).map_err(|e| format!("write settings: {e}"))?;
                let result = switch_display(index, &mut gpu, &mut windows, &stack, &clock_text, &mut ui_font);
                switched = true; // Even a refused switch must re-present the retained targets.
                match result {
                    Ok(()) => (),
                    Err(e) => { let _ = std::fs::remove_file(&temp); return Err(e); }
                }
                if let Err(error) = std::fs::rename(&temp, &paths.bwm) {
                    let _ = std::fs::remove_file(&temp);
                    let rollback = switch_display(modes.current, &mut gpu, &mut windows, &stack, &clock_text, &mut ui_font);
                    return Err(format!("save settings: {error}; rollback {}", match rollback { Ok(()) => "succeeded", _ => "failed" }));
                }
                let state = ui();
                let rect = |r: placement::Rect| display_protocol::Rect { x: r.x, y: r.y, width: r.width, height: r.height };
                Ok(display_protocol::Geometry { width: state.mode.width, height: state.mode.height, scale: state.scale,
                    taskbar: rect(state.layout.taskbar), appbar: rect(state.layout.appbar), work: rect(state.layout.work) })
            });
        }
        if switched {
            screen_w = ui().mode.width; screen_h = ui().mode.height;
            mouse_x = mouse_x.clamp(0, screen_w.saturating_sub(1) as i32);
            mouse_y = mouse_y.clamp(0, screen_h.saturating_sub(1) as i32);
            dragging = None; resizing = None; pressing = None; chrome_device = None; active_cursor_shape = cursor_shape::ARROW;
            validation.invalidate_scene(); pacing = pace::Pacer::default(); gpu.repaint_all(); full_redraw = true;
        }
        if let Some(wake) = &clock_wake {
            if poll_fds[2].revents != 0 {
                if let Err(error) = wake.drain() {
                    eprintln!("[bwm] UI clock wake stopped: {error}");
                    clock_wake = None;
                }
            }
        }
        clock.begin_epoch();
        launch::reap(&mut children);
        let input_ready = poll_fds[0].revents & io::poll_events::POLLIN as i16 != 0;
        let scene_changed = poll_fds[1].revents & io::poll_events::POLLIN as i16 != 0;
        if scene_changed {
            session::drain_scene(scene_fd);
        }

        if RELOAD_DISPLAY.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let settings = settings::Settings::load(&paths.bwm);
            report_settings(&paths.bwm, &settings);
            if let Some(index) = configured_display(&settings) {
                match switch_display(index, &mut gpu, &mut windows,
                    &stack, &clock_text, &mut ui_font) {
                    Ok(()) => {
                        screen_w = ui().mode.width;
                        screen_h = ui().mode.height;
                        mouse_x = mouse_x.clamp(0, screen_w.saturating_sub(1) as i32);
                        mouse_y = mouse_y.clamp(0, screen_h.saturating_sub(1) as i32);
                        dragging = None;
                        resizing = None;
                        pressing = None;
                        chrome_device = None;
                        active_cursor_shape = cursor_shape::ARROW;
                        validation.invalidate_scene();
                        pacing = pace::Pacer::default();
                    }
                    Err(error) => eprintln!("[bwm] display: {error}"),
                }
                // Refusal also re-presents the retained targets and layout.
                gpu.repaint_all();
                full_redraw = true;
            }
        }

        hotkey_mgr.cooldown = hotkey_mgr.cooldown.saturating_sub(1);

        // ── 1. Discover new/removed client windows, and see client frames ──
        if scene_changed {
            let first_new_order = next_creation_order;
            let changed = discover_windows(&mut windows, screen_w, screen_h, &mut next_creation_order, &mut win_defaults);
            if changed {
                for id in [closer.place(&mut windows), launch::place_error(&mut windows)].into_iter().flatten() {
                    let transition = stack.add(id, true);
                    publish_transition(&windows, &stack, transition);
                }
                request_first_terminal(
                    &mut prompt_watchers, &mut validation, &windows, first_new_order, skip_prompt,
                );
                reconcile_stack(&windows, &mut stack, false);
                if dragging.as_ref().and_then(|d| d.id()).is_some_and(|id| !windows.iter().any(|w| w.window_id == id))
                    || resizing.as_ref().is_some_and(|r| !windows.iter().any(|w| w.window_id == r.id)) {
                    dragging = None;
                    resizing = None;
                    chrome_device = None;
                }
                compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                full_redraw = true;
            }
            // A committed client frame is composed without repainting the desktop.
            windows_dirty |= gpu.pending();
        }

        send_pointer_notices(pointer_routes.reconcile(&stack, &pointer_contents(&windows)));
        drags.settle(&windows, &stack);

        // Dirty rect tracking is shared by the records drained in this epoch.
        let mut dirty_x0 = i32::MAX;
        let mut dirty_y0 = i32::MAX;
        let mut dirty_x1 = 0i32;
        let mut dirty_y1 = 0i32;
        let mut cursor_dirty = false;
        let mut mouse_moved_this_frame = false;

        let records = if input_ready { stream.read() } else { Vec::new() };
        let positions = stream.positions(&records, screen_w, screen_h);
        for ((event, payload), position) in records.into_iter().zip(positions) {
            input::begin(event);
            input_keys::follow_num_lock(&event);
            if event.kind == kind::SYN && event.code == libbreenix::input::syn::DROPPED {
                timing.key(event, stack.focus(), false, libbreenix::ui_clock::now_ns());
            }
            if input::suppress_device_repeat(event, &mut timing, || stack.focus()) {
                continue;
            }
            let current_mods = event.flags as u8;
            let super_taps = u32::from(event.kind == kind::KEY
                && matches!(event.code, key::LEFT_SUPER | key::RIGHT_SUPER)
                && event.value == 1 && stream.modifiers & modifier::SUPER == 0);
            stream.modifiers = current_mods;
            let mut hotkey_actions = Vec::new();
            if event.kind == kind::KEY && event.code < key::BUTTON_LEFT {
                let slot = (event.device, event.code);
                let released_chord = event.value == 0 && consumed_keys.remove(&slot);
                // A bound modifier-only gesture belongs to the WM, including
                // the first tap and its release before the action fires.
                let modifier_tap = matches!(event.code, key::LEFT_SUPER | key::RIGHT_SUPER)
                    && hotkey_mgr.bindings.iter().any(|binding|
                        binding.key == 0 && binding.modifiers == modifier::SUPER);
                let mut consumed = released_chord || modifier_tap;
                if event.value != 0 {
                    if current_mods == modifier::SUPER && (key::F1..key::F1 + 5).contains(&event.code) {
                        // Window selection uses Super as a chord, so cancel its tap sequence.
                        hotkey_mgr.key_pressed(current_mods, current_mods, 0, Some(event.value == 2));
                        if let Some(&id) = stack.order().get((event.code - key::F1) as usize) {
                            let transition = stack.raise(id);
                            publish_transition(&windows, &stack, transition);
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                        consumed = true;
                    } else if input_keys::chord_key(event.code, current_mods.into()) != 0 {
                        match hotkey_mgr.key_pressed(current_mods, current_mods,
                            input_keys::chord_key(event.code, current_mods.into()), Some(event.value == 2)) {
                            Chord::Fire(action) => { hotkey_actions.push(action); consumed = true; }
                            Chord::Consumed => consumed = true,
                            Chord::None => {}
                        }
                    }
                    // Escape closes an open session menu, and goes no further.
                    if !consumed && event.code == key::ESC && menu::close() {
                        compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                        full_redraw = true;
                        consumed = true;
                    }
                    // Escape cancels a drag, whichever window has the keyboard.
                    if !consumed && event.code == key::ESC && drags.cancel() { consumed = true; }
                    if consumed { consumed_keys.insert(slot); }
                }
                timing.key(event, stack.focus(), consumed, libbreenix::ui_clock::now_ns());
                if !consumed {
                    input::send_keys(&windows, &stack, event, &payload);
                }
            } else if event.kind == kind::TEXT {
                input::send_keys(&windows, &stack, event, &payload);
            }
            hotkey_actions.extend(hotkey_mgr.update(current_mods, super_taps, event.time_ns));
            for action in &hotkey_actions {
                match action {
                    HotkeyAction::FocusNext | HotkeyAction::FocusPrev => {
                        if let Some(id) = stack.cycle(matches!(action, HotkeyAction::FocusPrev)) {
                            let transition = stack.raise(id);
                            publish_transition(&windows, &stack, transition);
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                    }
                    HotkeyAction::Close => closer.close(&windows, focus_index(&windows, &stack)),
                    HotkeyAction::Exec(_) => if let Some(open) = execute_hotkey_action(action, &windows, &mut children) {
                        closer.close(&windows, open);
                    },
                }
            }

            // Content policy and chrome share one normalized pointer snapshot.
            // read() releases absolute frames only at SYN; positions assigns
            // motion to one axis before the buttons without removing source slots.
            if let Some((new_mx, new_my)) = stream.pointer(event, position) {
                let mouse_moved = new_mx != mouse_x || new_my != mouse_y;
                mouse_moved_this_frame |= mouse_moved;

                use pointer_route::Action;
                use libbreenix::input::{axis, syn};
                let action = match (event.kind, event.code) {
                    (kind::KEY, _) => Action::Button { code: event.code, value: event.value },
                    (kind::REL, axis::WHEEL) => Action::Wheel { dx: 0, dy: event.value },
                    (kind::REL, axis::HWHEEL) => Action::Wheel { dx: event.value, dy: 0 },
                    (kind::SYN, syn::DROPPED) => Action::Cancel,
                    _ => pointer_route::motion_action((mouse_x, mouse_y), (new_mx, new_my)),
                };
                let chrome_active = chrome_device == Some(event.device)
                    && (dragging.is_some() || resizing.is_some() || pressing.is_some());
                let enabled = !chrome_active && !drags.active() && pointer_content_enabled(
                    &windows, &stack, (new_mx, new_my), screen_h,
                );
                let routed = pointer_routes.route(&mut stack, &pointer_contents(&windows),
                    event.device, (new_mx, new_my), enabled, action);
                if let Some(transition) = routed.focus {
                    publish_transition(&windows, &stack, transition);
                    compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                    full_redraw = true;
                }
                // A press elsewhere closes an open session menu, and still acts.
                if menu::dismiss(&routed, (new_mx, new_my)) {
                    compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                    full_redraw = true;
                }
                // A content grab owns further presses from its device, including over chrome.
                let new_click = routed.fresh_press && event.code == key::BUTTON_LEFT
                    && !pointer_routes.grabbed(event.device) && !drags.active();
                let release_chrome = routed.release_edge && event.code == key::BUTTON_LEFT
                    && chrome_device == Some(event.device);
                send_timed_pointer_notices(routed.notices, &mut clicks, event, (new_mx, new_my));
                if mouse_moved {
                    mouse_x = new_mx;
                    mouse_y = new_my;

                    if let Some(press) = pressing.as_mut() {
                        press.motion(control_over(&windows, &stack, mouse_x, mouse_y));
                    }
                    if let Some((win_idx, (x, y))) = dragging.as_mut().filter(|_| chrome_active)
                        .and_then(|d| d.motion(&windows.iter().map(|w| w.window_id).collect::<Vec<_>>(), (mouse_x, mouse_y))) {
                        let new_x = x.clamp(px(32) as i32 - windows[win_idx].width as i32, screen_w as i32 - px(32) as i32);
                        let new_y = y.max(px(look().taskbar_height) as i32);
                        if new_x != windows[win_idx].x || new_y != windows[win_idx].y {
                            let old = windows[win_idx].bounds();
                            windows[win_idx].resize_right = None;
                            windows[win_idx].resize_bottom = None;
                            windows[win_idx].moving = None;
                            windows[win_idx].x = new_x;
                            windows[win_idx].y = new_y;
                            moved.step(old, windows[win_idx].bounds());
                        }
                    } else if let Some(resize) = resizing.as_ref().filter(|_| chrome_active) {
                        if let Some(win_idx) = windows.iter().position(|w| w.window_id == resize.id) {
                            let candidate = resize.size((mouse_x, mouse_y), ui().scale as u32, screen_w, screen_h);
                            let current = (windows[win_idx].content_width() as u32, windows[win_idx].content_height() as u32);
                            if let Some((width, height)) = windows[win_idx].resize_queue.motion(current, candidate) {
                                windows[win_idx].sized_by_hand();
                                send_to(&windows, win_idx, Input::Resize { width, height });
                            }
                        } else {
                            resizing = None;
                            chrome_device = None;
                        }
                    }


                }

                if drags.device() == Some(event.device) {
                    if matches!(action, Action::Cancel) { drags.cancel(); }
                    else if routed.release_edge && event.code == key::BUTTON_LEFT {
                        drags.aim(&windows, &stack, (mouse_x, mouse_y), stream.modifiers.into(), screen_h);
                        drags.release(event.time_ns);
                    }
                }

                // Release: end drag or route release event.
                // Per-endpoint button tracking in the kernel prevents dual USB HID
                // endpoints from racing (one endpoint can't cancel the other's press).
                if release_chrome {
                    chrome_device = None;
                    if let Some(resize) = resizing.take() {
                        cursor_dirty |= active_cursor_shape != cursor_shape::ARROW;
                        active_cursor_shape = cursor_shape::ARROW;
                        if let Some(win) = windows.iter().find(|w| w.window_id == resize.id) {
                            save_window_defaults(win, &mut win_defaults);
                        }
                    } else if let Some(press) = pressing.take() {
                        let at = control_over(&windows, &stack, mouse_x, mouse_y);
                        if let Some(i) = windows.iter().position(|w| press.over(at) && w.window_id == press.id) {
                            match press.control {
                                Control::Close => closer.close(&windows, i),
                                Control::Maximize => toggle_full(&mut windows, &stack, i),
                                Control::Minimize => {
                                    let transition = stack.minimize(press.id);
                                    publish_transition(&windows, &stack, transition);
                                }
                            }
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                    } else if let Some(drag) = dragging.take() {
                        clicks.release(event.device, event.code);
                        if let Some(i) = windows.iter().position(|w| Some(w.window_id) == drag.id()) {
                            save_window_defaults(&windows[i], &mut win_defaults);
                            if drag.double_click() {
                                toggle_full(&mut windows, &stack, i);
                                compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                                full_redraw = true;
                            }
                        }
                    }
                }
                if matches!(action, Action::Cancel) && chrome_device == Some(event.device) {
                    chrome_device = None;
                    dragging = None;
                    resizing = None;
                    pressing = None;
                }

                if new_click {
                    if menu::takes((mouse_x, mouse_y)) {
                        // The taskbar's one control is a desktop session's menu.
                        let press = menu::press(menu_name(&mut ui_font), (mouse_x, mouse_y));
                        if press != menu::Press::Nothing {
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                        if press == menu::Press::LogOut { log_out(); }
                    }
                    // Check appbar area
                    else if mouse_y >= (screen_h - px(look().appbar_height)) as i32 {
                        if let Some(idx) = appbar_hit_test(&windows, screen_w, screen_h, mouse_x, mouse_y, &mut ui_font) {
                            let id = windows[idx].window_id;
                            let transition = if stack.focus() == Some(id) {
                                stack.minimize(id)
                            } else {
                                stack.restore(id)
                            };
                            publish_transition(&windows, &stack, transition);
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                    }
                    // Between the bars, the topmost window there.
                    else if let Some((top, part)) = part_at(&windows, &stack, mouse_x, mouse_y) {
                        let id = windows[top].window_id;
                        let old_order = stack.order().to_vec();
                        let transition = stack.raise(id);
                        let z_changed = stack.order() != old_order;
                        let focus_changed = transition.0 != transition.1;
                        publish_transition(&windows, &stack, transition);

                        if !matches!(part, Part::Body) {
                            (dragging, resizing, pressing) = (None, None, None);
                            chrome_device = Some(event.device);
                        }
                        match part {
                            Part::Edge(edge) => {
                                windows[top].resize_queue.begin();
                                let shape = edge_shape(edge);
                                cursor_dirty |= active_cursor_shape != shape;
                                active_cursor_shape = shape;
                                windows[top].resize_right = matches!(edge,
                                    ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft)
                                    .then_some(windows[top].x + windows[top].width as i32);
                                windows[top].resize_bottom = matches!(edge,
                                    ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight)
                                    .then_some(windows[top].y + windows[top].height as i32);
                                resizing = Some(gesture::Resize::new(id, edge, (mouse_x, mouse_y),
                                    (windows[top].x, windows[top].y, windows[top].width, windows[top].height)));
                            }
                            Part::Control(control) => pressing = Some(gesture::Press::new(id, control)),
                            Part::Title => {
                                // A title bar's clicks count apart from its content's.
                                let (at, origin) = ((mouse_x, mouse_y), (windows[top].x, windows[top].y));
                                let count = clicks.press(event.device, event.code, !id, at, event.time_ns);
                                dragging = Some(if count == 2 { gesture::Drag::second(id, at, origin, pxi(4)) }
                                    else { gesture::Drag::new(id, at, origin) });
                            }
                            Part::Body => (),
                        }

                        // Full redraw for z-order or focus change
                        if !full_redraw && (z_changed || focus_changed) {
                            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                            full_redraw = true;
                        }
                    }
                }
            }

            send_pointer_notices(pointer_routes.reconcile(&stack, &pointer_contents(&windows)));
            drags.aim(&windows, &stack, (mouse_x, mouse_y), stream.modifiers.into(), screen_h);
            input::finish();
            timing.focus(stack.focus());
        }

        closer.service(&windows);
        launch::service_error();

        // The windows under a still pointer can change, and a drag may have just begun.
        drags.aim(&windows, &stack, (mouse_x, mouse_y), stream.modifiers.into(), screen_h);
        if let Some(id) = drags.take_landed() {
            let transition = stack.raise(id);
            publish_transition(&windows, &stack, transition);
            compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
            full_redraw = true;
        }

        // Device retirement may follow a release evicted by reader pressure.
        // Run after the batch so queued clicks keep their source-time ordering.
        if input_ready {
            timing::retire_unregistered(&mut clicks, &mut consumed_keys, |device| stream.registered(device));
            if drags.device().is_some_and(|device| !stream.registered(device)) { drags.cancel(); }
        }

        for repeat in timing.due(libbreenix::ui_clock::now_ns(), stack.focus()) {
            input::send_repeat(repeat);
        }

        // f48a2564: scene geometry can change under a stationary pointer.
        if dragging.is_none() && resizing.is_none() {
            // While a control is held, only it lights.
            let over = control_over(&windows, &stack, mouse_x, mouse_y)
                .filter(|at| !drags.active() && pressing.is_none_or(|press| press.over(Some(*at))));
            let hover_shape = match part_at(&windows, &stack, mouse_x, mouse_y) {
                _ if drags.active() || pressing.is_some() => cursor_shape::ARROW,
                Some((_, Part::Edge(edge))) if pointer_routes.holder().is_none() => edge_shape(edge),
                _ => drags.shape(pointer_routes.over()),
            };
            let lit = [
                hover_control(&mut gpu, &mut windows, &stack, &clock_text, over, pressing.is_some(), &mut ui_font),
                hover_menu(&mut gpu, &windows, &stack, &clock_text, (mouse_x, mouse_y), &mut ui_font),
            ];
            for [x0, y0, x1, y1] in lit.into_iter().flatten() {
                (dirty_x0, dirty_y0) = (dirty_x0.min(x0), dirty_y0.min(y0));
                (dirty_x1, dirty_y1) = (dirty_x1.max(x1), dirty_y1.max(y1));
                content_dirty = true;
            }
            cursor_dirty |= active_cursor_shape != hover_shape;
            active_cursor_shape = hover_shape;
        }

        cursor_dirty |= drags.follow(&mut gpu, (mouse_x, mouse_y));
        // A pointer that the window under it draws itself moves with that window's own frame.
        mouse_moved_this_frame &= active_cursor_shape != cursor_shape::HIDDEN;

        // ── Take up another appearance, looked for once a second ──
        if follows_appearance && clock.due() && settings_stamp() != settings_read {
            settings_read = settings_stamp();
            let light = settings::Settings::load(&paths.bwm).light;
            if light != (look::active().name == look::Look::LIGHT.name) {
                look::select(if light { &look::Look::LIGHT } else { &look::Look::CURRENT });
                // Both have shadows of one size, so the atlas stays and only what is in it changes.
                if let Err(error) = gpu.paint_atlas() { eprintln!("[bwm] appearance: {error}"); }
                paint_background(&mut gpu.background);
                compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                validation.invalidate_scene();
                gpu.repaint_all();
                full_redraw = true;
                // A window looks for it when an event comes, so an idle one hears of its focus once more.
                for win in &windows {
                    let has_focus = stack.focus() == Some(win.window_id);
                    input::send_id(win.window_id, if has_focus { Input::FocusGained } else { Input::FocusLost });
                }
            }
        }

        // ── 4. Update chrome on real UI-clock seconds ──
        if clock.due() && clock_pace.ready(pacing_ns(),
            full_redraw || content_dirty || windows_dirty || mouse_moved_this_frame || cursor_dirty, &pacing) {
            let sec = clock.update_clock().expect("due wall-clock update");
            format_clock(sec, &mut clock_text);
            let began = pacing_ns();
            redraw_clock(&mut gpu.desktop, &clock_text, &mut ui_font);
            let draw_ns = pacing_ns().saturating_sub(began);
            taskbar_prepare_ns = Some(draw_ns);
            clock_pace.reset();
            clock_dirty = true;
        }

        validation.retain_clients(|id| windows.iter().any(|w| w.window_id == id));
        prompt_watchers.retain(|id| validation.prompt_pending(id));
        for win in windows.iter().filter(|w| check_clients && !w.frame_checked) {
            validation.first_frame(win.window_id);
        }

        // ── 5. Composite on the GPU (only when something changed) ──
        let urgent_frame = full_redraw || content_dirty || windows_dirty || mouse_moved_this_frame || cursor_dirty;
        if urgent_frame || clock_dirty {
            refresh_pacing(&mut pacing);
            let clock_ready = !clock_dirty || clock_pace.ready(pacing_ns(), urgent_frame, &pacing);
            if clock_ready && matches!(pacing.decision(pacing_ns()), pace::Decision::WaitUntil(_)) {
                // Carry cursor/window dirt through descriptor wakes while the client handles input.
                windows_dirty = true;
                clock_pace.reset();
                if content_dirty { full_redraw = true; }
            } else if clock_ready {
                // Scene work already owns this paced composite. Refresh frozen
                // session chrome here without scheduling clock-only work.
                if let Some(sec) = clock.scene_clock() {
                    format_clock(sec, &mut clock_text);
                    redraw_clock(&mut gpu.desktop, &clock_text, &mut ui_font);
                    clock_dirty = true;
                }
                let pointer = Pointer { x: mouse_x, y: mouse_y, shape: active_cursor_shape };
                let mut damage = Vec::new();
                // However many motions a frame covers, the dragged window is published and
                // repainted once, at its newest place.
                if let Some((x0, y0, x1, y1)) = moved.take() {
                    let area = [x0.max(0), y0.max(0), x1.min(screen_w as i32), y1.min(screen_h as i32)];
                    let [x0, y0, x1, y1] = area.map(|edge| edge.max(0) as usize);
                    update_kernel_z_order(&windows, &stack);
                    compose_partial_redraw(&mut gpu, &windows, &stack, &clock_text, x0, y0, x1, y1, &mut ui_font);
                    damage.push(area);
                }
                if full_redraw {
                    damage.push([0, 0, screen_w as i32, screen_h as i32]);
                } else if content_dirty {
                    damage.push([dirty_x0.max(0), dirty_y0.max(0), dirty_x1.min(screen_w as i32), dirty_y1.min(screen_h as i32)]);
                }
                if clock_dirty {
                    damage.push([0, 0, screen_w as i32, px(look().taskbar_height) as i32]);
                }
                // The pointer where the last frame drew it and where this one draws it.
                if drawn_pointer.is_none_or(|p| (p.x, p.y, p.shape) != (pointer.x, pointer.y, pointer.shape)) {
                    damage.extend(drawn_pointer.map(|p| compositor::pointer_footprint(p, ui().scale as i32)));
                    damage.push(compositor::pointer_footprint(pointer, ui().scale as i32));
                }
                damage.extend(drags.take_damage());
                frame_layers(&windows, &stack, &mut working_scene.layers);
                publish_covered(&windows, &stack, &working_scene.layers);
                working_scene.pointer = pointer;
                let frame = gpu.compose(&working_scene.layers, cursor_pointer(pointer), &damage);
                full_redraw = false;
                content_dirty = false;
                windows_dirty = false;
                clock_dirty = false;
                clock_pace.reset();
                match frame {
                    Ok(()) => {
                        if let Some(draw_ns) = taskbar_prepare_ns.take() {
                            let prepare_ns = gpu.last_timing.prepare_ns;
                            let period_ns = gpu.last_timing.period_ns;
                            if draw_ns >= 100_000_000 || (period_ns != 0 && draw_ns.saturating_add(prepare_ns) >= period_ns) {
                                use std::io::Write;
                                if let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") {
                                    let _ = writeln!(evidence, "VALUE bwm-taskbar-overrun draw_ns={} prepare_ns={} period_ns={} serial={}", draw_ns, prepare_ns, period_ns, gpu.last_serial);
                                }
                            }
                        }
                        pacing.presented(gpu.last_timing);
                        frame_failed = false;
                        gpu_pace.worked();
                        if display_lost {
                            display_lost = false;
                            print!("[bwm] display back: composing again\n");
                        }
                        drawn_pointer = cursor_pointer(pointer);
                        launch::acknowledge(&mut children, &windows, gpu.last_serial);
                        clock.presented(gpu.last_serial);
                        working_scene = validation.presented(working_scene);
                    }
                    Err(FrameError::NotOwner) => {
                        validation.invalidate_scene();
                        // Another process took the display (probe, say): wait for it to give the
                        // display back, or exit, and then repaint everything.
                        if !display_lost {
                            print!("[bwm] display held by another process: waiting for it\n");
                        }
                        display_lost = true;
                        drawn_pointer = None;
                        full_redraw = true;
                    }
                    Err(FrameError::Failed(e)) => {
                        validation.invalidate_scene();
                        // Start again with a fresh context and targets; the next frame
                        // repaints everything. The first try follows at once.
                        if !frame_failed {
                            print!("[bwm] GPU frame failed: {}\n", e);
                        }
                        frame_failed = true;
                        gpu_pace.wait();
                        gpu_pace.refused();
                        let mut tries = 1;
                        while let Err(reopen_error) = gpu.reopen() {
                            if tries == GPU_REOPENS {
                                eprintln!("BWM_FAILURE site=gpu-reopen frame_error={e} reopen_error={reopen_error}");
                                process::exit(1);
                            }
                            tries += 1;
                            gpu_pace.wait();
                            gpu_pace.refused();
                        }
                        paint_background(&mut gpu.background);
                        compose_full_redraw(&mut gpu, &windows, &stack, &clock_text, &mut ui_font);
                        drawn_pointer = None;
                        full_redraw = true;
                    }
                }
            }
        }
        if let Some(publisher) = &mut desktop_tree {
            if let Err(error) = publisher.publish(&windows, &stack, [screen_w as i64, screen_h as i64],
                &clock_text, drawn_pointer, &mut ui_font, drags.label().zip(gpu.label.as_ref().map(|l| l.rect))) {
                eprintln!("[bwm] compositor tree publication failed: {}", error);
            }
        }
        defer_checks_after_activity(&mut windows, monotonic_ms().unwrap_or(0), gpu.validation_delay_ms(), input_ready);
        if !full_redraw && !content_dirty && !windows_dirty && !clock_dirty && !display_lost && !frame_failed {
            let mut ack = clock.acknowledgment(claim_epoch);
            ack.handled_serial = input::handled_serial();
            if let Some(deadline) = timing.deadline() {
                if ack.next_deadline_ns == 0 || deadline < ack.next_deadline_ns { ack.next_deadline_ns = deadline; }
            }
            if let Err(error) = libbreenix::window::call(
                libbreenix::window::abi::op::COMPOSITOR_ACK, &mut ack,
            ) {
                eprintln!("BWM_FAILURE site=compositor-ack error={error} claim_epoch={} handled_serial={} next_deadline_ns={}", ack.claim_epoch, ack.handled_serial, ack.next_deadline_ns);
                process::exit(1);
            }
            clock.acknowledged();
            let moving = resizing.is_some() || dragging.is_some() || gpu.label.is_some();
            run_deferred_check(&mut validation, &mut gpu, &mut windows, &mut poll_fds, moving, strict_startup);
            prompt_watchers.retain(|id| validation.prompt_pending(id));
        }
    }
}


/// Name the settings that were passed over in the log.
fn report_settings(path: &std::path::Path, settings: &settings::Settings) {
    for warning in &settings.warnings { eprintln!("[bwm] {}: {warning}", path.display()); }
}

/// Without a selection, keep the monitor-derived kernel default.
fn configured_display(settings: &settings::Settings) -> Option<u32> {
    if settings.display_mode.is_none() && settings.display_scale.is_none() { return None; }
    let (result, modes) = libbreenix::gpu::modes();
    if result != 0 {
        eprintln!("[bwm] display: MODES refused: {}; using default", -result);
        return None;
    }
    let entries: Vec<_> = modes.mode_list().map(|(_, m)| (m.width, m.height, m.scale)).collect();
    match display_select::select(&entries, settings.display_mode, settings.display_scale) {
        Some(Ok(index)) => Some(index as u32),
        Some(Err(reason)) => {
            eprintln!("[bwm] display: {:?} mode={:?} scale={:?}; using default", reason,
                settings.display_mode, settings.display_scale);
            None
        }
        None => None,
    }
}

fn window_frame(window: &Window) -> placement::Frame {
    placement::Frame {
        rect: placement::Rect { x: window.x, y: window.y, width: window.width, height: window.height },
        decoration: [window.width - window.content_width(), window.height - window.content_height()],
    }
}

fn mode_refusal(result: i64, report: &libbreenix::gpu::abi::ModeReport) -> String {
    format!("{} (errno {}, phase {}, elapsed_ns {}, pending {}, GET {}, PUT {}, notifier {})",
        report.reason(), -result, report.phase_name(), report.elapsed_ns,
        report.pending, report.get, report.put, report.notifier)
}

/// The pointer over a resize edge.
fn edge_shape(edge: ResizeEdge) -> u32 {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => cursor_shape::RESIZE_NS,
        ResizeEdge::Left | ResizeEdge::Right => cursor_shape::RESIZE_EW,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => cursor_shape::RESIZE_NWSE,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => cursor_shape::RESIZE_NESW,
    }
}

/// Take a window to full size, or back. Its app is asked for the size, and the window moves when
/// the app has drawn at it.
fn toggle_full(windows: &mut [Window], stack: &Stack, i: usize) {
    match windows[i].toggle_full() {
        Some((width, height)) => send_to(windows, i, Input::Resize { width, height }),
        None => update_kernel_z_order(windows, stack),
    }
}

/// The single live mode-switch path. SIGHUP reloads the display keys; the command
/// can save those keys then signal bwm without taking ownership of its display.
fn switch_display(index: u32, gpu: &mut Compositor, windows: &mut [Window],
    stack: &Stack, clock: &[u8],
    font: &mut Option<CachedFont>,
) -> Result<(), String> {
    let (result, modes) = libbreenix::gpu::modes();
    if result != 0 { return Err(format!("MODES refused: {}", -result)); }
    let mode = modes.mode_list().find(|(i, _)| *i == index)
        .map(|(_, mode)| mode).ok_or_else(|| format!("unknown mode {index}"))?;
    let old = ui();
    let frames: Vec<_> = windows.iter().map(window_frame).collect();
    let (result, report) = libbreenix::gpu::set_mode_report(index);
    let mut plan = switch_plan::switch_plan(old.mode, if result == 0 {
        Ok(switch_plan::Mode { width: mode.width as usize, height: mode.height as usize, scale: mode.scale as usize })
    } else { Err(-result) }, &frames);
    if plan.refusal.is_some() {
        let reason = mode_refusal(result, &report);
        eprintln!("[bwm] display: SET_MODE {index} refused: {reason}");
        return Err(reason);
    }
    if let Err(error) = gpu.resize(mode.width, mode.height, plan.layout.appbar.height as u32, mode.scale) {
        let rollback = libbreenix::gpu::set_mode(modes.current);
        if rollback != 0 {
            eprintln!("[bwm] display: target allocation failed: {error}; rollback refused: {}", -rollback);
            process::exit(1);
        }
        return Err(format!("target allocation failed: {error}; restored mode {}", modes.current));
    }
    replace_ui(Ui::for_scale(plan.mode.width, plan.mode.height, plan.mode.scale));
    for (i, window) in windows.iter_mut().enumerate() {
        window.moving = None;
        // A window at full size fills the new desktop, and its way back is scaled to it.
        let Some(back) = window.back else { continue };
        let [across, down] = frames[i].decoration;
        let rect = placement::Rect { x: back.x, y: back.y, width: back.size.0 as usize + across, height: back.size.1 as usize + down };
        let placement::Frame { rect, decoration } =
            switch_plan::switch_plan(old.mode, Ok(plan.mode), &[placement::Frame { rect, ..frames[i] }]).windows[0].frame;
        window.back = Some(Place { x: rect.x, y: rect.y,
            size: ((rect.width - decoration[0]) as u32, (rect.height - decoration[1]) as u32) });
        let full = window.full();
        (plan.windows[i].frame.rect.x, plan.windows[i].frame.rect.y) = (full.x, full.y);
        plan.windows[i].resize = Some(full.size.into());
    }
    for ((window, planned), previous) in windows.iter_mut().zip(plan.windows).zip(frames) {
        window.x = planned.frame.rect.x;
        window.y = planned.frame.rect.y;
        // The owner alone changes its buffer. Until it publishes a resize, keep
        // chrome fitted to the observed content, including across scale changes.
        window.width = previous.rect.width - previous.decoration[0] + planned.frame.decoration[0];
        window.height = previous.rect.height - previous.decoration[1] + planned.frame.decoration[1];
        window.resize_queue.begin();
        window.resize_right = None;
        window.resize_bottom = None;
        window.frame_checked = false;
        window.check_moved = 0;
        window.check_after_ms = monotonic_ms().unwrap_or(0) + 150;
        if let Some([width, height]) = planned.resize {
            input::send_id(window.window_id, Input::Resize { width, height });
        }
    }
    if let Some(font) = font.as_mut() {
        let titles: Vec<_> = windows.iter().filter(|w| !w.chromeless)
            .map(|w| &w.title[..w.title_len]).collect();
        let texts = startup_prepare::coverage(&look::CHROME_TEXT, clock, &titles);
        if let Err(error) = prepare_text(font, &texts, &titles) {
            eprintln!("[bwm] display: chrome text preparation unavailable: {error:?}");
        }
    }
    paint_background(&mut gpu.background);
    compose_full_redraw(gpu, windows, stack, clock, font);
    print!("[bwm] display: mode {} {}x{} scale {}; work {},{} {}x{}\n", index,
        mode.width, mode.height, ui().scale, ui().layout.work.x, ui().layout.work.y,
        ui().layout.work.width, ui().layout.work.height);
    Ok(())
}


fn pacing_ns() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |time| time.as_nanos() as u64)
}
fn refresh_pacing(pacing: &mut pace::Pacer) {
    for (id, serial) in input::take_delivered() { pacing.delivered(id,input::serial_key(serial)); }
    pacing.refresh(|id, wanted| match libbreenix::window::read_meta(id) {
        Ok((_, meta)) => Some(input::serial_key(meta.processed_serial)),
        Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ENOENT)) => Some(wanted),
        Err(_) => None,
    });
}

/// Publish focus notices around the kernel stack update.
fn publish_transition(windows: &[Window], stack: &Stack, transition: (Option<u64>, Option<u64>)) {
    stack::publish_focus(transition, |notice| {
        let (id, input) = match notice {
            stack::FocusNotice::Lost(id) => (id, Input::FocusLost),
            stack::FocusNotice::Gained(id) => (id, Input::FocusGained),
        };
        input::send_id(id, input);
    }, || update_kernel_z_order(windows, stack));
}

/// Reconcile membership without disturbing surviving ids' policy order.
fn reconcile_stack(windows: &[Window], stack: &mut Stack, initial: bool) -> bool {
    if initial {
        let adopted: Vec<_> = windows.iter().filter_map(|win| {
            win.published_stack.map(|(z, minimized, focused)|
                (win.window_id, z, minimized, focused, win.chromeless))
        }).collect();
        stack.adopt(&adopted);
    }
    let removed: Vec<_> = stack.order().iter().copied()
        .filter(|id| !windows.iter().any(|w| w.window_id == *id)).collect();
    for &id in &removed {
        let transition = stack.remove(id);
        publish_transition(windows, stack, transition);
    }
    for win in windows {
        if !stack.order().contains(&win.window_id) {
            let transition = stack.add(win.window_id, win.chromeless);
            if initial {
                stack::publish_focus(transition, |notice| {
                    let (id, input) = match notice {
                        stack::FocusNotice::Lost(id) => (id, Input::FocusLost),
                        stack::FocusNotice::Gained(id) => (id, Input::FocusGained),
                    };
                    input::send_id(id, input);
                }, || {});
            } else {
                publish_transition(windows, stack, transition);
            }
        }
    }
    // LIST can also change dimensions and therefore the content origin.
    update_kernel_z_order(windows, stack);
    !removed.is_empty()
}

fn pointer_contents(windows: &[Window]) -> Vec<pointer_route::Content> {
    windows.iter().map(|w| pointer_route::Content {
        id: w.window_id, x: w.content_x(), y: w.content_y(),
        width: w.content_width(), height: w.content_height(),
    }).collect()
}

fn pointer_content_enabled(windows: &[Window], stack: &Stack, (x, y): (i32, i32), screen_h: usize) -> bool {
    if y < px(look().taskbar_height) as i32 || y >= screen_h.saturating_sub(px(look().appbar_height)) as i32 {
        return false;
    }
    if menu::covers(x, y) { return false; }
    // Chrome and its resize margin occlude lower content as in the existing hit path.
    ordered_windows(windows, stack).rev().filter(|w| !stack.minimized(w.window_id))
        .find(|w| w.hit_any(x, y) || w.hit_resize_edge(x, y).is_some())
        .is_none_or(|w| w.hit_content(x, y) && w.hit_resize_edge(x, y).is_none())
}

fn send_pointer_notices(notices: Vec<pointer_route::Notice>) {
    use pointer_route::NoticeKind;
    for notice in notices {
        let (x, y) = (notice.x, notice.y);
        let input = match notice.kind {
            NoticeKind::Move => Input::Move { x, y },
            NoticeKind::Button { code, pressed } => Input::Button { button: (code - 0x110 + 1) as u32, pressed, x, y, clicks: 1 },
            NoticeKind::Wheel { dx, dy } => Input::Scroll { x, y, delta_x: dx, delta_y: dy },
            NoticeKind::Enter => Input::Enter { x, y },
            NoticeKind::Leave => Input::Leave { x, y },
            NoticeKind::Cancel => Input::Cancel { x, y },
        };
        input::send_id(notice.id, input);
    }
}

fn send_timed_pointer_notices(notices: Vec<pointer_route::Notice>, clicks: &mut timing::Clicks, event: libbreenix::input::Event, point: (i32, i32)) {
    for notice in notices {
        if let pointer_route::NoticeKind::Button { code, pressed } = notice.kind {
            let count = if pressed { clicks.press(event.device, code, notice.id, point, event.time_ns) } else { clicks.release(event.device, code) };
            input::send_id(notice.id, Input::Button { button: (code - 0x110 + 1) as u32, pressed, x: notice.x, y: notice.y, clicks: count });
        } else { send_pointer_notices(vec![notice]); }
    }
}

static TERMINATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RELOAD_DISPLAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn reload_display(_: i32) {
    RELOAD_DISPLAY.store(true, std::sync::atomic::Ordering::Relaxed);
    signal_wake::notify();
}

extern "C" fn terminate(_: i32) {
    TERMINATE.store(true, std::sync::atomic::Ordering::Relaxed);
    signal_wake::notify();
}

/// The session menu's Log out: shut down as for SIGTERM, then exit with
/// `session_exit::LOGOUT`, which bsession takes as the end of the session.
static LOG_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn log_out() {
    println!("[bwm] log out");
    LOG_OUT.store(true, std::sync::atomic::Ordering::Relaxed);
    terminate(0);
}

fn term_mask(how: i32) {
    let mask = (1u64 << (signal::SIGTERM - 1)) | (1u64 << (signal::SIGCHLD - 1))
        | (1u64 << (signal::SIGHUP - 1));
    if let Err(error) = signal::sigprocmask(how, Some(&mask), None) {
        eprintln!("BWM_FAILURE site=sigprocmask how={how} error={error}");
        process::exit(1);
    }
}

// Startup has not reached the poll loop that normally delivers blocked signals.
// Deliver a pending SIGTERM during the retry delay, before allocating targets.
fn startup_retry_wait() {
    term_mask(signal::SIG_UNBLOCK);
    let _ = libbreenix::time::sleep_ms(16);
    term_mask(signal::SIG_BLOCK);
    if TERMINATE.load(std::sync::atomic::Ordering::Relaxed) {
        process::exit(0);
    }
}

extern "C" fn child_exited(_: i32) { signal_wake::notify(); }

fn initialize_shutdown() -> signal_wake::SignalWake {
    term_mask(signal::SIG_BLOCK);
    let wake = signal_wake::SignalWake::open().unwrap_or_else(|error| {
        eprintln!("[bwm] cannot create signal wake pipe: {error}");
        process::exit(1);
    });
    if let Err(error) = signal::sigaction(signal::SIGHUP, Some(&signal::Sigaction::new(reload_display)), None) {
        eprintln!("[bwm] cannot install display reload handler: {error}");
        process::exit(1);
    }
    if let Err(error) = signal::sigaction(signal::SIGCHLD, Some(&signal::Sigaction::new(child_exited)), None) {
        eprintln!("[bwm] cannot install child handler: {error}");
        process::exit(1);
    }
    if let Err(error) = signal::sigaction(signal::SIGTERM, Some(&signal::Sigaction::new(terminate)), None) {
        eprintln!("[bwm] cannot install shutdown handler: {error}");
        process::exit(1);
    }
    wake
}

struct ShutdownWait<'a> {
    fds: &'a mut [io::PollFd],
    timeout: Option<u64>,
    failed: bool,
}

impl shutdown::Runtime for ShutdownWait<'_> {
    type Ready = ();
    fn unblock(&mut self) { term_mask(signal::SIG_UNBLOCK); }
    fn wait(&mut self) { let _ = io::poll_ns(self.fds, self.timeout); }
    fn block(&mut self) { term_mask(signal::SIG_BLOCK); }
    fn terminated(&self) -> bool { TERMINATE.load(std::sync::atomic::Ordering::Relaxed) }
    fn release(&mut self) {
        if let Err(error) = libbreenix::window::release_compositor() {
            eprintln!("BWM_FAILURE site=shutdown-release error={error}");
            self.failed = true;
        }
    }
    fn restore(&mut self) {
        if let Err(error) = libbreenix::graphics::give_back_display() {
            eprintln!("BWM_FAILURE site=shutdown-restore error={error}");
            self.failed = true;
        }
    }
    fn exit(&mut self, status: i32) {
        let logged_out = LOG_OUT.load(std::sync::atomic::Ordering::Relaxed);
        process::exit(if self.failed { 1 } else if logged_out { session_exit::LOGOUT } else { status });
    }
}
