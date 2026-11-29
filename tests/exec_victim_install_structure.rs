//! A thread an exec's kill marked is refused descriptor additions
//! (`ipc::fd::refuse_marked_installer`, E1-13, DEV-101(5)). These checks
//! hold the callers to what that refusal needs (#3371 third review):
//!
//! - a refused install gives its held slot back itself, so a caller never
//!   releases that slot again, and never rolls back a descriptor it did not
//!   install: the number may already be a CLONE_FILES sharer's;
//! - a socket call reports only descriptors it installed;
//! - the exec's kill publishes SIGKILL, and claims, in the hold that marks
//!   each peer, so no peer returns to user mode with a refusal's result.
//!
//! The callers are syscall-layer code that no host crate compiles, so the
//! checks read their source.

use std::fs;
use std::path::PathBuf;

fn repo_text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read repository file {relative}"))
}

/// The source with `//` comments blanked, so prose cannot satisfy a check.
fn code_only(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the item that starts at `signature`, through its closing brace.
fn item<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("find `{signature}`"));
    let open = start + source[start..].find('{').expect("item body");
    let mut depth = 0usize;
    for (offset, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced item `{signature}`");
}

#[test]
fn socket_install_reports_what_it_installed() {
    let source = code_only(&repo_text("kernel/src/syscall/socket.rs"));
    let install = item(&source, "fn install(");
    let signature = &install[..install.find('{').unwrap()];
    assert!(
        signature.contains("-> usize"),
        "socket.rs install must return how many held slots it filled: a refused \
         install leaves the rest given back, not installed"
    );
    let discarded: Vec<&str> = source
        .lines()
        .filter(|line| line.trim_start().starts_with("install("))
        .collect();
    assert!(
        discarded.is_empty(),
        "socket.rs discards install's count, so the call reports or rolls back \
         descriptors it never installed: {discarded:?}"
    );
}

#[test]
fn recvmsg_rolls_back_only_installed_rights() {
    let source = code_only(&repo_text("kernel/src/syscall/socket.rs"));
    let deliver = item(&source, "fn deliver_rights(");
    let install_at = deliver.find("install(").expect("deliver_rights installs");
    let truncate_at = deliver[install_at..].find("slots.truncate(");
    assert!(
        truncate_at.is_some(),
        "deliver_rights returns every held slot as installed; recvmsg's \
         rollback (close_own) would close a slot a refused install gave back, \
         which a CLONE_FILES sharer may have taken"
    );
}

#[test]
fn shm_slot_is_not_released_after_install_held() {
    let source = code_only(&repo_text("kernel/src/ipc/shmem/namespace.rs"));
    let install = item(&source, "fn install(mut self, descriptor: FileDescriptor)");
    let consumed = install.find("self.installed = true");
    let call = install.find(".install_held(").expect("Slot::install calls install_held");
    assert!(
        consumed.is_some_and(|at| at < call),
        "shm's Slot must count its hold spent before install_held: a refused \
         install gives the slot back itself, and Slot's drop releasing it again \
         in a later hold can take a sharer's reservation of that number"
    );
}

#[test]
fn exec_kill_publishes_sigkill_in_the_marking_hold() {
    let source = code_only(&repo_text("kernel/src/signal/delivery.rs"));
    let terminate = item(&source, "pub fn terminate_peers_for_exec(");
    let hold_start = terminate
        .find("with_process_manager(|manager| {")
        .expect("terminate_peers_for_exec marks under PROCESS_MANAGER");
    let hold = item(&terminate[hold_start..], "with_process_manager(|manager| {");
    assert!(hold.contains("exec_victim.store(true"), "the marks are stored in this hold");
    assert!(
        hold.contains("claim_kill_locked("),
        "terminate_peers_for_exec must publish SIGKILL and claim each peer in \
         the hold that marks it: between that hold and kill_process_now's own, \
         a marked peer's refused install returns EINTR to user mode"
    );
    assert!(
        !terminate.contains("kill_process_now(peer, 0, None)"),
        "kill_process_now must act on the claim made in the marking hold, not \
         publish again in a later one"
    );
}
