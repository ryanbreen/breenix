//! POSIX errno values
//!
//! These match Linux errno values for compatibility.

/// Error numbers returned by syscalls
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Errno {
    /// Operation not permitted
    EPERM = 1,
    /// No such file or directory
    ENOENT = 2,
    /// No such process
    ESRCH = 3,
    /// Interrupted system call
    EINTR = 4,
    /// I/O error
    EIO = 5,
    /// No such device or address
    ENXIO = 6,
    /// Argument list too long
    E2BIG = 7,
    /// Exec format error
    ENOEXEC = 8,
    /// Bad file descriptor
    EBADF = 9,
    /// No child processes
    ECHILD = 10,
    /// Resource temporarily unavailable
    EAGAIN = 11,
    /// Out of memory
    ENOMEM = 12,
    /// Permission denied
    EACCES = 13,
    /// Bad address
    EFAULT = 14,
    /// Block device required
    ENOTBLK = 15,
    /// Device or resource busy
    EBUSY = 16,
    /// File exists
    EEXIST = 17,
    /// Cross-device link
    EXDEV = 18,
    /// No such device
    ENODEV = 19,
    /// Not a directory
    ENOTDIR = 20,
    /// Is a directory
    EISDIR = 21,
    /// Invalid argument
    EINVAL = 22,
    /// File table overflow
    ENFILE = 23,
    /// Too many open files
    EMFILE = 24,
    /// Not a typewriter
    ENOTTY = 25,
    /// Text file busy
    ETXTBSY = 26,
    /// File too large
    EFBIG = 27,
    /// No space left on device
    ENOSPC = 28,
    /// Illegal seek
    ESPIPE = 29,
    /// Read-only file system
    EROFS = 30,
    /// Too many links
    EMLINK = 31,
    /// Broken pipe
    EPIPE = 32,
    /// Result buffer too small (Rust libc Linux ERANGE, getxattr(2)).
    ERANGE = 34,
    /// Resource deadlock would occur
    EDEADLK = 35,
    /// Path exceeds the limit (Rust libc Linux ENAMETOOLONG, path_resolution(7)).
    ENAMETOOLONG = 36,
    /// No record locks available
    ENOLCK = 37,
    /// Function not implemented
    ENOSYS = 38,
    /// Directory not empty
    ENOTEMPTY = 39,
    /// Attribute absent (Rust libc Linux ENODATA, getxattr(2)).
    ENODATA = 61,
    /// Protocol not supported
    EPROTONOSUPPORT = 93,
    /// Operation not supported
    EOPNOTSUPP = 95,
    /// Address family not supported
    EAFNOSUPPORT = 97,
    /// Address already in use
    EADDRINUSE = 98,
    /// Cannot assign requested address
    EADDRNOTAVAIL = 99,
    /// Network is down
    ENETDOWN = 100,
    /// Network is unreachable
    ENETUNREACH = 101,
    /// Connection reset by peer
    ECONNRESET = 104,
    /// No buffer space available
    ENOBUFS = 105,
    /// Transport endpoint is already connected
    EISCONN = 106,
    /// Transport endpoint is not connected
    ENOTCONN = 107,
    /// Connection timed out
    ETIMEDOUT = 110,
    /// Connection refused
    ECONNREFUSED = 111,
    /// Operation already in progress
    EALREADY = 114,
    /// Operation now in progress
    EINPROGRESS = 115,
    /// What the handle stood for is gone: a graphics context the kernel gave up, say
    ESTALE = 116,
    /// Bad message
    EBADMSG = 74,
    /// Message too long
    EMSGSIZE = 90,
    /// Argument outside the function's domain
    EDOM = 33,
    /// Too many symbolic links
    ELOOP = 40,
    /// No message of the desired type
    ENOMSG = 42,
    /// Identifier removed
    EIDRM = 43,
    /// Machine is not on the network
    ENONET = 64,
    /// Protocol error
    EPROTO = 71,
    /// The call is to be made again
    ERESTART = 85,
    /// Value too large for its type
    EOVERFLOW = 75,
    /// The descriptor is not in a state for the call
    EBADFD = 77,
    /// Too many users
    EUSERS = 87,
    /// Not a socket
    ENOTSOCK = 88,
    /// Destination address required
    EDESTADDRREQ = 89,
    /// Protocol wrong for this type of socket
    EPROTOTYPE = 91,
    /// Protocol option not available
    ENOPROTOOPT = 92,
    /// Socket type not supported
    ESOCKTNOSUPPORT = 94,
    /// Connection aborted
    ECONNABORTED = 103,
    /// Host is down
    EHOSTDOWN = 112,
    /// No route to host
    EHOSTUNREACH = 113,
    /// Operation canceled
    ECANCELED = 125,
}

impl Errno {
    /// Convert a raw syscall return value to Result
    ///
    /// Syscalls return negative errno on error, non-negative on success.
    pub fn from_syscall(ret: i64) -> Result<u64, Errno> {
        if ret >= 0 {
            Ok(ret as u64)
        } else {
            Err(Errno::from_raw(-ret))
        }
    }

    /// Convert raw errno value to Errno enum. A number the enum lacks becomes EINVAL, so
    /// each error in kernel/src/syscall/errno.rs needs a variant here.
    pub fn from_raw(val: i64) -> Errno {
        match val {
            1 => Errno::EPERM,
            2 => Errno::ENOENT,
            3 => Errno::ESRCH,
            4 => Errno::EINTR,
            5 => Errno::EIO,
            6 => Errno::ENXIO,
            7 => Errno::E2BIG,
            8 => Errno::ENOEXEC,
            9 => Errno::EBADF,
            10 => Errno::ECHILD,
            11 => Errno::EAGAIN,
            12 => Errno::ENOMEM,
            13 => Errno::EACCES,
            14 => Errno::EFAULT,
            15 => Errno::ENOTBLK,
            16 => Errno::EBUSY,
            17 => Errno::EEXIST,
            18 => Errno::EXDEV,
            19 => Errno::ENODEV,
            20 => Errno::ENOTDIR,
            21 => Errno::EISDIR,
            22 => Errno::EINVAL,
            23 => Errno::ENFILE,
            24 => Errno::EMFILE,
            25 => Errno::ENOTTY,
            26 => Errno::ETXTBSY,
            27 => Errno::EFBIG,
            28 => Errno::ENOSPC,
            29 => Errno::ESPIPE,
            30 => Errno::EROFS,
            31 => Errno::EMLINK,
            32 => Errno::EPIPE,
            34 => Errno::ERANGE,
            35 => Errno::EDEADLK,
            36 => Errno::ENAMETOOLONG,
            37 => Errno::ENOLCK,
            38 => Errno::ENOSYS,
            39 => Errno::ENOTEMPTY,
            61 => Errno::ENODATA,
            93 => Errno::EPROTONOSUPPORT,
            95 => Errno::EOPNOTSUPP,
            97 => Errno::EAFNOSUPPORT,
            98 => Errno::EADDRINUSE,
            99 => Errno::EADDRNOTAVAIL,
            100 => Errno::ENETDOWN,
            101 => Errno::ENETUNREACH,
            104 => Errno::ECONNRESET,
            105 => Errno::ENOBUFS,
            106 => Errno::EISCONN,
            107 => Errno::ENOTCONN,
            110 => Errno::ETIMEDOUT,
            111 => Errno::ECONNREFUSED,
            114 => Errno::EALREADY,
            115 => Errno::EINPROGRESS,
            116 => Errno::ESTALE,
            74 => Errno::EBADMSG,
            90 => Errno::EMSGSIZE,
            33 => Errno::EDOM,
            40 => Errno::ELOOP,
            42 => Errno::ENOMSG,
            43 => Errno::EIDRM,
            64 => Errno::ENONET,
            71 => Errno::EPROTO,
            75 => Errno::EOVERFLOW,
            77 => Errno::EBADFD,
            85 => Errno::ERESTART,
            87 => Errno::EUSERS,
            88 => Errno::ENOTSOCK,
            89 => Errno::EDESTADDRREQ,
            91 => Errno::EPROTOTYPE,
            92 => Errno::ENOPROTOOPT,
            94 => Errno::ESOCKTNOSUPPORT,
            103 => Errno::ECONNABORTED,
            112 => Errno::EHOSTDOWN,
            113 => Errno::EHOSTUNREACH,
            125 => Errno::ECANCELED,
            _ => Errno::EINVAL, // Unknown error
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Errno;

    /// EHOSTUNREACH and fifteen others once arrived in programs as EINVAL.
    #[test]
    fn every_kernel_error_keeps_its_number() {
        let kernel = include_str!("../../../kernel/src/syscall/errno.rs");
        let mut seen = 0;
        for line in kernel.lines().filter_map(|l| l.strip_prefix("pub const ")) {
            let (name, value) = line.split_once(": i32 = ").unwrap();
            // Not an errno: i32::MAX, and no program sees it.
            if name == "RESTART_CALL" {
                continue;
            }
            let number: i64 = value.trim_end_matches(';').parse().unwrap();
            assert_eq!(Errno::from_raw(number) as i64, number, "{name}");
            seen += 1;
        }
        assert!(seen > 60, "{seen}");
    }
}
