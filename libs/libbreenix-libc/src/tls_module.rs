//! Interpreter-to-libc TLS template ABI (ELF gABI §7.7, AMD64 psABI §4.4.1).

/// A process has at most this many TLS-bearing objects.
pub const MAX_TLS_MODULES: usize = 32;

/// The second word of an AArch64 TLS descriptor for an object that dlopen
/// added: its module ID less 1 from this bit on, and below that the offset of
/// the variable in the object's thread-local data.
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
pub const LATE_MODULE_SHIFT: u32 = 48;

/// One template. Its one-based table index is the module ID. The interpreter
/// supplies a process-lifetime, relocated tdata image.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TlsModule {
    pub image: *const u8,
    pub file_size: usize,
    pub mem_size: usize,
    pub align: usize,
}
