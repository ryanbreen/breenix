//! Numeric owner arguments use the command parser even before host
//! account lookup is available.
pub mod parse;

#[derive(Debug, Clone)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub gecos: String,
    pub home: String,
    pub shell: String,
    pub groups: Vec<u32>,
}
pub mod session {
    pub fn real_uid() -> u32 {
        crate::user_ids().0
    }
    pub fn account_by_uid(_: &std::path::Path, _: u32) -> Option<super::Account> {
        None
    }
    pub fn terminal_name(_: i32) -> Option<String> {
        None
    }
    pub fn terminal_owner(_: i32) -> Option<u32> {
        None
    }
    pub fn groups() -> std::io::Result<Vec<u32>> {
        super::super::unsupported()
    }
}
