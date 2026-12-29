//! Draw Preferences' window to PNG: `prefs-render <directory> <display font> [scale]` writes
//! `<state>-x<scale>.png` for each pane and sheet, and for the states that look different.
// The modules are the app's own; what reads the live system goes unused here.
#![allow(dead_code)]
extern crate gallery_render as libbui;
extern crate gallery_render as libgfx;

#[path = "../../../../../userspace/programs/src/bprefs/about.rs"]
mod about;
#[path = "../../../../../userspace/programs/src/bprefs/app.rs"]
mod app;
#[path = "../../../../../userspace/programs/src/bprefs/datetime.rs"]
mod datetime;
#[path = "../../../../../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
#[path = "../../../../../userspace/programs/src/bprefs/network.rs"]
mod network;
#[path = "../../../../../userspace/programs/src/network_time.rs"]
mod network_time;
#[path = "../../../../../userspace/programs/src/bprefs_helper/rules.rs"]
mod rules;
#[path = "../../../../../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "../../../../../userspace/programs/src/bprefs/view.rs"]
mod view;
#[path = "../../../../../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Loaded, Pane, Users};
use libbui::ttf_font::{CachedFont, Font};
use libbui::widget::status_line::StatusKind;
use libbui::{png, surface::Surface, text, InputState, Key, KeyInput, Theme};
use view::{Prefs, WINDOW};

const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
sam:x:1000:1000:Sam Quill:/home/sam:/bin/bsh\n\
robin:x:1001:1001:Robin Achterberg-Montgomery of the North Reading Room:/home/robin:/bin/bsh\n\
guest:x:1002:1002::/home/guest:/bin/bsh\n";

fn prefs(uid: u32, pane: Pane) -> Prefs {
    let about = about::About {
        kernel: "Breenix version 6.12.0-breenix (kernel) (rustc 1.94.0-nightly) #1 commit=407c1b722fadfa714".into(),
        userland: Ok("breenix-userland 0.9.2".into()),
        machine: "aarch64",
        processors: Ok(4),
        memory_kb: 2_015_232,
        display: Ok((2560, 1600, 2)),
        pci: Ok(vec!["one".into(), "two".into(), "three".into()]),
        usb: Ok(vec!["one".into()]),
    };
    let users = Users::new(uid, PASSWD.into(), b"root:x:0:\nwheel:x:10:sam\n".to_vec());
    let mut app = App::new(uid, pane, Loaded::Ready(about), Loaded::Ready(users));
    let iface = |name: &str, up, addresses: &[&str]| network::Iface {
        name: name.into(), up, addresses: addresses.iter().map(|a| a.to_string()).collect(), configured: None,
    };
    app.replace_network(Loaded::Ready(network::Network {
        interfaces: vec![iface("eth0", true, &["192.0.2.15/24"]), iface("eth1", false, &[])],
        gateway: Some(("192.0.2.2".into(), "eth0".into())),
        pnp: network::Pnp { dhcp: true, nameservers: vec!["192.0.2.3".into()] },
        client: Some(network::Client { state: "BOUND".into(), address: Some("192.0.2.15".into()), pending: "none".into(), last_result: "ok".into() }),
        nameservers: vec!["192.0.2.3".into(), "198.51.100.7".into()],
        hostname: "reading-room".into(),
    }));
    app.replace_datetime(Loaded::Ready(datetime::DateTime {
        clock: "2026-12-23 22:41:07 EST -0500".into(),
        hours_24: false,
        zone: datetime::zone_of(None, Some("EST5EDT,M3.2.0,M11.1.0")),
        network_time: uid == 1000,
        servers: vec!["time.example".into()],
        service: Some(datetime::Service { state: "running".into(), pid: 25, starts: 1 }),
        sync: Some(datetime::Sync { syncs: 3, last_ms: 60_000, source: "site".into() }),
        now_ms: 2_268_000,
    }));
    app.zones = || ["Asia/Kolkata", "Europe/Paris", "America/New_York"].map(String::from).to_vec();
    Prefs::new(app)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (dir, path) = (&args[0], &args[1]);
    let scale: u32 = args.get(2).map_or(2, |s| s.parse().expect("scale"));
    let font = |size: f32| {
        let bytes = std::fs::read(path).expect("font file");
        text::set_font(Some(CachedFont::with_default_cache(Font::parse(&bytes).expect("font"))), size);
    };
    font(14.0);
    std::fs::create_dir_all(dir).expect("output directory");
    let draw = |name: &str, prefs: &mut Prefs, size: (i32, i32)| {
        let mut fb = Surface::logical(size.0, size.1, scale);
        prefs.draw(&mut fb, Theme::active());
        let path = format!("{dir}/{name}-x{scale}.png");
        std::fs::write(&path, png(&fb)).expect("write PNG");
        println!("{path}");
    };
    let save = |name: &str, prefs: &mut Prefs, size: (i32, i32)| {
        prefs.layout(size);
        draw(name, prefs, size);
    };
    let sheet = |uid, pane, button: Button, row: usize, typed: &[&str]| {
        let mut p = prefs(uid, pane);
        p.app.selected = row;
        p.app.press(button);
        for (i, text) in typed.iter().enumerate() {
            if i > 0 {
                p.key(&KeyInput::new(Key::Tab));
            }
            p.key(&KeyInput::text(text));
        }
        p
    };

    save("about", &mut prefs(1000, Pane::About), WINDOW);
    let mut users = prefs(1000, Pane::Users);
    save("users", &mut users, WINDOW);
    users.app.selected = 1;
    users.app.status = "Password set for robin".into();
    users.say(StatusKind::Success, 0);
    users.key(&KeyInput::new(Key::Tab));
    save("users-other", &mut users, WINDOW);
    users.key(&KeyInput::new(Key::Tab));
    users.key(&KeyInput::new(Key::Tab));
    save("users-focus", &mut users, WINDOW);
    save("users-standard", &mut prefs(1002, Pane::Users), WINDOW);
    save("users-root", &mut prefs(0, Pane::Users), WINDOW);
    save("network", &mut prefs(1000, Pane::Network), WINDOW);
    save("network-standard", &mut prefs(1002, Pane::Network), WINDOW);
    save("datetime", &mut prefs(1000, Pane::DateTime), WINDOW);
    let mut hover = prefs(0, Pane::DateTime);
    hover.draw(&mut Surface::logical(WINDOW.0, WINDOW.1, 1), Theme::active());
    hover.pointer(&InputState::from_raw(690, 135, 0, 0, 0));
    save("datetime-manual", &mut hover, WINDOW);
    let mut failed = prefs(1000, Pane::Network);
    failed.app.replace_network(Loaded::Failed("/usr/bin/ip: No such file or directory (os error 2)".into()));
    save("failed", &mut failed, WINDOW);
    save("datetime-short", &mut prefs(1000, Pane::DateTime), (600, 300));
    let mut short = prefs(1000, Pane::Network);
    save("short", &mut short, (600, 300));
    short.key(&KeyInput::new(Key::Tab));
    short.key(&KeyInput { shift: true, ..KeyInput::new(Key::Tab) });
    short.key(&KeyInput { shift: true, ..KeyInput::new(Key::Tab) });
    save("short-end", &mut short, (600, 300));

    save("add-user", &mut sheet(1000, Pane::Users, Button::AddUser, 0, &["Nour Haddad", "nour", "longpass1"]), WINDOW);
    let mut wrong = sheet(1000, Pane::Users, Button::AddUser, 0, &["Nour Haddad", "nour", "longpass1", "longpass2", "mine"]);
    wrong.key(&KeyInput::new(Key::Enter));
    save("add-user-error", &mut wrong, WINDOW);
    save("add-user-short", &mut wrong, (600, 300));
    let mut busy = sheet(1000, Pane::Users, Button::ChangePassword, 0, &["old-secret", "new-secret", "new-secret"]);
    busy.key(&KeyInput::new(Key::Enter));
    busy.app.started();
    save("busy", &mut busy, WINDOW);
    save("change-password", &mut sheet(1000, Pane::Users, Button::ChangePassword, 0, &[]), WINDOW);
    save("remove", &mut sheet(1000, Pane::Users, Button::Remove, 1, &[]), WINDOW);
    save("remove-root", &mut sheet(0, Pane::Users, Button::Remove, 2, &[]), WINDOW);
    save("static", &mut sheet(1000, Pane::Network, Button::SetStatic, 0, &[]), WINDOW);
    let mut zone = sheet(0, Pane::DateTime, Button::SetZone, 0, &[]);
    save("zone", &mut zone, WINDOW);
    zone.key(&KeyInput::new(Key::Down));
    draw("zone-open", &mut zone, WINDOW);
    let mut time = sheet(0, Pane::DateTime, Button::SetTime, 0, &[]);
    time.key(&KeyInput::new(Key::Backspace));
    time.key(&KeyInput::new(Key::Enter));
    save("time-error", &mut time, WINDOW);

    font(20.0);
    save("large-users", &mut prefs(1000, Pane::Users), WINDOW);
    save("large-network", &mut prefs(1000, Pane::Network), WINDOW);
    save("large-add-user", &mut sheet(1000, Pane::Users, Button::AddUser, 0, &["Nour Haddad", "nour"]), WINDOW);
}
