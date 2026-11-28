An exclusive sleeping lock accepts a `Send` value, but its guard exposes `&T`.
Rust must reject sharing that guard when `T` is a `Cell`.

```compile_fail,E0277
# #[path = "lib.rs"] mod sync_host;
# pub use sync_host::*;
use std::cell::Cell;
use sleep_lock::SleepLock;

fn requires_send(_: impl Send) {}

# fn main() {
    let lock = SleepLock::new(Cell::new(0u32));
    let guard = lock.lock();
    requires_send(&guard);
# }
```

Moving an owned sleeping guard would release it on a different thread from
the one that owns its validator entry.

```compile_fail,E0277
# #[path = "lib.rs"] mod sync_host;
# pub use sync_host::*;
use sleep_lock::SleepLock;

fn requires_send(_: impl Send) {}

# fn main() {
    let lock = SleepLock::new(0u32);
    requires_send(lock.lock());
# }
```

```compile_fail,E0277
# #[path = "lib.rs"] mod sync_host;
# pub use sync_host::*;
use sleep_lock::SleepRwLock;

fn requires_send(_: impl Send) {}

# fn main() {
    let lock = SleepRwLock::new(0u32);
    requires_send(lock.read());
# }
```

```compile_fail,E0277
# #[path = "lib.rs"] mod sync_host;
# pub use sync_host::*;
use sleep_lock::SleepRwLock;

fn requires_send(_: impl Send) {}

# fn main() {
    let lock = SleepRwLock::new(0u32);
    requires_send(lock.write());
# }
```
