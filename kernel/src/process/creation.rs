//! Proper process creation with user threads from start
//!
//! This module implements the new process creation model that follows Unix semantics:
//! - Processes are created as user threads from the beginning
//! - No kernel-to-user transitions via spawn threads
//! - Direct creation of user threads in Ring 3 mode
//! - Proper integration with the new minimal timer interrupt system

use crate::process::ProcessId;
use alloc::boxed::Box;
use alloc::string::String;

/// Create a new user process directly without spawn mechanism
///
/// This creates a process that starts as a userspace thread from the beginning,
/// following proper Unix semantics. The process is ready to be scheduled and
/// will start executing in Ring 3 userspace.
///
/// This is a thin wrapper around the existing process creation that ensures
/// the process starts as a user thread without spawn thread transitions.
/// Note: Uses x86_64-specific ELF loader and process creation
#[cfg(target_arch = "x86_64")]
pub fn create_user_process(name: String, elf_data: &[u8]) -> Result<ProcessId, &'static str> {
    log::info!(
        "create_user_process: Creating user process '{}' with new model",
        name
    );
    crate::serial_println!("create_user_process: ENTRY - Creating '{}'", name);

    // Create the process using existing infrastructure
    // NOTE: We do NOT disable interrupts here. Process creation requires frame
    // allocation which needs the MEMORY_INFO lock. If we disable interrupts while
    // holding PROCESS_MANAGER and then try to acquire MEMORY_INFO, we can deadlock
    // with other threads doing the same. The process manager lock itself provides
    // mutual exclusion - interrupt protection is not needed.
    // argv[0] is the process name, as on ARM64; without it the program sees argc=0.
    crate::serial_println!("create_user_process: Acquiring process manager lock");
    let mut default_argv_buf = crate::task::fallible::try_to_vec(name.as_bytes()).map_err(|_| "process allocation failed")?;
    default_argv_buf.try_reserve_exact(1).map_err(|_| "process allocation failed")?;
    default_argv_buf.push(0);
    let argv_slices: &[&[u8]] = &[&default_argv_buf];
    // The row's exit's room on the reclaim queue, reserved before the row is
    // published and outside PROCESS_MANAGER (E1-13c).
    let reclaim_room = crate::task::process_task::reserve_process_reclaim()
        .map_err(|_| "process allocation failed")?;
    let pid = {
        let mut manager_guard = crate::process::manager();
        crate::serial_println!("create_user_process: Got process manager lock");
        if let Some(ref mut manager) = *manager_guard {
            crate::serial_println!("create_user_process: Calling manager.create_process_with_argv");
            let root = super::credentials::ProcessCredentials::root();
            let result =
                manager.create_process_with_argv(name.clone(), elf_data, argv_slices, &root, None, reclaim_room);
            crate::serial_println!(
                "create_user_process: manager.create_process_with_argv returned: {:?}",
                result.is_ok()
            );
            result
        } else {
            crate::serial_println!("create_user_process: Process manager not available!");
            Err("Process manager not available")
        }
    }?;
    crate::serial_println!(
        "create_user_process: Process created with PID {}",
        pid.as_u64()
    );

    // The key difference: Add the thread directly to scheduler as a user thread
    // without going through the spawn mechanism
    // Note: spawn() already has its own interrupt protection, so we don't need
    // to wrap this part
    crate::serial_println!("create_user_process: About to add thread to scheduler");
    let publication = {
        crate::serial_println!(
            "create_user_process: Acquiring process manager for thread scheduling"
        );
        let mut manager_guard = crate::process::manager();
        crate::serial_println!("create_user_process: Got process manager lock for scheduling");
        if let Some(ref mut manager) = *manager_guard {
            if let Some(process) = manager.get_process_mut(pid) {
                if let Some(ref mut main_thread) = process.main_thread {
                    // Verify it's a user thread
                    if main_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                        log::info!(
                            "create_user_process: Scheduling user thread {} ('{}')",
                            main_thread.id,
                            main_thread.name
                        );
                        crate::serial_println!(
                            "create_user_process: Calling scheduler::spawn for thread {}",
                            main_thread.id
                        );
                        let thread_id = main_thread.id;
                        // Boot and test creation: a refusal after the row is
                        // inserted stops the kernel (plan 7.4).
                        let copy = main_thread.try_publish_to_scheduler().expect("boot: scheduler thread copy");
                        Ok((Box::try_new(copy).expect("boot: scheduler thread box"), thread_id))
                    } else {
                        log::error!(
                            "create_user_process: Thread {} is not a user thread!",
                            main_thread.id
                        );
                        Err("Created thread is not a user thread")
                    }
                } else {
                    Err("Process has no main thread")
                }
            } else {
                Err("Failed to find created process")
            }
        } else {
            Err("Process manager not available")
        }
    };
    let (scheduler_thread, thread_id) = match publication {
        Ok(publication) => publication,
        Err(error) => return Err(error),
    };

    // Creation adopts the new process's group only when the console's
    // foreground group is missing or dead; a live one belongs to whoever set
    // it with tcsetpgrp (S21, S25).
    if let Some(tty) = crate::tty::console() {
        tty.initialize_foreground_pgrp(pid);
    }

    // Publish foreground ownership before the new process can run or exit.
    crate::task::scheduler::spawn(scheduler_thread);
    crate::serial_println!("create_user_process: scheduler::spawn completed");

    // REMOVED: set_next_cr3() call - CR3 switching happens during scheduling,
    // not during process creation. The context_switch.rs::setup_first_userspace_entry()
    // function handles CR3 switching when the thread is actually scheduled to run.

    log::info!(
        "create_user_process: User thread {} enqueued for scheduling",
        thread_id
    );

    log::info!(
        "create_user_process: Successfully created user process {} without spawn mechanism",
        pid.as_u64()
    );
    crate::serial_println!(
        "create_user_process: COMPLETE - returning PID {}",
        pid.as_u64()
    );

    Ok(pid)
}

/// Create a new user process directly without spawn mechanism (ARM64 version)
///
/// This creates a process that starts as a userspace thread from the beginning,
/// following proper Unix semantics. The process is ready to be scheduled and
/// will start executing in EL0 userspace.
#[cfg(target_arch = "aarch64")]
pub fn create_user_process(name: String, elf_data: &[u8]) -> Result<ProcessId, &'static str> {
    create_user_process_before_run(name, elf_data, |_| {})
}

/// `create_user_process`, calling `before_run` once the process is in the
/// process table but before its main thread is handed to the scheduler, so
/// `before_run` sees a process that has not run yet.
#[cfg(target_arch = "aarch64")]
pub fn create_user_process_before_run<'a>(
    name: String,
    elf_data: impl Into<crate::exec_elf::ProcessImage<'a>>,
    before_run: impl FnOnce(ProcessId),
) -> Result<ProcessId, &'static str> {
    log::info!(
        "create_user_process: Creating user process '{}' (ARM64)",
        name
    );
    crate::serial_println!("create_user_process: ENTRY - Creating '{}' (ARM64)", name);

    // Create the process using existing infrastructure
    // Use create_process_with_argv to set up a proper argc/argv on the user stack.
    // Without this, the process sees argc=0 and argv=NULL.
    crate::serial_println!("create_user_process: Acquiring process manager lock");
    let mut default_argv_buf = crate::task::fallible::try_to_vec(name.as_bytes()).map_err(|_| "process allocation failed")?;
    default_argv_buf.try_reserve_exact(1).map_err(|_| "process allocation failed")?;
    default_argv_buf.push(0); // null-terminate
    let argv_slices: &[&[u8]] = &[&default_argv_buf];
    // The row's exit's room on the reclaim queue, reserved before the row is
    // published and outside PROCESS_MANAGER (E1-13c).
    let reclaim_room = crate::task::process_task::reserve_process_reclaim()
        .map_err(|_| "process allocation failed")?;
    let pid = {
        let mut manager_guard = crate::process::manager();
        crate::serial_println!("create_user_process: Got process manager lock");
        if let Some(ref mut manager) = *manager_guard {
            crate::serial_println!("create_user_process: Calling manager.create_process_with_argv");
            let root = super::credentials::ProcessCredentials::root();
            let result =
                manager.create_process_with_argv(name.clone(), elf_data, argv_slices, &root, None, reclaim_room);
            crate::serial_println!(
                "create_user_process: manager.create_process_with_argv returned: {:?}",
                result.is_ok()
            );
            result
        } else {
            crate::serial_println!("create_user_process: Process manager not available!");
            Err("Process manager not available")
        }
    }?;
    crate::serial_println!(
        "create_user_process: Process created with PID {}",
        pid.as_u64()
    );

    // Add the thread directly to scheduler as a user thread
    crate::serial_println!("create_user_process: About to add thread to scheduler");
    let publication = {
        crate::serial_println!(
            "create_user_process: Acquiring process manager for thread scheduling"
        );
        let mut manager_guard = crate::process::manager();
        crate::serial_println!("create_user_process: Got process manager lock for scheduling");
        if let Some(ref mut manager) = *manager_guard {
            if let Some(process) = manager.get_process_mut(pid) {
                if let Some(ref mut main_thread) = process.main_thread {
                    // Verify it's a user thread
                    if main_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                        log::info!(
                            "create_user_process: Scheduling user thread {} ('{}')",
                            main_thread.id,
                            main_thread.name
                        );
                        crate::serial_println!(
                            "create_user_process: Calling scheduler::spawn for thread {}",
                            main_thread.id
                        );
                        let thread_id = main_thread.id;
                        // Boot and test creation: a refusal after the row is
                        // inserted stops the kernel (plan 7.4).
                        let copy = main_thread.try_publish_to_scheduler().expect("boot: scheduler thread copy");
                        Ok((Box::try_new(copy).expect("boot: scheduler thread box"), thread_id))
                    } else {
                        log::error!(
                            "create_user_process: Thread {} is not a user thread!",
                            main_thread.id
                        );
                        Err("Created thread is not a user thread")
                    }
                } else {
                    Err("Process has no main thread")
                }
            } else {
                Err("Failed to find created process")
            }
        } else {
            Err("Process manager not available")
        }
    };
    let (scheduler_thread, thread_id) = match publication {
        Ok(publication) => publication,
        Err(error) => return Err(error),
    };

    before_run(pid);

    // Same foreground liveness rule as x86_64 (S21, S25).
    if let Some(tty) = crate::tty::console() {
        tty.initialize_foreground_pgrp(pid);
    }

    // Publish foreground ownership before the new process can run or exit.
    crate::task::scheduler::spawn(scheduler_thread);
    crate::serial_println!("create_user_process: scheduler::spawn completed");

    log::info!(
        "create_user_process: User thread {} enqueued for scheduling",
        thread_id
    );

    log::info!(
        "create_user_process: Successfully created user process {} (ARM64)",
        pid.as_u64()
    );
    crate::serial_println!(
        "create_user_process: COMPLETE - returning PID {}",
        pid.as_u64()
    );

    Ok(pid)
}

/// Initialize the first user process (init)
///
/// This creates PID 1 as a proper user process without spawn mechanisms.
/// Note: Uses x86_64-specific process creation
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
pub fn init_user_process(elf_data: &[u8]) -> Result<ProcessId, &'static str> {
    log::info!("init_user_process: Creating init process (PID 1)");

    let name = crate::task::fallible::try_string("init").map_err(|_| "process allocation failed")?;
    let pid = create_user_process(name, elf_data)?;

    log::info!(
        "init_user_process: Successfully created init process with PID {}",
        pid.as_u64()
    );

    Ok(pid)
}

/// Initialize the first user process (init) - ARM64 version
#[cfg(target_arch = "aarch64")]
#[allow(dead_code)]
pub fn init_user_process(elf_data: &[u8]) -> Result<ProcessId, &'static str> {
    log::info!("init_user_process: Creating init process (PID 1) (ARM64)");

    let name = crate::task::fallible::try_string("init").map_err(|_| "process allocation failed")?;
    let pid = create_user_process(name, elf_data)?;

    log::info!(
        "init_user_process: Successfully created init process with PID {} (ARM64)",
        pid.as_u64()
    );

    Ok(pid)
}
