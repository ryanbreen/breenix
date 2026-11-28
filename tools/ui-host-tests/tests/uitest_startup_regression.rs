extern crate self as libbreenix;
use libuitest::supervisor::Message;

#[path = "../../../libs/libuitest/src/supervisor_startup.rs"]
mod startup_queue;

#[test]
fn a_closed_case_channel_still_queues_startup_without_sending() {
    struct Channel {
        queued: Vec<Message>,
        closed: bool,
    }
    impl Channel {
        fn queue(&mut self, message: &Message) -> Result<(), String> {
            match message {
                Message::Devices(ids) => self.queued.push(Message::Devices(*ids)),
                Message::Ready(pid) => self.queued.push(Message::Ready(*pid)),
                _ => panic!("unexpected startup message"),
            }
            Ok(())
        }

        fn send(&mut self, message: &Message) -> Result<(), String> {
            self.queue(message)?;
            if self.closed {
                Err("EPIPE".into())
            } else {
                Ok(())
            }
        }
    }

    for closed in [false, true] {
        let mut channel = Channel {
            queued: Vec::new(),
            closed,
        };
        startup_queue::queue_ready([11, 12], 23, |message| channel.queue(message))
            .expect("case exit prevented independent collection");
        assert!(matches!(
            &channel.queued[..],
            [Message::Devices([11, 12]), Message::Ready(23)]
        ));
    }
    let mut channel = Channel {
        queued: Vec::new(),
        closed: true,
    };
    assert!(channel.send(&Message::Ready(23)).is_err());
}

use std::sync::{Arc, Mutex};
static INFO: Mutex<abi::WinInfo> = Mutex::new(abi::WinInfo {
    id: 17,
    flags: 1,
    commit_id: 9,
});
mod abi {
    pub mod win_flags {
        pub const REGISTERED: u32 = 1;
        pub const VISIBLE: u32 = 2;
        pub const MINIMIZED: u32 = 4;
    }
    pub mod geometry_flags {
        pub const VISIBLE: u32 = 1;
    }
    #[derive(Default, Clone, Copy)]
    pub struct WinInfo {
        pub id: u64,
        pub flags: u32,
        pub commit_id: u64,
    }
}
#[derive(Debug)]
pub struct Error;
pub mod error {
    pub type Error = crate::Error;
}
mod window {
    use super::*;
    pub fn list(infos: &mut [abi::WinInfo]) -> Result<usize, Error> {
        infos[0] = *INFO.lock().unwrap();
        Ok(1)
    }
    pub fn set_geometry(id: u64, x: i32, y: i32, z: u32, flags: u32) -> Result<u64, Error> {
        assert_eq!((id, x, y, z, flags), (17, 0, 0, 0, 1));
        INFO.lock().unwrap().flags |= abi::win_flags::VISIBLE;
        Ok(0)
    }
}
struct Frame {
    serial: u64,
}
struct Compositor;
impl Compositor {
    fn pending(&self) -> Result<bool, i64> {
        Ok(true)
    }
    fn compose(&mut self) -> Result<Frame, i64> {
        assert_ne!(INFO.lock().unwrap().flags & 2, 0);
        Ok(Frame { serial: 5 })
    }
}
struct Kiosk {
    session: bool,
    compositor: Option<Arc<Mutex<Compositor>>>,
    last: u64,
}
impl Kiosk {
    fn compositor(&mut self) -> Result<Arc<Mutex<Compositor>>, i64> {
        let c = self
            .compositor
            .get_or_insert_with(|| Arc::new(Mutex::new(Compositor)));
        Ok(c.clone())
    }
}
fn custody() {}
#[path = "../../../userspace/programs/src/kiosk_compose.rs"]
mod compose;
use compose::{compose_damage, place_session_windows};
#[test]
fn registered_window_becomes_composited() {
    let mut kiosk = Kiosk {
        session: true,
        compositor: None,
        last: 0,
    };
    assert!(kiosk.session);
    compose_damage(&mut kiosk);
    assert_eq!(kiosk.last, 5);
    // Existing non-session kiosk protocol leaves geometry under its caller's control.
    *INFO.lock().unwrap() = abi::WinInfo {
        id: 17,
        flags: 1,
        commit_id: 9,
    };
    let mut kiosk = Kiosk {
        session: false,
        compositor: None,
        last: 0,
    };
    compose_damage(&mut kiosk);
    assert_eq!(kiosk.last, 0);
    // Visible or minimized geometry must survive subsequent session passes.
    for flags in [3, 5] {
        INFO.lock().unwrap().flags = flags;
        place_session_windows().unwrap();
        assert_eq!(INFO.lock().unwrap().flags, flags);
    }
    assert_eq!(INFO.lock().unwrap().id, 17);
    let _: Option<libbreenix::error::Error> = None;
    let _ = window::set_geometry as fn(u64, i32, i32, u32, u32) -> Result<u64, Error>;
    let _ = (
        abi::win_flags::REGISTERED,
        abi::win_flags::MINIMIZED,
        abi::geometry_flags::VISIBLE,
    );
}
