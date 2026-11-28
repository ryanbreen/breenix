use super::Message;

/// The case can already have exited. Publish both initial messages through
/// the queue and leave channel closure to the supervisor's collector loop.
pub(super) fn queue_ready(
    devices: [u32; 2], pid: u64, mut queue: impl FnMut(&Message) -> Result<(), String>,
) -> Result<(), String> {
    queue(&Message::Devices(devices))?;
    queue(&Message::Ready(pid))
}
