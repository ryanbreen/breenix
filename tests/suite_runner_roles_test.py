"""D4: pin the PID-1 bodies and inventory the admitted GUI role changes."""
import pathlib
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PATH = 'libs/libbreenix/src/suite.rs'
SEQUENCE = 'libs/libbreenix/src/suite_sequence.rs'
BASE = 'a0ee971de81168391d0a45f3a21dfd215f72253c'  # result transport, before roles
MAIN = '242f37ad'  # D4's main basis


def historical(commit, path):
    return subprocess.check_output(['git', 'show', f'{commit}:{path}'], cwd=ROOT, text=True)


def item(source, signature):
    start = source.index(signature)
    brace = source.index('{', start)
    depth = 0
    for i in range(brace, len(source)):
        depth += (source[i] == '{') - (source[i] == '}')
        if depth == 0:
            return source[start:i + 1]
    raise AssertionError(signature)


class RunnerRoles(unittest.TestCase):
    def test_case_death_uses_collection_death_fixture(self):
        suite = (ROOT / 'userspace/programs/src/suite_ui_testing.rs').read_text()
        diagnosis = suite.split('category("diagnosis",', 1)[1].split('    ]),', 1)[0]
        self.assertRegex(diagnosis, r'case\("case-death",[^\n]*diagnosis::case_death\)')
        source = (ROOT / 'userspace/programs/src/uitest_suite/diagnosis.rs').read_text()
        self.assertIn('collection_evidence("collection-death", "crash")', item(source, 'pub fn case_death('))

    def test_result_transport_opens_independently_of_the_live_strip(self):
        source = (ROOT / PATH).read_text()
        body = item(source, 'fn run_case_body(')
        transport = body[body.index('let mut results ='):body.index('// The live strip')]
        self.assertEqual(transport.strip(), '''let mut results = if gui {
        match ResultPipe::new(suite, name, case.checks, case.collects) {
            Ok(pipe) => Some(pipe),
            Err(msg) => return Outcome::Fail { ms: 0, msg: plain(&msg) },
        }
    } else { None };''')
        self.assertLess(body.index('ResultPipe::new('), body.index('let live ='))

    def test_result_writer_stays_blocking(self):
        source = (ROOT / PATH).read_text()
        pipe = item(source, "impl<'a> ResultPipe<'a>")
        constructor = item(pipe, 'fn new(')
        self.assertIn('io::pipe2(', constructor)
        # Only the read end changes flags; pipe2 must not make both ends nonblocking.
        flags = constructor.split('io::pipe2(', 1)[1].split(')', 1)[0]
        self.assertNotIn('O_NONBLOCK', flags)
        self.assertIn('io::fcntl_setfl(reader, status_flags::O_NONBLOCK)', constructor)
        self.assertNotIn('io::fcntl_setfl(writer', source)
        self.assertNotIn('io::fcntl(writer', source)
        writer = item(source, 'pub fn result_record(')
        self.assertEqual(writer.count('io::write('), 1)
        self.assertIn('Ok(n) if n == bytes.len()', writer)

    def test_result_pipe_closes_on_exec(self):
        source = (ROOT / PATH).read_text()
        pipe = item(source, "impl<'a> ResultPipe<'a>")
        constructor = item(pipe, 'fn new(')
        flags = constructor.split('io::pipe2(', 1)[1].split(')', 1)[0]
        self.assertIn('status_flags::O_CLOEXEC', flags.split(' | '))

    def test_spawn_closes_runner_descriptors_before_call_or_exec(self):
        source = (ROOT / 'libs/libbreenix/src/suite_spawn.rs').read_text()
        child = item(source, 'pub fn spawn(').split('ForkResult::Child => {', 1)[1]
        self.assertIn('crate::suite::close_result_output();', child)
        self.assertLess(child.index('crate::suite::close_result_output();'),
                        child.index('if arrange(keep).is_err()'))
        self.assertLess(child.index('if arrange(keep).is_err()'), child.index('match run'))
        arrange = item(source, 'fn arrange(')
        self.assertIn('let mut first = 3;', arrange)
        self.assertIn('io::close_range(first as u32, target as u32 - 1)?;', arrange)
        self.assertIn('first = target + 1;', arrange)
        self.assertIn('io::close_range(first as u32, u32::MAX)?;', arrange)

    def assert_ordered(self, source, *parts):
        for part in parts:
            self.assertIn(part, source)
            source = source.split(part, 1)[1]

    def test_pid_one_cleanup_preserves_the_original_path(self):
        source = (ROOT / PATH).read_text()
        main = historical(MAIN, PATH)
        for signature in ['fn sweep()', 'fn idle(']:
            self.assertEqual(item(source, signature), item(main, signature))
        sequence = (ROOT / SEQUENCE).read_text()
        original = historical(MAIN, SEQUENCE)
        self.assertEqual(item(sequence, 'fn reap_all_pid_one()').replace('fn reap_all_pid_one()', 'fn reap_all()'),
                         item(original, 'fn reap_all()'))

        # 246b5deb moved argv preparation into configure, so both PID 1 owners
        # can use hand_off. Keep the original signal, descriptor and reap path.
        expected = item(original, 'fn hand_off()')
        for old, new in [
            ('if let Some((next, _))', 'if let Some(next)'),
            ('.text(next).text(" FAIL processes outlived SIGKILL")',
             '.text(&next.id).text(" FAIL processes outlived SIGKILL")'),
            ('for (id, path) in after', 'for command in after'),
            (r"""        let mut argv = [path.as_ptr(), core::ptr::null(), core::ptr::null(), core::ptr::null()];
        if let Some(method) = HOSTKEYS.get() {
            argv[1] = b"--hostkeys\0".as_ptr();
            argv[2] = method.as_ptr();
        }
        let _ = process::execv(path, argv.as_ptr());
        let mut line = Line::new();
        line.text("SUITE_SEQUENCE FAIL exec ").text(id);""", """        let mut argv = [core::ptr::null(); 6];
        for (slot, arg) in argv.iter_mut().zip(&command.args) {
            *slot = arg.as_ptr();
        }
        let _ = process::execv(&command.path, argv.as_ptr());
        let mut line = Line::new();
        line.text("SUITE_SEQUENCE FAIL exec ").text(&command.id);"""),
        ]:
            self.assertEqual(expected.count(old), 1)
            expected = expected.replace(old, new)
        self.assertEqual(item(sequence, 'fn hand_off()'), expected)

    def test_scoped_runner_owns_its_transcript_and_descendants(self):
        source = (ROOT / PATH).read_text()
        base = historical(BASE, PATH)
        for signature in ['pub(super) fn emit(', 'fn keep_record_output(']:
            self.assertEqual(item(source, signature), item(base, signature).replace('Fd::STDOUT', 'transcript_output()'))
        self.assertEqual(item(source, 'fn scoped_gui('), """fn scoped_gui(gui: bool) -> bool {
    gui && process::getpid().is_ok_and(|pid| pid.raw() != 1)
}""")
        self.assertEqual(item(source, 'fn sweep_for_role('), """fn sweep_for_role(gui: bool) -> Option<&'static str> {
    if scoped_gui(gui) { descendants::sweep_descendants() } else { sweep() }
}""")
        self.assertEqual(item(source, 'fn detach_transcript('), """fn detach_transcript() {
    let fd = TRANSCRIPT_FD.swap(1, Ordering::Relaxed);
    if fd > 2 { let _ = io::close(Fd::from_raw(fd as u64)); }
}""")
        finish = (ROOT / 'libs/libbreenix/src/suite_finish.rs').read_text()
        # The GUI role, and the runner that is not PID 1 and so ends (#4569).
        self.assertEqual((source + finish).count('process::getpid()'), base.count('process::getpid()') + 2)
        self.assertEqual(item(finish, 'fn is_pid_one('),
                         'fn is_pid_one() -> bool { process::getpid().is_ok_and(|pid| pid.raw() == 1) }')
        self.assertEqual((source + finish).count('if !is_pid_one()'), 2)
        start = item(source, 'fn start_scoped_runner(')
        self.assertIn('process::set_child_subreaper(true)', start)
        self.assertIn('BREENIX_SUITE_TRANSCRIPT_FD', start)
        self.assertIn('if number > 2 { flags | i64::from(io::fd_flags::FD_CLOEXEC) } else { flags & !i64::from(io::fd_flags::FD_CLOEXEC) }', start)
        self.assertEqual(source.count('start_scoped_runner()'), 2)
        self.assertEqual(source.count('scoped_gui('), 3)
        self.assertEqual(source.count('descendants::sweep_descendants()'), 1)
        self.assertEqual(source.count('sweep_for_role('), 3)
        self.assertEqual(source.count('sweep()'), 3)

        runner = item(source, 'pub fn run_with_finalizer(')
        self.assert_ordered(
            runner,
            'let scoped = scoped_gui(self.gui);',
            'if scoped { result_table_error = start_scoped_runner().err(); }',
            'if self.gui {\n            for category in self.categories',
            'result::Accounting::new(self.id, &name, case.checks, case.collects)',
            'if let Some(message) = &error {',
            'emit(&std::format!("SUITE {} ERROR {}", self.id, message));',
            'emit(&std::format!("SUITE {} DONE passed=0 failed=1 skipped=0 total={}{}", self.id, total, suffix));',
            'if scoped { process::exit(1); }',
            'if !is_pid_one() { process::exit(1); }',
            'if self.defer_display { screen = Screen::open(false, self.id == "gpu"); }',
            'screen.draw(self, &title, &subtitle, &states, Verdict::Failed(message), &feed, only);',
            'idle(&mut screen, &feed);',
        )
        body = item(source, 'fn run_case_body(')
        self.assertIn('let mut results = if gui {', body)
        self.assertEqual(source.count('ResultPipe::new('), 1)
        child = item(body, 'Ok(ForkResult::Child) =>')
        self.assert_ordered(child, 'keep_record_output(suite, name);', 'detach_transcript();',
                            'silence_output()', 'run_inline(case)')
        parent = item(body, 'Ok(ForkResult::Parent(pid)) =>')
        self.assertIn("""let outcome = match sweep_for_role(gui) {
                Some(note) => with_note(outcome, note),
                None => outcome,
            };""", parent)

    def test_runner_finalizes_in_its_own_role(self):
        runner = item((ROOT / PATH).read_text(), 'pub fn run_with_finalizer(')
        finish = (ROOT / 'libs/libbreenix/src/suite_finish.rs').read_text()
        self.assertIn('let recording = self.records_memory(scoped, only);', runner)
        self.assertIn('scoped && self.id == "gui-apps" || only.is_none() && process::getpid().is_ok_and(|pid| pid.raw() == 1)',
                      item(finish, 'fn records_memory('))
        self.assertIn('let _ = sweep_for_role(self.gui);', item(runner, 'let reclaimed = !recording ||'))
        final = item(finish, 'fn finish_run(')
        panel = item(final, 'if !scoped || self.id == "gui-apps"')
        self.assertEqual(panel, """if !scoped || self.id == "gui-apps" {
            if self.defer_display { *screen = Screen::open(false, self.id == "gpu"); }
            if !screen.gui { screen.draw(self, title, subtitle, states, verdict, feed, only); }
            if let Some(upload) = evidence {
                emit(&upload.capture("suite-final-panel", evidence_scanout, evidence_transfer));
            }
        }""")
        exit_scoped = item(final, 'if scoped {\n')
        self.assertEqual(exit_scoped, """if scoped {
            if sequenced && !sequence::is_member() {
                emit(&std::format!("SUITE_SEQUENCE READY {}", self.id));
                sequence::finish();
            }
            process::exit(if failed == 0 && reclaimed { 0 } else { 1 });
        }""")
        self.assert_ordered(final, 'finalize();', 'feed.finish(', panel, exit_scoped)
        self.assert_ordered(
            runner, 'self.finish_run(', 'if only.is_some() { idle(&mut screen, &feed); }',
            'if let Err(error) = hand_off_text_panel(&screen, place.as_ref()) {',
            'emit(&std::format!("SUITE {} ERROR display handoff: {}", self.id, error));',
            'idle(&mut screen, &feed);',
            'emit(&std::format!("SUITE_SEQUENCE READY {}", self.id));',
            'if place.is_some() { sequence::finish(); }',
            'idle(&mut screen, &feed)',
        )
        for call, count in [('if scoped {', 3), ('sequence::is_member()', 1),
                            ('sequence::finish();', 2), ('hand_off_text_panel(', 1),
                            ('idle(&mut screen, &feed)', 4)]:
            self.assertEqual((runner + final).count(call), count, call)

    def test_deferred_display_uses_screen_role_and_keeps_gui_case_ownership(self):
        source = (ROOT / PATH).read_text()
        runner = item(source, 'pub fn run_with_finalizer(')
        # Transport and the session use the suite's GUI obligation. A deferred
        # suite's stage, pacing, readback and finale use the current display.
        for gate in [
            'let textual = !screen.gui && (screen.fb.is_some() || self.defer_display);',
            'let pace_ms = if screen.gui {crate::suite_stage::init(self)} else {0};',
            'let baseline_ready = if recording && screen.gui {',
            'if recording && screen.gui {\n            crate::suite_stage::init(self);',
            'if !screen.gui { screen.judged = None; }',
            'ReasonPanels { gui: screen.gui, text: screen.fb.is_some(), deferred: self.defer_display }',
            'if screen.gui { let _ = crate::suite_stage::redraw(); }',
            'if screen.gui { feed = Feed::default(); }',
            'let retired = if screen.gui {',
            'run_case(case, limit_ms, self.id, &name, self.gui, &mut screen, &mut feed)',
        ]:
            self.assertEqual(runner.count(gate), 1, gate)
        self.assertIn("""let mut screen = if self.defer_display {
            console_takes_screen();
            Screen::empty()
        } else {
            Screen::open(self.gui, self.id == "gpu")
        };""", runner)
        self.assert_ordered(
            item(runner, 'if self.gui && self.defer_display &&'), 'case.supervisor.is_some()',
            'screen = Screen::open(false, self.id == "gpu");', 'screen.live = false;',
        )
        recording = item(runner.split('let mut line = make_line(&outcome);', 1)[1], 'if screen.gui {')
        self.assert_ordered(recording, 'collect_values(self.id, &name)', 'crate::suite_stage::record(',
                            'crate::suite_stage::completed()', 'crate::suite_stage::finale()')
        self.assertIn('screen.draw(self, &title, &subtitle, &states, Verdict::Running(&progress), &feed, only);',
                      item(runner, 'if self.gui && case.supervisor.is_some()'))
        collect = 'for checkpoint in screen::collect(self.id, &name) { screen::emit(&checkpoint); }'
        self.assert_ordered(runner, 'emit(&start_record(self.id, total, &suffix, &pace_suffix, proof));', collect)
        after_collect = runner.split(collect, 1)[1]
        upload = after_collect.split('if self.gui && case.supervisor.is_some()', 1)[0]
        self.assertEqual(upload.strip(), '''if let Some(picture) = intent_picture.as_deref() {
                    intent::show(self.id, &name, picture, intent_pace_ms, || {
                        screen::upload_pending(&mut screen_upload, self.id, &name);
                    });
                    if screen.gui { let _ = crate::suite_stage::redraw(); }
                } else {
                    screen::upload_pending(&mut screen_upload, self.id, &name);
                }''')

        self.assertIn('#[path = "suite_run_case.rs"]\nmod case_run;\nuse case_run::run_case;', source)
        wrapper = (ROOT / 'libs/libbreenix/src/suite_run_case.rs').read_text()
        case = item(wrapper, 'fn run_case(')
        self.assertIn("""let snapshot = if gui {
        match config::Snapshot::capture() {
            Ok(snapshot) => Some(snapshot),
            Err(msg) => return Outcome::Fail { ms: 0, msg },
        }
    } else { None };""", case)
        self.assertIn("""let outcome = (|| {
        if session {
            if let Err(msg) = screen.release_for_session() { return Outcome::Fail { ms: 0, msg }; }
        }
        let outcome = run_case_body(case, limit_ms, suite, name, gui, screen, feed);
        if session {
            if let Err(note) = screen.reclaim_after_session() { return with_note(outcome, &note); }
        }
        outcome
    })();""", case)
        self.assert_ordered(
            case, 'let snapshot = if gui {', 'let session = gui && case.supervisor.is_some();',
            'screen.release_for_session()', 'run_case_body(', 'screen.reclaim_after_session()',
            """let outcome = match snapshot.map(config::Snapshot::verify_restore).transpose() {
        Err(note) => match outcome {
            Outcome::Pass { ms } => Outcome::Fail { ms, msg: plain(&note) },
            Outcome::Fail { ms, msg } => with_note(Outcome::Fail { ms, msg: note }, &msg),
            Outcome::Skip { msg } => with_note(Outcome::Fail { ms: 0, msg: note }, &msg),
        },
        Ok(_) => outcome,
    };""",
        )
        body = item(source, 'fn run_case_body(')
        self.assertIn("""let mut session = if gui {
        match case.supervisor.map(|serve| {
            if case.collects { session_runner::RunnerSession::start_collecting(serve, suite, name) }
            else { session_runner::RunnerSession::start(serve) }
        }).transpose() {
            Ok(session) => session,
            Err(msg) => return Outcome::Fail { ms: 0, msg },
        }
    } else { None };""", body)

    def test_sequence_owner_member_and_pid_one_gates_are_disjoint(self):
        source = (ROOT / SEQUENCE).read_text()
        # 28d5bccd adds member detection and captures the runner PID used by
        # the existing watchdog. Checks stay confined to these five sites.
        signatures = ['fn sequence_paths()', 'pub fn is_member()', 'pub fn prepare(',
                      'extern "C" fn on_alarm(', 'fn reap_all()']
        self.assertEqual(source.count('process::getpid()'), len(signatures))
        for signature in signatures:
            self.assertEqual(item(source, signature).count('process::getpid()'), 1, signature)
        self.assertEqual(source.count('BREENIX_SUITE_SEQUENCE_DIR'), 1)
        self.assertEqual(item(source, 'fn reap_all()'), """fn reap_all() -> bool {
    if process::getpid().is_ok_and(|pid| pid.raw() != 1) {
        return super::descendants::sweep_descendants().is_none();
    }
    reap_all_pid_one()
}""")
        self.assertEqual(source.count('super::descendants::sweep_descendants()'), 1)
        paths = item(source, 'fn sequence_paths()')
        # 9b372133 adds the private share tables alongside the sequence files.
        self.assertIn("""if process::getpid().is_ok_and(|pid| pid.raw() != 1) {
            if let Some(directory) = std::env::var_os("BREENIX_SUITE_SEQUENCE_DIR") {
                let directory = std::path::PathBuf::from(directory);
                return SequencePaths {
                    list: directory.join("suite-sequence"),
                    baseline: directory.join("suite-baseline"),
                    shares: directory.join("shares"),
                    desktop_shares: directory.join("desktop-shares"),
                    executables: directory,
                };
            }
        }
        SequencePaths { list: LIST.into(), baseline: BASELINE.into(), executables: "/sbin".into(),
            shares: "/etc/shares".into(), desktop_shares: "/etc/breenix/desktop-shares".into() }""", paths)
        self.assertIn('std::fs::read_to_string(&sequence_paths().list)', item(source, 'pub fn read('))
        self.assertIn('sequence_paths().executables', item(source, 'fn configure('))
        # 5bdaf418 made the baseline walk root explicit for mount-boundary reset.
        for signature in ['fn record_baseline(', 'fn load_baseline()', 'fn skipped(']:
            self.assertIn('sequence_paths().baseline', item(source, signature))

        self.assertEqual(item(source, 'pub fn is_member()'), """pub fn is_member() -> bool {
    process::getpid().is_ok_and(|pid| pid.raw() != 1)
        && std::env::var_os("BREENIX_SUITE_SEQUENCE_MEMBER").is_some_and(|value| value == "1")
}""")
        self.assert_ordered(
            item(source, 'pub fn prepare('), 'let member = is_member();',
            'MEMBER.store(member, Ordering::Relaxed);',
            'RUNNER_PID.store(process::getpid().map_or(0, |pid| pid.raw()), Ordering::Relaxed);',
            'Sigaction::new(on_alarm)', 'if !member { prepare_owner(ids, index); }',
        )
        self.assertEqual(source.count('prepare_owner('), 2)
        self.assertEqual(item(source, 'pub fn finish()'), """pub fn finish() {
    if MEMBER.load(Ordering::Relaxed) {
        arm(0);
        ACTIVE.store(false, Ordering::Relaxed);
        return;
    }
    hand_off();
}""")
        alarm = item(source, 'extern "C" fn on_alarm(')
        self.assert_ordered(
            alarm,
            """if !process::getpid().is_ok_and(|pid| pid.raw() == RUNNER_PID.load(Ordering::Relaxed)
        && (pid.raw() == 1 || MEMBER.load(Ordering::Relaxed))) {
        return;
    }""",
            'line.text("SUITE_SEQUENCE STALLED ")', 'line.emit();',
            'if MEMBER.load(Ordering::Relaxed) { process::exit(1); }', 'hand_off();',
        )
        self.assertEqual(source.count('hand_off()'), 3)


if __name__ == '__main__':
    unittest.main()
