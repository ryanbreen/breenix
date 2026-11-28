use super::{process, BTreeMap, Channel, Display, Errno, Error, Event, Message, Output, Ownership};

pub(super) fn reap(channel: &mut Channel, outputs: &mut BTreeMap<u64, Output>, connected: bool, compositor: Option<u64>, ownership: &mut Ownership, recover: bool) -> Result<bool, String> {
    loop {
        let mut status = 0;
        match process::waitpid(-1, &mut status, process::WNOHANG) {
            Ok(pid) if pid.raw() != 0 => {
                if let Some(output) = outputs.get_mut(&pid.raw()) { output.status = Some(status); output.stdin.take(); }
                // Collect the exited child's last writes before custody recovery can fail.
                // A descendant may retain a pipe writer: report the bounded snapshot now,
                // without waiting for EOF or delaying the exit notification.
                super::outputs(outputs, channel, connected)?;
                if compositor == Some(pid.raw()) {
                    ownership.apply(Event::Died, &mut Display)?;
                    if recover { ownership.apply(Event::Recover, &mut Display)?; }
                }
                // Exit is observable only after the supervisor has recovered custody.
                if connected { channel.queue(&Message::Exited { pid: pid.raw(), status })?; }
            }
            Ok(_) => return Ok(false),
            Err(Error::Os(Errno::EINTR)) => continue,
            Err(Error::Os(Errno::ECHILD)) => return Ok(true),
            Err(error) => return Err(error.to_string()),
        }
    }
}
