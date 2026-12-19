use super::{abi, configuration};
use crate::os::config::{CS, PC, SC};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn realtime_bounds() {
    extern "C" {
        fn clock_gettime(id: i32, time: *mut abi::Time) -> i32;
    }
    let mut stamp = abi::Time { sec: 0, nsec: 0 };
    let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    // SAFETY: clock_gettime(2) writes one timestamp to the exclusive record.
    // Std's clock hides which clock ID it reads.
    assert_eq!(unsafe { clock_gettime(abi::CLOCK_REALTIME, &mut stamp) }, 0);
    let after = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    assert!((0..1_000_000_000).contains(&stamp.nsec));
    let value = std::time::Duration::new(stamp.sec.try_into().unwrap(), stamp.nsec as u32);
    assert!((before..=after).contains(&value));
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn oracle(args: &[&str]) -> std::collections::HashMap<String, String> {
    let output = std::process::Command::new("/usr/bin/getconf")
        .arg("-a")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(": ")?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

#[test]
pub(crate) fn system_names() {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let limits = oracle(&[]);
    for &(name, key, native) in SC {
        let result = configuration::system(key).unwrap_or_else(|e| panic!("{name}: {e}"));
        #[cfg(target_os = "freebsd")]
        {
            let label = if name == "_PHYS_PAGES" {
                "PHYS_PAGES"
            } else {
                name
            };
            assert_eq!(
                result.map(|v| v.to_string()),
                limits.get(label).filter(|s| *s != "undefined").cloned(),
                "{name} ({native:?})"
            );
            assert_eq!(native.is_some(), limits.contains_key(label), "{name}");
        }
        if native.is_none() {
            assert_eq!(result, None, "{name}");
            continue;
        }
        #[cfg(target_os = "macos")]
        if name == "_PHYS_PAGES" {
            assert!(result.unwrap() > 0);
        } else {
            assert_eq!(
                result.map_or("undefined".into(), |n| n.to_string()),
                limits[name],
                "{name}"
            );
        }
        // ARM64 Linux 7.0.14, static musl. These calls use that runtime's
        // limits, which can differ from the container's getconf.
        #[cfg(all(target_os = "linux", target_env = "musl", target_arch = "aarch64"))]
        match key {
            4 | 30 | 31 | 75 | 83..=86 => assert!(result.unwrap() > 0, "{name}"),
            _ => assert_eq!(result, musl_limit(key), "{name}"),
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "musl", target_arch = "aarch64"))]
fn musl_limit(key: i32) -> Option<i64> {
    Some(match key {
        0 => 131072,
        2 => 100,
        3 | 72 => 32,
        6 => 6,
        7 | 8 | 91 | 93 | 94 | 155 | 157 | 239 => 1,
        9
        | 11
        | 12
        | 15..=22
        | 29
        | 46
        | 47
        | 67
        | 68
        | 77..=79
        | 82
        | 132
        | 133
        | 137..=139
        | 149
        | 153
        | 154
        | 159
        | 164
        | 235
        | 236 => 200809,
        25 => 0,
        26 | 33 => i32::MAX.into(),
        28 => 32768,
        32 | 71 => 256,
        36 | 38 => 99,
        37 => 2048,
        39 => 1000,
        40 => 2,
        44 | 180 => 255,
        60 => 1024,
        73 => 4,
        74 => 128,
        89 => 700,
        173 => 40,
        _ => return None,
    })
}

#[test]
pub(crate) fn path_names() {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let limits = oracle(&["."]);
    for &(name, key, native) in PC {
        let result =
            configuration::path(key, Path::new(".")).unwrap_or_else(|e| panic!("{name}: {e}"));
        #[cfg(target_os = "freebsd")]
        {
            let label = if name == "_PHYS_PAGES" {
                "PHYS_PAGES"
            } else {
                name
            };
            assert_eq!(
                result.map(|v| v.to_string()),
                limits.get(label).filter(|s| *s != "undefined").cloned(),
                "{name} ({native:?})"
            );
            assert_eq!(native.is_some(), limits.contains_key(label), "{name}");
        }
        if native.is_none() {
            assert_eq!(result, None, "{name}");
            continue;
        }
        #[cfg(target_os = "macos")]
        assert_eq!(
            result.map_or("undefined".into(), |n| n.to_string()),
            limits[name],
            "{name}"
        );
        #[cfg(all(target_os = "linux", target_env = "musl"))]
        assert_eq!(
            result,
            match key {
                0 => Some(8),
                1..=3 => Some(255),
                4 | 5 | 14..=18 => Some(4096),
                6 | 7 | 9 | 20 => Some(1),
                8 => Some(0),
                13 => Some(64),
                _ => None,
            },
            "{name}"
        );
    }
}

#[test]
pub(crate) fn string_names() {
    #[cfg(target_os = "freebsd")]
    let limits = oracle(&[]);
    for &(name, key, native) in CS {
        let result = configuration::string(key).unwrap_or_else(|e| panic!("{name}: {e}"));
        #[cfg(target_os = "freebsd")]
        assert_eq!(
            result.as_ref().map(|v| v.0.as_slice()),
            limits.get(name).map(String::as_bytes),
            "{name}"
        );
        if native.is_none() {
            assert!(result.is_none(), "{name}");
        } else if key == 0 {
            assert!(result
                .unwrap()
                .0
                .split(|&b| b == b':')
                .any(|p| p == b"/usr/bin"));
        } else {
            #[cfg(all(target_os = "linux", target_env = "musl"))]
            assert!(result.unwrap().0.is_empty(), "{name}");
        }
    }
}
