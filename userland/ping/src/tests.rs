use super::*;

#[test]
fn send_cadence_and_last_wait_are_independent() {
    let args = ["-4q", "-c2", "-i", "1.25", "-W3", "-s0", "target"].map(OsString::from);
    let o = Options::parse(&args).unwrap();
    assert_eq!(o.size, 0);
    assert!(o.quiet);
    let now = Instant::now();
    assert_eq!(o.deadline(now, 1) - now, Duration::from_millis(1250));
    assert_eq!(o.deadline(now, 2) - now, Duration::from_secs(3));
}

#[test]
fn late_duplicate_cannot_count_twice_or_replace_a_newer_send() {
    let mut pending = Pending::default();
    pending.insert(4, 17);
    pending.insert(5, 21);
    assert_eq!(pending.take(4), Some(17));
    assert_eq!(pending.take(4), None);
    pending.insert(5 + WINDOW as u16, 33);
    assert_eq!(pending.take(5), None);
    assert_eq!(pending.take(5 + WINDOW as u16), Some(33));
}

#[test]
fn the_destination_chooses_the_form_before_the_options_are_checked() {
    let form = |args: &[&str]| {
        let args: Vec<_> = args.iter().map(OsString::from).collect();
        match Form::choose(&args) {
            Ok(Form::Four(..)) => "four".to_owned(),
            Ok(Form::Six) => "six".to_owned(),
            Err(e) => e.into_string().unwrap(),
        }
    };
    assert_eq!(form(&["-c1", "127.0.0.1"]), "four");
    assert_eq!(form(&["-c1", "::1"]), "six");
    // An option that only the IPv6 form has, and values that only it takes.
    assert_eq!(form(&["-c1", "-w", "2", "::1"]), "six");
    assert_eq!(form(&["::1", "-nW.5"]), "six");
    assert_eq!(form(&["-s65527", "::1"]), "six");
    // The operand of such an option is not the destination.
    assert_eq!(form(&["-I", "::1", "127.0.0.1"]), "invalid option -- 'I'");
    assert_eq!(form(&["-w", "2", "127.0.0.1"]), "invalid option -- 'w'");
    assert_eq!(form(&["-4", "-w", "2", "::1"]), "invalid option -- 'w'");
    assert_eq!(form(&["-w", "2"]), "invalid option -- 'w'");
}

#[test]
fn usage_option_is_not_help() {
    assert!(help(&["--help".into()]));
    assert!(help(&["-?".into()]));
    assert!(!help(&["--usage".into()]));
}
