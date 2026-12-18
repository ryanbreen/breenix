//! Run each entry in a fresh process because commands can exit or change signals.
use std::ffi::OsString;
use std::process::{Command, ExitCode};

type Entry = fn(std::vec::IntoIter<OsString>) -> ExitCode;

const ENTRIES: &[(&str, Entry)] = &[
    ("ar", ar::main),
    ("arch", arch::main),
    ("awk", awk::main),
    ("b2sum", b2sum::main),
    ("base32", base32::main),
    ("base64", base64::main),
    ("basename", basename::main),
    ("bc", bc::main),
    ("bracket", bracket::main),
    ("bunzip2", bunzip2::main),
    ("bzcat", bzcat::main),
    ("cal", cal::main),
    ("cat", cat::main),
    ("chgrp", chgrp::main),
    ("chmod", chmod::main),
    ("chroot", chroot::main),
    ("cmp", cmp::main),
    ("column", column::main),
    ("comm", comm::main),
    ("cp", |args| cp::run_with_args("cp", args)),
    ("cpio", cpio::main),
    ("cut", cut::main),
    ("date", date::main),
    ("dc", dc::main),
    ("dd", dd::main),
    ("df", df::main),
    ("diff", diff::main),
    ("dir", dir::main),
    ("dircolors", dircolors::main),
    ("dirname", dirname::main),
    ("du", du::main),
    ("echo", echo::main),
    ("ed", ed::main),
    ("egrep", egrep::main),
    ("env", env::main),
    ("ex", ex::main),
    ("expand", expand::main),
    ("expr", expr::main),
    ("false", r#false::main),
    ("fgrep", fgrep::main),
    ("find", find::main),
    ("flock", flock::main),
    ("fold", fold::main),
    ("getconf", getconf::main),
    ("getopt", getopt::main),
    ("grep", |args| grep::run_with_args("grep", args)),
    ("groups", groups::main),
    ("gunzip", gunzip::main),
    ("gzip", |args| gzip::run_with_args("gzip", args)),
    ("hd", hd::main),
    ("head", head::main),
    ("hostname", hostname::main),
    ("install", install::main),
    ("join", join::main),
    ("kill", kill::main),
    ("less", less::main),
    ("link", link::main),
    ("ln", ln::main),
    ("logname", logname::main),
    ("ls", |args| ls::run_with_args("ls", args)),
    ("lzcat", lzcat::main),
    ("lzma", lzma::main),
    ("man", man::main),
    ("md5sum", md5sum::main),
    ("mkdir", mkdir::main),
    ("mkfifo", mkfifo::main),
    ("mktemp", mktemp::main),
    ("more", more::main),
    ("mv", mv::main),
    ("nice", nice::main),
    ("nl", nl::main),
    ("nohup", nohup::main),
    ("nproc", nproc::main),
    ("od", od::main),
    ("paste", paste::main),
    ("patch", patch::main),
    ("printenv", printenv::main),
    ("printf", printf::main),
    ("pwd", pwd::main),
    ("readlink", readlink::main),
    ("renice", renice::main),
    ("resize", resize::main),
    ("rev", rev::main),
    ("rm", rm::main),
    ("rmdir", rmdir::main),
    ("script", script::main),
    ("scriptreplay", scriptreplay::main),
    ("seq", seq::main),
    ("setsid", setsid::main),
    ("sha1sum", sha1sum::main),
    ("sha224sum", sha224sum::main),
    ("sha256sum", sha256sum::main),
    ("sha384sum", sha384sum::main),
    ("sha512sum", sha512sum::main),
    ("shuf", shuf::main),
    ("sleep", sleep::main),
    ("sort", sort::main),
    ("split", split::main),
    ("stat", stat::main),
    ("strings", strings::main),
    ("sync", sync::main),
    ("tac", tac::main),
    ("tail", tail::main),
    ("tar", tar::main),
    ("tee", tee::main),
    ("time", time::main),
    ("timeout", timeout::main),
    ("touch", touch::main),
    ("tput", tput::main),
    ("tr", tr::main),
    ("tree", tree::main),
    ("true", r#true::main),
    ("truncate", truncate::main),
    ("tset", tset::main),
    ("tty", tty::main),
    ("uncompress", uncompress::main),
    ("unexpand", unexpand::main),
    ("uniq", uniq::main),
    ("unix2dos", unix2dos::main),
    ("unlink", unlink::main),
    ("unlzma", unlzma::main),
    ("unxz", unxz::main),
    ("unzip", unzip::main),
    ("uudecode", uudecode::main),
    ("vdir", vdir::main),
    ("view", view::main),
    ("watch", watch::main),
    ("wc", wc::main),
    ("which", which::main),
    ("whoami", whoami::main),
    ("xargs", xargs::main),
    ("xxd", xxd::main),
    ("xzcat", xzcat::main),
    ("yes", yes::main),
    ("zcat", zcat::main),
    ("zcmp", zcmp::main),
    ("zegrep", zegrep::main),
    ("zfgrep", zfgrep::main),
    ("zmore", zmore::main),
    ("free", free::main),
    ("fuser", fuser::main),
    ("lspci", lspci::main),
    ("lsusb", lsusb::main),
    ("pidof", pidof::main),
    ("pmap", pmap::main),
    ("ps", ps::main),
    ("pstree", pstree::main),
    ("pwdx", pwdx::main),
    ("stdbuf", stdbuf::main),
    ("sysctl", sysctl::main),
    ("uptime", uptime::main),
    ("vmstat", vmstat::main),
    ("prototype-awk", gawk::run_with_args),
    ("prototype-less", |args| {
        bu_pager::run_with_args(bu_pager::Mode::Less, args)
    }),
    ("sed", sed::main),
    ("stty", stty::main),
    ("prototype-tar", |args| {
        bu_archive::run_with_args(true, args)
    }),
    ("vi", |args| vi::run_with_args("vi", args)),
    ("xz", |args| xz::run_with_args("xz", args)),
];

// These link libbreenix, so macOS and FreeBSD hosts neither build nor run them here.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
const BREENIX_ENTRIES: &[(&str, Entry)] = &[
    ("adjtimex", adjtimex::main),
    ("btest", btest::main),
    ("chrt", chrt::main),
    ("deallocvt", deallocvt::main),
    ("dmesg", dmesg::main),
    ("dumpkeys", dumpkeys::main),
    ("fbset", fbset::main),
    ("fgconsole", fgconsole::main),
    ("hwclock", hwclock::main),
    ("ionice", ionice::main),
    ("ipcrm", ipcrm::main),
    ("ipcs", ipcs::main),
    ("kbd_mode", kbd_mode::main),
    ("killall", killall::main),
    ("loadkeys", loadkeys::main),
    ("lscpu", lscpu::main),
    ("lsof", lsof::main),
    ("openvt", openvt::main),
    ("pidwait", pidwait::main),
    ("pkill", pkill::main),
    ("setconsole", setconsole::main),
    ("setfont", setfont::main),
    ("setkeycodes", setkeycodes::main),
    ("setlogcons", setlogcons::main),
    ("showkey", showkey::main),
    ("taskset", taskset::main),
];
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
const BREENIX_ENTRIES: &[(&str, Entry)] = &[];

fn entries() -> impl Iterator<Item = &'static (&'static str, Entry)> {
    ENTRIES.iter().chain(BREENIX_ENTRIES)
}

fn main() -> ExitCode {
    if let Ok(name) = std::env::var("BU_ENTRY_CHILD") {
        let (_, entry) = entries().find(|(key, _)| *key == name).unwrap();
        let command = name.strip_prefix("prototype-").unwrap_or(&name);
        let option = std::env::var_os("BU_ENTRY_OPTION").unwrap();
        let mut argv = vec![OsString::from(command), option];
        if command == "bracket" {
            argv[0] = "[".into();
            argv.push("]".into());
        }
        return entry(argv.into_iter());
    }

    let exe = std::env::current_exe().unwrap();
    for &(name, _) in entries() {
        let invoke = |option: &str| {
            let output = Command::new(&exe)
                .arg("--decoy")
                .env("BU_ENTRY_CHILD", name)
                .env("BU_ENTRY_OPTION", option)
                .output()
                .unwrap();
            assert!(
                output.status.code().is_some(),
                "{name} {option}: {output:?}"
            );
            (output.status, output.stdout, output.stderr)
        };
        // Process arguments stay identical. Only the supplied argv changes.
        let (first, second) = if name == "bracket" {
            ("", "nonempty")
        } else {
            ("--help", "--version")
        };
        assert_ne!(invoke(first), invoke(second), "{name} ignored argv");
    }
    println!("{} entry points passed", entries().count());
    ExitCode::SUCCESS
}
