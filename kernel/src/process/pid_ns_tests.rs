use super::*;

const ALIVE: &dyn Fn(ProcessId) -> bool = &|_| true;

fn p(id: u64) -> ProcessId {
    ProcessId::new(id)
}

fn made(parent: &PidNs) -> PidNs {
    PidNs::new(parent, UserNs::FIRST, 99, None).unwrap()
}

#[test]
fn a_process_has_a_number_at_each_level_and_none_beside() {
    let (outer, beside) = (made(&PidNs::FIRST), made(&PidNs::FIRST));
    let inner = made(&outer);
    outer.enter(p(500), &[], ALIVE).unwrap();
    inner.enter(p(501), &[], ALIVE).unwrap();
    inner.enter(p(502), &[], ALIVE).unwrap();
    beside.enter(p(503), &[], ALIVE).unwrap();
    assert_eq!([500, 501, 502, 503].map(|id| outer.number(p(id))), [1, 2, 3, 0]);
    assert_eq!([500, 501, 502, 503].map(|id| inner.number(p(id))), [0, 1, 2, 0]);
    assert_eq!((inner.find(1), inner.find(501), inner.process(501)), (Some(p(501)), None, NOBODY));
    assert_eq!((PidNs::FIRST.find(501), PidNs::FIRST.number(p(501))), (Some(p(501)), 501));
    assert_eq!((inner.find(1 << 32 | 1), inner.init()), (None, Some(p(501))));
    let numbers = |of: &PidNs, reader: &PidNs| {
        let mut text = alloc::string::String::new();
        of.write_numbers(p(502), reader, &mut text).unwrap();
        text
    };
    assert_eq!(numbers(&inner, &PidNs::FIRST), "\t502\t3\t2");
    assert_eq!((numbers(&inner, &outer), numbers(&inner, &inner)), ("\t3\t2".into(), "\t2".into()));
    assert_eq!(numbers(&inner, &beside), "\t0");
    assert!(inner.is_within(&outer) && inner.is_within(&PidNs::FIRST) && !outer.is_within(&inner) && !beside.is_within(&outer));
}

/// A message keeps what names its sender, which has ended when another process gets its number.
#[test]
fn a_name_outlives_its_process() {
    let outer = made(&PidNs::FIRST);
    outer.enter(p(500), &[], ALIVE).unwrap();
    let inner = made(&outer);
    inner.enter(p(501), &[], ALIVE).unwrap();
    inner.enter(p(502), &[], ALIVE).unwrap();
    let sender = Named::new(p(502), inner.names(p(502)).unwrap());
    inner.set_last(1);
    outer.set_last(2);
    inner.enter(p(503), &[], &|other| other != p(502)).unwrap();
    assert_eq!((inner.number(p(503)), outer.number(p(503)), inner.number(p(502))), (2, 3, 0));
    assert_eq!([&inner, &outer, &PidNs::FIRST, &made(&outer)].map(|reader| sender.number(reader)), [2, 3, 502, 0]);
    let other = Named::new(p(503), inner.names(p(503)).unwrap());
    assert!(sender != other && sender == Named::new(p(502), None));
    assert_eq!((Named::new(p(9), None).number(&PidNs::FIRST), Named::new(p(9), None).number(&inner)), (9, 0));
}

/// clone(2), set_tid: the innermost level first, and nothing kept of a refused one.
#[test]
fn chosen_numbers_are_taken_at_every_level_or_at_none() {
    let outer = made(&PidNs::FIRST);
    outer.enter(p(10), &[], ALIVE).unwrap();
    let inner = made(&outer);
    assert_eq!(inner.enter(p(11), &[5], ALIVE), Err(EINVAL), "the first process has 1");
    assert_eq!((outer.number(p(11)), inner.init()), (0, None));
    inner.enter(p(12), &[1, 40], ALIVE).unwrap();
    assert_eq!((inner.number(p(12)), outer.number(p(12))), (1, 40));
    assert_eq!(inner.enter(p(13), &[7, 40], ALIVE), Err(EEXIST));
    assert_eq!((inner.find(7), outer.number(p(13))), (None, 0));
    assert_eq!(inner.enter(p(13), &[7, 41], &|other| other != p(12)), Ok(()));
    // A chosen number is not the one that the next follows.
    inner.enter(p(14), &[], ALIVE).unwrap();
    assert_eq!(inner.number(p(14)), 2);
    inner.leave(p(14));
    assert_eq!((inner.number(p(14)), outer.number(p(14))), (0, 0));
}

#[test]
fn numbers_go_on_from_the_last_past_those_in_use() {
    let ns = made(&PidNs::FIRST);
    ns.enter(p(1), &[], ALIVE).unwrap();
    ns.set_last(PID_MAX - 2);
    for (id, number) in [(2, PID_MAX - 1), (3, 2), (4, 3)] {
        ns.enter(p(id), &[], ALIVE).unwrap();
        assert_eq!(ns.number(p(id)), number.into());
    }
    ns.set_last(1);
    ns.enter(p(5), &[], ALIVE).unwrap();
    assert_eq!((ns.number(p(5)), ns.last()), (4, Some(4)));
    // Those that nothing goes by any more are let go of, and the table stays small.
    for id in 6..5000 {
        ns.enter(p(id), &[], &|other| other == p(1) || other.as_u64() + 3 > id).unwrap();
    }
    assert!(ns.0.as_ref().unwrap().numbers.lock().given.len() <= 64);
    assert_eq!(ns.number(p(1)), 1);
}

#[test]
fn no_process_is_made_after_the_first_has_ended() {
    let outer = made(&PidNs::FIRST);
    outer.enter(p(10), &[], ALIVE).unwrap();
    let inner = made(&outer);
    inner.enter(p(11), &[], ALIVE).unwrap();
    assert!(outer.end() && !outer.end() && outer.ended() && !inner.ended());
    assert_eq!((outer.enter(p(12), &[], ALIVE), inner.enter(p(12), &[], ALIVE)), (Err(ENOMEM), Err(ENOMEM)));
    assert_eq!(inner.number(p(12)), 0, "nothing is kept at the level that would have had it");
    assert!(!PidNs::FIRST.end() && !PidNs::FIRST.ended());
}

/// A child whose numbers were chosen before the end has them, and is asked for again as
/// it is made (`ProcessManager::start_in_namespaces`).
#[test]
fn a_namespace_is_open_until_a_first_process_of_it_or_above_has_ended() {
    let outer = made(&PidNs::FIRST);
    outer.enter(p(10), &[], ALIVE).unwrap();
    let inner = made(&outer);
    inner.enter(p(11), &[], ALIVE).unwrap();
    inner.enter(p(12), &[7], ALIVE).unwrap();
    assert!(PidNs::FIRST.is_open() && outer.is_open() && inner.is_open());
    outer.end();
    assert!(!outer.is_open() && !inner.is_open() && PidNs::FIRST.is_open());
    assert_eq!(inner.number(p(12)), 7);
}

/// proc_sys_kernel(5), ns_last_pid: the next number is the one after it, though an ended
/// process had that.
#[test]
fn the_number_of_a_process_that_has_gone_is_given_again() {
    let ns = made(&PidNs::FIRST);
    ns.enter(p(1), &[], ALIVE).unwrap();
    ns.enter(p(2), &[], ALIVE).unwrap();
    ns.enter(p(3), &[], ALIVE).unwrap();
    ns.set_last(1);
    ns.enter(p(4), &[], &|other| other != p(2)).unwrap();
    assert_eq!((ns.number(p(4)), ns.find(2), ns.number(p(2))), (2, Some(p(4)), 0));
    ns.enter(p(5), &[], ALIVE).unwrap();
    assert_eq!((ns.number(p(5)), ns.number(p(3))), (4, 3), "one in use is passed over");
}
