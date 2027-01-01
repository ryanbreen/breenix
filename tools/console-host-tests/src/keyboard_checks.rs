//! Exercise the real KD dispatcher, the input core and the console consumer.
use super::*;
use event::*;
use input::{report_key as key, Device::UsbBootKeyboard as Usb};
use kbd::abi::*;

fn run(vt: usize, request: u64, arg: u64, root: bool, own: bool) -> Result<i32, i32> {
    kbd::ioctl::run(vt, request, arg, || Ok((root, own)))
}

fn call<T>(request: u64, data: &mut T) -> Result<i32, i32> {
    assert!(kbd::ioctl::handles(request));
    run(1, request, data as *mut T as u64, true, false)
}

fn set(table: u8, key: u16, value: u16) {
    let mut entry = KbEntry {
        table,
        index: key as u8,
        value,
    };
    assert_eq!(call(KDSKBENT, &mut entry), Ok(0));
    entry.value = !value;
    assert_eq!(call(KDGKBENT, &mut entry), Ok(0));
    assert_eq!(entry.value, value);
}

fn tap(code: u16) {
    key(Usb(1), code, PRESS);
    key(Usb(1), code, RELEASE);
}

pub(super) fn check() {
    FG.store(1, Ordering::Relaxed);
    ACCEPT.store(true, Ordering::Relaxed);
    // The previous session was authorized just before getty revoked the VT.
    let late = kbd::ioctl::run(1, KDSKBMODE, K_OFF.into(), || {
        kbd::reset(1);
        Ok((false, true))
    });
    kbd::reset(1);
    // A single refused byte must not turn the rest of a function string
    // into a different command.
    REFUSE_ONCE.store(true, Ordering::Relaxed);
    tap(KEY_F1);
    let suffix = BYTES.lock().unwrap().drain(..).collect::<Vec<_>>();
    assert_eq!((late, suffix), (Err(5), Vec::new()));
    // A dropped device must not leave another device typing with Shift.
    key(Usb(2), KEY_LEFTSHIFT, PRESS);
    crate::keyboard::reset_keyboard(Usb(2));
    tap(KEY_A);
    received(b"a");
    for request in [KDSKBENT, KDSKBSENT, KDSKBDIACR, KDSETKEYCODE] {
        assert_eq!(run(1, request, 0, false, true), Err(1));
    }
    assert_eq!(run(1, KDSKBMODE, 0, false, false), Err(1));
    assert_eq!(run(1, KDSKBMODE, 256, true, false), Err(22));
    // The meta mode goes by itself beside the mode, and the flags with their defaults.
    let meta = || {
        // An int, and behind it what has to stay.
        let mut meta = [0i32, 2];
        run(2, KDGKBMETA, meta.as_mut_ptr() as u64, false, false).map(|_| meta.into())
    };
    assert_eq!(meta(), Ok((4, 2)));
    assert_eq!(run(2, KDSKBMETA, 3, false, false), Err(1));
    assert_eq!(run(2, KDSKBMETA, 5, true, false), Err(22));
    assert_eq!(run(2, KDSKBMETA, 1 << 32 | 3, false, true), Ok(0));
    assert_eq!(meta(), Ok((3, 2)));
    assert_eq!(run(2, KDSKBMODE, K_RAW.into(), true, false), Ok(0));
    assert_eq!(meta(), Ok((3, 2)));
    assert_eq!(run(2, KDSKBMODE, K_XLATE.into(), true, false), Ok(0));
    assert_eq!(run(2, KDSKBMETA, 4, true, false), Ok(0));
    let mut flags = [0u8, 7];
    assert_eq!(run(2, KDSKBLED, 0x80, true, false), Err(22));
    assert_eq!(run(2, KDSKBLED, 1 << 32 | 1, true, false), Err(22));
    assert_eq!(run(2, KDSKBLED, 0x62, true, false), Ok(0));
    assert_eq!(run(2, KDGKBLED, flags.as_mut_ptr() as u64, false, false), Ok(0));
    assert_eq!(flags, [0x62, 7]);
    assert_eq!(run(2, KDSKBLED, 0, true, false), Ok(0));
    assert_eq!(run(1, KDGKBENT, 0, false, false), Err(14));
    assert_eq!(run(1, KDSKBMODE, K_RAW.into(), false, true), Ok(0));
    tap(KEY_UP);
    received(&[0xe0, 0x48, 0xe0, 0xc8]);
    let mut mode = -1i32;
    assert_eq!(
        run(2, KDGKBMODE, &mut mode as *mut i32 as u64, false, false),
        Ok(0)
    );
    assert_eq!(mode, i32::from(K_XLATE));
    let mut scan = Keycode {
        scancode: 0xc8,
        keycode: 0,
    };
    call(KDGETKEYCODE, &mut scan).unwrap();
    assert_eq!(scan.keycode, u32::from(KEY_UP));
    scan.keycode = KEY_A.into();
    call(KDSETKEYCODE, &mut scan).unwrap();
    tap(KEY_UP);
    received(&[0xe0, 0x48, 0xe0, 0xc8]);
    run(1, KDSKBMODE, K_MEDIUMRAW.into(), true, false).unwrap();
    tap(KEY_UP);
    received(&[30, 158]);
    scan.scancode = 88;
    assert_eq!(call(KDSETKEYCODE, &mut scan), Err(22));
    kbd::reset(1);
    set(0, KEY_A, b'x'.into());
    tap(KEY_UP);
    received(b"x");
    set(0, KEY_RIGHTALT, ALTGR);
    set(2, KEY_A, b'y'.into());
    key(Usb(1), KEY_RIGHTALT, PRESS);
    tap(KEY_A);
    key(Usb(1), KEY_RIGHTALT, RELEASE);
    received(b"y");
    set(0, KEY_Q, DEAD + u16::from(b'^'));
    let mut accents = Accents {
        count: 257,
        triples: [[0; 3]; 256],
    };
    assert_eq!(call(KDSKBDIACR, &mut accents), Err(22));
    accents.count = 1;
    accents.triples[0] = [b'^', b'x', 0xea];
    call(KDSKBDIACR, &mut accents).unwrap();
    accents.count = 0;
    call(KDGKBDIACR, &mut accents).unwrap();
    assert_eq!(accents.count, 1);
    tap(KEY_Q);
    tap(KEY_A);
    received(&[0xea]);
    run(1, KDSKBMODE, K_UNICODE.into(), true, false).unwrap();
    tap(KEY_Q);
    tap(KEY_A);
    received("ê".as_bytes());
    // The recovery chord is resolved before OFF or any table lookup.
    set(12, KEY_F1 + 1, b'!'.into());
    run(1, KDSKBMODE, K_OFF.into(), true, false).unwrap();
    tap(KEY_A);
    key(Usb(1), KEY_LEFTCTRL, PRESS);
    key(Usb(1), KEY_LEFTALT, PRESS);
    tap(KEY_F1 + 1);
    key(Usb(1), KEY_LEFTCTRL, RELEASE);
    key(Usb(1), KEY_LEFTALT, RELEASE);
    assert_eq!(FG.load(Ordering::Relaxed), 2);
    received(b"");
    FG.store(1, Ordering::Relaxed);
    kbd::reset(1);
    GRAPHICS.store(true, Ordering::Relaxed);
    tap(KEY_A);
    received(b"a");
    GRAPHICS.store(false, Ordering::Relaxed);

    // A key must see one complete string from a single generation.
    set(0, KEY_A, F1 + 30);
    let mut text = KbString {
        function: 30,
        string: [b'z'; 512],
    };
    assert_eq!(call(KDSKBSENT, &mut text), Err(22));
    text.string[511] = 0;
    call(KDSKBSENT, &mut text).unwrap();
    text.string.fill(0);
    call(KDGKBSENT, &mut text).unwrap();
    assert_eq!(text.string[..511], [b'z'; 511]);
    let (ready, wait) = std::sync::mpsc::sync_channel(0);
    let seen = AtomicUsize::new(0);
    std::thread::scope(|threads| {
        let seen = &seen;
        threads.spawn(move || {
            for event in 0..512 {
                if event % 2 == 0 {
                    ready.send(()).unwrap();
                }
                tap(KEY_A);
                let mut bytes = BYTES.lock().unwrap();
                assert!(bytes.as_slice() == [b'z'; 511] || bytes.as_slice() == [b'w'; 257]);
                bytes.clear();
                seen.fetch_add(1, Ordering::Release);
            }
        });
        for i in 0..256 {
            wait.recv().unwrap();
            text.string.fill(0);
            if i % 2 == 0 {
                text.string[..257].fill(b'w');
            } else {
                text.string[..511].fill(b'z');
            }
            call(KDSKBSENT, &mut text).unwrap();
        }
    });
    assert_eq!(seen.load(Ordering::Acquire), 512);
    println!("keyboard: five KD families, permissions, recovery, graphics, 512 key events during 256 updates");
}
