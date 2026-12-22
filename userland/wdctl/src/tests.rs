use super::*;
use std::collections::BTreeMap;

/// A stand-in for the devices and sysfs files wdctl reads. It has no way to
/// open a device, so these tests also show that wdctl never needs one.
#[derive(Default)]
struct Fake {
    devices: BTreeMap<PathBuf, Option<(u64, u64)>>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    writes: Vec<(PathBuf, Vec<u8>)>,
}
impl System for Fake {
    fn device(&self, path: &Path) -> io::Result<Option<Option<(u64, u64)>>> {
        Ok(self.devices.get(path).copied())
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.files.get(path).cloned().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        if !self.files.contains_key(path) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        self.writes.push((path.to_owned(), data.to_vec()));
        Ok(())
    }
}

impl Fake {
    fn file(mut self, dir: &str, name: &str, text: &str) -> Self {
        self.files.insert(Path::new(dir).join(name), text.as_bytes().to_vec());
        self
    }
    fn device(mut self, path: &str, number: Option<(u64, u64)>) -> Self {
        self.devices.insert(path.into(), number);
        self
    }
}

const DIR: &str = "/sys/dev/char/10:130";

/// A watchdog like the one the reference was observed on: one flag set.
fn fanfault() -> Fake {
    Fake::default()
        .device("/dev/watchdog0", Some((10, 130)))
        .file(DIR, "identity", "Short\n")
        .file(DIR, "fw_version", "26\n")
        .file(DIR, "options", "0x2\n")
        .file(DIR, "status", "0x2\n")
        .file(DIR, "bootstatus", "2\n")
        .file(DIR, "timeout", "5\n")
        .file(DIR, "timeleft", "613\n")
        .file(DIR, "pretimeout", "1000\n")
}

fn every_flag() -> Fake {
    Fake::default()
        .device("/dev/watchdog0", Some((10, 130)))
        .file(DIR, "identity", "Every Flag WDT\n")
        .file(DIR, "fw_version", "2\n")
        .file(DIR, "options", "0x87ff\n")
        .file(DIR, "status", "0x87ff\n")
        .file(DIR, "bootstatus", "0\n")
        .file(DIR, "timeout", "60\n")
        .file(DIR, "timeleft", "59\n")
        .file(DIR, "pretimeout", "10\n")
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

const HEAD: &str = "Device:        /dev/watchdog0
Identity:      Short [version 1a]
Timeout:        5 seconds
Timeleft:      613 seconds
Pre-timeout:   1000 seconds
";

#[test]
fn the_default_report_matches_the_reference() {
    let (status, out, err) = call(&mut fanfault(), &[]);
    assert_eq!((status, err.as_str()), (0, ""));
    let table = "FLAG           DESCRIPTION STATUS BOOT-STATUS\nFANFAULT       Fan failed       1           1\n";
    assert_eq!(out, format!("{HEAD}{table}"));
}

#[test]
fn every_flag_is_listed_in_the_reference_order() {
    let (status, out, _) = call(&mut every_flag(), &["-x"]);
    assert_eq!(status, 0);
    let expected = "\
FLAG           DESCRIPTION                   STATUS BOOT-STATUS
CARDRESET      Card previously reset the CPU      1           0
EXTERN1        External relay 1                   1           0
EXTERN2        External relay 2                   1           0
FANFAULT       Fan failed                         1           0
KEEPALIVEPING  Keep alive ping reply              1           0
MAGICCLOSE     Supports magic close char          1           0
OVERHEAT       Reset due to CPU overheat          1           0
POWEROVER      Power over voltage                 1           0
POWERUNDER     Power bad/power fault              1           0
PRETIMEOUT     Pretimeout (in seconds)            1           0
SETTIMEOUT     Set timeout (in seconds)           1           0
ALARMONLY      Not trigger reboot                 1           0
";
    assert_eq!(out, expected);
}

#[test]
fn no_headings_keeps_the_flag_column_fourteen_wide() {
    let (_, out, _) = call(&mut fanfault(), &["-n"]);
    assert_eq!(out, format!("{HEAD}FANFAULT       Fan failed 1 1\n"));
}

#[test]
fn chosen_columns_keep_their_order_and_alignment() {
    let (_, out, _) = call(&mut fanfault(), &["-o", "STATUS,FLAG"]);
    assert_eq!(out, format!("{HEAD}STATUS FLAG\n     1 FANFAULT\n"));
    let (_, out, _) = call(&mut fanfault(), &["-o", "description,flag"]);
    assert_eq!(out, format!("{HEAD}DESCRIPTION FLAG\nFan failed  FANFAULT\n"));
    let (_, out, _) = call(&mut fanfault(), &["-o", "FLAG,DEVICE", "-r"]);
    assert_eq!(out, format!("{HEAD}FLAG DEVICE\nFANFAULT /dev/watchdog0\n"));
    // A list does not add to the defaults: + is no column, as the
    // reference refuses it.
    assert_eq!(call(&mut fanfault(), &["-o", "+DEVICE"]), (1, String::new(), "wdctl: unknown column: +DEVICE\n".into()));
}

#[test]
fn raw_output_escapes_blanks() {
    let (_, out, _) = call(&mut every_flag(), &["-r", "-n", "-x", "-f", "POWERUNDER"]);
    assert_eq!(out, "POWERUNDER Power\\x20bad/power\\x20fault 1 0\n");
}

#[test]
fn oneline_output_quotes_and_escapes() {
    let (_, out, _) = call(&mut fanfault(), &["-O"]);
    assert_eq!(
        out,
        "/dev/watchdog0: VERSION=\"1a\" IDENTITY=\"Short\" TIMEOUT=\"5\" PRETIMEOUT=\"1000\" \
         TIMELEFT=\"613\" FANFAULT=\"1\" FANFAULT_BOOT=\"1\"\n"
    );
    let mut quoted = fanfault().file(DIR, "identity", "A \"quoted\" name\\x\n");
    let (_, out, _) = call(&mut quoted, &["-O", "-T", "-F"]);
    assert_eq!(out, "/dev/watchdog0: VERSION=\"1a\" IDENTITY=\"A \\x22quoted\\x22 name\\x5cx\"\n");
    let (_, out, _) = call(&mut fanfault(), &["-O", "-I", "-T", "-F"]);
    assert_eq!(out, "/dev/watchdog0:\n");
}

#[test]
fn flags_select_rows_without_regard_to_case() {
    let (status, out, _) = call(&mut every_flag(), &["-x", "-f", "overheat,ALARMONLY"]);
    assert_eq!(status, 0);
    let expected = "\
FLAG           DESCRIPTION               STATUS BOOT-STATUS
OVERHEAT       Reset due to CPU overheat      1           0
ALARMONLY      Not trigger reboot             1           0
";
    assert_eq!(out, expected);
}

#[test]
fn unknown_names_are_refused() {
    assert_eq!(call(&mut fanfault(), &["-f", "NOSUCH"]), (1, String::new(), "wdctl: unknown flag: NOSUCH\n".into()));
    let (status, _, err) = call(&mut fanfault(), &["-f", "KEEPALIVEPING,"]);
    assert_eq!((status, err.as_str()), (1, "wdctl: unknown flag: KEEPALIVEPING,\n"));
    let (status, _, err) = call(&mut fanfault(), &["-o", "FLAG,COLOR"]);
    assert_eq!((status, err.as_str()), (1, "wdctl: unknown column: COLOR\n"));
    assert_eq!(call(&mut fanfault(), &["-o", ""]), (1, String::new(), String::new()));
}

#[test]
fn boot_status_is_decimal_and_status_is_hexadecimal() {
    let mut fake = every_flag().file(DIR, "status", "0\n").file(DIR, "bootstatus", "32\n");
    let (_, out, _) = call(&mut fake, &["-x", "-n", "-f", "CARDRESET"]);
    assert_eq!(out, "CARDRESET      Card previously reset the CPU 0 1\n");
    let mut fake = every_flag().file(DIR, "status", "0\n").file(DIR, "bootstatus", "0x20\n");
    let (_, out, _) = call(&mut fake, &["-x", "-n", "-f", "CARDRESET"]);
    assert_eq!(out, "CARDRESET      Card previously reset the CPU 0 0\n");
}

#[test]
fn missing_files_leave_their_lines_out() {
    let mut fake = Fake::default().device("/dev/watchdog0", Some((10, 130))).file(DIR, "identity", "softdog\n");
    assert_eq!(call(&mut fake, &[]).1, "Device:        /dev/watchdog0\nIdentity:      softdog [version 0]\n");
    assert_eq!(call(&mut fake, &["-O"]).1, "/dev/watchdog0: VERSION=\"0\" IDENTITY=\"softdog\"\n");
    // An empty or unreadable options mask shows no table.
    let mut fake = fanfault().file(DIR, "options", "junk\n");
    assert_eq!(call(&mut fake, &[]).1, HEAD);
}

#[test]
fn governors_are_shown_but_not_on_one_line() {
    let mut fake = fanfault()
        .file(DIR, "pretimeout_governor", "noop\n")
        .file(DIR, "pretimeout_available_governors", "noop\npanic\n");
    let (_, out, _) = call(&mut fake, &["-F"]);
    assert_eq!(out, format!("{HEAD}Pre-timeout governor: noop\nAvailable pre-timeout governors: noop panic\n"));
    assert!(!call(&mut fake, &["-O"]).1.contains("noop"));
}

#[test]
fn the_default_device_is_watchdog0_then_watchdog() {
    let mut none = Fake::default();
    let expected = (1, String::new(), "wdctl: No default device is available.: No such file or directory\n".into());
    assert_eq!(call(&mut none, &[]), expected);
    // Breenix names its watchdog /dev/watchdog; the class directory is
    // watchdog0 when the device number has no sysfs entry.
    let class = "/sys/class/watchdog/watchdog0";
    let mut legacy = Fake::default()
        .device("/dev/watchdog", Some((10, 130)))
        .file(class, "identity", "softdog\n")
        .file(class, "timeout", "60\n");
    let (status, out, _) = call(&mut legacy, &[]);
    assert_eq!((status, out.as_str()), (0, "Device:        /dev/watchdog\nIdentity:      softdog [version 0]\nTimeout:       60 seconds\n"));
}

#[test]
fn a_device_without_sysfs_cannot_be_read() {
    // Breenix's /dev/watchdog before its watchdog class lands in sysfs.
    let mut bare = Fake::default().device("/dev/watchdog", Some((10, 130)));
    let expected = (1, String::new(), "wdctl: cannot read information about /dev/watchdog: No such file or directory\n".into());
    assert_eq!(call(&mut bare, &[]), expected);
    let mut missing = Fake::default();
    let expected = (1, String::new(), "wdctl: cannot read information about /dev/nosuch: No such file or directory\n".into());
    assert_eq!(call(&mut missing, &["/dev/nosuch"]), expected);
}

#[test]
fn a_device_that_is_no_watchdog_is_reported_as_the_reference_does() {
    let mut fake = Fake::default().device("/dev/null", Some((1, 3))).file("/sys/dev/char/1:3", "dev", "1:3\n");
    let (status, out, err) = call(&mut fake, &["/dev/null"]);
    assert_eq!((status, out.as_str()), (0, "Device:        /dev/null\nIdentity:       [version 0]\n"));
    assert_eq!(err, "wdctl: /dev/null: failed to get information about watchdog: Inappropriate ioctl for device\n");
    // A governor that cannot be set there fails the run.
    let (status, _, err) = call(&mut fake, &["-g", "noop", "/dev/null"]);
    assert_eq!(status, 1);
    assert!(err.starts_with("wdctl: cannot set pre-timeout governor: No such file or directory\n"), "{err}");
}

#[test]
fn flags_only_output_is_the_flags_rows_alone() {
    let mut fake = fanfault()
        .file(DIR, "pretimeout_governor", "noop\n")
        .file(DIR, "pretimeout_available_governors", "noop\npanic\n");
    assert_eq!(call(&mut fake, &["-x", "-n", "-r"]), (0, "FANFAULT Fan\\x20failed 1 1\n".into(), String::new()));
    let (_, out, _) = call(&mut fake, &["-I", "-F"]);
    assert_eq!(out, "Timeout:        5 seconds\nTimeleft:      613 seconds\nPre-timeout:   1000 seconds\n");
}

#[test]
fn each_further_device_follows_a_blank_line() {
    let (status, out, err) = call(&mut fanfault(), &["/dev/nosuch", "/dev/watchdog0", "-F", "-T"]);
    assert_eq!(status, 1);
    assert_eq!(out, "\nDevice:        /dev/watchdog0\nIdentity:      Short [version 1a]\n");
    assert_eq!(err, "wdctl: cannot read information about /dev/nosuch: No such file or directory\n");
}

#[test]
fn timeouts_are_refused_because_setting_one_would_start_the_watchdog() {
    let (status, out, err) = call(&mut fanfault(), &["-s", "60", "-F"]);
    assert_eq!((status, out.as_str()), (1, HEAD));
    assert_eq!(
        err,
        "wdctl: /dev/watchdog0: cannot set the timeout: that needs the device open, and opening it starts the watchdog\n"
    );
    let (status, _, err) = call(&mut fanfault(), &["-p", "5", "-F"]);
    assert_eq!(status, 1);
    assert!(err.contains("cannot set the pre-timeout"));
}

#[test]
fn bad_timeouts_are_refused_first() {
    assert_eq!(call(&mut fanfault(), &["-s", "abc"]), (1, String::new(), "wdctl: invalid timeout argument: 'abc'\n".into()));
    assert_eq!(call(&mut fanfault(), &["-p", "abc"]), (1, String::new(), "wdctl: invalid pretimeout argument: 'abc'\n".into()));
    let (status, _, err) = call(&mut fanfault(), &["-s", "99999999999"]);
    assert_eq!((status, err.as_str()), (1, "wdctl: invalid timeout argument: '99999999999': Numerical result out of range\n"));
}

#[test]
fn the_governor_is_written_to_sysfs() {
    let mut fake = fanfault().file(DIR, "pretimeout_governor", "noop\n");
    let (status, _, err) = call(&mut fake, &["-g", "panic", "-F"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(fake.writes, vec![(Path::new(DIR).join("pretimeout_governor"), b"panic".to_vec())]);
    let (status, out, err) = call(&mut fanfault(), &["-g", "noop", "-F"]);
    assert_eq!((status, out.as_str()), (1, HEAD));
    assert_eq!(err, "wdctl: cannot set pre-timeout governor: No such file or directory\n");
}

#[test]
fn bad_options_point_at_help() {
    let (status, _, err) = call(&mut fanfault(), &["-z"]);
    assert_eq!((status, err.as_str()), (1, "wdctl: invalid option -- 'z'\nTry 'wdctl --help' for more information.\n"));
}

#[test]
fn device_numbers_decode_as_linux_lays_them_out() {
    assert_eq!((major(0x0a82), minor(0x0a82)), (10, 130));
    // Major numbers past 4095 keep their high bits above bit 32.
    assert_eq!((major(0x1000_0000_0a82), minor(0x1000_0000_0a82)), (0x100a, 130));
    // Minor numbers past 255 keep their high bits from bit 20.
    assert_eq!((major(0x1230_0a82), minor(0x1230_0a82)), (10, 0x12382));
}
