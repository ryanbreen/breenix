//! The record that `log` writes.

/// One authentication-log record (`docs/users/design.md`, section 3,
/// "Logging"): `<ISO time> <program>[pid] user= target= tty= result= cmd=`.
pub struct Record<'a> {
    pub program: &'a str,
    /// The account acting: the real user's name, or its uid.
    pub user: &'a str,
    pub target: &'a str,
    pub tty: &'a str,
    /// The refusal's reason (`refused:<reason>`), or no reason for `ok`.
    pub refused: Option<&'a str>,
    pub cmd: &'a str,
}
