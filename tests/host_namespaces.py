"""The kernel's user and PID namespaces for a harness that copies process code.

`MODULES` goes at the root of the harness, whose `process` has `ProcessId` and
takes in `PROCESS`, whose `fs` takes in `FS` (or is `FS_MODULE`), and whose
`syscall` has `errno`.
"""
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
KERNEL = ROOT / "kernel/src"

MODULES = f'''
pub mod irq_safe_mutex {{
    /// Each test has its rows to itself, and a lock of the standard library may ask for memory.
    pub struct IrqSafeMutex<T>(std::cell::RefCell<T>);
    unsafe impl<T: Send> Sync for IrqSafeMutex<T> {{}}
    impl<T> IrqSafeMutex<T> {{
        pub const fn new(value: T) -> Self {{ Self(std::cell::RefCell::new(value)) }}
        pub fn lock(&self) -> std::cell::RefMut<'_, T> {{ self.0.borrow_mut() }}
    }}
}}
#[path = "{KERNEL}/process/capability.rs"]
pub mod capability;
#[path = "{KERNEL}/fs/attrs.rs"]
pub mod attrs;
#[path = "{ROOT}/tools/test-support/namespaces.rs"]
pub mod namespaces;
use attrs::{{Kgid, Kuid}};
use namespaces::{{pid_ns::PidNs, user_ns::UserNs}};
'''
PROCESS = '''
    pub use crate::capability;
    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub const RESERVED_INIT_PID: u64 = 1;
'''
FS_MODULE = "pub mod fs { pub use crate::attrs; }\n"
