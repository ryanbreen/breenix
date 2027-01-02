//! What Preferences and bprefs-helper agree on: the operations and the framing
//! of the fields on the helper's standard input. The operation is the helper's
//! only argument; its operands and the caller's password arrive on standard
//! input, so secrets stay out of the argument vector and the environment.
//!
//! Standard input is a sequence of fields, each a 4-byte little-endian length
//! followed by that many bytes. The first field is the caller's own password
//! (empty for root, which needs no password). The operation fixes how many
//! fields follow.

/// The longest password, in bytes (bu_crypt's limit).
pub const MAX_SECRET: usize = 1024;
/// The shortest new password: 8 bytes for the helper (chpasswd's limit), and
/// 8 characters, which is at least that, for Preferences.
pub const MIN_NEW_SECRET: usize = 8;
/// The longest account name.
pub const MAX_LOGIN: usize = 32;
/// The longest full name, in bytes.
pub const MAX_FULL_NAME: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Change the password of the caller's own login: [password, login, new]. The login
    /// must carry the caller's user ID; it is named because two logins may share one.
    Password,
    /// Set another account's password: [password, login, new].
    SetPassword,
    /// Add an account: [password, login, full name, new, administrator "0" or "1"].
    AddUser,
    /// Remove an account and its home: [password, login].
    RemoveUser,
    /// Make an account an administrator or not: [password, login, "0" or "1"].
    SetAdmin,
    /// Configure an interface: [password, interface, "dhcp" or "static",
    /// address, netmask, gateway]; the last three are empty for DHCP, and the
    /// gateway may be empty for a static address.
    Interface,
    /// Set the name servers: [password, addresses separated by spaces].
    Dns,
    /// Set the host name: [password, name].
    Hostname,
    /// Set the time zone: [password, zone name or "UTC"].
    Zone,
    /// Turn network time on or off: [password, "on" or "off", servers
    /// separated by spaces]; the servers are empty to turn it off.
    NetworkTime,
    /// Set the clock while network time is off: [password, local date and
    /// time as YYYY-MM-DD HH:MM:SS, or with AM or PM after it].
    Time,
    /// Write the desktop's times with 12 hours or 24: ["", "12" or "24"].
    Hours,
    /// Make the desktop a light one or a dark one: ["", "light" or "dark"].
    Appearance,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Password => "password",
            Op::SetPassword => "set-password",
            Op::AddUser => "add-user",
            Op::RemoveUser => "remove-user",
            Op::SetAdmin => "set-admin",
            Op::Interface => "interface",
            Op::Dns => "dns",
            Op::Hostname => "hostname",
            Op::Zone => "zone",
            Op::NetworkTime => "network-time",
            Op::Time => "time",
            Op::Hours => "hours",
            Op::Appearance => "appearance",
        }
    }
    /// How many fields the operation takes, the caller's password included.
    pub fn fields(self) -> usize {
        match self {
            Op::Password => 3,
            Op::SetPassword => 3,
            Op::AddUser => 5,
            Op::RemoveUser => 2,
            Op::SetAdmin => 3,
            Op::Interface => 6,
            Op::Dns => 2,
            Op::Hostname => 2,
            Op::Zone => 2,
            Op::NetworkTime => 3,
            Op::Time => 2,
            Op::Hours => 2,
            Op::Appearance => 2,
        }
    }
    /// Whether only an administrator may ask for it. Changing your own
    /// password is open to each account; the network, date, and time
    /// settings, like the other accounts, are an administrator's.
    pub fn needs_admin(self) -> bool {
        self != Op::Password
    }
}
