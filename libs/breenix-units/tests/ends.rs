//! Whatever units ask of each other, init finds an end: of a request, of a job, of a wait, and of the machine.
mod world;

use breenix_units::{
    load::{answer, look, Found, ANSWER},
    manager::Kind,
    span::SECOND,
};
use world::World;

const STAY: &str = "[Service]\nExecStart=/p/stay\n";

#[test]
fn units_that_contradict_each_other_are_refused_or_left_out() {
    let mut world = World::boot("contradict", &[
        // t starts without a hard wish for either, and b and c need each other.
        ("t.target", "[Unit]\nWants=a.service b.service"),
        ("a.service", &format!("[Unit]\nConflicts=b.service\n{STAY}")),
        ("b.service", &format!("[Unit]\nRequires=c.service\n{STAY}")),
        ("c.service", &format!("[Unit]\nRequires=b.service\n{STAY}")),
        ("n.target", "[Unit]\nRequires=a.service b.service"),
        // It would stop what it needs.
        ("d.service", &format!("[Unit]\nRequires=e.service\nConflicts=f.service\n{STAY}")),
        ("e.service", &format!("[Unit]\nBindsTo=f.service\n{STAY}")),
        ("f.service", STAY),
        ("w.target", "[Unit]\nWants=d.service"),
        ("later.target", "[Unit]\nRequires=e.service\nWants=a.service"),
        ("g.service", &format!("[Unit]\nConflicts=e.service\n{STAY}")),
    ]);
    assert_eq!(world.ask("start t.target", 100), "job t.target start done success\nok\n");
    assert_eq!(["a", "b", "c"].map(|name| world.state(&format!("{name}.service")).starts_with("active")), [true, false, false]);
    assert!(world.said("b.service: left out of the start of t.target, because a.service conflicts with b.service, and a.service starts"), "{:?}", world.m.log);
    let answer = world.ask("start n.target", 100);
    assert!(answer.starts_with("refused n.target conflict ") && answer.contains("n.target needs both a.service and b.service, and the two conflict"), "{answer}");
    let answer = world.ask("start d.service", 100);
    assert!(answer.contains("refused d.service conflict") && answer.contains("d.service needs both d.service and f.service"), "{answer}");
    assert_eq!(world.ask("start w.target", 100), "job w.target start done success\nok\n");
    assert_eq!(world.state("d.service"), "inactive/dead success");
    // What runs already gives way to what is asked for now.
    world.ask("start e.service", 100);
    assert_eq!(world.ask("start g.service", 100), "job g.service start done success\nok\n");
    assert_eq!(world.state("e.service"), "inactive/dead success");
    assert_eq!(world.ask("start later.target", 100), "job later.target start done success\nok\n");
    assert_eq!((world.state("e.service"), world.state("g.service")), ("active/running success".into(), "inactive/dead success".into()));
}

/// A timer, a socket, and a restart wait for the end of a job. None of its ends may leave them waiting.
#[test]
fn every_end_of_a_job_lets_its_triggers_wait_again() {
    let mut world = World::boot("triggers", &[
        // Done without a start, timeout, failed, dependency, and assert.
        ("skipped.service", &format!("[Unit]\nConditionPathExists=/no\n{STAY}")),
        ("late.service", &format!("[Unit]\nJobTimeoutSec=1\nAfter=slow.service\n{STAY}")),
        ("slow.service", "[Service]\nType=oneshot\nTimeoutStartSec=infinity\nExecStart=/p/stay"),
        ("fails.service", "[Unit]\nStartLimitIntervalSec=0\n[Service]\nExecStart=/p/refuse"),
        ("needs.service", &format!("[Unit]\nRequires=broken.service\nAfter=broken.service\n{STAY}")),
        ("broken.service", "[Unit]\nStartLimitIntervalSec=0\n[Service]\nType=oneshot\nExecStart=/p/run 1 1"),
        ("asserts.service", &format!("[Unit]\nAssertPathExists=/no\n{STAY}")),
        ("canceled.service", &format!("[Unit]\nAfter=slow.service\n{STAY}")),
        ("off.service", &format!("[Unit]\nConflicts=canceled.service\n{STAY}")),
    ]);
    world.ask("start wait=no slow.service", 10);
    let names = ["skipped", "late", "fails", "needs", "asserts", "canceled"];
    for name in names {
        world.write(&format!("{name}.timer"), "[Timer]\nOnActiveSec=1\nOnUnitActiveSec=5\nOnCalendar=*:0/1");
        world.write(&format!("{name}.socket"), &format!("[Socket]\nListenStream=/run/{name}\n"));
    }
    world.ask("daemon-reload", 0);
    for name in names {
        for kind in ["timer", "socket"] {
            assert_eq!(world.ask(&format!("start {name}.{kind}"), 0), format!("job {name}.{kind} start done success\nok\n"));
            let sub = if kind == "timer" { world.go(1100); "waiting" } else {
                let descriptor = world.units.listening().next().unwrap();
                world.units.incoming(&mut world.m, descriptor);
                world.go(10);
                "listening"
            };
            // The first one lets a request cancel the job, and the second one the start of another unit.
            if name == "canceled" { world.ask(if kind == "timer" { "cancel" } else { "start off.service" }, 10); }
            world.go(1100);
            assert_eq!(world.state(&format!("{name}.{kind}")), format!("active/{sub} success"), "{:?}", world.m.log);
            assert!(!world.units.unit(&format!("{name}.service")).unwrap().active.is_up());
            world.ask(&format!("stop {name}.{kind}"), 0);
            if name == "canceled" && kind == "timer" { world.ask("start wait=no slow.service", 10); }
        }
    }
}

/// As Debian 13 does it: a start that fails is over at once for whoever waits for it, and the service is tried again
/// all the same.
#[test]
fn a_start_that_fails_is_over_and_the_service_starts_again() {
    let again = "Restart=on-failure\nRestartSec=1\n";
    let kinds = [
        ("oneshot", "Type=oneshot\nExecStart=/p/run 1 1"), ("exec", "Type=exec\nExecStart=/p/missing"), ("notify", "Type=notify\nExecStart=/p/run 1 1"),
        ("forking", "Type=forking\nExecStart=/p/run 1 1"), ("pre", "ExecStartPre=/p/run 1 1\nExecStart=/p/stay"), ("post", "ExecStart=/p/stay\nExecStartPost=/p/run 1 1"),
        ("refused", "ExecStart=/p/refuse"),
    ];
    let mut files = Vec::new();
    for (name, text) in kinds {
        files.push((format!("{name}.service"), format!("[Unit]\nStartLimitBurst=3\nStartLimitIntervalSec=60\n[Service]\n{text}\n{again}")));
        files.push((format!("{name}-w.service"), format!("[Unit]\nAfter={name}.service\nWants={name}.service\n{STAY}")));
        files.push((format!("{name}-r.service"), format!("[Unit]\nAfter={name}.service\nRequires={name}.service\n{STAY}")));
    }
    files.push(("sees.service".into(), format!("[Unit]\nRequisite=oneshot.service\nAfter=oneshot.service\n{STAY}")));
    files.push(("ends.service".into(), format!("[Unit]\nStartLimitIntervalSec=0\n[Service]\nExecStart=/p/run 5 1\nExecStopPost=/p/run 500\n{again}")));
    let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (name.as_str(), text.as_str())).collect();
    let mut world = World::boot("failed", &files);
    for (name, _) in kinds {
        let unit = format!("{name}.service");
        let result = if name == "refused" { "resources" } else { "exit-code" };
        assert_eq!(world.ask(&format!("start {unit}"), 10), format!("job {unit} start failed {result}\nok\n"));
        assert_eq!(world.state(&unit), format!("activating/auto-restart {result}"));
        world.go(1020);
        assert_eq!((world.units.unit(&unit).unwrap().run.restarts, world.state(&unit)), (1, format!("activating/auto-restart {result}")));
        world.go(3000);
        assert_eq!((world.units.unit(&unit).unwrap().run.restarts, world.state(&unit)), (3, format!("failed/failed {result}")));
        world.ask("reset-failed", 0);
        assert_eq!(world.ask(&format!("start {name}-w.service"), 10), format!("job {name}-w.service start done success\nok\n"));
        world.ask(&format!("stop {unit}"), 10);
        assert_eq!(world.ask(&format!("start {name}-r.service"), 10), format!("job {name}-r.service start dependency success\nok\n"));
        world.ask(&format!("stop {unit}"), 10);
        world.ask("reset-failed", 0);
    }
    // Who only wants to see it up waits for the next try, and does not keep it from that.
    world.ask("start oneshot.service", 10);
    assert_eq!(world.ask("start sees.service", 500), "waits\n");
    world.go(600);
    assert_eq!((world.units.unit("oneshot.service").unwrap().run.restarts, world.state("sees.service")), (1, "inactive/dead success".into()));
    // A service that somebody stops while it ends on its own stays down, and one that is to restart does so.
    world.ask("start ends.service", 10);
    assert_eq!(world.state("ends.service"), "deactivating/stop-post exit-code");
    assert_eq!(world.ask("stop ends.service", 2000), "job ends.service stop done exit-code\nok\n");
    assert_eq!(world.state("ends.service"), "failed/failed exit-code");
    world.ask("start ends.service", 10);
    assert_eq!(world.ask("restart ends.service", 501), "job ends.service start done success\nok\n");
}

#[test]
fn a_restart_that_comes_to_nothing_ends() {
    let flaky = |more: &str, delay: &str| format!("[Unit]\n{more}\n[Service]\nExecStart=/p/run 10 1\nRestart=always\nRestartSec={delay}\n");
    let mut world = World::boot("again", &[
        ("skip.service", &flaky("ConditionPathExists=/there", "1")),
        ("assert.service", &flaky("AssertPathExists=/there", "1")),
        ("needs.service", &flaky("BindsTo=dep.service\nAfter=dep.service", "1")),
        ("dep.service", "[Service]\nType=oneshot\nExecStart=/p/run 1 1"),
        ("never.service", &flaky("", "infinity")),
        ("skip.timer", "[Timer]\nOnActiveSec=1h\nOnUnitInactiveSec=1h"),
    ]);
    world.m.paths.push("/there".into());
    world.ask("start skip.timer skip.service assert.service never.service", 100);
    assert_eq!(world.state("skip.service"), "activating/auto-restart exit-code");
    assert_eq!(world.state("never.service"), "failed/failed exit-code");
    world.m.paths.clear();
    world.go(1500);
    assert_eq!((world.state("skip.service"), world.state("assert.service")), ("inactive/dead success".into(), "failed/failed exit-code".into()));
    assert!(!world.units.units.values().any(|unit| unit.job.is_some()) && world.units.jobs.is_empty());
    assert!(world.ask("start needs.service", 5000).contains("dependency"));
    assert_eq!(world.state("needs.service"), "inactive/dead success");
}

#[test]
fn nothing_starts_once_the_machine_goes_down() {
    let mut world = World::boot("down", &[
        ("slow.service", "[Service]\nExecStart=/p/stay\nExecStop=/p/run 3000 stop"),
        ("again.service", "[Service]\nExecStart=/p/run 10 1\nRestart=always\nRestartSec=1\nStartLimitIntervalSec=0"),
        ("tick.service", "[Service]\nType=oneshot\nExecStart=/p/run 1 tick"),
        ("tick.timer", "[Unit]\nAfter=slow.service\nBefore=slow.service\n[Timer]\nOnActiveSec=1\nOnUnitActiveSec=1"),
        ("s.socket", "[Unit]\nBefore=slow.service\n[Socket]\nListenStream=7"),
        ("s.service", STAY),
        ("fail.service", "[Unit]\nOnFailure=tick.service\n[Service]\nExecStart=/p/deaf\nTimeoutStopSec=1"),
    ]);
    world.ask("start slow.service again.service tick.timer s.socket fail.service", 100);
    assert_eq!(world.state("again.service"), "activating/auto-restart exit-code");
    world.m.runs.clear();
    let descriptor = world.units.listening().next().unwrap();
    world.units.stop_all(&mut world.m);
    world.units.incoming(&mut world.m, descriptor);
    assert!(world.ask("start tick.service", 0).contains("refused tick.service stopping"));
    world.go(10_000);
    assert_eq!(world.ran(), ["/p/run 3000 stop"]);
    assert!(world.units.all_stopped());
    assert!(world.units.units.values().all(|unit| unit.job.is_none() && (unit.active.is_down() || unit.def.name.kind() == "target")));
}

#[test]
fn a_time_that_went_by_while_the_machine_slept_counts_once() {
    let mut world = World::new("slept", &[("n.service", "[Service]\nType=oneshot\nExecStart=/p/run 1"), ("n.timer", "[Timer]\nOnCalendar=*:0/10")]);
    // It is 12:00:05, and 12:10, 12:20, and 12:30 go by.
    world.ask("start n.timer", 1000);
    let slept = 1900 * SECOND;
    world.m.skew += slept as i64;
    world.units.slept(slept);
    world.go(1000);
    assert_eq!(world.m.runs.len(), 1);
    // 12:40 comes, and then somebody sets the clock two hours forward, which is no time that went by.
    world.go(600_000);
    assert_eq!(world.m.runs.len(), 2);
    world.m.skew += 7200 * SECOND as i64;
    world.go(100_000);
    assert_eq!(world.m.runs.len(), 2);
}

#[test]
fn init_shares_no_socket_from_which_it_takes_connections() {
    let mut world = World::new("shared", &[
        ("a.socket", "[Socket]\nListenStream=7\nAccept=yes"),
        ("a@.service", STAY),
        ("b.socket", "[Socket]\nListenFIFO=/run/b"),
        ("b.service", &format!("{STAY}Sockets=a.socket b.socket\n")),
    ]);
    world.ask("start a.socket b.socket b.service", 10);
    assert_eq!(world.m.sockets, [[(50, "b.socket".to_string())]]);
    assert!(world.said("a.socket: not passed on, because init takes its connections (Accept=yes)"));
}

/// Whoever has had a listener can have made it wait, so that init takes connections only from those that it never gave away.
#[test]
fn another_accept_makes_another_listener() {
    let mut world = World::new("accept", &[("x.socket", "[Socket]\nListenStream=/run/x"), ("x.service", "[Service]\nExecStart=/p/run 5"), ("x@.service", STAY)]);
    world.ask("start x.socket", 10);
    world.units.incoming(&mut world.m, 50);
    world.go(100);
    assert_eq!((world.m.sockets.concat(), world.state("x.socket")), (vec![(50, "x.socket".to_string())], "active/listening success".into()));
    world.write("x.socket", "[Socket]\nListenStream=/run/x\nAccept=yes");
    world.m.waiting = 2;
    world.reload();
    assert_eq!((&world.m.closed[..], world.units.listening().count()), (&[50][..], 0));
    world.go(10);
    assert_eq!((world.state("x.socket"), world.m.waiting), ("active/listening success".into(), 2));
    world.units.incoming(&mut world.m, 50);
    world.go(10);
    assert_eq!((world.m.waiting, world.units.connections("x.socket")), (1, 1));
    assert!(world.said("x.socket: Accept= is another one now, and the socket is made anew"));
}

/// The limit closes a socket that asks for one start too many, and no other time than that.
#[test]
fn a_limit_that_was_hit_closes_a_socket_once() {
    let mut world = World::new("limit", &[("x.socket", "[Socket]\nListenStream=7"), ("x.service", "[Unit]\nStartLimitBurst=2\n[Service]\nExecStart=/p/run 1 1")]);
    world.ask("start x.socket", 10);
    for _ in 0..3 {
        assert_eq!(world.state("x.socket"), "active/listening success");
        world.units.incoming(&mut world.m, 50);
        world.go(10);
    }
    assert_eq!(world.state("x.socket"), "failed/failed service-start-limit-hit");
    assert_eq!(world.ask("start x.socket", 10), "job x.socket start done success\nok\n");
    world.reload();
    world.go(10);
    world.ask("stop x.service", 10);
    world.ask("start x.service", 10);
    assert_eq!((world.state("x.service"), world.state("x.socket")), ("failed/failed exit-code".into(), "active/listening success".into()));
}

#[test]
fn a_look_has_limits() {
    let world = World::new("limits", &[]);
    let folder = world.root.join("etc/systemd/system/a.target.wants");
    std::fs::create_dir_all(&folder).unwrap();
    for n in 0..32_768 { std::os::unix::fs::symlink("../b.service", folder.join(format!("b{n}.service"))).unwrap(); }
    assert!(look(&world.root).is_ok_and(|found| answer(Ok(found)).len() < ANSWER));
    std::os::unix::fs::symlink("../b.service", folder.join("c.service")).unwrap();
    let why = "there are more than 32768 units, drop-ins, and links";
    assert_eq!(Found::from_bytes(&answer(look(&world.root))), Err(why.into()));
}

#[test]
fn a_file_is_no_link_and_a_new_one_is_found() {
    let mut world = World::boot("default", &[("default.target", "[Unit]\nDescription=mine\nWants=new.service")]);
    let place = world.root.join("etc/systemd/system/default.target");
    let answer = world.ask("set-default graphical.target", 0);
    assert_eq!(answer, "failed \"File '/etc/systemd/system/default.target' already exists\"\nok\n");
    assert!(std::fs::read_to_string(&place).unwrap().contains("Description=mine"));
    std::fs::remove_file(&place).unwrap();
    assert!(world.ask("set-default graphical.target", 0).starts_with("made"));
    assert_eq!(world.ask("set-default graphical.target", 0), "ok\n");
    assert!(world.ask("set-default rescue.target", 0).starts_with("made"));
    assert_eq!(std::fs::read_link(&place).unwrap(), std::path::Path::new("/usr/lib/systemd/system/rescue.target"));
    // Before the next daemon-reload.
    world.write("new.service", &format!("[Unit]\nWants=other.service\n{STAY}"));
    world.write("other.service", STAY);
    assert_eq!(world.ask("start new.service", 10), "job new.service start done success\nok\n");
    assert_eq!(world.state("other.service"), "active/running success");
}

#[test]
fn only_root_sees_the_text_of_a_closed_file() {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::new("closed", &[
        ("a.service", "[Unit]\nDescription=open\n[Service]\nEnvironment=KEY=word\nExecStart=/p/stay word"),
        ("b.service", "[Unit]\nDescription=secret\nRequires=a.service\n[Service]\nEnvironment=KEY=word\nExecStart=/p/stay word"),
        ("a.service.d/more.conf", "[Service]\nEnvironment=MORE=word"),
    ]);
    let close = |name: &str| std::fs::set_permissions(world.root.join("etc/systemd/system").join(name), std::fs::Permissions::from_mode(0o600)).unwrap();
    close("b.service");
    world.ask("daemon-reload", 0);
    world.ask("start b.service", 10);
    world.root_asks = false;
    assert!(world.ask("show a.service", 0).contains("Environment=KEY=word MORE=word\n"));
    let shown = world.ask("show b.service", 0);
    assert!(shown.contains("ActiveState=active\n") && shown.contains("ActiveEnterTimestampMonotonic=5"), "{shown}");
    assert!(!shown.contains("word") && !shown.contains("secret") && shown.contains(" Requires "), "{shown}");
    let (_, hidden) = shown.split_once("NotShown=").unwrap();
    assert!(["ExecStart", "Environment", "Description"].iter().all(|key| hidden.split_whitespace().any(|name| name == *key)), "{hidden}");
    assert!(!world.ask("list-units", 0).contains("secret"));
    world.root_asks = true;
    assert!(world.ask("show b.service", 0).contains("Environment=KEY=word\n"));
    // One drop-in that is closed is enough.
    std::fs::set_permissions(world.root.join("etc/systemd/system/a.service.d/more.conf"), std::fs::Permissions::from_mode(0o640)).unwrap();
    world.ask("daemon-reload", 0);
    world.root_asks = false;
    assert!(!world.ask("show a.service", 0).contains("word"));
}

/// Thousands of small worlds whose units want, need, and exclude each other at random, with requests while jobs run,
/// services of every type, and commands that fail at every step. `WORLDS` says how many.
#[test]
fn small_worlds_at_random_have_an_end() {
    const RELATIONS: [&str; 14] = [
        "Wants", "Requires", "Requisite", "BindsTo", "PartOf", "Upholds", "Conflicts", "Conflicts", "Before", "After", "OnFailure", "OnSuccess", "PropagatesStopTo", "PropagatesReloadTo",
    ];
    const RUNS: [&str; 9] = ["/p/stay", "/p/stay", "/p/run 20", "/p/run 5 1", "/p/refuse", "/p/missing", "/p/deaf", "/p/crash 3", "/p/run 0"];
    const TYPES: [&str; 6] = ["simple", "exec", "notify", "forking\nPIDFile=/run/pid", "oneshot", "idle"];
    // Those of the stop are marked, because they may still run when nothing starts any more.
    const STEPS: [(&str, &str); 6] = [
        ("ExecCondition", ""), ("ExecStartPre", ""), ("ExecStartPost", ""), ("ExecReload", ""), ("ExecStop", " stop"), ("ExecStopPost", " stop"),
    ];
    const VERBS: [&str; 12] = [
        "start", "start", "stop", "restart", "try-restart", "reload-or-restart", "start mode=isolate", "start mode=fail", "start mode=ignore-dependencies",
        "start wait=no", "reset-failed", "cancel",
    ];
    let names = ["a.service", "b.service", "c.service", "d.service", "e.target", "f.target", "a.timer", "b.socket"];
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let worlds = std::env::var("WORLDS").ok().and_then(|count| count.parse().ok()).unwrap_or(2000);
    for round in 0..worlds {
        let mut texts = Vec::new();
        for name in names {
            let mut text = String::from("[Unit]\nAllowIsolate=yes\n");
            for _ in 0..random(4) { text += &format!("{}={}\n", RELATIONS[random(RELATIONS.len())], names[random(names.len())]); }
            for line in ["StopWhenUnneeded=yes", "ConditionPathExists=/no", "AssertPathExists=/no", "JobTimeoutSec=30ms", "DefaultDependencies=no"] {
                if random(12) == 0 { text += &format!("{line}\n"); }
            }
            text += &match name.split_once('.').unwrap().1 {
                "service" => {
                    let kind = TYPES[random(TYPES.len())];
                    let main = match kind { "notify" => "/p/ready 4", kind if kind.starts_with("forking") => "/p/fork 4 /run/pid", _ => "/p/run 3" };
                    let main = if random(2) == 0 { main } else { RUNS[random(RUNS.len())] };
                    let mut service = format!("[Service]\nType={kind}\nExecStart={main}\nTimeoutStartSec=50ms\nTimeoutStopSec=40ms\nRestartSec={}ms\n", random(3) * 10);
                    for (key, mark) in STEPS { if random(5) == 0 { service += &format!("{key}={}{mark}\n", RUNS[random(RUNS.len())]); } }
                    if random(4) == 0 { service += "RemainAfterExit=yes\n"; }
                    service + ["", "Restart=on-failure\n", "Restart=always\n"][random(3)]
                }
                "timer" => "[Timer]\nOnActiveSec=10ms\nOnUnitInactiveSec=30ms\n".into(),
                "socket" => "[Socket]\nListenStream=/run/b\n".into(),
                _ => String::new(),
            };
            texts.push((name, text));
        }
        let files: Vec<(&str, &str)> = texts.iter().map(|(name, text)| (*name, text.as_str())).collect();
        let mut world = World::new("small", &files);
        for name in &names[..4] { if random(2) == 0 { world.write(&format!("multi-user.target.wants/{name}"), &format!("-> ../{name}")); } }
        world.reload();
        world.units.begin(&mut world.m);
        for _ in 0..8 {
            world.go(random(30) as u64);
            let line = match VERBS[random(VERBS.len())] { "cancel" => "cancel".into(), verb => format!("{verb} {}", names[random(names.len())]) };
            world.ask(&line, 0);
            let descriptor = world.units.listening().next().filter(|_| random(3) == 0);
            if let Some(descriptor) = descriptor { world.units.incoming(&mut world.m, descriptor); }
            if random(12) == 0 {
                let _ = std::fs::remove_file(world.root.join("etc/systemd/system").join(names[random(names.len())]));
                world.reload();
            }
            check(&world, round);
        }
        world.go(2000);
        // From here on only the time goes on. A restart is tried when its pause is over, every job ends, and no unit
        // stays on its way to somewhere.
        let between = |world: &World| -> Vec<(String, &'static str, String, u32)> {
            let on_its_way = world.units.units.iter().filter(|(_, unit)| !unit.active.is_down() && !unit.active.is_up());
            on_its_way.map(|(name, unit)| (name.clone(), unit.sub(), unit.invocation.clone(), unit.run.restarts)).collect()
        };
        let (jobs, before) = (world.units.jobs.clone(), between(&world));
        world.go(21);
        let still = between(&world).into_iter().find(|now| now.1 == "auto-restart" && before.contains(now));
        assert!(still.is_none(), "{round}: {still:?} waits for its restart: {files:?}");
        world.go(2000);
        let still = between(&world).into_iter().find(|now| before.contains(now));
        assert!(still.is_none(), "{round}: {still:?} has no end: {files:?}");
        let still = jobs.iter().find(|(number, _)| world.units.jobs.contains_key(number));
        assert!(still.is_none(), "{round}: {still:?} has no end: {files:?}");
        for unit in world.units.units.values() {
            let name = unit.def.name.as_str();
            let rests = |name: &str| world.units.unit(name).is_none_or(|unit| unit.active.is_down() && unit.job.is_none());
            let of = match name { "a.timer" => "a.service", "b.socket" => "b.service", _ => continue };
            assert!(unit.sub() != "running" || !rests(of), "{round}: {name} waits for {of}: {files:?}");
        }
        check(&world, round);
        world.units.stop_all(&mut world.m);
        let runs = world.m.runs.iter().filter(|(_, _, words)| !words.ends_with(" stop")).count();
        world.go(2000);
        assert!(world.units.all_stopped(), "{round}: {:?} {files:?}", world.units.jobs);
        assert_eq!(world.m.runs.iter().filter(|(_, _, words)| !words.ends_with(" stop")).count(), runs, "{round}: {files:?}");
    }
}

/// Each job has its unit, and each unit with a job has that one.
fn check(world: &World, round: usize) {
    for (number, job) in &world.units.jobs {
        assert_eq!(world.units.units.get(&job.unit).and_then(|unit| unit.job), Some(*number), "{round}: {} {}", job.unit, job.kind.name());
        assert!(job.kind != Kind::Verify || !job.running);
    }
    for (name, unit) in &world.units.units { assert!(unit.job.is_none_or(|job| world.units.jobs.contains_key(&job)), "{round}: {name}"); }
}
