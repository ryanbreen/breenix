//! Guest suite harness, separate from the production syscall library.
//! CPU reference drawing supplies independent expectations only in suite binaries.

use libbreenix::{compositor, errno, error, etc_reconcile, fs, gpu, graphics, io, process, signal, syscall, test_control, time, types, ui_clock, window};

// Kept out of libbreenix: a row added for a new command would recompile the userland.
pub mod layout;
pub mod suite;
mod suite_selection;
pub mod suite_gpu_backend;
mod suite_stage;
pub mod suite_spawn;
