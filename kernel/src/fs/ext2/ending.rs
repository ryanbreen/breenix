//! How long the end of a mount's writes goes on (`shutdown_mount`): only time ends it. Also
//! builds in tools/ext2-host-tests.

/// What one turn of it came to.
pub(crate) enum Turn {
    Done,
    /// There is more, and others have the mount first.
    More,
    /// A step of it was refused, and does not say why.
    Refused,
}

/// Take turns until one says that it is done. What a turn is refused can be there a moment
/// later, as memory can and a disk that refused a block once, so it is taken again, however
/// often that comes, until `deadline`. A caller without one (`u64::MAX`) has ten seconds from
/// the first of the refusals that follow each other. An error for which `is_last`, as that of a
/// disk that the mount has stopped for, ends it at once.
pub(crate) fn take_turns(
    deadline: u64,
    now: impl Fn() -> u64,
    pause: impl Fn(u64),
    is_last: impl Fn(&'static str) -> bool,
    mut turn: impl FnMut() -> Result<Turn, &'static str>,
) -> Result<(), &'static str> {
    const LATE: &str = "Filesystem shutdown deadline expired";
    let (mut until, mut said) = (deadline, LATE);
    loop {
        if now() >= until {
            return Err(said);
        }
        let refused = match turn() {
            Ok(Turn::Done) => return Ok(()),
            Ok(Turn::More) => {
                (until, said) = (deadline, LATE);
                pause(1_000_000);
                continue;
            }
            Ok(Turn::Refused) => LATE,
            Err(error) => error,
        };
        if is_last(refused) {
            return Err(refused);
        }
        said = refused;
        if until == u64::MAX {
            until = now().saturating_add(10_000_000_000);
        }
        pause(10_000_000);
    }
}
