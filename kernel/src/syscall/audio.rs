//! Audio-related system calls.
//!
//! Provides syscalls for initializing audio playback and writing PCM data.
//! Root plays sound, and so does the owner of the console seat
//! (`fs::devfs::seat`); a reassignment of the seat stops a stream its owner
//! played, and its next call is refused.

use super::SyscallResult;
use crate::fs::devfs::seat::{self, Admission};
use crate::process::privilege::Operation;

/// Maximum PCM payload accepted by either VirtIO sound backend per write.
const MAX_PCM_WRITE: usize = 16 * 1024;

/// The caller's admission to the sound device, or its refusal.
fn admit() -> Result<Admission, u64> {
    let admission = seat::admit_current().ok_or(Operation::Audio.errno())?;
    seat::sound_used(&admission);
    Ok(admission)
}

/// After the device call: an assignment since the admission has stopped, or
/// will stop, the stream, so the caller gets the refusal it would get now.
fn settle(admission: &Admission, result: SyscallResult) -> SyscallResult {
    if admission.holds() {
        result
    } else {
        seat::stop_sound();
        SyscallResult::Err(Operation::Audio.errno())
    }
}

/// sys_audio_init - Initialize the audio stream for playback
///
/// Sets up the VirtIO sound device for S16_LE, 44100 Hz, stereo output.
///
/// # Returns
/// * 0 on success
/// * -EPERM for a caller that is neither root nor the seat's owner
/// * -EIO on failure
pub fn sys_audio_init() -> SyscallResult {
    let admission = match admit() {
        Ok(admission) => admission,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(target_arch = "aarch64")]
    let result = crate::drivers::virtio::sound_mmio::setup_stream();

    #[cfg(target_arch = "x86_64")]
    let result = crate::drivers::virtio::sound::setup_stream();

    settle(&admission, match result {
        Ok(()) => SyscallResult::Ok(0),
        Err(_) => SyscallResult::Err(super::ErrorCode::IoError as u64),
    })
}

/// sys_audio_write - Write PCM data to the audio device
///
/// # Arguments
/// * `buf_ptr` - Pointer to PCM data buffer in userspace
/// * `buf_len` - Length of data in bytes
///
/// # Returns
/// * Number of bytes written on success
/// * -EPERM for a caller that is neither root nor the seat's owner
/// * -EFAULT if pointer is invalid
/// * -EIO on device error
pub fn sys_audio_write(buf_ptr: u64, buf_len: u64) -> SyscallResult {
    let admission = match admit() {
        Ok(admission) => admission,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // The device accepts a short write for larger buffers. Only the bytes
    // submitted in this call need to be mapped and copied.
    let len = (buf_len as usize).min(MAX_PCM_WRITE);
    let data = match super::handlers::copy_from_user(buf_ptr, len) {
        Ok(data) => data,
        Err(errno) => return SyscallResult::Err(errno),
    };

    #[cfg(target_arch = "aarch64")]
    let result = crate::drivers::virtio::sound_mmio::write_pcm(&data);

    #[cfg(target_arch = "x86_64")]
    let result = crate::drivers::virtio::sound::write_pcm(&data);

    settle(&admission, match result {
        Ok(written) => SyscallResult::Ok(written as u64),
        Err(_) => SyscallResult::Err(super::ErrorCode::IoError as u64),
    })
}
