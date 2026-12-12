mod handoff {
    pub fn word(rec: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(rec[at..at + 4].try_into().unwrap())
    }
}
mod console_probe {
    use super::*;
    mod breenix_suite {
        pub mod suite {
            #[derive(Debug)]
            pub enum CaseError {
                Fail(String),
            }
            impl From<String> for CaseError {
                fn from(s: String) -> Self {
                    Self::Fail(s)
                }
            }
            impl From<&str> for CaseError {
                fn from(s: &str) -> Self {
                    Self::Fail(s.into())
                }
            }
        }
    }
    trait Cite<T> {
        fn cite(self, _: &str) -> Result<T, String>;
    }
    impl<T, E: std::fmt::Display> Cite<T> for Result<T, E> {
        fn cite(self, _: &str) -> Result<T, String> {
            self.map_err(|e| e.to_string())
        }
    }
    fn ensure(ok: bool, _: &str, msg: &str) -> Result<(), String> {
        if ok {
            Ok(())
        } else {
            Err(msg.into())
        }
    }
    const CONTRACT: &str = "breengel";
    fn outcome(r: i64) -> String {
        r.to_string()
    }
    mod bgl {
        use gpu_abi::Plain;
        pub fn modes() -> Result<gpu_abi::Modes, i64> {
            Ok(super::with_core(|c| {
                let mut m = gpu_abi::Modes::ZERO;
                m.current = c.display.mode;
                m.count = c.display.modes.len() as u32;
                m.owner_depth = c.display.stack.len() as u32;
                for (i, v) in c.display.modes.iter().enumerate() {
                    if i < 2 {
                        m.modes[i] = *v;
                    } else {
                        m.extra_modes[i - 2] = *v;
                    }
                }
                m
            })
            .unwrap())
        }
    }
    mod libbreenix {
        pub mod gpu {
            pub use gpu_abi as abi;
        }
        pub mod error {
            pub enum Error {
                Os(u32),
            }
        }
        pub mod window {
            pub mod abi {
                pub struct Readback {
                    pub dst: u64,
                    pub dst_len: u64,
                    pub record: u64,
                    pub record_len: u32,
                    pub reason: u32,
                }
                impl Readback {
                    pub const ZERO: Self = Self {
                        dst: 0,
                        dst_len: 0,
                        record: 0,
                        record_len: 0,
                        reason: 0,
                    };
                }
            }
            pub fn readback(rb: &mut abi::Readback) -> Result<(), super::error::Error> {
                let m = super::super::bgl::modes()
                    .map_err(|_| super::error::Error::Os(5))?
                    .current_mode()
                    .unwrap();
                assert_eq!(rb.dst_len, u64::from(m.width) * u64::from(m.height) * 4);
                let bytes = unsafe {
                    std::slice::from_raw_parts_mut(rb.record as *mut u8, rb.record_len as usize)
                };
                for (at, v) in [
                    (0, 2u32),
                    (4, 1024),
                    (gpu_abi::record::WIDTH, m.width),
                    (gpu_abi::record::HEIGHT, m.height),
                ] {
                    bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
                Ok(())
            }
        }
    }
    include!(concat!(
        env!("BREENIX_SOURCE"),
        "/userspace/programs/src/suite_breengel/window_cases/screen_readback.rs"
    ));
    pub fn check(native: bool) {
        assert_eq!(libbreenix::gpu::abi::record::VERSION, 2);
        reset();
        with_core(|c| {
            if native {
                c.display.modes = vec![
                    abi::Mode {
                        width: 1024,
                        height: 768,
                        scale: 1,
                        reserved: 0,
                    },
                    abi::Mode {
                        width: 1280,
                        height: 1024,
                        scale: 1,
                        reserved: 0,
                    },
                    abi::Mode {
                        width: 2560,
                        height: 2048,
                        scale: 2,
                        reserved: 0,
                    },
                ]
                .into();
            }
            c.display.mode = if native { 2 } else { 1 };
            c.display.stack = vec![display::Owner {
                pid: 99,
                group: 99,
                mode: c.display.mode,
                last: None,
            }];
        });
        syscall::display::DISPLAY_OWNER_GROUP.store(99, Ordering::Release);
        display::back(99).unwrap();
        assert_eq!(with_core(|c| c.display.mode), Some(1));
        let expected = if native { (1280, 1024) } else { (2560, 1600) };
        let result = console_screen();
        assert!(
            result.is_ok(),
            "native={native}: boot-ribbon after giveback: {:?}",
            result.as_ref().err()
        );
        let (pixels, record) = result.unwrap();
        assert_eq!(pixels.len(), expected.0 * expected.1 * 4);
        assert_eq!(
            u32::from_le_bytes(
                record[gpu_abi::record::WIDTH..gpu_abi::record::WIDTH + 4]
                    .try_into()
                    .unwrap()
            ) as usize,
            expected.0
        );
        let result = console_screen();
        assert!(
            result.is_ok(),
            "kernel-screens after giveback: {:?}",
            result.as_ref().err()
        );
        assert_eq!(result.unwrap().0.len(), pixels.len());
        assert_eq!(
            u32::from_le_bytes(
                record[gpu_abi::record::HEIGHT..gpu_abi::record::HEIGHT + 4]
                    .try_into()
                    .unwrap()
            ) as usize,
            expected.1
        );
        if native {
            assert!(
                screen().is_err(),
                "the composed-stage helper must still require scale2"
            );
        } else {
            assert_eq!(screen().unwrap().0.len(), pixels.len());
        }
    }
}
#[test]
fn kernel_screen_readback_uses_its_unowned_native_mode() {
    console_probe::check(true);
    console_probe::check(false);
}
