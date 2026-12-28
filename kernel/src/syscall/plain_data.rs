//! Which types a copy from user memory may give (#3174).

/// A type for which every pattern of its bytes is a value. The bytes that
/// `userptr::copy_from_user` reads are the program's choice, so a type
/// without this property would let a program give the kernel a value that
/// its code takes to be impossible.
///
/// # Safety
/// Integers, floating-point numbers, raw pointers, and arrays and structs
/// of them are such types, with padding or without. A `bool`, a `char`, an
/// enum, a reference, and a type that holds one are not. `plain_data!`
/// implements the trait for a struct, and checks each field.
pub unsafe trait PlainData: Copy {}

macro_rules! numbers {
    ($($number:ty)*) => { $(
        // SAFETY: every pattern of bits is a number.
        unsafe impl PlainData for $number {}
    )* };
}
numbers!(u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize f32 f64);

// SAFETY: a raw pointer may hold any address.
unsafe impl<T> PlainData for *const T {}
// SAFETY: as above.
unsafe impl<T> PlainData for *mut T {}
// SAFETY: an array is its elements.
unsafe impl<T: PlainData, const N: usize> PlainData for [T; N] {}

/// `plain_data! { Header { version, pid } }` makes a struct `PlainData`, and
/// `Set { 0 }` one whose fields have no names. It does not compile when a
/// field is missing or is not `PlainData` itself.
macro_rules! plain_data {
    ($($type:path { $($field:tt),+ $(,)? })+) => { $(
        const _: fn($type) = |value| {
            fn plain<T: $crate::syscall::plain_data::PlainData>(_: T) {}
            let $type { $($field: _),+ } = value;
            $(plain(value.$field);)+
        };
        // SAFETY: the function above names each field, and each is plain data.
        unsafe impl $crate::syscall::plain_data::PlainData for $type {}
    )+ };
}
pub(crate) use plain_data;
