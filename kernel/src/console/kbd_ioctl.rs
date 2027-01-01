//! ioctl_console(2), ioctl_kd(2) and docs/console/contract.md §§4.1, 9.3.
//! Copy user data outside the table read section and the writer lock.
use super::*;
use crate::syscall::{
    errno::{EFAULT, EINVAL, EIO, EPERM},
    userptr::{copy_from_user, copy_to_user},
};

pub(crate) fn handles(request: u64) -> bool {
    (KDGKBMODE..=KDSETKEYCODE).contains(&request) || (KDGKBMETA..=KDSKBLED).contains(&request)
}

fn get<T: crate::syscall::plain_data::PlainData>(arg: u64) -> Result<T, i32> {
    copy_from_user(arg as *const T).map_err(|_| EFAULT)
}

fn put<T: Copy>(arg: u64, value: &T) -> Result<i32, i32> {
    copy_to_user(arg as *mut T, value)
        .map(|()| 0)
        .map_err(|_| EFAULT)
}

pub(crate) fn run(
    vt: usize,
    request: u64,
    arg: u64,
    authority: impl FnOnce() -> Result<(bool, bool), i32>,
) -> Result<i32, i32> {
    let mode = &MODE[vt - 1];
    let lifetime = mode.load(SeqCst) & LIFETIME;
    let (root, own) = authority()?;
    // Global writes can affect another user's login. Only keyboard mode
    // is private to a VT. console_ioctl(4) specifies EPERM on denial.
    if !root
        && (matches!(request, KDSKBENT | KDSKBSENT | KDSKBDIACR | KDSETKEYCODE)
            || (matches!(request, KDSKBMODE | KDSKBMETA | KDSKBLED) && !own))
    {
        return Err(EPERM);
    }
    match request {
        KDGKBMODE => return put(arg, &((mode.load(SeqCst) & !LIFETIME & !METABIT) as i32)),
        KDSKBMODE => {
            if arg > u64::from(K_OFF) {
                return Err(EINVAL);
            }
            mode.fetch_update(SeqCst, SeqCst, |current| {
                (current & LIFETIME == lifetime).then_some(current & (LIFETIME | METABIT) | arg as usize)
            })
            .map_err(|_| EIO)?;
            ACCENT[vt - 1].store(0, SeqCst);
        }
        KDGKBMETA => {
            let meta = if mode.load(SeqCst) & METABIT != 0 { K_METABIT } else { K_ESCPREFIX };
            return put(arg, &i32::from(meta));
        }
        KDSKBMETA => {
            // An int: what is above it in `arg` does not count, as on Linux.
            let bit = match u8::try_from(arg as u32) {
                Ok(K_METABIT) => METABIT,
                Ok(K_ESCPREFIX) => 0,
                _ => return Err(EINVAL),
            };
            mode.fetch_update(SeqCst, SeqCst, |current| {
                (current & LIFETIME == lifetime).then_some(current & !METABIT | bit)
            })
            .map_err(|_| EIO)?;
        }
        KDGKBLED => return put(arg, &super::super::keys::flags(vt)),
        KDSKBLED => {
            if arg & !0x77 != 0 {
                return Err(EINVAL);
            }
            super::super::keys::set_flags(vt, arg as u8);
            // As for a key that turns one of them: the keyboards get their lights.
            crate::drivers::xhci::lock_state_changed();
        }
        KDGKBENT => {
            let [table, index] = get::<[u8; 2]>(arg)?;
            let value = read(|map| map.entry(table, index));
            return put(
                arg,
                &KbEntry {
                    table,
                    index,
                    value,
                },
            );
        }
        KDSKBENT => {
            let KbEntry {
                table,
                index,
                value,
            } = get(arg)?;
            match value {
                HOLE..=CTRLR
                | CAPS_LOCK..=SCROLL_LOCK
                | DECR_CONSOLE..=SCROLL_FORWARD
                | CONSOLE_1..=0xd837
                | F1..=0xdeff => {}
                0xd800..=0xdfff => return Err(EINVAL),
                _ => {}
            }
            update(|map| map.entries[table as usize][index as usize] = value);
        }
        KDGKBSENT => {
            let function = get::<u8>(arg)?;
            let mut result = KbString {
                function,
                string: [0; 512],
            };
            read(|map| {
                let text = map.string(function);
                result.string[..text.len()].copy_from_slice(text);
            });
            return put(arg, &result);
        }
        KDSKBSENT => {
            let mut entry = get::<KbString>(arg)?;
            let n = entry.string.iter().position(|&b| b == 0).ok_or(EINVAL)?;
            entry.string[n..].fill(0);
            update(|map| {
                map.strings[entry.function as usize] = entry.string;
                map.loaded[entry.function as usize] = true;
            });
        }
        KDGKBDIACR => return put(arg, &read(|map| map.accents)),
        KDSKBDIACR => {
            let mut accents = get::<Accents>(arg)?;
            let n = accents.count as usize;
            if n > accents.triples.len() {
                return Err(EINVAL);
            }
            accents.triples[n..].fill([0; 3]);
            update(|map| map.accents = accents);
        }
        KDGETKEYCODE => {
            let scancode = get::<u32>(arg)?;
            if !(1..=255).contains(&scancode) {
                return Err(EINVAL);
            }
            let keycode = read(|map| u32::from(map.code(scancode as u8)));
            return put(arg, &Keycode { scancode, keycode });
        }
        KDSETKEYCODE => {
            let Keycode { scancode, keycode } = get(arg)?;
            if !(89..=255).contains(&scancode) || keycode >= KEYS as u32 {
                return Err(EINVAL);
            }
            update(|map| map.codes[scancode as usize] = keycode as u16);
        }
        _ => return Err(EINVAL),
    }
    Ok(0)
}

crate::syscall::plain_data::plain_data! {
    KbEntry { table, index, value }
    KbString { function, string }
    Accents { count, triples }
    Keycode { scancode, keycode }
}
