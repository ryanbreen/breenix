extern crate self as breenix_suite;
extern crate self as libbreenix;
extern crate self as std;
extern crate std as host_std;

use host_std::sync::Mutex;
pub use host_std::{env, net, str, sync};

#[path = "../../../userspace/programs/src/gt710_artifacts.rs"]
pub mod artifacts;
#[path = "../../../libs/libbreenix/src/evidence_reference.rs"]
pub mod evidence_reference;
#[path = "../../../libs/libbreenix/src/crypto/sha256.rs"]
pub mod sha256;

pub mod crypto {
    pub use crate::sha256;
}

pub mod gpu {
    pub use gpu_abi as abi;
}

pub mod fs {
    pub fn read(path: &str) -> Result<Vec<u8>, ()> {
        assert_eq!(path, "/proc/gt710-pixels");
        Ok(b"startup and runtime probes\n".to_vec())
    }

    pub fn read_to_string(path: &str) -> Result<String, ()> {
        match path {
            "/proc/breenix/frames" => Ok("site gpu/dma.rs:197 8013\nowner buffers 13598\n".into()),
            "/proc/console/check" => Ok("console check: ok\n".into()),
            "/etc/breenix/gt710-upload" => {
                Ok("http://192.0.2.1:8000/gt710-upload/fixture\n".into())
            }
            "/proc/net/pnp" => Ok("bootserver 192.0.2.1\n".into()),
            "/etc/breenix/suite-sequence" => Err(()),
            _ => panic!("unexpected file input {path}"),
        }
    }
}

pub mod types {
    pub struct Timespec {
        pub tv_sec: u64,
        pub tv_nsec: u64,
    }
}

pub mod time {
    pub fn now_monotonic() -> Result<crate::types::Timespec, ()> {
        Ok(crate::types::Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        })
    }

    pub fn sleep_ms(_: u64) -> Result<(), ()> {
        panic!("the fixture already has a bootserver")
    }
}

pub mod dns {
    pub struct Address {
        pub addr: [u8; 4],
    }

    pub fn resolve_auto(_: &str) -> Result<Address, ()> {
        panic!("the fixture supplies a literal address")
    }
}

pub mod suite {
    pub fn evidence_check(_: usize) -> Result<(), String> {
        Ok(())
    }
    pub fn evidence_reserve(_: usize) -> Result<(), String> {
        Ok(())
    }
    pub fn screen_proof_enabled(_: &str) -> bool {
        false
    }
}

pub mod io {
    pub mod poll_events {
        pub const POLLIN: u32 = 1;
    }

    pub struct PollFd;

    impl PollFd {
        pub fn new(fd: i32, flags: u32) -> Self {
            assert_eq!((fd, flags), (1, poll_events::POLLIN));
            Self
        }
    }

    pub fn poll(_: &mut [PollFd], _: u32) -> Result<usize, ()> {
        Ok(1)
    }
    pub fn close(fd: i32) -> Result<(), ()> {
        assert_eq!(fd, 1);
        Ok(())
    }
}

static TRANSMITTED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

pub mod socket {
    pub const AF_INET: u32 = 2;
    pub const SOCK_STREAM: u32 = 1;
    pub struct SockAddrIn([u8; 4], u16);

    impl SockAddrIn {
        pub fn new(ip: [u8; 4], port: u16) -> Self {
            Self(ip, port)
        }
    }

    pub fn socket(domain: u32, kind: u32, protocol: u32) -> Result<i32, ()> {
        assert_eq!((domain, kind, protocol), (AF_INET, SOCK_STREAM, 0));
        Ok(1)
    }

    pub fn connect_inet(fd: i32, address: &SockAddrIn) -> Result<(), ()> {
        assert_eq!((fd, address.0, address.1), (1, [192, 0, 2, 1], 8000));
        Ok(())
    }

    pub fn send(fd: i32, chunk: &[u8]) -> Result<usize, ()> {
        assert_eq!(fd, 1);
        crate::TRANSMITTED.lock().unwrap().extend_from_slice(chunk);
        Ok(chunk.len())
    }

    pub fn recv(fd: i32, buffer: &mut [u8]) -> Result<usize, ()> {
        assert_eq!(fd, 1);
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        buffer[..response.len()].copy_from_slice(response);
        Ok(response.len())
    }
}

#[test]
fn final_resources_upload_retains_the_bytes_from_the_frame_census() {
    // Caps is the integer-only, native ABI record, with no padding.
    let caps = unsafe { core::mem::transmute::<[u8; 512], gpu_abi::Caps>([3; 512]) };
    artifacts::upload_slot(Some(&caps), true).unwrap();
    let transmitted = TRANSMITTED.lock().unwrap();
    let transcript = host_std::str::from_utf8(&transmitted).unwrap();
    let (header, body) = transcript.split_once("\r\n\r\n").unwrap();
    assert!(header.starts_with("PUT /gt710-upload/fixture/final HTTP/1.1\r\n"));
    assert!(header.contains(&format!("\r\nContent-Length: {}\r\n", body.len())));

    let mut lines = body.lines();
    assert_eq!(lines.next(), Some("startup and runtime probes"));
    let row = lines.next().unwrap();
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
    assert_eq!(
        row,
        format!("GT710_RESOURCES {{\"schema\":1,\"type\":\"caps\",\"bytes\":512,\"hex\":\"{}\",\"frame_census_hex\":\"{}\",\"console_check_hex\":\"{}\"}}",
                "03".repeat(512),
                hex(b"site gpu/dma.rs:197 8013\nowner buffers 13598\n"),
                hex(b"console check: ok\n"))
    );
    assert!(lines.next().is_none());
}
