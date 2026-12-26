use super::{set_errno, Charset};
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::{AtomicU32, Ordering};

// Breenix category numbers, mirrored in include/locale.h: 0-6 in the order
// POSIX.1-2024 <locale.h> lists the categories. A locale is two bits per category: at
// 1 << category, set when the category has UTF-8 rather than the bytes of C, and at
// US << category, set besides when it is en_US.UTF-8 rather than C.UTF-8.
const LC_ALL: i32 = 0;
const LC_CTYPE: usize = 2;
const LC_MESSAGES: usize = 3;
const LC_MONETARY: usize = 4;
const LC_NUMERIC: usize = 5;
const LC_TIME: usize = 6;
const CATEGORIES: usize = 7;
const ALL_MASK: u32 = 0x7e;
const US: u32 = 1 << 8;
static GLOBAL: AtomicU32 = AtomicU32::new(0);
const NAMES: [&[u8]; CATEGORIES] = [
    b"LC_ALL",
    b"LC_COLLATE",
    b"LC_CTYPE",
    b"LC_MESSAGES",
    b"LC_MONETARY",
    b"LC_NUMERIC",
    b"LC_TIME",
];
const C: &[u8] = b"C\0";
const UTF8: &[u8] = b"C.UTF-8\0";
const US_UTF8: &[u8] = b"en_US.UTF-8\0";
static mut QUERY: [u8; 512] = [0; 512];
#[repr(C)]
struct Locale {
    bits: u32,
}

unsafe fn bytes<'a>(s: *const u8) -> &'a [u8] {
    let mut n = 0;
    while *s.add(n) != 0 {
        n += 1;
    }
    core::slice::from_raw_parts(s, n)
}
/// The bits of the locale `name` in a category, before the shift by the category.
fn parse(name: &[u8]) -> Option<u32> {
    match name {
        b"C" | b"POSIX" => Some(0),
        b"C.UTF-8" | b"C.utf8" => Some(1),
        b"en_US.UTF-8" | b"en_US.utf8" => Some(1 | US),
        _ => None,
    }
}
fn put(bits: u32, cat: usize, value: u32) -> u32 {
    bits & !((1 | US) << cat) | value << cat
}
fn name_of(bits: u32, cat: usize) -> &'static [u8] {
    match bits >> cat & (1 | US) {
        0 => C,
        1 => UTF8,
        _ => US_UTF8,
    }
}
fn environment(cat: usize) -> Option<u32> {
    for name in [NAMES[LC_ALL as usize], NAMES[cat], b"LANG".as_slice()] {
        if let Some(value) = crate::env::getenv_bytes(name) {
            if !value.is_empty() {
                return parse(value);
            }
        }
    }
    Some(0)
}
fn selected() -> u32 {
    unsafe {
        let p = *crate::pthread::locale_slot();
        if p.is_null() {
            GLOBAL.load(Ordering::Acquire)
        } else {
            (*(p as *const Locale)).bits
        }
    }
}
fn ctype(bits: u32) -> Charset {
    if bits & (1 << LC_CTYPE) != 0 {
        Charset::Utf8
    } else {
        Charset::Byte
    }
}
pub(super) fn encoding() -> Charset {
    ctype(selected())
}
pub(super) unsafe fn encoding_l(p: *mut c_void) -> Charset {
    ctype(bits_l(p))
}
fn is_us(bits: u32, cat: usize) -> bool {
    bits & US << cat != 0
}
pub(super) fn us_time() -> bool {
    is_us(selected(), LC_TIME)
}
pub(super) unsafe fn us_time_l(p: *mut c_void) -> bool {
    is_us(bits_l(p), LC_TIME)
}
pub(super) fn groups_digits() -> bool {
    is_us(selected(), LC_NUMERIC)
}
unsafe fn bits_l(p: *mut c_void) -> u32 {
    if p.is_null() || p as usize == usize::MAX {
        GLOBAL.load(Ordering::Acquire)
    } else {
        (*(p as *const Locale)).bits
    }
}
unsafe fn result(bits: u32, cat: i32) -> *mut u8 {
    if cat != LC_ALL {
        return name_of(bits, cat as usize).as_ptr() as *mut u8;
    }
    let first = name_of(bits, 1);
    if (2..CATEGORIES).all(|cat| name_of(bits, cat) == first) {
        return first.as_ptr() as *mut u8;
    }
    let out = &mut *addr_of_mut!(QUERY);
    let mut n = 0;
    for (cat, name) in NAMES.iter().enumerate().skip(1) {
        if n != 0 {
            out[n] = b';';
            n += 1;
        }
        for &c in *name {
            out[n] = c;
            n += 1;
        }
        out[n] = b'=';
        n += 1;
        let value = name_of(bits, cat);
        for &c in &value[..value.len() - 1] {
            out[n] = c;
            n += 1;
        }
    }
    out[n] = 0;
    out.as_mut_ptr()
}
fn apply(mut bits: u32, mask: u32, name: &[u8]) -> Option<u32> {
    // Accept our own aggregate LC_ALL query string as POSIX requires.
    if name.starts_with(b"LC_") {
        if mask != ALL_MASK {
            return None;
        }
        let mut found = 0;
        for assignment in name.split(|&c| c == b';') {
            let at = assignment.iter().position(|&c| c == b'=')?;
            let cat = NAMES.iter().position(|n| *n == &assignment[..at])?;
            if cat == 0 || found & (1 << cat) != 0 {
                return None;
            }
            found |= 1 << cat;
            bits = put(bits, cat, parse(&assignment[at + 1..])?);
        }
        return if found == ALL_MASK { Some(bits) } else { None };
    }
    for cat in 1..CATEGORIES {
        if mask & (1 << cat) == 0 {
            continue;
        }
        let value = if name.is_empty() {
            environment(cat)?
        } else {
            parse(name)?
        };
        bits = put(bits, cat, value);
    }
    Some(bits)
}
#[no_mangle]
pub unsafe extern "C" fn setlocale(cat: i32, name: *const u8) -> *mut u8 {
    if !(0..CATEGORIES as i32).contains(&cat) {
        return null_mut();
    }
    let old = GLOBAL.load(Ordering::Acquire);
    if name.is_null() {
        return result(old, cat);
    }
    let mask = if cat == LC_ALL { ALL_MASK } else { 1 << cat };
    let Some(bits) = apply(old, mask, bytes(name)) else {
        return null_mut();
    };
    GLOBAL.store(bits, Ordering::Release);
    result(bits, cat)
}
#[no_mangle]
pub unsafe extern "C" fn newlocale(mask: i32, name: *const u8, base: *mut c_void) -> *mut c_void {
    if name.is_null() || mask < 0 || mask as u32 & !ALL_MASK != 0 || base as usize == usize::MAX {
        set_errno(22);
        return null_mut();
    }
    let old = if base.is_null() {
        0
    } else {
        (*(base as *const Locale)).bits
    };
    let Some(bits) = apply(old, mask as u32, bytes(name)) else {
        set_errno(2);
        return null_mut();
    };
    // Reuse the base only after all validation succeeds.
    let p = if base.is_null() {
        crate::malloc(core::mem::size_of::<Locale>()) as *mut c_void
    } else {
        base
    };
    if p.is_null() {
        set_errno(12);
        return p;
    }
    (*(p as *mut Locale)).bits = bits;
    p
}
#[no_mangle]
pub unsafe extern "C" fn duplocale(p: *mut c_void) -> *mut c_void {
    if p.is_null() {
        set_errno(22);
        return null_mut();
    }
    let bits = bits_l(p);
    let out = crate::malloc(core::mem::size_of::<Locale>()) as *mut Locale;
    if out.is_null() {
        set_errno(12);
        return null_mut();
    }
    (*out).bits = bits;
    out as *mut c_void
}
#[no_mangle]
pub unsafe extern "C" fn freelocale(p: *mut c_void) {
    if !p.is_null() && p as usize != usize::MAX {
        crate::free(p as *mut u8);
    }
}
#[no_mangle]
pub unsafe extern "C" fn uselocale(p: *mut c_void) -> *mut c_void {
    let slot = crate::pthread::locale_slot();
    let old = *slot;
    if !p.is_null() {
        *slot = if p as usize == usize::MAX {
            null_mut()
        } else {
            p
        };
    }
    if old.is_null() {
        usize::MAX as *mut c_void
    } else {
        old
    }
}

#[repr(C)]
pub struct Lconv {
    decimal_point: *const u8,
    thousands_sep: *const u8,
    grouping: *const u8,
    int_curr_symbol: *const u8,
    currency_symbol: *const u8,
    mon_decimal_point: *const u8,
    mon_thousands_sep: *const u8,
    mon_grouping: *const u8,
    positive_sign: *const u8,
    negative_sign: *const u8,
    int_frac_digits: u8,
    frac_digits: u8,
    p_cs_precedes: u8,
    p_sep_by_space: u8,
    n_cs_precedes: u8,
    n_sep_by_space: u8,
    p_sign_posn: u8,
    n_sign_posn: u8,
    int_p_cs_precedes: u8,
    int_p_sep_by_space: u8,
    int_n_cs_precedes: u8,
    int_n_sep_by_space: u8,
    int_p_sign_posn: u8,
    int_n_sign_posn: u8,
}
// CHAR_MAX, which C17 7.11.2.1 uses for "not available in this locale": char is
// unsigned on aarch64 and signed on x86-64 (each architecture's psABI).
const UNSPEC: u8 = if cfg!(target_arch = "aarch64") {
    255
} else {
    127
};
const POSIX: Lconv = Lconv {
    decimal_point: b".\0".as_ptr(),
    thousands_sep: b"\0".as_ptr(),
    grouping: b"\0".as_ptr(),
    int_curr_symbol: b"\0".as_ptr(),
    currency_symbol: b"\0".as_ptr(),
    mon_decimal_point: b"\0".as_ptr(),
    mon_thousands_sep: b"\0".as_ptr(),
    mon_grouping: b"\0".as_ptr(),
    positive_sign: b"\0".as_ptr(),
    negative_sign: b"\0".as_ptr(),
    int_frac_digits: UNSPEC,
    frac_digits: UNSPEC,
    p_cs_precedes: UNSPEC,
    p_sep_by_space: UNSPEC,
    n_cs_precedes: UNSPEC,
    n_sep_by_space: UNSPEC,
    p_sign_posn: UNSPEC,
    n_sign_posn: UNSPEC,
    int_p_cs_precedes: UNSPEC,
    int_p_sep_by_space: UNSPEC,
    int_n_cs_precedes: UNSPEC,
    int_n_sep_by_space: UNSPEC,
    int_p_sign_posn: UNSPEC,
    int_n_sign_posn: UNSPEC,
};
/// The values that Debian 13 shows for en_US.UTF-8, in LC_NUMERIC and LC_MONETARY.
const fn conventions(numeric: bool, monetary: bool) -> Lconv {
    let mut values = POSIX;
    if numeric {
        values.thousands_sep = b",\0".as_ptr();
        values.grouping = b"\x03\0".as_ptr();
    }
    if !monetary {
        return values;
    }
    Lconv {
        int_curr_symbol: b"USD \0".as_ptr(),
        currency_symbol: b"$\0".as_ptr(),
        mon_decimal_point: b".\0".as_ptr(),
        mon_thousands_sep: b",\0".as_ptr(),
        mon_grouping: b"\x03\0".as_ptr(),
        negative_sign: b"-\0".as_ptr(),
        int_frac_digits: 2,
        frac_digits: 2,
        p_cs_precedes: 1,
        p_sep_by_space: 0,
        n_cs_precedes: 1,
        n_sep_by_space: 0,
        p_sign_posn: 1,
        n_sign_posn: 1,
        int_p_cs_precedes: 1,
        int_p_sep_by_space: 1,
        int_n_cs_precedes: 1,
        int_n_sep_by_space: 1,
        int_p_sign_posn: 1,
        int_n_sign_posn: 1,
        ..values
    }
}
static mut CONVENTIONS: [[Lconv; 2]; 2] = [
    [conventions(false, false), conventions(false, true)],
    [conventions(true, false), conventions(true, true)],
];
#[no_mangle]
pub extern "C" fn localeconv() -> *mut Lconv {
    let bits = selected();
    let (numeric, monetary) = (is_us(bits, LC_NUMERIC), is_us(bits, LC_MONETARY));
    unsafe { addr_of_mut!(CONVENTIONS[numeric as usize][monetary as usize]) }
}

// Item numbers, mirrored in include/langinfo.h: consecutive from 1 in the order
// of the POSIX.1-2024 <langinfo.h> table.
const CODESET: i32 = 1;
const D_T_FMT: i32 = 2;
const D_FMT: i32 = 3;
const T_FMT: i32 = 4;
const T_FMT_AMPM: i32 = 5;
const AM_STR: i32 = 6;
const PM_STR: i32 = 7;
const DAY_1: i32 = 8;
const ABDAY_1: i32 = 15;
const MON_1: i32 = 22;
const ALTMON_1: i32 = 34;
const ABMON_1: i32 = 46;
const ABALTMON_1: i32 = 58;
const ERA: i32 = 70;
const ALT_DIGITS: i32 = 74;
const RADIXCHAR: i32 = 75;
const THOUSEP: i32 = 76;
const YESEXPR: i32 = 77;
const NOEXPR: i32 = 78;
const CRNCYSTR: i32 = 79;

fn info(item: i32, bits: u32) -> *mut u8 {
    use super::calendar::{day_info, month_info};
    // The values are the POSIX locale's (POSIX.1-2024 XBD 7.3), which C.UTF-8 shares
    // apart from its codeset. en_US.UTF-8 has its own formats, answers, and separators.
    let us = |cat| is_us(bits, cat);
    let text: &[u8] = match item {
        DAY_1..=14 => return day_info((item - DAY_1) as usize, true),
        ABDAY_1..=21 => return day_info((item - ABDAY_1) as usize, false),
        // The POSIX locale has no alternative month names, so they are the plain ones.
        MON_1..=33 => return month_info((item - MON_1) as usize, true),
        ALTMON_1..=45 => return month_info((item - ALTMON_1) as usize, true),
        ABMON_1..=57 => return month_info((item - ABMON_1) as usize, false),
        ABALTMON_1..=69 => return month_info((item - ABALTMON_1) as usize, false),
        CODESET => {
            if ctype(bits) == Charset::Utf8 {
                b"UTF-8\0"
            } else {
                // The C locale maps each byte 0x00-0xFF to U+0000-U+00FF and back; this
                // is the IANA character-set registry's name for that mapping.
                b"ISO-8859-1\0"
            }
        }
        D_T_FMT if us(LC_TIME) => b"%a %d %b %Y %r %Z\0",
        D_FMT if us(LC_TIME) => b"%m/%d/%Y\0",
        T_FMT if us(LC_TIME) => b"%r\0",
        THOUSEP if us(LC_NUMERIC) => b",\0",
        YESEXPR if us(LC_MESSAGES) => b"^[+1yY]\0",
        NOEXPR if us(LC_MESSAGES) => b"^[-0nN]\0",
        CRNCYSTR if us(LC_MONETARY) => b"-$\0",
        D_T_FMT => b"%a %b %e %H:%M:%S %Y\0",
        D_FMT => b"%m/%d/%y\0",
        T_FMT => b"%H:%M:%S\0",
        T_FMT_AMPM => b"%I:%M:%S %p\0",
        AM_STR => b"AM\0",
        PM_STR => b"PM\0",
        RADIXCHAR => b".\0",
        YESEXPR => b"^[yY]\0",
        NOEXPR => b"^[nN]\0",
        // No eras or alternative digits. In C, THOUSEP is empty, and CRNCYSTR is empty
        // because the currency symbol is (POSIX.1-2024 <langinfo.h> allows "" then).
        ERA..=ALT_DIGITS | THOUSEP | CRNCYSTR => b"\0",
        _ => b"\0",
    };
    text.as_ptr() as *mut u8
}
#[no_mangle]
pub extern "C" fn nl_langinfo(item: i32) -> *mut u8 {
    info(item, selected())
}
#[no_mangle]
pub unsafe extern "C" fn nl_langinfo_l(item: i32, p: *mut c_void) -> *mut u8 {
    info(item, bits_l(p))
}
/// POSIX.1-2024 getlocalename_l: the name of one category of a locale object.
#[no_mangle]
pub unsafe extern "C" fn getlocalename_l(cat: i32, p: *mut c_void) -> *const u8 {
    if !(1..CATEGORIES as i32).contains(&cat) || p.is_null() {
        return core::ptr::null();
    }
    result(bits_l(p), cat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ffi::CStr;

    #[test]
    fn c_locale_objects_use_dot_radix_without_grouping() {
        // Each category independently selects C or C.UTF-8. Aliases and the
        // environment resolve to the same bit patterns as the named locales.
        for selection in 0..(1 << (CATEGORIES - 1)) {
            let mut locale = Locale {
                bits: selection << 1,
            };
            let object = (&mut locale as *mut Locale).cast();
            unsafe {
                let previous = uselocale(object);
                let conventions = &*localeconv();
                let radix = CStr::from_ptr(conventions.decimal_point.cast()).to_bytes();
                let separator = CStr::from_ptr(conventions.thousands_sep.cast()).to_bytes();
                let grouping = CStr::from_ptr(conventions.grouping.cast()).to_bytes();
                uselocale(previous);

                assert_eq!(radix, b".");
                assert!(separator.is_empty());
                assert!(grouping.is_empty());
                assert_eq!(
                    CStr::from_ptr(nl_langinfo_l(RADIXCHAR, object).cast()).to_bytes(),
                    b"."
                );
                assert!(CStr::from_ptr(nl_langinfo_l(THOUSEP, object).cast())
                    .to_bytes()
                    .is_empty());
            }
        }
    }

    /// The values are those that a program sees on Debian 13.
    #[test]
    fn en_us_has_its_own_conventions() {
        let text = |p: *const u8| unsafe { CStr::from_ptr(p.cast()) }.to_str().unwrap();
        let name = |bits| text(unsafe { result(bits, LC_ALL) });
        let all = apply(0, ALL_MASK, b"en_US.utf8").unwrap();
        assert_eq!(name(all), "en_US.UTF-8");
        assert_eq!(ctype(all), Charset::Utf8);
        let mixed = apply(all, 1 << LC_TIME, b"C.UTF-8").unwrap();
        let mixed = apply(mixed, 1 << LC_NUMERIC, b"POSIX").unwrap();
        let aggregate = "LC_COLLATE=en_US.UTF-8;LC_CTYPE=en_US.UTF-8;LC_MESSAGES=en_US.UTF-8;\
                         LC_MONETARY=en_US.UTF-8;LC_NUMERIC=C;LC_TIME=C.UTF-8";
        assert_eq!(name(mixed), aggregate);
        assert_eq!(apply(0, ALL_MASK, aggregate.as_bytes()), Some(mixed));
        assert_eq!(apply(0, ALL_MASK, b"en_US"), None);

        let items = |bits| {
            [D_T_FMT, D_FMT, T_FMT, T_FMT_AMPM, THOUSEP, YESEXPR, NOEXPR, CRNCYSTR]
                .map(|item| text(info(item, bits)))
        };
        let us = [
            "%a %d %b %Y %r %Z", "%m/%d/%Y", "%r", "%I:%M:%S %p", ",", "^[+1yY]", "^[-0nN]", "-$",
        ];
        assert_eq!(items(all), us);
        let c = ["%a %b %e %H:%M:%S %Y", "%m/%d/%y", "%H:%M:%S", "%I:%M:%S %p", ""];
        assert_eq!(items(mixed), [&c[..], &us[5..]].concat()[..]);

        let conventions = |bits| {
            let mut locale = Locale { bits };
            unsafe {
                let previous = uselocale((&mut locale as *mut Locale).cast());
                let values = &*localeconv();
                uselocale(previous);
                let strings = [
                    values.decimal_point, values.thousands_sep, values.grouping,
                    values.int_curr_symbol, values.currency_symbol, values.mon_decimal_point,
                    values.mon_thousands_sep, values.mon_grouping, values.positive_sign,
                    values.negative_sign,
                ];
                let numbers = [
                    values.int_frac_digits, values.frac_digits, values.p_cs_precedes,
                    values.p_sep_by_space, values.n_cs_precedes, values.n_sep_by_space,
                    values.p_sign_posn, values.n_sign_posn, values.int_p_cs_precedes,
                    values.int_p_sep_by_space, values.int_n_cs_precedes, values.int_n_sep_by_space,
                    values.int_p_sign_posn, values.int_n_sign_posn,
                ];
                (strings.map(text), numbers)
            }
        };
        let money = ["USD ", "$", ".", ",", "\x03", "", "-"];
        let places = [2, 2, 1, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1];
        let (strings, numbers) = conventions(all);
        assert_eq!((strings[..3].concat(), &strings[3..], numbers), (".,\x03".into(), &money[..], places));
        let (strings, numbers) = conventions(mixed);
        assert_eq!((strings[..3].concat(), &strings[3..], numbers), (".".into(), &money[..], places));
        let (strings, numbers) = conventions(put(0, LC_NUMERIC, 1 | US));
        assert_eq!((strings.concat(), numbers), (".,\x03".into(), [UNSPEC; 14]));
    }

    // The C headers and these constants must agree; parse the headers' #defines.
    fn defines(header: &str) -> std::collections::HashMap<&str, i32> {
        header
            .lines()
            .filter_map(|l| {
                let mut w = l.strip_prefix("#define ")?.split_whitespace();
                Some((w.next()?, w.next()?.parse().ok()?))
            })
            .collect()
    }
    #[test]
    fn headers_match_breenix_numbering() {
        let lc = defines(include_str!("../../include/locale.h"));
        assert_eq!(lc["LC_ALL"], super::LC_ALL);
        assert_eq!(lc["LC_CTYPE"] as usize, super::LC_CTYPE);
        assert_eq!(lc.len(), super::CATEGORIES);
        for (i, name) in super::NAMES.iter().enumerate() {
            assert_eq!(lc[core::str::from_utf8(name).unwrap()], i as i32);
        }
        let li = defines(include_str!("../../include/langinfo.h"));
        for (name, value) in [
            ("CODESET", super::CODESET),
            ("D_T_FMT", super::D_T_FMT),
            ("D_FMT", super::D_FMT),
            ("T_FMT", super::T_FMT),
            ("T_FMT_AMPM", super::T_FMT_AMPM),
            ("AM_STR", super::AM_STR),
            ("PM_STR", super::PM_STR),
            ("DAY_1", super::DAY_1),
            ("DAY_7", 14),
            ("ABDAY_1", super::ABDAY_1),
            ("ABDAY_7", 21),
            ("MON_1", super::MON_1),
            ("MON_12", 33),
            ("ALTMON_1", super::ALTMON_1),
            ("ALTMON_12", 45),
            ("ABMON_1", super::ABMON_1),
            ("ABMON_12", 57),
            ("ABALTMON_1", super::ABALTMON_1),
            ("ABALTMON_12", 69),
            ("ERA", super::ERA),
            ("ALT_DIGITS", super::ALT_DIGITS),
            ("RADIXCHAR", super::RADIXCHAR),
            ("THOUSEP", super::THOUSEP),
            ("YESEXPR", super::YESEXPR),
            ("NOEXPR", super::NOEXPR),
            ("CRNCYSTR", super::CRNCYSTR),
        ] {
            assert_eq!(li[name], value, "{name}");
        }
        assert_eq!(li.len(), 79);
        let mut values: Vec<_> = li.values().collect();
        values.sort();
        assert!(values.iter().enumerate().all(|(i, &&v)| v == i as i32 + 1));
    }
}
