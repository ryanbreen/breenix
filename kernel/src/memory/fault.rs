//! The kernel's page-fault resolution step (E2.9, docs/plans/e2-sleepable-contexts.md
//! §5.2), shared by both architectures' fault handlers: each resolves through
//! `AddressSpace::resolve_fault` with a lookup run under the mapping lock
//! shared, and acts on the `Resolution`.
use super::address_space::{AddressSpace, FaultMode, KernelFaultEnv, Lookup, NoTarget, Resolution};
use super::file_map::{Access, FaultOutcome};

/// Resolve a fault on `space` with `lookup` (`AddressSpace::resolve_fault`).
pub(crate) fn resolve(
    space: &AddressSpace,
    from_user: bool,
    mode: FaultMode,
    lookup: impl FnMut(&super::address_space::Mapping) -> Lookup<NoTarget>,
) -> Resolution {
    space.resolve_fault(&KernelFaultEnv, from_user, mode, lookup)
}

/// A resolution step's `FaultOutcome` as a lookup result.
pub(crate) fn lookup_of(outcome: FaultOutcome) -> Lookup<NoTarget> {
    match outcome {
        FaultOutcome::NotFile => Lookup::Unhandled,
        FaultOutcome::Resolved => Lookup::Resolved,
        FaultOutcome::Signal(signal) => Lookup::Signal(signal),
        FaultOutcome::OutOfMemory => Lookup::NoMemory,
    }
}

/// A fault in a private anonymous, shared-memory or file mapping of
/// `space` (`memory::anon_map`, then `memory::file_map`).
pub(crate) fn mapping_fault(
    space: &AddressSpace,
    address: u64,
    access: Access,
    from_user: bool,
    mode: FaultMode,
) -> Resolution {
    resolve(space, from_user, mode, |mapping| {
        lookup_of(match super::anon_map::handle_fault(space, mapping, address, access) {
            FaultOutcome::NotFile => super::file_map::handle_fault(space, mapping, address, access),
            outcome => outcome,
        })
    })
}

/// What a fault that would have had to wait and may not does: a user access
/// or a kernel access refaults; a copy that may not wait
/// (`write_user_bytes_nofault`) takes its fixup.
pub(crate) fn busy_refaults() -> bool {
    !crate::syscall::userptr::uaccess_nofault()
}

/// The `FaultOutcome` a mapping fault's resolution reports to its handler.
/// A fault that would have waited refaults (`Resolved`) or, for a nofault
/// copy, reports no mapping so the copy takes its fixup.
pub(crate) fn outcome_of(resolution: Resolution) -> FaultOutcome {
    match resolution {
        Resolution::Unhandled => FaultOutcome::NotFile,
        Resolution::Resolved => FaultOutcome::Resolved,
        Resolution::Signal(signal) => FaultOutcome::Signal(signal),
        Resolution::OutOfMemory => FaultOutcome::OutOfMemory,
        Resolution::Busy | Resolution::Killed => {
            if busy_refaults() {
                FaultOutcome::Resolved
            } else {
                FaultOutcome::NotFile
            }
        }
    }
}
