//! A task's command name (proc_pid_comm(5), PR_SET_NAME(2const)): at most 15
//! bytes of any value but NUL. Each task has its own. An exec sets it to the
//! last component of the program's path, a fork or clone copies the caller's,
//! and prctl(2) or a write to the `comm` file changes it.

/// The bytes PR_GET_NAME gives: the longest name and its NUL (TASK_COMM_LEN).
pub const SIZE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comm([u8; SIZE]);

impl Comm {
    /// `name` up to its first NUL, cut to 15 bytes.
    pub fn new(name: &[u8]) -> Self {
        let mut bytes = [0; SIZE];
        for (to, from) in bytes[..SIZE - 1].iter_mut().zip(name.iter().take_while(|byte| **byte != 0)) {
            *to = *from;
        }
        Self(bytes)
    }

    /// The name an exec of the program at `path` gives.
    pub fn of_program(path: &[u8]) -> Self {
        Self::new(path.rsplit(|byte| *byte == b'/').next().unwrap_or(path))
    }

    pub fn as_bytes(&self) -> &[u8] {
        let end = self.0.iter().position(|byte| *byte == 0).unwrap_or(SIZE);
        &self.0[..end]
    }

    /// The name, followed by NUL bytes.
    pub fn padded(&self) -> &[u8; SIZE] {
        &self.0
    }

    /// The bytes of the name as /proc/PID/status shows them: a newline is
    /// `\n` and a backslash is `\\`, so the name stays on its line.
    pub fn escaped(&self) -> impl Iterator<Item = u8> + '_ {
        self.as_bytes().iter().flat_map(|byte| {
            let (first, second) = match byte {
                b'\n' => (b'\\', Some(b'n')),
                b'\\' => (b'\\', Some(b'\\')),
                byte => (*byte, None),
            };
            core::iter::once(first).chain(second)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_cut_to_fifteen_bytes_and_ends_at_a_nul() {
        assert_eq!(Comm::new(b"abcdefghijklmnopqrst").as_bytes(), b"abcdefghijklmno");
        assert_eq!(Comm::new(b"ab\0cd").padded(), b"ab\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        assert_eq!(Comm::new(b"").as_bytes(), b"");
        // Linux counts bytes, not characters: it cuts one in two.
        let accents = "\u{e9}".repeat(8);
        assert_eq!(Comm::new(accents.as_bytes()).as_bytes(), &accents.as_bytes()[..15]);
        assert_eq!(Comm::new(b"\xe9\xff!").as_bytes(), b"\xe9\xff!");
    }

    #[test]
    fn a_program_gives_the_last_component_of_its_path() {
        assert_eq!(Comm::of_program(b"/bin/true").as_bytes(), b"true");
        assert_eq!(Comm::of_program(b"bsh").as_bytes(), b"bsh");
        assert_eq!(Comm::of_program(b"/usr/local/cbin/a_rather_long_program").as_bytes(), b"a_rather_long_p");
    }

    #[test]
    fn status_escapes_what_would_break_its_line() {
        let shown: Vec<u8> = Comm::new(b"with\nline\\ (x").escaped().collect();
        assert_eq!(shown, b"with\\nline\\\\ (x");
    }
}
