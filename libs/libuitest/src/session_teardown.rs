/// Keep the last supervisor phase on any failed stop poll.
pub(super) fn wait_for_stop<T>(
    session: &mut T,
    mut poll: impl FnMut(&mut T) -> Result<bool, String>,
    phase: impl FnOnce(&T) -> String,
) -> Result<(), String> {
    loop {
        match poll(session) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => return Err(format!("{error}; {}", phase(session))),
        }
    }
}
