//! Units from their files to their end, on a machine that is a game. What is expected is what Debian 13 did with the
//! same files.
mod world;

use breenix_units::{
    manager::{Level, Table},
    span::SECOND,
};
use world::World;

fn table(state: &str) -> Table {
    Table { state: state.into(), pid: 7, enabled: true, user: "root".into(), coming: false, since: 0 }
}

const WANTED: &str = "[Install]\nWantedBy=multi-user.target\n";

#[test]
fn a_boot_without_unit_files_starts_nothing_and_has_rest() {
    let mut world = World::boot("empty", &[]);
    assert_eq!(world.state("multi-user.target"), "active/active success");
    assert_eq!(world.units.system_state(), "running");
    world.go(3_600_000);
    assert!(world.m.runs.is_empty() && world.m.log.is_empty(), "{:?}", world.m.log);
}

#[test]
fn order_and_links() {
    let mut world = World::boot("order", &[
        ("a.service", "[Unit]\nAfter=b.service\nRequires=b.service\n[Service]\nExecStart=/p/stay a"),
        ("b.service", "[Unit]\nBefore=c.service\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/p/run 100\nExecStart=/p/run 50"),
        ("c.service", "[Unit]\nWants=missing.service\n[Service]\nExecStart=/p/stay c"),
        ("fails.service", "[Service]\nType=oneshot\nExecStart=/p/run 10 3\nExecStop=/p/run 1\nExecStopPost=/p/run 2"),
        ("needs.service", "[Unit]\nRequires=fails.service\nAfter=fails.service\n[Service]\nExecStart=/p/stay never"),
        ("gone.service", "-> /dev/null"),
        ("multi-user.target.wants/a.service", "-> ../a.service"),
        ("multi-user.target.wants/c.service", "-> ../c.service"),
        ("multi-user.target.wants/needs.service", "-> ../needs.service"),
        ("multi-user.target.wants/gone.service", "-> ../gone.service"),
    ]);
    world.go(1000);
    let mut runs: Vec<(u64, &str)> = world.m.runs.iter().map(|(at, _, words)| (*at, words.as_str())).collect();
    runs.sort();
    assert_eq!(runs, [
        (5000, "/p/run 10 3"), (5000, "/p/run 100"), (5010, "/p/run 2"), (5100, "/p/run 50"), (5150, "/p/stay a"), (5150, "/p/stay c"),
    ]);
    assert_eq!(world.state("b.service"), "active/exited success");
    assert_eq!(world.state("fails.service"), "failed/failed exit-code");
    assert_eq!(world.state("needs.service"), "inactive/dead success");
    assert_eq!(world.state("multi-user.target"), "active/active success");
    assert_eq!(world.units.system_state(), "degraded");
    assert!(world.said("fails.service: Main process exited, code=exited, status=3/NOTIMPLEMENTED"));
    assert!(world.said("Dependency failed for needs.service."));
    // A stop goes to those that require the unit, and what is after it stops first.
    assert_eq!(world.ask("stop b.service", 1000), "job b.service stop done success\nok\n");
    assert_eq!(world.state("a.service"), "inactive/dead success");
    assert_eq!(world.state("c.service"), "active/running success");
    assert_eq!(world.ask("start needs.service gone.service nosuch.service", 1000),
        "refused gone.service masked \"Unit gone.service is masked.\"\nrefused nosuch.service not-found \"Unit nosuch.service not found.\"\n\
         job needs.service start dependency success\nok\n");
}

#[test]
fn circles_do_not_hold_the_start() {
    let mut world = World::boot("circle", &[
        ("a.service", "[Unit]\nAfter=b.service\n[Service]\nExecStart=/p/stay a"),
        ("b.service", "[Unit]\nAfter=c.service\n[Service]\nExecStart=/p/stay b"),
        ("c.service", "[Unit]\nAfter=a.service\n[Service]\nExecStart=/p/stay c"),
        ("i.service", "[Service]\nType=idle\nExecStart=/p/stay i"),
        ("p.service", "[Unit]\nAfter=q.service\n[Service]\nExecStart=/p/stay p"),
        ("q.service", "[Unit]\nAfter=p.service\n[Service]\nExecStart=/p/stay q"),
        ("x.service", "[Unit]\nRequires=y.service\nAfter=y.service\n[Service]\nExecStart=/p/stay x"),
        ("y.service", "[Unit]\nRequires=x.service\nAfter=x.service\n[Service]\nExecStart=/p/stay y"),
        ("multi-user.target.wants/a.service", "-> ../a.service"),
        ("multi-user.target.wants/b.service", "-> ../b.service"),
        ("multi-user.target.wants/c.service", "-> ../c.service"),
        ("multi-user.target.wants/x.service", "-> ../x.service"),
    ]);
    world.go(1000);
    assert_eq!(world.state("multi-user.target"), "active/active success");
    assert_eq!(world.m.runs.len(), 2, "{:?}", world.m.runs);
    assert!(world.said("Found ordering cycle on") && world.said("deleted to break ordering cycle"), "{:?}", world.m.log);
    // An idle service waits for the others, but does not keep a circle of two requests from its end.

    assert_eq!(world.ask("start i.service p.service q.service", 100).matches(" start done success").count(), 3);
    let answer = world.ask("start x.service", 10);
    assert_eq!(answer, "refused x.service cycle \"Transaction order is cyclic. See system logs for details.\"\nok\n");
}

#[test]
fn restarts_have_a_delay_and_a_limit() {
    let mut world = World::new("restart", &[
        ("r.service", "[Service]\nExecStart=/p/run 10 1\nRestart=on-failure"),
        ("s.service", "[Unit]\nStartLimitIntervalSec=0\n[Service]\nExecStart=/p/crash 100\nRestart=always\nRestartSec=1s\nRestartPreventExitStatus=5"),
        ("n.service", "[Service]\nExecStart=/p/run 10 5\nRestart=always\nRestartPreventExitStatus=5"),
    ]);
    assert_eq!(world.ask("start r.service", 5), "job r.service start done success\nok\n");
    world.go(5000);
    let times: Vec<u64> = world.m.runs.iter().map(|(at, ..)| at - 5000).collect();
    assert_eq!(times, [0, 110, 220, 330, 440]);
    assert_eq!(world.state("r.service"), "failed/failed exit-code");
    assert!(world.said("r.service: Scheduled restart job, restart counter is at 5.") && world.said("r.service: Start request repeated too quickly."));
    assert_eq!(world.ask("reset-failed r.service", 0), "ok\n");
    assert_eq!(world.state("r.service"), "inactive/dead success");
    world.m.runs.clear();
    world.ask("start s.service n.service", 10_000);
    assert_eq!(world.m.runs.iter().filter(|(_, unit, _)| unit == "s.service").count(), 10);
    assert_eq!(world.state("n.service"), "failed/failed exit-code");
    // A stop while it waits for its next start is the end of it.
    world.go(300);
    assert_eq!(world.state("s.service"), "activating/auto-restart signal");
    assert_eq!(world.ask("stop s.service", 5000), "job s.service stop done success\nok\n");
    assert_eq!(world.state("s.service"), "inactive/dead success");
}

#[test]
fn each_type_is_up_at_its_own_time() {
    let mut world = World::new("types", &[
        ("exec.service", "[Service]\nType=exec\nExecStart=/p/missing"),
        ("simple.service", "[Service]\nExecStart=/p/missing"),
        ("notify.service", "[Service]\nType=notify\nExecStart=/p/ready 300\nExecStartPost=/p/run 100\nExecReload=/p/run 20\nTimeoutStartSec=2"),
        ("mute.service", "[Service]\nType=notify\nExecStart=/p/stay\nTimeoutStartSec=2"),
        ("hands-on.service", "[Unit]\nPropagatesReloadTo=plain.service\n[Service]\nExecStart=/p/stay\nExecReload=/p/run 1"),
        ("plain.service", "[Service]\nExecStart=/p/stay"),
        ("early.service", "[Service]\nType=notify\nExecStart=/p/run 5"),
        ("fork.service", "[Service]\nType=forking\nPIDFile=/run/f.pid\nExecStart=/p/fork 50 /run/f.pid"),
        ("nofile.service", "[Service]\nType=forking\nPIDFile=/run/g.pid\nExecStart=/p/fork 50 /run/other\nTimeoutStartSec=1"),
        ("skip.service", "[Service]\nType=oneshot\nExecCondition=/p/run 1 1\nExecStart=/p/stay"),
        ("cond.service", "[Unit]\nConditionPathExists=/nope\n[Service]\nExecStart=/p/stay"),
        ("assert.service", "[Unit]\nAssertPathExists=/nope\n[Service]\nExecStart=/p/stay"),
        ("minus.service", "[Service]\nType=oneshot\nExecStart=-/p/run 1 4\nExecStart=/p/run 1"),
        ("dynamic.service", "[Service]\nDynamicUser=yes\nExecStart=/p/stay"),
    ]);
    for (unit, ms, answer, state) in [
        ("exec", 100, "failed exit-code", "failed/failed exit-code"),
        ("simple", 0, "done success", "failed/failed exit-code"),
        ("mute", 2100, "failed timeout", "failed/failed timeout"),
        ("early", 100, "failed protocol", "failed/failed protocol"),
        ("fork", 60, "done success", "active/running success"),
        ("nofile", 1100, "failed timeout", "failed/failed timeout"),
        ("skip", 100, "done success", "inactive/dead success"),
        ("cond", 10, "done success", "inactive/dead success"),
        ("assert", 10, "assert success", "inactive/dead success"),
        ("minus", 10, "done success", "inactive/dead success"),
    ] {
        let said = world.ask(&format!("start {unit}.service"), ms);
        assert_eq!((said, world.state(&format!("{unit}.service"))), (format!("job {unit}.service start {answer}\nok\n"), state.to_string()));
    }
    assert_eq!(world.ask("start notify.service", 350), "waits\n");
    assert_eq!(world.state("notify.service"), "activating/start-post success");
    world.go(50);
    assert_eq!(world.state("notify.service"), "active/running success");
    assert_eq!(world.ask("reload notify.service", 5), "waits\n");
    assert_eq!(world.state("notify.service"), "reloading/reload success");
    world.go(50);
    assert_eq!(world.state("notify.service"), "active/running success");
    world.ask("start hands-on.service plain.service", 5);
    assert_eq!(world.ask("reload hands-on.service", 5), "job hands-on.service reload done success\nok\n");
    assert!(world.units.jobs.is_empty(), "{:?}", world.units.jobs);
    assert!(world.ask("start dynamic.service", 5).starts_with("refused dynamic.service bad-setting"));
    assert!(world.said("DynamicUser= is not done here"));
    assert!(world.said("cond.service skipped, unmet condition check ConditionPathExists=/nope"));
}

#[test]
fn a_stop_ends_with_kill() {
    let mut world = World::new("stop", &[
        ("deaf.service", "[Service]\nExecStart=/p/deaf\nExecStop=/p/run 10\nTimeoutStopSec=2"),
        ("watch.service", "[Service]\nType=notify\nWatchdogSec=1\nExecStart=/p/ready 1\nTimeoutStopSec=3"),
        ("long.service", "[Service]\nRuntimeMaxSec=5\nExecStart=/p/stay"),
        ("bound.service", "[Unit]\nBindsTo=long.service\nAfter=long.service\n[Service]\nExecStart=/p/stay"),
        ("told.service", "[Unit]\n[Service]\nType=oneshot\nExecStart=/p/run 1"),
    ]);
    world.write("long.service.d/x.conf", "[Unit]\nOnFailure=told.service");
    world.reload();
    world.ask("start deaf.service watch.service bound.service", 100);
    assert_eq!(world.ask("stop deaf.service", 1000), "waits\n");
    world.go(1100);
    assert_eq!(world.state("deaf.service"), "failed/failed timeout");
    assert_eq!(world.state("watch.service"), "failed/failed watchdog");
    world.go(3000);
    assert_eq!(world.state("long.service"), "failed/failed timeout");
    assert_eq!(world.state("bound.service"), "inactive/dead success");
    let at = world.ran().iter().position(|words| *words == "/p/run 1").unwrap();
    let environment = &world.m.environments[at];
    assert!(environment.contains(&("MONITOR_UNIT".into(), "long.service".into())) && environment.contains(&("MONITOR_SERVICE_RESULT".into(), "timeout".into())));
}

#[test]
fn timers() {
    let mut world = World::new("timers", &[
        ("job.service", "[Service]\nType=oneshot\nExecStart=/p/run 100"),
        ("a.timer", "[Timer]\nOnActiveSec=1s\nOnUnitActiveSec=2s\nUnit=job.service"),
        ("b.service", "[Service]\nExecStart=/p/run 1"),
        ("b.timer", "[Timer]\nOnBootSec=1\nOnCalendar=*:0/10\nPersistent=yes"),
        ("bad.service", "[Service]\nExecStart=/p/run 1 1"),
        ("bad.timer", "[Timer]\nOnUnitInactiveSec=0\nOnActiveSec=0"),
        ("none.timer", "[Timer]\nOnActiveSec=1"),
        ("empty.timer", "[Timer]"),
    ]);
    assert_eq!(world.ask("start a.timer", 7500), "job a.timer start done success\nok\n");
    let times: Vec<u64> = world.m.runs.iter().map(|(at, ..)| at - 5000).collect();
    assert_eq!(times, [1000, 3000, 5000, 7000]);
    world.ask("stop a.timer", 10_000);
    world.m.runs.clear();
    // It is 12:00:22, and the time after the start of the machine is over.
    world.ask("start b.timer", 1_200_000);
    let times: Vec<u64> = world.m.runs.iter().map(|(at, ..)| at / 1000).collect();
    assert_eq!(times, [22, 600, 1200]);
    let rows = world.ask("list-timers", 0);
    assert!(rows.contains("1798720200000000 1798719600000000 b.timer b.service\n"), "{rows}");
    // Somebody sets the clock an hour back.
    world.m.skew -= 3_600 * SECOND as i64;
    world.m.runs.clear();
    world.go(1_200_000);
    assert_eq!(world.m.runs.len(), 2);
    world.ask("stop b.timer", 0);
    // The unit cannot run any more, and the timer gives init its rest all the same.
    world.ask("start bad.timer", 60_000);
    assert_eq!(world.ask("start none.timer", 10), "job none.timer start failed resources\nok\n");
    assert!(world.said("none.timer: Refusing to start, unit none.service to trigger not loaded."));
    assert!(world.ask("start empty.timer", 10).contains("bad-setting"));
}

#[test]
fn sockets() {
    let mut world = World::new("sockets", &[
        ("s.socket", "[Socket]\nListenStream=7\nListenFIFO=/run/f\nFileDescriptorName=web"),
        ("s.service", "[Service]\nExecStart=/p/stay"),
        ("t.socket", "[Socket]\nListenStream=8\nAccept=yes\nMaxConnections=2"),
        ("t@.service", "[Service]\nExecStart=/p/run 1000\nStandardInput=socket"),
        ("f.socket", "[Socket]\nListenStream=9"),
        ("f.service", "[Service]\nExecStart=/p/run 1 1"),
    ]);
    world.ask("start s.socket", 10);
    assert_eq!((world.state("s.socket"), world.state("s.service")), ("active/listening success".into(), "inactive/dead success".into()));
    let descriptor = world.units.listening().next().unwrap();
    world.units.incoming(&mut world.m, descriptor);
    world.go(10);
    assert_eq!((world.state("s.socket"), world.state("s.service")), ("active/running success".into(), "active/running success".into()));
    assert_eq!(world.m.sockets[0], [(50, "web".to_string()), (51, "web".to_string())]);
    assert_eq!(world.units.listening().count(), 0);
    world.ask("stop s.service", 10);
    assert_eq!(world.state("s.socket"), "active/listening success");
    world.ask("stop s.socket", 10);
    assert_eq!(world.m.closed, [50, 51]);

    world.ask("start t.socket", 10);
    world.m.waiting = 3;
    for left in [2, 1, 0] {
        world.units.incoming(&mut world.m, 50);
        assert_eq!(world.m.waiting, left);
    }
    world.go(10);
    assert_eq!(world.state("t@0-127.0.0.1:7-127.0.0.1:9.service"), "active/running success");
    assert_eq!(world.state("t@2-127.0.0.1:7-127.0.0.1:9.service"), "none");
    assert!(world.said("t.socket: Too many incoming connections (2), dropping connection."));
    world.go(2000);
    assert_eq!(world.state("t@0-127.0.0.1:7-127.0.0.1:9.service"), "none");
    assert_eq!(world.units.connections("t.socket"), 0);
    assert_eq!(world.m.closed.len(), 5);
    world.ask("stop t.socket", 10);

    // Each start fails while the message is still there.
    world.ask("start f.socket", 10);
    for _ in 0..10 {
        let Some(descriptor) = world.units.listening().next() else { break };
        world.units.incoming(&mut world.m, descriptor);
        world.go(5);
    }
    assert_eq!(world.state("f.socket"), "failed/failed service-start-limit-hit");
}

#[test]
fn files_read_again_leave_services_up() {
    let mut world = World::boot("reload", &[
        ("a.service", "[Service]\nExecStart=/p/stay old\nExecStop=/p/run 1"),
        ("b.service", "[Service]\nExecStart=/p/stay b"),
    ]);
    world.ask("start a.service b.service", 10);
    let pid = world.units.unit("a.service").unwrap().run.main;
    world.write("a.service", "[Service]\nExecStart=/p/stay new");
    std::fs::remove_file(world.root.join("etc/systemd/system/b.service")).unwrap();
    assert!(world.ask("show a.service", 0).contains("NeedDaemonReload=yes\n"));
    assert_eq!(world.ask("daemon-reload", 10), "ok\n");
    assert_eq!(world.units.unit("a.service").unwrap().run.main, pid);
    assert_eq!((world.state("a.service"), world.state("b.service")), ("active/running success".into(), "active/running success".into()));
    // How it stops is known from its start.
    world.ask("restart a.service", 100);
    assert_eq!(world.ran()[2..], ["/p/run 1", "/p/stay new"]);
    assert_eq!(world.ask("stop b.service", 10), "job b.service stop done success\nok\n");
    assert!(world.ask("start b.service", 10).contains("Unit b.service not found."));
}

#[test]
fn services_of_the_table_are_units() {
    let mut world = World::new("table", &[
        ("crond.service", "[Service]\nExecStart=/p/stay"),
        ("sshd.service", "-> /dev/null"),
        ("mine.service", "[Unit]\nAfter=net.service\nWants=net.service\n[Service]\nExecStart=/p/stay"),
        ("multi-user.target.wants/mine.service", "-> ../mine.service"),
    ]);
    for name in ["crond", "sshd", "net"] { world.m.tables.insert(name.into(), table("running")); }
    world.m.tables.get_mut("net").unwrap().coming = true;
    world.m.tables.get_mut("net").unwrap().state = "stopped".into();
    world.units.begin(&mut world.m);
    world.go(1000);
    assert_eq!(world.state("mine.service"), "inactive/dead success");
    world.m.tables.insert("net".into(), table("running"));
    world.go(1000);
    assert_eq!(world.state("mine.service"), "active/running success");
    assert_eq!(world.state("cron.service"), "none");
    assert_eq!(world.ask("restart cron.service", 10), "job crond.service restart done success\nok\n");
    assert_eq!(world.m.asked, ["restart crond"]);
    assert!(world.ask("start sshd.service", 10).contains("masked") || world.state("sshd.service").starts_with("active"));
    assert!(world.ask("disable runtime=yes -- cron.service", 0).starts_with("failed"));
    assert!(world.ask("show cron.service", 0).contains("UnitFileState=enabled\n"));
    assert_eq!(world.ask("disable cron.service", 0), "disabled cron.service\nok\n");
    assert!(world.ask("show cron.service", 0).contains("UnitFileState=disabled\n"));
}

/// A link to a template hangs an instance on the unit: that of the unit, or one with the unit's name.
#[test]
fn a_template_is_hung_on_a_template() {
    let mut world = World::new("hung", &[
        ("a@.target", "[Unit]"),
        ("b@.service", "[Service]\nExecStart=/p/stay\n[Install]\nWantedBy=a@.target"),
        ("graphical.target.wants/b@.service", "-> ../b@.service"),
        ("a@y.target.wants/b@k.service", "-> ../b@.service"),
    ]);
    assert!(world.ask("enable b@.service", 0).starts_with("made"));
    for (target, services) in [("a@x.target", &["b@x.service"][..]), ("a@y.target", &["b@k.service", "b@y.service"]), ("graphical.target", &["b@graphical.service"])] {
        world.ask(&format!("start {target}"), 10);
        for name in services { assert_eq!(world.state(name), "active/running success", "{name}"); }
    }
}

#[test]
fn links_of_unit_files_by_requests() {
    let mut world = World::new("enable", &[("a.service", &format!("[Service]\nExecStart=/p/stay\n{WANTED}")), ("/usr/lib/systemd/system/b.service", "[Service]\nExecStart=/p/stay")]);
    let folder = world.root.join("etc/systemd/system");
    let answer = world.ask("enable a.service", 0);
    assert_eq!(answer, format!("made {}/multi-user.target.wants/a.service /etc/systemd/system/a.service\nok\n", folder.display()));
    assert!(world.ask("list-unit-files", 0).contains("a.service enabled"));
    world.ask("start multi-user.target", 10);
    assert_eq!(world.state("a.service"), "active/running success");
    assert!(world.ask("enable b.service", 0).contains("no-install\n"));
    assert!(world.ask("mask b.service", 0).contains("made"));
    assert!(world.ask("start b.service", 0).starts_with("refused b.service masked"));
    assert!(world.ask("mask rescue.target", 0).contains("made"));
    assert!(world.ask("set-default rescue.target", 0).starts_with("failed"));
    assert!(world.ask("set-default graphical.target", 0).starts_with("made /etc/systemd/system/default.target"));
    assert!(world.ask("show", 0).contains("DefaultUnit=graphical.target\n"));
    let files = world.ask("list-unit-files", 0);
    assert!(files.contains("default.target alias") && files.contains("graphical.target static"), "{files}");
    assert!(world.ask("show graphical.target", 0).contains("UnitFileState=static\n"));
    assert!(world.ask("disable a.service", 0).contains("removed"));
    assert_eq!(world.state("a.service"), "active/running success");
    assert!(world.ask("fly a.service", 0).starts_with("error no such request"));
    assert!(world.ask("start mode=odd a.service", 0).starts_with("error"));
}

#[test]
fn units_are_hung_on_targets_without_a_file() {
    let mut world = World::new("hang", &[
        ("a.service", "[Service]\nExecStart=/p/stay"),
        ("t@.service", "[Service]\nExecStart=/p/stay"),
        ("/usr/lib/systemd/system/b.service", "[Service]\nExecStart=/p/stay"),
        ("own.target", "[Unit]"),
    ]);
    let made = "made /etc/systemd/system/multi-user.target.wants/a.service /etc/systemd/system/a.service\nmade /etc/systemd/system/multi-user.target.wants/b.service /usr/lib/systemd/system/b.service\nok\n";
    assert_eq!(world.ask("add-wants -- multi-user.target a.service b.service", 0), made);
    assert_eq!(world.ask("add-wants -- multi-user.target a.service b.service", 0), "ok\n");
    assert!(world.ask("add-requires -- graphical.target t@one.service", 0).starts_with("made /etc/systemd/system/graphical.target.requires/t@one.service"));
    assert!(world.ask("add-wants -- own.target a.service", 0).starts_with("made"));
    for wrong in ["graphical.target t@.service", "graphical.target a.service no.service", "no.target a.service"] {
        assert!(world.ask(&format!("add-wants -- {wrong}"), 0).starts_with("failed"), "{wrong}");
    }
    assert!(!world.root.join("etc/systemd/system/graphical.target.wants").exists());
    world.ask("start multi-user.target", 10);
    for name in ["a.service", "b.service"] { assert_eq!(world.state(name), "active/running success"); }
}

/// The administrator takes a link of the vendor's away with one of the same name that leads to nothing.
#[test]
fn a_link_to_nothing_hides_one_of_a_later_folder() {
    let vendor = "/usr/lib/systemd/system/multi-user.target.wants";
    let mut world = World::boot("hide", &[
        ("a.service", "[Service]\nExecStart=/p/stay"),
        ("b.service", "[Service]\nExecStart=/p/stay"),
        (&format!("{vendor}/a.service"), "-> /etc/systemd/system/a.service"),
        (&format!("{vendor}/b.service"), "-> /etc/systemd/system/b.service"),
        ("multi-user.target.wants/a.service", "-> /dev/null"),
    ]);
    world.go(10);
    assert_eq!((world.state("a.service"), world.state("b.service")), ("none".into(), "active/running success".into()));
}

#[test]
fn the_end_of_the_machine_stops_units_in_order() {
    let mut world = World::boot("end", &[
        ("a.service", "[Service]\nExecStart=/p/stay\nExecStop=/p/run 100 a"),
        ("b.service", "[Unit]\nAfter=a.service\n[Service]\nExecStart=/p/stay\nExecStop=/p/run 100 b\nRestart=always"),
        ("deaf.service", "[Service]\nExecStart=/p/deaf\nTimeoutStopSec=1"),
        ("b.timer", "[Timer]\nOnUnitInactiveSec=0\nOnActiveSec=1h"),
        ("multi-user.target.wants/a.service", "-> ../a.service"),
        ("multi-user.target.wants/b.service", "-> ../b.service"),
        ("timers.target.wants/b.timer", "-> ../b.timer"),
    ]);
    world.ask("start deaf.service", 100);
    world.m.runs.clear();
    world.units.stop_all(&mut world.m);
    world.go(500);
    assert_eq!(world.ran(), ["/p/run 100 b", "/p/run 100 a"]);
    assert!(!world.units.all_stopped());
    world.go(1000);
    assert!(world.units.all_stopped() && world.m.processes.is_empty());
    world.units.resume(&mut world.m);
    world.go(100);
    assert_eq!((world.state("a.service"), world.state("b.timer")), ("active/running success".into(), "active/running success".into()));
    world.ask("start reboot.target", 100);
    assert_eq!(world.m.levels, [Level::Reboot]);
}

/// Whatever the files say, init has its rest and its answers.
#[test]
fn damaged_files_at_random() {
    let texts = [
        "[Unit]\nDescription=x\nAfter=b.service c.timer\nRequires=b.service\nConflicts=d.socket\n[Service]\nType=notify\nExecStart=/p/ready 5\nRestart=always\nRestartSec=0\nWatchdogSec=1ms\n[Install]\nWantedBy=multi-user.target\n",
        "[Unit]\nBefore=a.service\nBindsTo=a.service\nUpholds=c.timer\nOnFailure=a.service\n[Service]\nExecStartPre=/p/run 1\nExecStart=/p/run 3 1\nExecStopPost=-/p/run 1\nTimeoutSec=0\nKillMode=mixed\n",
        "[Unit]\nPartOf=a.service\nStopWhenUnneeded=yes\n[Timer]\nOnActiveSec=0\nOnUnitInactiveSec=0\nOnCalendar=*:*:*\nUnit=b.service\n",
        "[Unit]\nStartLimitBurst=0\n[Socket]\nListenStream=/run/x\nListenDatagram=@y\nService=a.service\n",
        "[Unit]\nRequires=a.service c.timer d.socket\nAfter=a.service\nAllowIsolate=yes\nOnSuccess=e.target\n",
    ];
    let names = ["a.service", "b.service", "c.timer", "d.socket", "e.target"];
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let parts: Vec<&str> = texts.iter().flat_map(|text| text.split_inclusive(['\n', '=', ' '])).collect();
    for round in 0..400 {
        let mut files: Vec<(&str, String)> = Vec::new();
        for (name, text) in names.iter().zip(texts) {
            let mut bytes = text.as_bytes().to_vec();
            for _ in 0..random(4) {
                let at = random(bytes.len());
                match random(4) {
                    0 => bytes[at] = [b'\\', b'"', b'%', b'\n', b'[', b'=', b' ', 0x7f][random(8)],
                    1 => bytes.truncate(at.max(1)),
                    2 => { let part = parts[random(parts.len())]; bytes.splice(at..at, part.bytes()); }
                    _ => { let end = (at + random(20)).min(bytes.len()); if bytes.len() > end - at + 1 { bytes.drain(at..end); } }
                }
            }
            files.push((name, String::from_utf8_lossy(&bytes).into_owned()));
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (*name, text.as_str())).collect();
        let mut world = World::new("damage", &files);
        for name in names { world.write(&format!("multi-user.target.wants/{name}"), &format!("-> ../{name}")); }
        world.reload();
        world.m.forgiving = true;
        world.units.begin(&mut world.m);
        world.go(3000);
        for verb in ["restart", "stop", "reload-or-restart", "start mode=isolate", "kill signal=KILL", "show"] {
            let answer = world.ask(&format!("{verb} {}", names[random(5)]), 500);
            assert!(answer.ends_with("ok\n") || answer.ends_with("waits\n") || answer.starts_with("error"), "{round} {verb}: {answer}");
        }
        world.ask("daemon-reload", 500);
        world.units.stop_all(&mut world.m);
        world.go(200_000);
        assert!(world.units.all_stopped(), "round {round}: {:?}", world.units.jobs);
    }
}

/// Many units cost their number, and not its square.
#[test]
fn thousands_of_units() {
    let mut world = World::new("many", &[]);
    for n in 0..3000 {
        world.write(&format!("u{n}.service"), &format!("[Unit]\nAfter=u{}.service\n[Service]\nType=oneshot\nExecStart=/p/run 0", n / 2));
        world.write(&format!("multi-user.target.wants/u{n}.service"), &format!("-> ../u{n}.service"));
    }
    world.reload();
    let began = std::time::Instant::now();
    world.units.begin(&mut world.m);
    world.go(10_000);
    assert_eq!(world.m.runs.len(), 3000);
    assert_eq!(world.state("multi-user.target"), "active/active success");
    assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
    eprintln!("3000 units: {:?}", began.elapsed());
}
