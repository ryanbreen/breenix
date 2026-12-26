//! PSCI calls through the HVC conduit: SMP bring-up and system power.

/// Request a system reset. Returns if firmware rejects the request.
pub fn system_reset() {
    power_call(0x84000009);
}

/// Request system power-off. Returns if firmware rejects the request.
pub fn system_off() {
    power_call(0x84000008);
}

fn power_call(function_id: u64) {
    call(function_id, [0; 3]);
}

/// Make one PSCI call and return its status, which is negative for an error.
///
/// A panic comes through here after its capture: no locks or allocation.
pub(super) fn call(function_id: u64, arguments: [u64; 3]) -> i64 {
    let status: u64;
    // SAFETY: the firmware changes no memory of ours, and of our registers at
    // most x0 to x17 (SMCCC 1.0; from 1.1 on, only x0 to x3), which the C ABI's
    // clobbers cover. Without `nomem`, what a CPU reads as it starts is written
    // before the call that starts it.
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inout("x0") function_id => status,
            inout("x1") arguments[0] => _,
            inout("x2") arguments[1] => _,
            inout("x3") arguments[2] => _,
            clobber_abi("C"),
            options(nostack),
        );
    }
    // Each status fits in w0. The upper half of x0 is undefined after a 32-bit call.
    i64::from(status as i32)
}
