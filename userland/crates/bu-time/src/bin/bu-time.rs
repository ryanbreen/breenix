//! Suite-only adapter. No command is installed.
#![forbid(unsafe_code)]
use bu_time::{TimeStyle, Timestamp, Zone};
fn main() {
    let a: Vec<_> = std::env::args().skip(1).collect();
    let utc = Zone::utc();
    let now = Timestamp::new(1704110400, 123).unwrap(); // Mon 2024-01-01 noon
    let parse = |s| utc.parse(s, now).unwrap();
    match a[0].as_str() {
        "-d" => {
            let Ok(t) = utc.parse(&a[1], now) else {
                eprintln!("bu-time: invalid date ‘{}’", a[1]);
                std::process::exit(1)
            };
            println!("{}", utc.format(t, &a[2][1..]).unwrap());
            return;
        }
        "-gGo" => {
            let style = TimeStyle::parse(&a[1][13..]).unwrap();
            let meta = std::fs::metadata(&a[2]).unwrap();
            let sec = meta
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let text = style
                .format(&utc, Timestamp::new(sec as i64, 0).unwrap(), now)
                .unwrap();
            println!("-rw-r--r-- 1 {} {} file", meta.len(), text);
            return;
        }
        "clock" => {
            for (s, want) in [
                ("next friday", "2024-01-05 00:00:00"),
                ("last monday", "2023-12-25 00:00:00"),
                ("2 days ago", "2023-12-30 12:00:00"),
                ("third Tue, 4pm", "2024-01-16 16:00:00"),
                ("tomorrow 13:30", "2024-01-02 13:30:00"),
                ("12/31/22 -1 month", "2022-12-01 00:00:00"),
                ("20240229 0900", "2024-02-29 09:00:00"),
                ("", "2024-01-01 00:00:00"),
            ] {
                assert_eq!(utc.format(parse(s), "%F %T").unwrap(), want, "{s}");
            }
            assert_eq!(parse("now"), now);
            for (input, expected) in [
                ("2024-06-15 12:00 -5 minutes", "2024-06-15 17:01"),
                ("2024-01-01 12:00:00 -1 day", "2024-01-02 13:00"),
                ("2024-06-15 10:00 +0200 day", "2024-06-16 08:00"),
                ("2024-06-15 12:00 UTC -5 minutes", "2024-06-15 11:55"),
            ] {
                assert_eq!(parse(input), parse(expected), "{input}");
            }
            assert!(utc.parse("2024-06-15 12:00 +30 days", now).is_err());
            let style = TimeStyle::parse("+old\n%R").unwrap();
            assert_eq!(style.format(&utc, now, now).unwrap(), "12:00");
            assert_eq!(style.format(&utc, parse("1 second"), now).unwrap(), "old");
            assert_eq!(
                TimeStyle::parse("iso")
                    .unwrap()
                    .format(&utc, now, now)
                    .unwrap(),
                "01-01 12:00"
            );
        }
        "rules" => {
            let z = Zone::posix("NST3:30NDT,M3.2.0,M11.1.0").unwrap();
            assert_eq!(
                z.format(parse("2024-03-10 05:29:59"), "%T %:z").unwrap(),
                "01:59:59 -03:30"
            );
            assert_eq!(
                z.format(parse("2024-03-10 05:30"), "%T %Z").unwrap(),
                "03:00:00 NDT"
            );
            assert!(z.parse("2024-03-10 02:30", now).is_err());
            let chile = Zone::posix("<-04>4<-03>,M9.1.6/24,M4.1.6/24").unwrap();
            assert_eq!(
                chile.parse("2024-09-09 -1 day", now).unwrap(),
                parse("2024-09-08 04:00")
            );
            let eastern = Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
            for (input, expected) in [
                ("Sat Dec 12 12:00:00 EST 2026 +6 months", "2027-06-12 17:00"),
                ("2024-11-02 12:00 EDT 1 day", "2024-11-03 16:00"),
            ] {
                assert_eq!(
                    eastern.parse(input, now).unwrap(),
                    parse(expected),
                    "{input}"
                );
            }
            assert_eq!(
                eastern.parse("2024-03-11 02:30 yesterday", now).unwrap(),
                parse("2024-03-10 07:30")
            );
            let east = Zone::posix("<+0545>-5:45:30").unwrap();
            assert_eq!(
                east.format(now, "%z %:z %::z %:::z").unwrap(),
                "+0545 +05:45 +05:45:30 +05:45:30"
            );
            let j = Zone::posix("AAA0BBB,J60/0,300/0").unwrap();
            assert_eq!(j.format(parse("2024-02-29"), "%Z").unwrap(), "AAA");
            assert_eq!(j.format(parse("2024-03-01"), "%Z").unwrap(), "BBB");
        }
        "tzif" => {
            let mut data = b"TZif2".to_vec();
            data.resize(32, 0);
            data.extend([0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 8]);
            let header = data.clone();
            for n in [4, 8] {
                if n == 8 {
                    data.extend(&header)
                }
                data.extend(vec![0; n + 1]);
                *data.last_mut().unwrap() = 1;
                data.extend([0, 0, 0, 0, 0, 0, 0, 0, 14, 16, 1, 4]);
                data.extend(b"STD\0DST\0");
            }
            data.extend(b"\nABC-2\n");
            let z = Zone::tzif(&data).unwrap();
            for (s, want) in [("@-1", "STD"), ("@0", "DST"), ("@1", "ABC")] {
                assert_eq!(z.format(parse(s), "%Z").unwrap(), want)
            }
            assert!(Zone::tzif(&data[..65]).is_err());
            // Reuse the fixture with historical EST and current Central rules.
            data.truncate(data.len() - b"\nABC-2\n".len());
            let names = data.len() - 8;
            data[names..names + 3].copy_from_slice(b"EST");
            data.extend(b"\nCST6CDT,M3.2.0,M11.1.0\n");
            let central = Zone::tzif(&data).unwrap();
            for (input, expected) in [
                ("2024-01-15 12:00 EST", "2024-01-15 17:00"),
                ("2024-07-15 12:00 EST", "2024-07-15 17:00"),
            ] {
                assert_eq!(central.parse(input, now).unwrap(), parse(expected));
            }
        }
        "invalid" => {
            for s in [
                "2023-02-29",
                "24:00",
                "12:60",
                "@1 day",
                "@",
                "1e2 days",
                "2024-01-01 garbage",
                "999999999999999999 years",
                "12:01 12:02",
                "(oops",
            ] {
                assert!(utc.parse(s, now).is_err(), "{s}")
            }
            assert!(TimeStyle::parse("+a\nb\nc").is_err());
            assert!(Zone::posix("EST5EDT,M13.1.1,M8.1.0").is_err());
        }
        _ => panic!(),
    }
    println!("ok")
}
