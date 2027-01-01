extern crate alloc;
mod fs {
    pub mod vfs {
        pub mod held_names {
            pub struct HeldName {
                pub mount: u64,
                pub ino: u64,
            }
            impl HeldName {
                pub fn listed(&self) -> Result<Vec<u8>, u64> {
                    Ok(b"/file\x80\n\xff (deleted)".to_vec())
                }
            }
        }
    }
}

mod maps {
    include!("../kernel/src/fs/procfs/maps_render.rs");

    /// proc_pid_smaps(5): Pss has each page divided by the number of processes that have it.
    #[test]
    fn a_page_counts_in_shares() {
        let mut row = Row { start: 0x1000, end: 0x5000, ..Row::default() };
        for (holders, dirty, locked) in [(1, true, true), (2, true, true), (4, true, false), (2, false, false)] {
            row.count(holders, dirty, locked);
        }
        let data = String::from_utf8(render(vec![row], true).unwrap()).unwrap();
        let kb = |key: &str| {
            let line = data.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
            line.and_then(|rest| rest.trim().strip_suffix(" kB")?.parse::<u64>().ok())
        };
        let got = ["Rss", "Pss", "Private_Dirty", "Shared_Dirty", "Private_Clean", "Shared_Clean", "Locked"].map(kb);
        assert_eq!(got, [16, 9, 4, 8, 0, 4, 6].map(Some));
    }

    #[test]
    fn report_path_bytes() {
        for detail in [false, true] {
            let rows = vec![
                Row {
                    start: 1,
                    end: 2,
                    label: b"/exe\xfe\\012",
                    swap: 12,
                    ..Row::default()
                },
                Row {
                    start: 2,
                    end: 3,
                    file: Some(Arc::new(HeldName { mount: 1, ino: 5 })),
                    ..Row::default()
                },
            ];
            let data = render(rows, detail).unwrap();
            let headers: Vec<_> = data
                .split(|b| *b == b'\n')
                .filter(|l| l.starts_with(b"000"))
                .collect();
            assert_eq!(headers.len(), 2);
            assert!(headers[0].ends_with(b" /exe\xfe\\012"), "{:?}", headers[0]);
            assert!(
                headers[1].ends_with(b" /file\x80\\012\xff (deleted)"),
                "{:?}",
                headers[1]
            );
            let swap: Vec<_> = data.split(|b| *b == b'\n').filter(|l| l.starts_with(b"Swap:")).collect();
            let expected: &[&[u8]] = &[b"Swap:       12 kB", b"Swap:        0 kB"];
            assert_eq!(swap, if detail { expected } else { &[] });
            assert_eq!(
                data.windows(8).filter(|w| *w == b"VmFlags:").count(),
                if detail { 2 } else { 0 }
            );
        }
    }
}
