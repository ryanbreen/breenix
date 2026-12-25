//! Breenish Shell (bsh) - ECMAScript-powered shell for Breenix OS
//!
//! A shell with a full ECMAScript scripting language. Processes and
//! subprocesses are managed through async/await and Promises.
//!
//! Usage:
//!   bsh              # Interactive REPL
//!   bsh script.js    # Execute a script file
//!   bsh -e 'code'    # Evaluate a string
//!   bsh -c 'command' # Run one command line; POSIX shell syntax runs in /bin/sh -c

mod bsh_alias;
mod bsh_completion;
mod bsh_path;
mod bsh_rc;
mod bsh_words;
pub mod history;
pub mod history_js;
pub mod keys;

use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;

use breenish_js::error::{JsError, JsResult};
use breenish_js::object::{JsObject, ObjectHeap, ObjectKind};
use breenish_js::string::StringPool;
use breenish_js::value::JsValue;
use breenish_js::Context;
use keys::Key;
use libbreenix::audio;
use libbreenix::synth;

// ---------------------------------------------------------------------------
// Terminal bell (short chime on a completion miss)
// ---------------------------------------------------------------------------

/// Play a short bell/chime tone for tab completion feedback.
/// Lazily initializes audio on first call; silently does nothing if audio
/// is unavailable.
fn play_bell() {
    static mut AUDIO_OK: Option<bool> = None;

    let ok = unsafe {
        if let Some(v) = AUDIO_OK {
            v
        } else {
            let v = audio::init().is_ok();
            AUDIO_OK = Some(v);
            v
        }
    };
    if !ok {
        return;
    }

    // Bell: 880 Hz (A5), ~60ms, exponential-ish decay
    const SAMPLE_RATE: u32 = 44100;
    const DURATION_SAMPLES: u32 = SAMPLE_RATE * 60 / 1000; // 2646 samples
    const FREQ: u32 = 880;
    // Phase increment per sample: freq * 65536 / sample_rate
    const PHASE_INC: u32 = FREQ * 65536 / SAMPLE_RATE; // ~1306

    let mut samples = [0i16; (DURATION_SAMPLES as usize) * 2]; // stereo
    let mut phase: u32 = 0;

    for i in 0..DURATION_SAMPLES as usize {
        let idx = ((phase >> 8) & 0xFF) as usize;
        let raw = synth::SINE_TABLE[idx] as i32;

        // Envelope: linear decay over the full duration (simulates a bell strike)
        let env = ((DURATION_SAMPLES as usize - i) * 256 / DURATION_SAMPLES as usize) as i32;
        // Keep volume moderate (1/4 of full scale)
        let sample = ((raw * env) >> 10) as i16;

        samples[i * 2] = sample;
        samples[i * 2 + 1] = sample;
        phase = phase.wrapping_add(PHASE_INC);
    }

    let _ = audio::write_samples(&samples);
}

// ---------------------------------------------------------------------------
// Native function implementations
// ---------------------------------------------------------------------------

/// exec(cmd, arg1, arg2, ...) -> { exitCode, stdout, stderr }
///
/// Forks a child process, executes the command, waits for it to finish,
/// and returns an object with the exit code and captured stdout/stderr.
fn native_exec(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() {
        return Err(JsError::type_error("exec: expected at least one argument"));
    }

    // Collect command and arguments as strings
    let mut cmd_args: Vec<String> = Vec::new();
    for arg in args {
        if arg.is_string() {
            cmd_args.push(String::from(strings.get(arg.as_string_id())));
        } else if arg.is_number() {
            cmd_args.push(format!("{}", arg.to_number()));
        } else {
            cmd_args.push(String::from("undefined"));
        }
    }

    let cmd = &cmd_args[0];

    // Resolve command path
    let resolved = resolve_command(cmd);
    let exec_path = resolved.as_deref().unwrap_or(cmd.as_str());

    // Pre-fork: copy exec path and argv to stack buffers.
    // After fork, heap pages may not be accessible due to a kernel CoW bug.
    let path_bytes_len = exec_path.len();
    if path_bytes_len >= 255 {
        return Err(JsError::runtime("exec: path too long"));
    }
    let mut path_buf = [0u8; 256];
    path_buf[..path_bytes_len].copy_from_slice(exec_path.as_bytes());
    path_buf[path_bytes_len] = 0;

    const ARGV_BUF_SIZE: usize = 4096;
    const MAX_ARGS: usize = 64;
    let mut argv_data = [0u8; ARGV_BUF_SIZE];
    let mut argv_offsets = [0usize; MAX_ARGS];
    let mut argv_pos = 0usize;
    if cmd_args.len() >= MAX_ARGS {
        return Err(JsError::runtime("exec: argument list too long"));
    }
    let argc = cmd_args.len();
    for i in 0..argc {
        let arg_bytes = cmd_args[i].as_bytes();
        if arg_bytes.contains(&0) {
            return Err(JsError::runtime("exec: argument contains NUL"));
        }
        if argv_pos + arg_bytes.len() + 1 > ARGV_BUF_SIZE {
            return Err(JsError::runtime("exec: argument list too long"));
        }
        argv_offsets[i] = argv_pos;
        argv_data[argv_pos..argv_pos + arg_bytes.len()].copy_from_slice(arg_bytes);
        argv_pos += arg_bytes.len();
        argv_data[argv_pos] = 0;
        argv_pos += 1;
    }

    // Validate argv before allocating descriptors or creating a child.
    let (stdout_r, stdout_w) = match libbreenix::io::pipe() {
        Ok(p) => p,
        Err(_) => return Err(JsError::runtime("exec: pipe() failed")),
    };
    let (stderr_r, stderr_w) = match libbreenix::io::pipe() {
        Ok(p) => p,
        Err(_) => {
            let _ = libbreenix::io::close(stdout_r);
            let _ = libbreenix::io::close(stdout_w);
            return Err(JsError::runtime("exec: pipe() failed"));
        }
    };

    // Save shell's process group for terminal reclaim after child exits
    let shell_pgid = libbreenix::process::getpgrp().map(|p| p.raw() as i32).unwrap_or(0);
    let foreground = shell_owns_terminal();

    // Fork
    let fork_result = match libbreenix::process::fork() {
        Ok(r) => r,
        Err(_) => return Err(JsError::runtime("exec: fork() failed")),
    };

    match fork_result {
        libbreenix::process::ForkResult::Child => {
            // Put child in its own process group (for signal delivery)
            let _ = libbreenix::process::setpgid(0, 0);
            if foreground {
                take_terminal_in_child();
            }

            // Ensure default signal handling so Ctrl+C can kill the child
            default_job_signals();

            // Child: redirect stdout/stderr to pipes, close read ends
            let _ = libbreenix::io::close(stdout_r);
            let _ = libbreenix::io::close(stderr_r);
            let _ = libbreenix::io::dup2(stdout_w, libbreenix::types::Fd::STDOUT);
            let _ = libbreenix::io::dup2(stderr_w, libbreenix::types::Fd::STDERR);
            let _ = libbreenix::io::close(stdout_w);
            let _ = libbreenix::io::close(stderr_w);

            // Build argv pointer array from stack-buffered data (no heap access)
            let mut argv_ptrs = [core::ptr::null::<u8>(); MAX_ARGS];
            for i in 0..argc {
                argv_ptrs[i] = argv_data[argv_offsets[i]..].as_ptr();
            }
            argv_ptrs[argc] = core::ptr::null();

            let _ = libbreenix::process::execv(
                &path_buf[..path_bytes_len + 1],
                argv_ptrs.as_ptr(),
            );
            libbreenix::process::exit(127);
        }
        libbreenix::process::ForkResult::Parent(child_pid) => {
            let child_pid_raw = child_pid.raw() as i32;

            // Set child's process group from parent side (POSIX race avoidance)
            let _ = libbreenix::process::setpgid(child_pid_raw, child_pid_raw);

            // Give the terminal to the child's process group so Ctrl+C sends
            // SIGINT to the child, not the shell (the child does the same)
            if foreground {
                let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, child_pid_raw);
            }

            // Parent: close write ends, read from pipes
            let _ = libbreenix::io::close(stdout_w);
            let _ = libbreenix::io::close(stderr_w);

            // Read stdout and stderr until the child exits, or until it stops
            let mut outputs = [Output::captured(stdout_r), Output::captured(stderr_r)];
            let mut pids = vec![child_pid_raw];
            let end = wait_foreground(child_pid_raw, &mut pids, child_pid_raw, &mut outputs);
            if foreground {
                reclaim_terminal(shell_pgid);
                end_interrupted_line(&end);
            }
            let stdout_str = String::from_utf8_lossy(&core::mem::take(&mut outputs[0].data)).into_owned();
            let stderr_str = String::from_utf8_lossy(&core::mem::take(&mut outputs[1].data)).into_owned();
            let exit_code = match end {
                JobEnd::Done(status) => exit_code_of(status),
                JobEnd::Stopped(sig) => {
                    let [out, err] = outputs;
                    stop_job(child_pid_raw, pids, child_pid_raw, vec![out, err], cmd_args.join(" "), sig)
                }
            };

            // Build result object: { exitCode, stdout, stderr, pid }
            let mut obj = JsObject::new();
            let k_exit = strings.intern("exitCode");
            let k_stdout = strings.intern("stdout");
            let k_stderr = strings.intern("stderr");
            let k_pid = strings.intern("pid");

            obj.set(k_exit, JsValue::number(exit_code as f64));

            let stdout_id = strings.intern(&stdout_str);
            obj.set(k_stdout, JsValue::string(stdout_id));

            let stderr_id = strings.intern(&stderr_str);
            obj.set(k_stderr, JsValue::string(stderr_id));

            obj.set(k_pid, JsValue::number(child_pid.raw() as f64));

            let idx = heap.alloc(obj);
            Ok(JsValue::object(idx))
        }
    }
}

/// cd(path) -> undefined
fn native_cd(
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let path = if args.is_empty() {
        // cd with no args goes to "/"
        String::from("/")
    } else if args[0].is_string() {
        String::from(strings.get(args[0].as_string_id()))
    } else {
        return Err(JsError::type_error("cd: expected string path"));
    };

    let mut path_bytes: Vec<u8> = path.as_bytes().to_vec();
    path_bytes.push(0);

    match libbreenix::process::chdir(&path_bytes) {
        Ok(()) => Ok(JsValue::undefined()),
        Err(_) => Err(JsError::runtime(format!("cd: {}: No such directory", path))),
    }
}

/// pwd() -> string
fn native_pwd(
    _args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let mut buf = [0u8; 1024];
    match libbreenix::process::getcwd(&mut buf) {
        // The count includes the terminating NUL.
        Ok(len) if (1..=buf.len()).contains(&len) => {
            let path = core::str::from_utf8(&buf[..len - 1]).unwrap_or("/");
            let id = strings.intern(path);
            Ok(JsValue::string(id))
        }
        _ => {
            let id = strings.intern("/");
            Ok(JsValue::string(id))
        }
    }
}

/// which(cmd) -> string | null
fn native_which(
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() || !args[0].is_string() {
        return Ok(JsValue::null());
    }

    let cmd = String::from(strings.get(args[0].as_string_id()));

    match resolve_command(&cmd) {
        Some(path) => {
            let id = strings.intern(&path);
            Ok(JsValue::string(id))
        }
        None => Ok(JsValue::null()),
    }
}

/// readFile(path) -> string
fn native_read_file(
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() || !args[0].is_string() {
        return Err(JsError::type_error("readFile: expected string path"));
    }

    let path = String::from(strings.get(args[0].as_string_id()));

    match std::fs::read_to_string(&path) {
        Ok(contents) => {
            let id = strings.intern(&contents);
            Ok(JsValue::string(id))
        }
        Err(e) => Err(JsError::runtime(format!("readFile: {}: {}", path, e))),
    }
}

/// writeFile(path, data) -> undefined
fn native_write_file(
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.len() < 2 || !args[0].is_string() || !args[1].is_string() {
        return Err(JsError::type_error(
            "writeFile: expected (path: string, data: string)",
        ));
    }

    let path = String::from(strings.get(args[0].as_string_id()));
    let data = String::from(strings.get(args[1].as_string_id()));

    match std::fs::write(&path, data.as_bytes()) {
        Ok(()) => Ok(JsValue::undefined()),
        Err(e) => Err(JsError::runtime(format!("writeFile: {}: {}", path, e))),
    }
}

/// exit(code?) -> never returns
fn native_exit(
    args: &[JsValue],
    _strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let code = if !args.is_empty() {
        args[0].to_number() as i32
    } else {
        0
    };
    std::process::exit(code);
}

/// pipe("cmd1 arg1", "cmd2 arg2", ...) -> { exitCode, stdout, stderr }
///
/// Creates a Unix pipeline connecting N commands via pipes. Each argument is
/// a string containing the command and its arguments, separated by whitespace.
/// Returns the result of the last command in the pipeline.
fn native_pipe(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() {
        return Err(JsError::type_error("pipe: expected at least one command string"));
    }

    // Parse each argument into a command string
    let mut commands: Vec<Vec<String>> = Vec::new();
    for arg in args {
        if !arg.is_string() {
            return Err(JsError::type_error("pipe: each argument must be a command string"));
        }
        // A stage of a typed line may start with an alias.
        let parts = bsh_alias::with(|aliases| aliases.command_words(strings.get(arg.as_string_id())))
            .map_err(JsError::runtime)?;
        if parts.is_empty() {
            return Err(JsError::type_error("pipe: empty command string"));
        }
        commands.push(parts);
    }

    let n = commands.len();

    // If only one command, just execute it directly (no pipes needed)
    if n == 1 {
        let mut exec_args = Vec::new();
        for part in &commands[0] {
            let id = strings.intern(part);
            exec_args.push(JsValue::string(id));
        }
        return native_exec(&exec_args, strings, heap);
    }

    // Create N-1 pipes for inter-process communication
    let mut pipes: Vec<(libbreenix::types::Fd, libbreenix::types::Fd)> = Vec::new();
    for _ in 0..(n - 1) {
        match libbreenix::io::pipe() {
            Ok(p) => pipes.push(p),
            Err(_) => {
                for (r, w) in &pipes {
                    let _ = libbreenix::io::close(*r);
                    let _ = libbreenix::io::close(*w);
                }
                return Err(JsError::runtime("pipe: pipe() syscall failed"));
            }
        }
    }

    // Create pipes to capture stdout and stderr of the last command
    let (last_stdout_r, last_stdout_w) = match libbreenix::io::pipe() {
        Ok(p) => p,
        Err(_) => {
            for (r, w) in &pipes {
                let _ = libbreenix::io::close(*r);
                let _ = libbreenix::io::close(*w);
            }
            return Err(JsError::runtime("pipe: pipe() syscall failed"));
        }
    };

    let (last_stderr_r, last_stderr_w) = match libbreenix::io::pipe() {
        Ok(p) => p,
        Err(_) => {
            for (r, w) in &pipes {
                let _ = libbreenix::io::close(*r);
                let _ = libbreenix::io::close(*w);
            }
            let _ = libbreenix::io::close(last_stdout_r);
            let _ = libbreenix::io::close(last_stdout_w);
            return Err(JsError::runtime("pipe: pipe() syscall failed"));
        }
    };

    // Save shell's process group for terminal reclaim
    let shell_pgid = libbreenix::process::getpgrp().map(|p| p.raw() as i32).unwrap_or(0);
    let foreground = shell_owns_terminal();

    // Fork each child in the pipeline, all in the same process group
    let mut child_pids: Vec<i32> = Vec::new();
    let mut pipeline_pgid: i32 = 0; // First child's pid becomes the pipeline group
    for i in 0..n {
        let fork_result = match libbreenix::process::fork() {
            Ok(r) => r,
            Err(_) => {
                for (r, w) in &pipes {
                    let _ = libbreenix::io::close(*r);
                    let _ = libbreenix::io::close(*w);
                }
                let _ = libbreenix::io::close(last_stdout_r);
                let _ = libbreenix::io::close(last_stdout_w);
                let _ = libbreenix::io::close(last_stderr_r);
                let _ = libbreenix::io::close(last_stderr_w);
                // The commands already started are half a pipeline, and may hold the
                // terminal: end them, reap them and take the terminal back.
                if pipeline_pgid > 0 {
                    let _ = libbreenix::signal::kill(-pipeline_pgid, libbreenix::signal::SIGKILL);
                    let mut status: i32 = 0;
                    while libbreenix::process::waitpid(-pipeline_pgid, &mut status as *mut i32, 0).is_ok() {}
                }
                if foreground {
                    reclaim_terminal(shell_pgid);
                }
                return Err(JsError::runtime("pipe: fork() failed"));
            }
        };

        match fork_result {
            libbreenix::process::ForkResult::Child => {
                // Put all pipeline children in the same process group
                // (first child creates the group, others join it)
                let target_pgid = if pipeline_pgid == 0 { 0 } else { pipeline_pgid };
                let _ = libbreenix::process::setpgid(0, target_pgid);
                // Before stdin is redirected: it is still the shell's terminal.
                if foreground {
                    take_terminal_in_child();
                }

                // Ensure default signal handling
                default_job_signals();

                // Set up stdin: first child keeps original stdin,
                // others read from previous pipe
                if i > 0 {
                    let _ = libbreenix::io::dup2(pipes[i - 1].0, libbreenix::types::Fd::STDIN);
                }

                // Set up stdout: last child writes to capture pipe,
                // others write to next pipe
                if i < n - 1 {
                    let _ = libbreenix::io::dup2(pipes[i].1, libbreenix::types::Fd::STDOUT);
                } else {
                    let _ = libbreenix::io::dup2(last_stdout_w, libbreenix::types::Fd::STDOUT);
                    let _ = libbreenix::io::dup2(last_stderr_w, libbreenix::types::Fd::STDERR);
                }

                // Close all pipe fds in the child
                for (r, w) in &pipes {
                    let _ = libbreenix::io::close(*r);
                    let _ = libbreenix::io::close(*w);
                }
                let _ = libbreenix::io::close(last_stdout_r);
                let _ = libbreenix::io::close(last_stdout_w);
                let _ = libbreenix::io::close(last_stderr_r);
                let _ = libbreenix::io::close(last_stderr_w);

                // Resolve and exec the command
                let cmd = &commands[i][0];
                let resolved = resolve_command(cmd);
                let exec_path = resolved.as_deref().unwrap_or(cmd.as_str());

                let mut c_args: Vec<Vec<u8>> = Vec::new();
                for a in &commands[i] {
                    let mut v: Vec<u8> = a.as_bytes().to_vec();
                    v.push(0);
                    c_args.push(v);
                }
                let mut argv_ptrs: Vec<*const u8> = c_args.iter().map(|a| a.as_ptr()).collect();
                argv_ptrs.push(core::ptr::null());

                let mut path_bytes: Vec<u8> = exec_path.as_bytes().to_vec();
                path_bytes.push(0);

                let _ = libbreenix::process::execv(&path_bytes, argv_ptrs.as_ptr());
                libbreenix::process::exit(127);
            }
            libbreenix::process::ForkResult::Parent(child_pid) => {
                let cpid = child_pid.raw() as i32;
                if i == 0 {
                    pipeline_pgid = cpid;
                }
                // Set child's process group from parent side (POSIX race avoidance)
                let _ = libbreenix::process::setpgid(cpid, pipeline_pgid);
                child_pids.push(cpid);
            }
        }
    }

    // Give the terminal to the pipeline's process group (its children do the same)
    if foreground && pipeline_pgid > 0 {
        let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, pipeline_pgid);
    }

    // Parent: close all inter-process pipe ends
    for (r, w) in &pipes {
        let _ = libbreenix::io::close(*r);
        let _ = libbreenix::io::close(*w);
    }
    let _ = libbreenix::io::close(last_stdout_w);
    let _ = libbreenix::io::close(last_stderr_w);

    // Read stdout and stderr of the last command while waiting for every member,
    // capturing the exit code of the last one, until they finish or one stops
    let last_pid = *child_pids.last().unwrap();
    let mut outputs = [Output::captured(last_stdout_r), Output::captured(last_stderr_r)];
    let mut pids = child_pids.clone();
    let end = wait_foreground(pipeline_pgid, &mut pids, last_pid, &mut outputs);

    // Reclaim the terminal for the shell
    if foreground {
        reclaim_terminal(shell_pgid);
        end_interrupted_line(&end);
    }
    let stdout_str = String::from_utf8_lossy(&core::mem::take(&mut outputs[0].data)).into_owned();
    let stderr_str = String::from_utf8_lossy(&core::mem::take(&mut outputs[1].data)).into_owned();
    let last_exit_code = match end {
        JobEnd::Done(status) => exit_code_of(status),
        JobEnd::Stopped(sig) => {
            let command = commands.iter().map(|c| c.join(" ")).collect::<Vec<_>>().join(" | ");
            let [out, err] = outputs;
            stop_job(pipeline_pgid, pids, last_pid, vec![out, err], command, sig)
        }
    };

    // Build result object: { exitCode, stdout, stderr }
    let mut obj = JsObject::new();
    let k_exit = strings.intern("exitCode");
    let k_stdout = strings.intern("stdout");
    let k_stderr = strings.intern("stderr");

    obj.set(k_exit, JsValue::number(last_exit_code as f64));

    let stdout_id = strings.intern(&stdout_str);
    obj.set(k_stdout, JsValue::string(stdout_id));

    let stderr_id = strings.intern(&stderr_str);
    obj.set(k_stderr, JsValue::string(stderr_id));

    let idx = heap.alloc(obj);
    Ok(JsValue::object(idx))
}

/// glob(pattern) -> array of matching file paths
///
/// Performs basic glob expansion on the given pattern string.
/// Supports `*` (match any sequence of chars) and `?` (match single char).
/// If the pattern has no wildcards, returns the pattern as-is in an array.
/// For patterns with a directory prefix (e.g., `/bin/*.rs`), splits into
/// directory + filename pattern.
fn native_glob(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() || !args[0].is_string() {
        return Err(JsError::type_error("glob: expected string pattern"));
    }

    let pattern = String::from(strings.get(args[0].as_string_id()));

    // If no wildcards, return the pattern as a single-element array
    if !pattern.contains('*') && !pattern.contains('?') {
        let mut arr = JsObject::new_array();
        let id = strings.intern(&pattern);
        arr.push(JsValue::string(id));
        let idx = heap.alloc(arr);
        return Ok(JsValue::object(idx));
    }

    // Split pattern into directory and filename pattern
    let (dir, file_pattern) = if let Some(pos) = pattern.rfind('/') {
        let d = &pattern[..pos];
        let f = &pattern[pos + 1..];
        (if d.is_empty() { "/" } else { d }, f.to_string())
    } else {
        (".", pattern.clone())
    };

    let mut arr = JsObject::new_array();

    // Read directory entries and filter by pattern
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            let mut names: Vec<String> = Vec::new();
            for entry in entries {
                if let Ok(entry) = entry {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy().to_string();
                    if glob_match(&file_pattern, &name_str) {
                        // Build full path
                        let full = if dir == "." {
                            name_str
                        } else if dir == "/" {
                            format!("/{}", name_str)
                        } else {
                            format!("{}/{}", dir, name_str)
                        };
                        names.push(full);
                    }
                }
            }
            names.sort();
            for name in &names {
                let id = strings.intern(name);
                arr.push(JsValue::string(id));
            }
        }
        Err(_) => {
            // Directory not readable: return empty array
        }
    }

    let idx = heap.alloc(arr);
    Ok(JsValue::object(idx))
}

/// Simple glob pattern matching supporting `*` and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    glob_match_inner(&pat, &txt)
}

fn glob_match_inner(pat: &[char], txt: &[char]) -> bool {
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pi = usize::MAX;
    let mut star_ti = 0;

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_pi = pi;
            star_ti = ti;
            pi += 1;
        } else if star_pi != usize::MAX {
            pi = star_pi + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }

    pi == pat.len()
}

/// env() -> object with all env vars
/// env(name) -> get environment variable value
/// env(name, value) -> set environment variable, returns undefined
fn native_env(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    match args.len() {
        0 => {
            // Return an object with all environment variables
            let mut obj = JsObject::new();
            for (key, value) in std::env::vars() {
                let k = strings.intern(&key);
                let v_id = strings.intern(&value);
                obj.set(k, JsValue::string(v_id));
            }
            let idx = heap.alloc(obj);
            Ok(JsValue::object(idx))
        }
        1 => {
            // Get environment variable
            if !args[0].is_string() {
                return Err(JsError::type_error("env: expected string name"));
            }
            let name = String::from(strings.get(args[0].as_string_id()));
            match std::env::var(&name) {
                Ok(val) => {
                    let id = strings.intern(&val);
                    Ok(JsValue::string(id))
                }
                Err(_) => Ok(JsValue::undefined()),
            }
        }
        _ => {
            // Set environment variable
            if !args[0].is_string() {
                return Err(JsError::type_error("env: expected string name"));
            }
            let name = String::from(strings.get(args[0].as_string_id()));
            if args[1].is_string() {
                let value = String::from(strings.get(args[1].as_string_id()));
                std::env::set_var(&name, &value);
            } else if args[1].is_undefined() || args[1].is_null() {
                std::env::remove_var(&name);
            } else {
                let value = format!("{}", args[1].to_number());
                std::env::set_var(&name, &value);
            }
            Ok(JsValue::undefined())
        }
    }
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

/// Return the default PATH, including /usr/libexec/breenix if the kernel
/// is built with the `testing` feature (detected via /proc/breenix/testing).
fn default_path() -> String {
    if let Ok(content) = std::fs::read_to_string("/proc/breenix/testing") {
        if content.trim() == "1" {
            return String::from("/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin:/usr/libexec/breenix");
        }
    }
    String::from("/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin")
}

fn search_path() -> std::ffi::OsString {
    std::env::var_os("PATH").unwrap_or_else(|| default_path().into())
}

fn resolve_bytes(cmd: &[u8]) -> Option<Vec<u8>> {
    if cmd.contains(&b'/') {
        return Some(cmd.to_vec());
    }
    std::env::split_paths(&search_path()).find_map(|dir| {
        let path = dir.join(std::ffi::OsStr::from_bytes(cmd));
        let bytes = path.as_os_str().as_bytes();
        bsh_completion::executable(&path).then(|| bytes.to_vec())
    })
}

fn resolve_command(cmd: &str) -> Option<String> {
    String::from_utf8(resolve_bytes(cmd.as_bytes())?).ok()
}

// ---------------------------------------------------------------------------
// PATH-as-scope: command resolver and executor for JS global lookup
// ---------------------------------------------------------------------------

/// Command resolver: returns true if a command name exists in PATH.
fn command_resolver_fn(name: &str) -> bool {
    resolve_command(name).is_some()
}

/// Command executor: fork+exec with direct terminal output (no pipe capture).
/// Returns the exit code as a JsValue number.
fn command_executor_fn(
    cmd: &str,
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    // Build argument list: command name + JsValue args converted to strings
    let mut cmd_args: Vec<String> = Vec::new();
    cmd_args.push(String::from(cmd));
    for arg in args {
        if arg.is_string() {
            cmd_args.push(String::from(strings.get(arg.as_string_id())));
        } else if arg.is_number() {
            let n = arg.to_number();
            if n == (n as i64) as f64 && n.abs() < 1e15 {
                cmd_args.push(format!("{}", n as i64));
            } else {
                cmd_args.push(format!("{}", n));
            }
        } else if arg.is_boolean() {
            cmd_args.push(if arg.as_boolean() { String::from("true") } else { String::from("false") });
        } else {
            cmd_args.push(String::from("undefined"));
        }
    }

    let args: Vec<_> = cmd_args.into_iter().map(String::into_bytes).collect();
    run_external(&args)
}

fn run_external(cmd_args: &[Vec<u8>]) -> JsResult<JsValue> {
    let cmd = &cmd_args[0];
    let resolved = resolve_bytes(cmd);
    let exec_path = resolved.as_deref().unwrap_or(cmd);

    // Pre-fork: copy exec path and argv to stack buffers.
    // After fork, heap pages may not be accessible due to a kernel CoW bug.
    let path_bytes_len = exec_path.len();
    if path_bytes_len >= 255 {
        return Err(JsError::runtime("command exec: path too long"));
    }
    let mut path_buf = [0u8; 256];
    path_buf[..path_bytes_len].copy_from_slice(exec_path);
    path_buf[path_bytes_len] = 0;

    // Pack all argv strings into a single stack buffer (4KB) with null terminators.
    // argv_offsets[i] = byte offset in argv_data where arg i starts.
    const ARGV_BUF_SIZE: usize = 4096;
    const MAX_ARGS: usize = 64;
    let mut argv_data = [0u8; ARGV_BUF_SIZE];
    let mut argv_offsets = [0usize; MAX_ARGS];
    let mut argv_pos = 0usize;
    if cmd_args.len() >= MAX_ARGS {
        return Err(JsError::runtime("command exec: argument list too long"));
    }
    let argc = cmd_args.len();
    for i in 0..argc {
        let arg_bytes = &cmd_args[i];
        if arg_bytes.contains(&0) {
            return Err(JsError::runtime("command exec: argument contains NUL"));
        }
        if argv_pos + arg_bytes.len() + 1 > ARGV_BUF_SIZE {
            return Err(JsError::runtime("command exec: argument list too long"));
        }
        argv_offsets[i] = argv_pos;
        argv_data[argv_pos..argv_pos + arg_bytes.len()].copy_from_slice(arg_bytes);
        argv_pos += arg_bytes.len();
        argv_data[argv_pos] = 0; // null terminator
        argv_pos += 1;
    }

    // Save the shell's process group so we can reclaim the terminal after the child exits
    let shell_pgid = libbreenix::process::getpgrp().map(|p| p.raw() as i32).unwrap_or(0);
    let foreground = shell_owns_terminal();

    // Fork
    let fork_result = match libbreenix::process::fork() {
        Ok(r) => r,
        Err(_) => return Err(JsError::runtime("command exec: fork() failed")),
    };

    match fork_result {
        libbreenix::process::ForkResult::Child => {
            // Put child in its own process group (for job control / signal delivery)
            let _ = libbreenix::process::setpgid(0, 0);
            if foreground {
                take_terminal_in_child();
            }

            // Ensure default signal handling so Ctrl+C can kill the child
            default_job_signals();

            // Build argv pointer array from stack-buffered data (no heap access)
            let mut argv_ptrs = [core::ptr::null::<u8>(); MAX_ARGS];
            for i in 0..argc {
                argv_ptrs[i] = argv_data[argv_offsets[i]..].as_ptr();
            }
            argv_ptrs[argc] = core::ptr::null();

            let _ = libbreenix::process::execv(
                &path_buf[..path_bytes_len + 1],
                argv_ptrs.as_ptr(),
            );
            libbreenix::process::exit(127);
        }
        libbreenix::process::ForkResult::Parent(child_pid) => {
            let child_pid_raw = child_pid.raw() as i32;

            // Set child's process group from parent side too (POSIX race avoidance)
            let _ = libbreenix::process::setpgid(child_pid_raw, child_pid_raw);

            // Give the terminal to the child's process group so Ctrl+C sends
            // SIGINT to the child, not the shell (the child does the same)
            if foreground {
                let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, child_pid_raw);
            }

            // Wait until the child exits, or until it stops (Ctrl+Z)
            let mut pids = vec![child_pid_raw];
            let end = wait_foreground(child_pid_raw, &mut pids, child_pid_raw, &mut []);

            // Reclaim the terminal for the shell
            if foreground {
                reclaim_terminal(shell_pgid);
                end_interrupted_line(&end);
            }

            // A child killed by a signal gives 128 + signal number
            let exit_code = match end {
                JobEnd::Done(status) => exit_code_of(status),
                JobEnd::Stopped(sig) => {
                    let command = String::from_utf8(cmd_args.join(&b' ')).unwrap_or_else(|e| {
                        format!("{:?}", std::ffi::OsStr::from_bytes(e.as_bytes()))
                    });
                    stop_job(child_pid_raw, pids, child_pid_raw, Vec::new(), command, sig)
                }
            };

            Ok(JsValue::number(exit_code as f64))
        }
    }
}

/// sleep(ms) - sleep for the given number of milliseconds.
fn native_sleep(
    args: &[JsValue],
    _strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let ms = if !args.is_empty() {
        args[0].as_f64() as u64
    } else {
        0
    };
    let ts = libbreenix::types::Timespec {
        tv_sec: (ms / 1000) as i64,
        tv_nsec: ((ms % 1000) * 1_000_000) as i64,
    };
    let _ = libbreenix::time::nanosleep(&ts);
    Ok(JsValue::undefined())
}

/// spawn(cmd) -> pid
///
/// Starts a child process in the background.
/// Does NOT wait for the child to finish. Returns the child PID.
/// Used by init scripts to start services without blocking.
fn native_spawn(
    args: &[JsValue],
    strings: &mut StringPool,
    _heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() {
        return Err(JsError::type_error("spawn: expected at least one argument"));
    }

    let cmd_str = if args[0].is_string() {
        strings.get(args[0].as_string_id())
    } else {
        return Err(JsError::type_error("spawn: command must be a string"));
    };

    // Copy path to a stack buffer before invoking the kernel spawn syscall.
    let cmd_bytes = cmd_str.as_bytes();
    if cmd_bytes.len() >= 255 {
        return Err(JsError::type_error("spawn: path too long"));
    }
    let mut path_buf = [0u8; 256];
    path_buf[..cmd_bytes.len()].copy_from_slice(cmd_bytes);
    path_buf[cmd_bytes.len()] = 0;
    let path_len = cmd_bytes.len() + 1;

    match libbreenix::process::spawn(&path_buf[..path_len]) {
        Ok(child_pid) => {
            let _ = libbreenix::process::yield_now();
            Ok(JsValue::number(child_pid.raw() as f64))
        }
        Err(_) => Err(JsError::runtime("spawn: kernel spawn failed")),
    }
}

/// run(cmd, arg1, arg2, ...) -> exitCode
///
/// Forks a child process, executes the command with direct terminal I/O
/// (no pipe capture), waits for it to finish, and returns the exit code.
/// Unlike exec(), stdout and stderr go directly to the terminal.
fn native_run(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    if args.is_empty() {
        return Err(JsError::type_error("run: expected at least one argument"));
    }

    // Extract command name
    let cmd = if args[0].is_string() {
        String::from(strings.get(args[0].as_string_id()))
    } else if args[0].is_number() {
        format!("{}", args[0].to_number())
    } else {
        return Err(JsError::type_error("run: command must be a string"));
    };

    command_executor_fn(&cmd, &args[1..], strings, heap)
}

fn string_arg<'a>(args: &[JsValue], i: usize, strings: &'a StringPool, what: &str) -> JsResult<Option<&'a str>> {
    match args.get(i) {
        None => Ok(None),
        Some(v) if v.is_string() => Ok(Some(strings.get(v.as_string_id()))),
        Some(_) => Err(JsError::type_error(format!("{what} must be a string"))),
    }
}

/// alias() lists the aliases, alias(name) shows one, and alias(name, command)
/// makes a command line whose first word is `name` run `command` with the
/// line's other words after it.
fn native_alias(args: &[JsValue], strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let name = string_arg(args, 0, strings, "alias: name")?;
    let value = string_arg(args, 1, strings, "alias: command")?;
    let out = bsh_alias::with(|aliases| match (name, value) {
        (None, _) => Ok(aliases.names().filter_map(|n| aliases.describe(n)).map(|d| d + "\n").collect()),
        (Some(name), None) => aliases
            .describe(name)
            .map(|d| d + "\n")
            .ok_or_else(|| JsError::runtime(format!("alias: {name}: not found"))),
        (Some(name), Some(value)) => aliases.define(name, value).map(|()| String::new()).map_err(JsError::type_error),
    })?;
    let _ = io::stdout().write_all(out.as_bytes());
    let _ = io::stdout().flush();
    Ok(JsValue::undefined())
}

/// unalias(name) removes an alias.
fn native_unalias(args: &[JsValue], strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let name = string_arg(args, 0, strings, "unalias: name")?
        .ok_or_else(|| JsError::type_error("unalias: expected a name"))?;
    if !bsh_alias::with(|aliases| aliases.remove(name)) {
        return Err(JsError::runtime(format!("unalias: {name}: not found")));
    }
    Ok(JsValue::undefined())
}

// ---------------------------------------------------------------------------
// Context setup
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Console native functions
// ---------------------------------------------------------------------------

/// console.log(...args) - print args to stdout separated by spaces, with newline
fn native_console_log(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let msg = format_console_args(args, strings, heap);
    let _ = io::stdout().write_all(msg.as_bytes());
    let _ = io::stdout().write_all(b"\n");
    let _ = io::stdout().flush();
    Ok(JsValue::undefined())
}

/// console.error(...args) - print args to stderr separated by spaces, with newline
fn native_console_error(
    args: &[JsValue],
    strings: &mut StringPool,
    heap: &mut ObjectHeap,
) -> JsResult<JsValue> {
    let msg = format_console_args(args, strings, heap);
    let _ = io::stderr().write_all(msg.as_bytes());
    let _ = io::stderr().write_all(b"\n");
    Ok(JsValue::undefined())
}

/// Format arguments for console.log/error/warn: space-separated string representations.
fn format_console_args(args: &[JsValue], strings: &mut StringPool, heap: &mut ObjectHeap) -> String {
    let mut parts: Vec<String> = Vec::new();
    for arg in args {
        if arg.is_string() {
            parts.push(String::from(strings.get(arg.as_string_id())));
        } else if arg.is_undefined() {
            parts.push(String::from("undefined"));
        } else if arg.is_null() {
            parts.push(String::from("null"));
        } else if arg.is_boolean() {
            parts.push(if arg.as_boolean() { String::from("true") } else { String::from("false") });
        } else if arg.is_number() {
            let n = arg.to_number();
            if n == (n as i64) as f64 && n.abs() < 1e15 {
                parts.push(format!("{}", n as i64));
            } else {
                parts.push(format!("{}", n));
            }
        } else if arg.is_object() {
            // Simple object representation
            let idx = arg.as_object_index();
            // Extract array info before releasing the borrow on heap
            let arr_info = heap.get(idx).map(|obj| {
                if obj.kind == ObjectKind::Array {
                    let len = obj.elements_len();
                    let elements: Vec<JsValue> = (0..len.min(10))
                        .map(|i| obj.get_index(i))
                        .collect();
                    Some((len, elements))
                } else {
                    None
                }
            });
            match arr_info {
                Some(Some((len, elements))) => {
                    let mut elems = Vec::new();
                    for v in &elements {
                        if !v.is_undefined() {
                            if v.is_string() {
                                elems.push(format!("'{}'", strings.get(v.as_string_id())));
                            } else {
                                elems.push(format_console_args(&[*v], strings, heap));
                            }
                        }
                    }
                    if len > 10 {
                        elems.push(String::from("..."));
                    }
                    parts.push(format!("[{}]", elems.join(", ")));
                }
                Some(None) => {
                    parts.push(String::from("[object Object]"));
                }
                None => {
                    parts.push(String::from("[object]"));
                }
            }
        } else {
            parts.push(format!("{}", arg.to_number()));
        }
    }
    parts.join(" ")
}

// ---------------------------------------------------------------------------
// Context setup
// ---------------------------------------------------------------------------

/// Create a new breenish-js Context with all shell builtins registered.
fn create_shell_context() -> Context {
    let mut ctx = Context::new();
    ctx.set_print_fn(print_fn);

    // Register PATH-as-scope callbacks
    ctx.set_command_resolver(command_resolver_fn);
    ctx.set_command_executor(command_executor_fn);

    // Register native shell functions
    ctx.register_native("exec", native_exec);
    ctx.register_native("run", native_run);
    ctx.register_native("spawn", native_spawn);
    ctx.register_native("sleep", native_sleep);
    ctx.register_native("cd", native_cd);
    ctx.register_native("pwd", native_pwd);
    ctx.register_native("which", native_which);
    ctx.register_native("readFile", native_read_file);
    ctx.register_native("writeFile", native_write_file);
    ctx.register_native("exit", native_exit);
    ctx.register_native("pipe", native_pipe);
    ctx.register_native("glob", native_glob);
    ctx.register_native("env", native_env);
    ctx.register_native("fg", native_fg);
    ctx.register_native("bg", native_bg);
    ctx.register_native("jobs", native_jobs);
    ctx.register_native("alias", native_alias);
    ctx.register_native("unalias", native_unalias);

    // Register console object (console.log, console.error, console.warn, console.info)
    ctx.register_native_object("console", &[
        ("log", native_console_log as breenish_js::NativeFn),
        ("error", native_console_error as breenish_js::NativeFn),
        ("warn", native_console_error as breenish_js::NativeFn),
        ("info", native_console_log as breenish_js::NativeFn),
    ]);

    // history.length, get, entries, search and clear: the line editor's list
    history_js::register(&mut ctx);

    // Register built-in objects
    ctx.register_promise_builtins();
    ctx.register_json_builtins();
    ctx.register_math_builtins();
    ctx.register_collection_builtins();

    ctx
}

fn print_fn(s: &str) {
    let _ = io::stdout().write_all(s.as_bytes());
    let _ = io::stdout().flush();
}

// ---------------------------------------------------------------------------
// Line editor with history and cursor movement
// ---------------------------------------------------------------------------

/// Interactive line editor with history support, cursor movement, and editing.
///
/// Handles raw terminal I/O and ANSI escape sequences. Up and Down browse the
/// shell's history list (history_js), which the `history` object also reads.
struct LineEditor {
    /// Current line buffer
    buffer: Vec<u8>,
    /// Cursor position within the buffer (byte offset)
    cursor: usize,
    /// Position while Up and Down browse the history.
    browse: history::Browse,
    /// Original terminal attributes, saved on entry to raw mode.
    orig_termios: Option<libbreenix::termios::Termios>,
}

impl LineEditor {
    fn new() -> Self {
        LineEditor {
            buffer: Vec::new(),
            cursor: 0,
            browse: history::Browse::default(),
            orig_termios: None,
        }
    }

    /// Enter raw mode: disable canonical mode and echo so we get individual
    /// key presses and handle display ourselves.
    fn enable_raw_mode(&mut self) {
        let fd = libbreenix::types::Fd::STDIN;
        let mut termios = libbreenix::termios::Termios::default();
        if libbreenix::termios::tcgetattr(fd, &mut termios).is_ok() {
            self.orig_termios = Some(termios);
            let mut raw = termios;
            // Disable canonical mode (line buffering) and echo
            raw.c_lflag &= !(libbreenix::termios::lflag::ICANON
                | libbreenix::termios::lflag::ECHO
                | libbreenix::termios::lflag::ECHOE
                | libbreenix::termios::lflag::ECHOK
                | libbreenix::termios::lflag::ECHONL);
            // Disable signal generation for Ctrl+C/Ctrl+Z so we handle them
            raw.c_lflag &= !libbreenix::termios::lflag::ISIG;
            // Read one byte at a time, no timeout
            raw.c_cc[libbreenix::termios::cc::VMIN] = 1;
            raw.c_cc[libbreenix::termios::cc::VTIME] = 0;
            let _ = libbreenix::termios::tcsetattr(
                fd,
                libbreenix::termios::TCSADRAIN,
                &raw,
            );
        }
    }

    /// Restore the original terminal attributes saved by `enable_raw_mode`.
    /// Keep input queued behind Enter or typed while a foreground child runs.
    fn disable_raw_mode(&mut self) {
        if let Some(ref orig) = self.orig_termios {
            let fd = libbreenix::types::Fd::STDIN;
            let _ = libbreenix::termios::tcsetattr(
                fd,
                libbreenix::termios::TCSADRAIN,
                orig,
            );
        }
    }

    /// Read a single byte from stdin. Returns `None` on EOF.
    fn read_byte() -> Option<u8> {
        let mut buf = [0u8; 1];
        loop {
            match io::stdin().read(&mut buf) {
                Ok(1) => return Some(buf[0]),
                Ok(0) => return None, // EOF
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue, // EINTR retry
                Ok(_) => return None,
                Err(_) => return None,
            }
        }
    }

    /// Read a single key press, decoding multi-byte escape sequences.
    fn read_key() -> Key {
        keys::decode(&mut Self::read_byte)
    }

    /// Write raw bytes to stdout (used for terminal control).
    fn write_out(data: &[u8]) {
        let _ = io::stdout().write_all(data);
    }

    /// Flush stdout.
    fn flush_out() {
        let _ = io::stdout().flush();
    }

    /// Redraw the current line: prompt + buffer, then position the cursor
    /// correctly.
    fn refresh_line(&self, prompt: &str) {
        // Move to start of line
        Self::write_out(b"\r");
        // Print prompt and buffer
        Self::write_out(prompt.as_bytes());
        Self::write_out(&bsh_completion::display(&self.buffer));
        // Clear from cursor to end of line (in case text was deleted)
        Self::write_out(b"\x1b[K");
        // Move cursor back to the correct position if not at end of buffer
        let chars_after_cursor = bsh_completion::width(&bsh_completion::display(&self.buffer[self.cursor..]));
        if chars_after_cursor > 0 {
            let seq = format!("\x1b[{}D", chars_after_cursor);
            Self::write_out(seq.as_bytes());
        }
        Self::flush_out();
    }

    /// Insert a character at the current cursor position.
    fn insert_char(&mut self, ch: u8) {
        self.buffer.insert(self.cursor, ch);
        self.cursor += 1;
    }

    /// Delete the character before the cursor (backspace).
    fn delete_back(&mut self) {
        let end = self.cursor;
        self.move_left();
        self.buffer.drain(self.cursor..end);
    }

    /// Delete the character at the cursor (delete key).
    fn delete_at(&mut self) {
        let start = self.cursor;
        self.move_right();
        self.buffer.drain(start..self.cursor);
        self.cursor = start;
    }

    /// Move cursor one position to the left.
    fn move_left(&mut self) {
        if let Some((_, bytes)) = bu_locale::units(&self.buffer[..self.cursor]).last() {
            self.cursor -= bytes.len();
        }
    }

    /// Move cursor one position to the right.
    fn move_right(&mut self) {
        if let Some((_, bytes)) = bu_locale::units(&self.buffer[self.cursor..]).next() {
            self.cursor += bytes.len();
        }
    }

    /// Move cursor to the start of the line.
    fn move_home(&mut self) {
        self.cursor = 0;
    }

    /// Move cursor to the end of the line.
    fn move_end(&mut self) {
        self.cursor = self.buffer.len();
    }

    /// Clear everything before the cursor (Ctrl+U).
    fn kill_line_before(&mut self) {
        if self.cursor > 0 {
            self.buffer.drain(..self.cursor);
            self.cursor = 0;
        }
    }

    /// Clear everything from the cursor to end of line (Ctrl+K).
    fn kill_line_after(&mut self) {
        self.buffer.truncate(self.cursor);
    }

    /// Delete the word before the cursor (Ctrl+W).
    /// Skips trailing whitespace, then deletes back to the previous whitespace
    /// boundary.
    fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let orig = self.cursor;
        // Skip whitespace before cursor
        while self.cursor > 0 && self.buffer[self.cursor - 1] == b' ' {
            self.cursor -= 1;
        }
        // Delete back to the next whitespace or start of line
        while self.cursor > 0 && self.buffer[self.cursor - 1] != b' ' {
            self.cursor -= 1;
        }
        self.buffer.drain(self.cursor..orig);
    }

    // ----- Tab completion -----

    fn list_choices(&self, prompt: &str, items: &[Vec<u8>]) {
        Self::write_out(b"\r\n");
        let show = if bsh_completion::needs_confirmation(items) {
            Self::write_out(format!("Display all {} possibilities? (y or n) ", items.len()).as_bytes());
            Self::flush_out();
            let yes = matches!(Self::read_key(), Key::Char(b'y' | b'Y'));
            Self::write_out(b"\r\n");
            yes
        } else {
            true
        };
        if show {
            let cols = libbreenix::termios::get_winsize(Fd::STDIN)
                .ok().map(|ws| usize::from(ws.ws_col)).filter(|&n| n > 0).unwrap_or(80);
            Self::write_out(&bsh_completion::columns(items, cols));
        }
        self.refresh_line(prompt);
    }

    // ----- History and buffer management -----

    /// Replace the buffer with a history entry or the saved line.
    fn set_buffer(&mut self, s: &[u8]) {
        self.buffer.clear();
        self.buffer.extend_from_slice(s);
        self.cursor = self.buffer.len();
    }

    /// Up: show the next older history entry.
    fn history_up(&mut self) {
        let (browse, line) = (&mut self.browse, &self.buffer);
        if let Some(entry) = history_js::with(|h| browse.up(h.entries(), line)) {
            self.set_buffer(&entry);
        }
    }

    /// Down: show the next newer entry, and after the newest the edited line.
    fn history_down(&mut self) {
        let browse = &mut self.browse;
        if let Some(entry) = history_js::with(|h| browse.down(h.entries())) {
            self.set_buffer(&entry);
        }
    }

    /// Ctrl+C: drop the line being edited and stop browsing the history.
    fn cancel_line(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
        self.browse = history::Browse::default();
    }

    /// Read a complete line from the user with full editing support.
    ///
    /// Returns `Some(line)` when the user presses Enter, or `None` on
    /// EOF (Ctrl+D on an empty line).
    fn read_line(&mut self, prompt: &str, global_names: &[String]) -> Option<Vec<u8>> {
        self.buffer.clear();
        self.cursor = 0;
        self.browse = history::Browse::default();

        self.enable_raw_mode();

        // Print the prompt
        Self::write_out(prompt.as_bytes());
        Self::flush_out();

        let mut pending: Option<Vec<Vec<u8>>> = None;
        let result = loop {
            let choices = pending.take();
            match Self::read_key() {
                Key::Enter => {
                    // Print newline and return the line
                    Self::write_out(b"\r\n");
                    Self::flush_out();
                    break Some(std::mem::take(&mut self.buffer));
                }
                Key::Eof => {
                    Self::write_out(b"\r\n");
                    Self::flush_out();
                    break None;
                }
                Key::CtrlD => {
                    if self.buffer.is_empty() {
                        Self::write_out(b"\r\n");
                        Self::flush_out();
                        break None;
                    }
                    // Non-empty line: Ctrl+D does nothing (or could delete-at)
                }
                Key::CtrlC => {
                    // Clear current line, print ^C and a new prompt
                    Self::write_out(b"^C\r\n");
                    Self::flush_out();
                    self.cancel_line();
                    Self::write_out(prompt.as_bytes());
                    Self::flush_out();
                }
                Key::Backspace => {
                    self.delete_back();
                    self.refresh_line(prompt);
                }
                Key::Delete => {
                    self.delete_at();
                    self.refresh_line(prompt);
                }
                Key::Left => {
                    self.move_left();
                    self.refresh_line(prompt);
                }
                Key::Right => {
                    self.move_right();
                    self.refresh_line(prompt);
                }
                Key::Home | Key::CtrlA => {
                    self.move_home();
                    self.refresh_line(prompt);
                }
                Key::End | Key::CtrlE => {
                    self.move_end();
                    self.refresh_line(prompt);
                }
                Key::Up => {
                    self.history_up();
                    self.refresh_line(prompt);
                }
                Key::Down => {
                    self.history_down();
                    self.refresh_line(prompt);
                }
                Key::CtrlU => {
                    self.kill_line_before();
                    self.refresh_line(prompt);
                }
                Key::CtrlK => {
                    self.kill_line_after();
                    self.refresh_line(prompt);
                }
                Key::CtrlW => {
                    self.delete_word_back();
                    self.refresh_line(prompt);
                }
                Key::Tab => {
                    if let Some(items) = choices {
                        self.list_choices(prompt, &items);
                    } else {
                        let path = search_path();
                        let items = bsh_completion::complete(
                            &mut self.buffer, &mut self.cursor, global_names, &path,
                            || std::env::vars_os().map(|(name, _)| name),
                        );
                        if items.is_empty() {
                            play_bell();
                        } else {
                            if items.len() > 1 {
                                pending = Some(items);
                            }
                            self.refresh_line(prompt);
                        }
                    }
                }
                Key::Char(ch) => {
                    self.insert_char(ch);
                    self.refresh_line(prompt);
                }
                Key::Unknown => {
                    // Ignore unrecognized keys
                }
            }
        };

        self.disable_raw_mode();
        result
    }
}

// ---------------------------------------------------------------------------
// Shell modes
// ---------------------------------------------------------------------------

/// The caller's home directory from the account database.
fn account_home(uid: u32) -> Option<std::path::PathBuf> {
    bsh_rc::account_home(&std::fs::read("/etc/passwd").ok()?, uid)
}

/// A shell context after the startup files: `/etc/bshrc`, then `~/.bshrc`
/// when `personal` (an interactive shell).
fn prepare_shell_context(personal: bool) -> Context {
    // Make the shell a process group leader so we can manage foreground groups
    let _ = libbreenix::process::setpgid(0, 0);

    // Set default PATH based on kernel testing mode
    if std::env::var_os("PATH").is_none() {
        std::env::set_var("PATH", default_path());
    }

    // The account decides where home is; a HOME the session set stays.
    let ids = bu_sys::user_ids();
    let home = account_home(ids.0).or_else(|| {
        std::env::var_os("HOME").map(std::path::PathBuf::from).filter(|h| h.is_absolute())
    });
    if std::env::var_os("HOME").is_none() {
        if let Some(home) = &home {
            std::env::set_var("HOME", home);
        }
    }

    let mut ctx = create_shell_context();

    // Load startup scripts
    let personal_rc = home.filter(|_| personal).map(|h| h.join(".bshrc"));
    bsh_rc::load(
        std::path::Path::new("/etc/bshrc"),
        personal_rc.as_deref(),
        ids,
        |text| ctx.eval(text).map(drop).map_err(|e| (e.line, format!("{}: {}", e.kind_name(), e.message))),
        |warning| eprintln!("{warning}"),
    );
    if let (Some(path), Some(home)) = (std::env::var_os("PATH"), std::env::var_os("HOME")) {
        if let Some(path) = bsh_path::with_user_bin(&path, std::path::Path::new(&home)) {
            std::env::set_var("PATH", path);
        }
    }
    ctx
}

fn run_init_shell() {
    let mut ctx = prepare_shell_context(false);
    let _ = io::stdout().write_all(b"[bsh] init shell: loading /etc/init.js\n");
    let _ = io::stdout().flush();
    load_rc_file(&mut ctx, "/etc/init.js");
}

fn run_repl() {
    // Only a person at a terminal gets ~/.bshrc and saves history; a script
    // piped to bsh does neither.
    let interactive = libbreenix::termios::isatty(libbreenix::types::Fd::STDIN);
    let mut ctx = prepare_shell_context(interactive);

    let _ = io::stdout().write_all(b"breenish v0.5.0 -- ECMAScript shell for Breenix\n");
    let _ = io::stdout().flush();

    if interactive {
        if let Some(home) = std::env::var_os("HOME") {
            history_js::with(|h| *h = history::History::open(std::path::Path::new(&home)));
        }
    }
    let mut editor = LineEditor::new();

    loop {
        history_js::with(history::History::finish);
        // Show current directory in prompt
        let prompt = match get_short_cwd() {
            Some(cwd) => format!("bsh {}> ", cwd),
            None => String::from("bsh> "),
        };

        let mut global_names = ctx.global_names();
        bsh_alias::with(|aliases| global_names.extend(aliases.names().cloned()));
        let line = match editor.read_line(&prompt, &global_names) {
            Some(line) => line,
            None => {
                let _ = io::stderr().write_all(b"[bsh] EOF on stdin, exiting REPL\n");
                return;
            }
        };

        let line = line.trim_ascii_start();
        if line.is_empty() {
            continue;
        }
        history_js::with(|h| h.add(line));
        // A typed command line, not JavaScript and not a script piped to
        // bsh, may start with an alias.
        let command = std::str::from_utf8(line).map_or(true, should_auto_exec);
        let expanded = (interactive && command).then(|| bsh_alias::with(|aliases| aliases.expand(line))).flatten();
        let line = expanded.as_deref().unwrap_or(line);
        let Ok(line) = std::str::from_utf8(line) else {
            // JavaScript strings cannot represent arbitrary argument bytes.
            if let Err(error) = run_byte_command(line) {
                eprintln!("bsh: {error}");
            }
            continue;
        };

        // Handle `source <path>` as a shell builtin
        if let Some(path) = parse_source_command(line) {
            source_file(&mut ctx, &path);
            continue;
        }

        // Handle shell builtins (cd, pwd, exit, which, help) in shell syntax
        if let Some(code) = builtin_wrap(line) {
            match ctx.eval(&code) {
                Ok(result) => {
                    if !result.is_undefined() {
                        let formatted = ctx.format_value(result);
                        let msg = format!("{}\n", formatted);
                        let _ = io::stdout().write_all(msg.as_bytes());
                        let _ = io::stdout().flush();
                    }
                }
                Err(e) => {
                    let msg = format!("{}\n", e);
                    let _ = io::stderr().write_all(msg.as_bytes());
                }
            }
            continue;
        }

        // Handle bare command shorthand: if it looks like a command (starts with
        // a letter, no JS operators), wrap it in exec() automatically
        let is_auto_exec = should_auto_exec(line);
        let code = if is_auto_exec {
            auto_exec_wrap(line)
        } else {
            line.to_string()
        };

        // pipe() stages of a typed line may start with an alias; a sourced or
        // piped script's stages run outside typed_line and are not expanded.
        match bsh_alias::typed_line(interactive, || ctx.eval(&code)) {
            Ok(result) => {
                // Auto-print non-undefined expression results (like Node REPL),
                // but only for JS expressions -- auto-exec'd commands handle
                // their own output via auto_exec_wrap().
                if !is_auto_exec && !result.is_undefined() {
                    let formatted = ctx.format_value(result);
                    let msg = format!("{}\n", formatted);
                    let _ = io::stdout().write_all(msg.as_bytes());
                    let _ = io::stdout().flush();
                }
            }
            Err(e) => {
                let msg = format!("{}\n", e);
                let _ = io::stderr().write_all(msg.as_bytes());
            }
        }
    }
}

fn run_byte_command(line: &[u8]) -> JsResult<()> {
    let args = bsh_words::byte_words(line).map_err(JsError::runtime)?;
    match args.as_slice() {
        [] => {}
        [cmd, path] if cmd == b"cd" => {
            std::env::set_current_dir(std::ffi::OsStr::from_bytes(path))
                .map_err(|e| JsError::runtime(format!("cd: {e}")))?;
        }
        _ => {
            let status = run_external(&args)?.to_number() as i32;
            if status == 127 {
                let _ = io::stderr().write_all(&args[0]);
                eprintln!(": command not found");
            } else if status >= 128 {
                eprintln!("[bsh] command failed status={status}");
            }
        }
    }
    Ok(())
}

fn shell_argument(text: &str) -> String {
    match bsh_words::words(text) {
        Ok(mut words) if words.len() == 1 => words.remove(0),
        _ => text.trim().to_string(),
    }
}

/// Convert shell-style builtin commands to JS function calls.
///
/// Returns `Some(js_code)` if the line is a recognized builtin, `None` otherwise.
/// This handles commands like `cd /bin` -> `cd("/bin")`, `help` -> print help text, etc.
fn builtin_wrap(line: &str) -> Option<String> {
    let line = line.trim_start();
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let args_str = parts.next().unwrap_or("").trim();

    match cmd {
        "cd" => {
            if args_str.is_empty() {
                Some(String::from("cd(\"/\")"))
            } else {
                let path = shell_argument(&line[cmd.len()..]);
                Some(format!("cd({})", bsh_words::js_string(&path)))
            }
        }
        "pwd" => Some(String::from("print(pwd())")),
        "exit" | "logout" => {
            if args_str.is_empty() {
                Some(String::from("exit(0)"))
            } else {
                Some(format!("exit({})", args_str))
            }
        }
        "which" => {
            if args_str.is_empty() {
                Some(String::from("print(\"usage: which <command>\")"))
            } else {
                let name = shell_argument(&line[cmd.len()..]);
                Some(format!("print(which({}) ?? \"not found\")", bsh_words::js_string(&name)))
            }
        }
        "help" => {
            Some(String::from(r#"print("bsh -- Breenish ECMAScript Shell\n\nShell builtins:\n  cd <dir>       Change directory\n  pwd            Print working directory\n  exit [code]    Exit the shell\n  which <cmd>    Find command in PATH\n  source <file>  Execute a script file\n  alias [name[=command]]  List, show or define aliases\n  unalias <name> Remove an alias\n  help           Show this help\n\nProcess execution:\n  exec(cmd, ...args)    Run a command, returns {exitCode, stdout, stderr}\n  pipe(cmd1, cmd2, ...) Pipeline commands\n  ls /bin               Bare commands are auto-wrapped in exec()\n\nFile operations:\n  readFile(path)          Read file contents\n  writeFile(path, data)   Write to file\n  glob(pattern)           Wildcard expansion (*.rs)\n\nEnvironment:\n  env()              All environment variables\n  env(name)          Get variable\n  env(name, value)   Set variable\n\nJavaScript:\n  Full ECMAScript: let/const, functions, arrows, closures,\n  if/else, for/while, try/catch, async/await, template literals,\n  destructuring, spread, Map, Set, JSON, Math, Promise\n\nUse Tab for auto-completion. Up/Down for history.\nSee: docs/user-guide/bsh-shell-guide.md for full documentation.")"#))
        }
        _ => bsh_alias::builtin_js(cmd, args_str),
    }
}

/// Check if a line looks like a shell command rather than JavaScript.
///
/// The heuristic: a line is treated as a command if it looks like
/// `command arg1 arg2 ...` — an unadorned identifier (possibly a path)
/// followed by whitespace-separated arguments. Anything that looks like
/// a JS expression (contains `.`, `(`, `=`, etc. in the first token) is
/// evaluated as JavaScript instead.
fn should_auto_exec(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return false;
    }

    // Explicit JS constructs - don't auto-exec
    let js_starts = [
        "let ", "const ", "var ", "function ", "if ", "if(", "while ", "while(",
        "for ", "for(", "switch ", "switch(", "try ", "try{", "return ",
        "throw ", "class ", "import ", "export ", "async ", "await ",
        "new ", "delete ", "typeof ", "void ",
        "{", "[", "(", "//", "/*", "\"", "'", "`",
    ];
    for prefix in &js_starts {
        if line.starts_with(prefix) {
            return false;
        }
    }

    // Lines with assignment, arrow, or comparison syntax are JS
    if line.split_once(char::is_whitespace).is_some_and(|(_, rest)| ["=", "+=", "-=", "*=", "/=", "%=", "!=", "<=", ">=", "**=", "&&=", "||=", "??=", "&=", "|=", "^=", "<<=", ">>=", ">>>="].iter().any(|op| rest.trim_start().starts_with(op))) {
        return false;
    }

    // Numeric literals are JS (e.g. "1+1", "42", "3.14")
    let first_char = line.chars().next().unwrap();
    if first_char.is_ascii_digit() {
        return false;
    }

    // Extract the first token (before whitespace). If it contains `.` or `(`
    // it's a JS expression (method call like `console.log(...)`, function call
    // like `foo(1)`), not a shell command. Exception: tokens starting with
    // `./` or `../` are relative paths (commands).
    let first_token = line.split_whitespace().next().unwrap_or("");
    if first_token.contains('(') {
        return false; // Function call: foo(), console.log("hi"), etc.
    }
    if first_token.contains('.')
        && !first_token.starts_with("./")
        && !first_token.starts_with("../")
    {
        return false; // Method chain: console.log, obj.method, etc.
    }

    // Lines that start with a valid command character: letter, '/', './'
    if first_char.is_ascii_alphabetic() || first_char == '/' || first_char == '.' {
        return true;
    }

    false
}

/// Wrap a bare command line in run() for direct terminal I/O.
///
/// Uses run() instead of exec() so that the child process inherits the
/// terminal's stdout/stderr directly. This avoids the pipe-capture-reprint
/// chain that exec() uses, which is essential for commands that produce
/// large output (like curl).
fn auto_exec_wrap(line: &str) -> String {
    // A line in POSIX syntax (`ls | cat`, `make && ./a > log`) runs in
    // /bin/sh -c, as with bsh -c; the shell reports its own errors.
    if bsh_words::needs_posix_shell(line.trim().as_bytes()) {
        return format!(r#"let __ec = run("/bin/sh", "-c", {}); if (__ec >= 128) {{ console.error("[bsh] command failed status=" + __ec); }}"#, bsh_words::js_string(line.trim()));
    }
    let parts = match bsh_words::words(line) {
        Ok(parts) => parts,
        Err(why) => return format!("throw new Error({});", bsh_words::js_string(why)),
    };
    if parts.is_empty() { return line.to_string(); }
    let args = parts.iter().map(|word| bsh_words::js_string(word)).collect::<Vec<_>>().join(", ");
    format!(r#"let __ec = run({args}); if (__ec === 127) {{ console.error({} + ": command not found"); }} else if (__ec >= 128) {{ console.error("[bsh] command failed status=" + __ec); }}"#, bsh_words::js_string(&parts[0]))
}

/// Load and evaluate an RC (startup) file, silently ignoring missing files.
/// Errors during evaluation are printed to stderr but do not abort the shell.
fn load_rc_file(ctx: &mut Context, path: &str) {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            if let Err(e) = ctx.eval(&contents) {
                let message = format!("{}: {}", e.kind_name(), e.message);
                eprintln!("{}", bsh_rc::report(std::path::Path::new(path), e.line, &message));
            }
        }
        Err(_) => {
            // File doesn't exist or can't be read -- silently ignore
        }
    }
}

/// Parse a `source <path>` command line. Returns the path if the line
/// is a source command, or None otherwise.
///
/// Accepted forms:
///   source path/to/file
///   source "path/to/file"
///   source 'path/to/file'
///   source("path/to/file")
fn parse_source_command(line: &str) -> Option<String> {
    let trimmed = line.trim();

    if let Some(rest) = trimmed.strip_prefix("source(") {
        // source("path") or source('path')
        let rest = rest.trim_end_matches(')').trim();
        let path = rest.trim_matches('"').trim_matches('\'');
        if !path.is_empty() {
            return Some(path.to_string());
        }
    } else if let Some(rest) = trimmed.strip_prefix("source ") {
        // source path or source "path" or source 'path'
        let path = shell_argument(rest);
        if !path.is_empty() {
            return Some(path);
        }
    }

    None
}

/// Read a file and evaluate its contents in the given context.
fn source_file(ctx: &mut Context, path: &str) {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            if let Err(e) = ctx.eval(&contents) {
                let msg = format!("{}\n", e);
                let _ = io::stderr().write_all(msg.as_bytes());
            }
        }
        Err(e) => {
            let msg = format!("source: {}: {}\n", path, e);
            let _ = io::stderr().write_all(msg.as_bytes());
        }
    }
}

/// Get a shortened version of the current working directory.
fn get_short_cwd() -> Option<String> {
    let mut buf = [0u8; 1024];
    match libbreenix::process::getcwd(&mut buf) {
        // The count includes the terminating NUL.
        Ok(len) if (1..=buf.len()).contains(&len) => {
            let cwd = std::str::from_utf8(&buf[..len - 1]).ok()?;
            if cwd == "/" {
                Some(String::from("/"))
            } else {
                // Show only the last component
                cwd.rsplit('/').next().map(String::from)
            }
        }
        _ => None,
    }
}

/// Run one line with the same builtins and shorthand as the interactive shell.
/// Bare commands inherit stdin/stdout/stderr and return their actual exit status.
fn run_command(line: &str) {
    // Noninteractive commands must not load a greeting or login configuration.
    let mut ctx = create_shell_context();
    let line = line.trim();
    let code = if let Some(code) = builtin_wrap(line) {
        code
    } else if should_auto_exec(line) {
        let parts = match bsh_words::words(line) {
            Ok(parts) => parts,
            Err(why) => {
                eprintln!("bsh: {}", why);
                std::process::exit(2);
            }
        };
        let args = parts.iter().map(|word| bsh_words::js_string(word)).collect::<Vec<_>>().join(", ");
        format!("exit(run({args}));")
    } else {
        line.to_string()
    };
    if let Err(error) = ctx.eval(&code) {
        eprintln!("{}", error);
        std::process::exit(1);
    }
}

fn run_string(code: &str) {
    let mut ctx = create_shell_context();

    match ctx.eval(code) {
        Ok(_) => {}
        Err(e) => {
            let msg = format!("{}\n", e);
            let _ = io::stderr().write_all(msg.as_bytes());
            std::process::exit(1);
        }
    }
}

fn run_file(path: &str) {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let msg = format!("bsh: cannot open '{}': {}\n", path, e);
            let _ = io::stderr().write_all(msg.as_bytes());
            std::process::exit(1);
        }
    };

    let mut source = String::new();
    if let Err(e) = file.read_to_string(&mut source) {
        let msg = format!("bsh: cannot read '{}': {}\n", path, e);
        let _ = io::stderr().write_all(msg.as_bytes());
        std::process::exit(1);
    }

    let mut ctx = create_shell_context();

    match ctx.eval(&source) {
        Ok(_) => {}
        Err(e) => {
            let msg = format!("{}\n", e);
            let _ = io::stderr().write_all(msg.as_bytes());
            std::process::exit(1);
        }
    }
}

/// The signals a job-control shell ignores for itself, so that it is not stopped when it
/// reads, writes or takes the terminal back while another group is in the foreground.
const JOB_STOP_SIGNALS: [i32; 3] =
    [libbreenix::signal::SIGTSTP, libbreenix::signal::SIGTTIN, libbreenix::signal::SIGTTOU];

/// Restore the default disposition of the signals a job takes from the terminal, and of
/// SIGPIPE, which Rust's runtime ignores, in a forked child before it runs the job: an
/// ignored disposition would survive exec.
fn default_job_signals() {
    let dfl = libbreenix::signal::Sigaction::default_action();
    let _ = libbreenix::signal::sigaction(libbreenix::signal::SIGINT, Some(&dfl), None);
    let _ = libbreenix::signal::sigaction(libbreenix::signal::SIGQUIT, Some(&dfl), None);
    for sig in JOB_STOP_SIGNALS.into_iter().chain([libbreenix::signal::SIGPIPE]) {
        let _ = libbreenix::signal::sigaction(sig, Some(&dfl), None);
    }
}

// ---------------------------------------------------------------------------
// Job control: terminal handoff, foreground waits and stopped jobs
// ---------------------------------------------------------------------------

use libbreenix::types::Fd;

/// Whether the shell's process group owns the terminal on its standard input. Only then
/// does the shell hand the terminal to the foreground jobs it starts.
fn shell_owns_terminal() -> bool {
    let Ok(me) = libbreenix::process::getpgrp() else {
        return false;
    };
    matches!(libbreenix::termios::tcgetpgrp(Fd::STDIN), Ok(pgrp) if pgrp == me.raw() as i32)
}

/// In a forked foreground job child, once it is in the job's process group: give the
/// terminal to that group before exec. POSIX shells hand the terminal over from both
/// sides of the fork, so the job owns it before it can read from it, whichever of parent
/// and child runs first; otherwise a quick child meets SIGTTIN. SIGTTOU is still ignored
/// here (inherited from the shell), so the call cannot stop the child.
fn take_terminal_in_child() {
    if let Ok(pgrp) = libbreenix::process::getpgrp() {
        let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, pgrp.raw() as i32);
    }
}

/// Give the terminal back to the shell's process group after a foreground job.
fn reclaim_terminal(shell_pgid: i32) {
    if shell_pgid > 0 {
        let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, shell_pgid);
    }
}

/// After a foreground job that ^C or ^\ killed, move past the terminal's echo of
/// that character. `stop_job` does the same after ^Z.
fn end_interrupted_line(end: &JobEnd) {
    use libbreenix::{process::{wifsignaled, wtermsig}, signal::{SIGINT, SIGQUIT}};
    if matches!(end, JobEnd::Done(Some(s)) if wifsignaled(*s) && [SIGINT, SIGQUIT].contains(&wtermsig(*s))) {
        end_echoed_line();
    }
}

/// Start a new line where the prompt goes: standard output, if that is a terminal.
fn end_echoed_line() {
    use std::io::IsTerminal;
    let mut out = io::stdout();
    if out.is_terminal() {
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    } else {
        let _ = io::stderr().write_all(b"\n");
    }
}

/// The read end of a pipe carrying a job's output to the shell.
struct Output {
    fd: Fd,
    /// What has been read, when the output is captured.
    data: Vec<u8>,
    /// Copy what is read to the shell's standard output instead of keeping it.
    forward: bool,
    open: bool,
}

impl Output {
    fn captured(fd: Fd) -> Self {
        Output { fd, data: Vec::new(), forward: false, open: true }
    }

    fn close(&mut self) {
        if self.open {
            let _ = libbreenix::io::close(self.fd);
            self.open = false;
        }
    }
}

/// How a foreground job came back to the shell.
enum JobEnd {
    /// Every member exited; the wait status of the job's last command, if the shell reaped it.
    Done(Option<i32>),
    /// A member stopped, with this signal.
    Stopped(i32),
}

/// Read whatever the open `outputs` have, waiting at most `timeout_ms` (-1: until one has
/// data or reaches end of file). An output closes at end of file.
fn drain_outputs(outputs: &mut [Output], timeout_ms: i32) {
    use libbreenix::io::poll_events::{POLLERR, POLLHUP, POLLIN, POLLNVAL};
    let mut fds: Vec<libbreenix::io::PollFd> = outputs
        .iter()
        .filter(|o| o.open)
        .map(|o| libbreenix::io::PollFd::new(o.fd, POLLIN))
        .collect();
    if fds.is_empty() || libbreenix::io::poll(&mut fds, timeout_ms).is_err() {
        return;
    }
    let mut buf = [0u8; 4096];
    for pfd in &fds {
        if pfd.revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL) == 0 {
            continue;
        }
        let Some(output) = outputs.iter_mut().find(|o| o.open && o.fd.raw() as i32 == pfd.fd) else {
            continue;
        };
        match libbreenix::io::read(output.fd, &mut buf) {
            Ok(0) | Err(_) => output.close(),
            Ok(n) if output.forward => {
                let _ = io::stdout().write_all(&buf[..n]);
                let _ = io::stdout().flush();
            }
            Ok(n) => output.data.extend_from_slice(&buf[..n]),
        }
    }
}

/// Wait for the foreground job in process group `pgid`, whose unreaped members are `pids`,
/// while reading its `outputs`. Returns once every member has exited and every output has
/// reached end of file, or as soon as a member stops: a stopped member keeps its pipes'
/// write ends open, so a shell that waited for end of file would wait forever.
fn wait_foreground(pgid: i32, pids: &mut Vec<i32>, last_pid: i32, outputs: &mut [Output]) -> JobEnd {
    use libbreenix::process::{waitpid, wifstopped, wstopsig, WNOHANG, WUNTRACED};
    let mut last_status = None;
    loop {
        let draining = outputs.iter().any(|o| o.open);
        if pids.is_empty() && !draining {
            return JobEnd::Done(last_status);
        }
        if draining {
            // While members run, look at them every 50 ms so a stop is noticed.
            drain_outputs(outputs, if pids.is_empty() { -1 } else { 50 });
        }
        while !pids.is_empty() {
            let mut status: i32 = 0;
            let options = WUNTRACED | if draining { WNOHANG } else { 0 };
            match waitpid(-pgid, &mut status as *mut i32, options) {
                Ok(pid) if pid.raw() > 0 => {
                    if wifstopped(status) {
                        return JobEnd::Stopped(wstopsig(status));
                    }
                    let pid = pid.raw() as i32;
                    pids.retain(|&p| p != pid);
                    if pid == last_pid {
                        last_status = Some(status);
                    }
                }
                Ok(_) => break,
                Err(libbreenix::error::Error::Os(libbreenix::Errno::EINTR)) => {}
                // No member of the group is left to wait for.
                Err(_) => pids.clear(),
            }
        }
    }
}

/// The exit code a finished foreground job gives the script: its last command's exit
/// status, or 128 plus the signal that killed it.
fn exit_code_of(status: Option<i32>) -> i32 {
    match status {
        Some(s) if libbreenix::process::wifexited(s) => libbreenix::process::wexitstatus(s),
        Some(s) if libbreenix::process::wifsignaled(s) => 128 + libbreenix::process::wtermsig(s),
        _ => -1,
    }
}

/// A job that stopped in the foreground, or was continued in the background with bg().
struct Job {
    id: u32,
    pgid: i32,
    /// Members not yet reaped.
    pids: Vec<i32>,
    last_pid: i32,
    /// Output pipes the shell was reading when the job stopped. fg() copies what they
    /// carry to the terminal, since the call that captured them has already returned.
    outputs: Vec<Output>,
    command: String,
    stopped: bool,
}

static JOBS: std::sync::Mutex<Vec<Job>> = std::sync::Mutex::new(Vec::new());

/// Keep a job that stopped in the foreground, report it, and return the exit code the
/// stopping call gives: 128 plus the stop signal, as POSIX shells report it.
fn stop_job(pgid: i32, pids: Vec<i32>, last_pid: i32, outputs: Vec<Output>, command: String, sig: i32) -> i32 {
    let mut jobs = JOBS.lock().unwrap();
    let id = jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    end_echoed_line();
    let msg = format!("[{}]+  Stopped\t\t{}\n", id, command);
    let _ = io::stderr().write_all(msg.as_bytes());
    let mut outputs = outputs;
    for output in &mut outputs {
        output.forward = true;
    }
    jobs.push(Job { id, pgid, pids, last_pid, outputs, command, stopped: true });
    128 + sig
}

/// Reap background jobs' members that have finished, without waiting, and drop the
/// jobs that have none left.
fn reap_jobs(jobs: &mut Vec<Job>) {
    use libbreenix::process::{waitpid, wifstopped, WNOHANG, WUNTRACED};
    for job in jobs.iter_mut() {
        loop {
            let mut status: i32 = 0;
            match waitpid(-job.pgid, &mut status as *mut i32, WNOHANG | WUNTRACED) {
                Ok(pid) if pid.raw() > 0 => {
                    if wifstopped(status) {
                        job.stopped = true;
                    } else {
                        let pid = pid.raw() as i32;
                        job.pids.retain(|&p| p != pid);
                    }
                }
                Ok(_) => break,
                Err(libbreenix::error::Error::Os(libbreenix::Errno::EINTR)) => {}
                Err(_) => {
                    job.pids.clear();
                    break;
                }
            }
        }
    }
    jobs.retain_mut(|job| {
        if job.pids.is_empty() {
            for output in &mut job.outputs {
                output.close();
            }
            let msg = format!("[{}]   Done\t\t{}\n", job.id, job.command);
            let _ = io::stderr().write_all(msg.as_bytes());
            false
        } else {
            true
        }
    });
}

/// The job a fg()/bg() argument names: its number, or the most recent job when absent.
fn job_index(jobs: &[Job], args: &[JsValue], name: &str) -> JsResult<usize> {
    let wanted = match args.first() {
        Some(v) if v.is_number() => Some(v.to_number() as u32),
        Some(_) => return Err(JsError::type_error(format!("{}: job number must be a number", name))),
        None => None,
    };
    let found = match wanted {
        Some(id) => jobs.iter().position(|j| j.id == id),
        None => jobs.iter().enumerate().max_by_key(|(_, j)| j.id).map(|(i, _)| i),
    };
    found.ok_or_else(|| JsError::runtime(format!("{}: no such job", name)))
}

/// fg([job]) -> exitCode
///
/// Continue a stopped or background job in the foreground and wait for it, as the shell
/// waits for any foreground job. Returns its exit code, or 128 plus the signal if it stops
/// again.
fn native_fg(args: &[JsValue], _strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let mut job = {
        let mut jobs = JOBS.lock().unwrap();
        reap_jobs(&mut jobs);
        let index = job_index(&jobs, args, "fg")?;
        jobs.remove(index)
    };
    let _ = io::stderr().write_all(format!("{}\n", job.command).as_bytes());
    let shell_pgid = libbreenix::process::getpgrp().map(|p| p.raw() as i32).unwrap_or(0);
    let owns = shell_owns_terminal();
    if owns {
        let _ = libbreenix::termios::tcsetpgrp(Fd::STDIN, job.pgid);
    }
    let _ = libbreenix::signal::kill(-job.pgid, libbreenix::signal::SIGCONT);
    let end = wait_foreground(job.pgid, &mut job.pids, job.last_pid, &mut job.outputs);
    if owns {
        reclaim_terminal(shell_pgid);
        end_interrupted_line(&end);
    }
    let code = match end {
        JobEnd::Stopped(sig) => stop_job(job.pgid, job.pids, job.last_pid, job.outputs, job.command, sig),
        JobEnd::Done(status) => exit_code_of(status),
    };
    Ok(JsValue::number(code as f64))
}

/// bg([job]) -> undefined
///
/// Continue a stopped job in the background. A background job that reads the terminal
/// stops again (SIGTTIN).
fn native_bg(args: &[JsValue], _strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let mut jobs = JOBS.lock().unwrap();
    reap_jobs(&mut jobs);
    let index = job_index(&jobs, args, "bg")?;
    let job = &mut jobs[index];
    job.stopped = false;
    let _ = libbreenix::signal::kill(-job.pgid, libbreenix::signal::SIGCONT);
    let _ = io::stderr().write_all(format!("[{}]+ {} &\n", job.id, job.command).as_bytes());
    Ok(JsValue::undefined())
}

/// jobs() -> undefined
///
/// List the stopped and background jobs.
fn native_jobs(_args: &[JsValue], _strings: &mut StringPool, _heap: &mut ObjectHeap) -> JsResult<JsValue> {
    let mut jobs = JOBS.lock().unwrap();
    reap_jobs(&mut jobs);
    for job in jobs.iter() {
        let state = if job.stopped { "Stopped" } else { "Running" };
        let _ = io::stdout().write_all(format!("[{}]  {}\t\t{}\n", job.id, state, job.command).as_bytes());
    }
    Ok(JsValue::undefined())
}

/// Whether `bsh -c` hands its command to the POSIX shell: a command line, not
/// ECMAScript, whose syntax bsh's shorthand does not implement, or bytes that
/// are not UTF-8 and so cannot be ECMAScript source.
fn posix_command(command: &[u8]) -> bool {
    std::str::from_utf8(command)
        .map_or(true, |line| should_auto_exec(line) && bsh_words::needs_posix_shell(line.trim().as_bytes()))
}

/// Replace bsh with `/bin/sh -c COMMAND`, the command unchanged, so the
/// shell's status, signals and standard streams are the command's own.
fn exec_posix_shell(command: &[u8]) -> ! {
    // Rust's runtime ignored it before main, and exec would pass that on.
    let dfl = libbreenix::signal::Sigaction::default_action();
    let _ = libbreenix::signal::sigaction(libbreenix::signal::SIGPIPE, Some(&dfl), None);
    let command = [command, b"\0"].concat();
    let argv = [b"sh\0".as_ptr(), b"-c\0".as_ptr(), command.as_ptr(), core::ptr::null()];
    let error = match libbreenix::process::execv(b"/bin/sh\0", argv.as_ptr()) {
        Ok(never) => match never {},
        Err(error) => error,
    };
    eprintln!("bsh: cannot run /bin/sh: {error:?}");
    std::process::exit(127);
}

pub fn main() {
    // Before bsh ignores the job stop signals, which would survive exec.
    if let [_, flag, command] = std::env::args_os().collect::<Vec<_>>().as_slice() {
        if flag == "-c" && posix_command(command.as_bytes()) {
            exec_posix_shell(command.as_bytes());
        }
    }
    let ign = libbreenix::signal::Sigaction::ignore();
    for sig in JOB_STOP_SIGNALS {
        let _ = libbreenix::signal::sigaction(sig, Some(&ign), None);
    }

    let args: Vec<String> = std::env::args().collect();

    if args.len() == 1 {
        // No arguments: interactive REPL
        run_repl();
    } else if args.len() == 3 && args[1] == "-c" {
        run_command(&args[2]);
    } else if args.len() == 3 && args[1] == "-e" {
        // -e 'code': evaluate string
        run_string(&args[2]);
    } else if args.len() == 2 && args[1] == "--init-shell" {
        // Init confers this role with this argument and nothing else, never a PID value, so
        // process renumbering cannot change which shell runs the boot script.
        run_init_shell();
    } else if args.len() == 2 {
        // script file
        run_file(&args[1]);
    } else {
        let _ = io::stderr().write_all(b"Usage: bsh [script.js | -e 'code' | -c 'command']\n");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::{builtin_wrap, history_js, posix_command, LineEditor};
    use breenish_js::object::ObjectHeap;
    use breenish_js::string::StringPool;
    use breenish_js::value::JsValue;
    use std::sync::atomic::{AtomicI32, Ordering};

    static EXIT_CODE: AtomicI32 = AtomicI32::new(-1);

    fn record_exit(args: &[JsValue], _: &mut StringPool, _: &mut ObjectHeap) -> breenish_js::error::JsResult<JsValue> {
        EXIT_CODE.store(args.first().map_or(0, |code| code.to_number() as i32), Ordering::SeqCst);
        Ok(JsValue::undefined())
    }

    /// `bsh -c LINE` for an exit line, by the route bsh takes: /bin/sh -c,
    /// or bsh's own `exit` shorthand evaluated as ECMAScript.
    fn bsh_c_exit_status(line: &str) -> i32 {
        if posix_command(line.as_bytes()) {
            return std::process::Command::new("/bin/sh").args(["-c", line]).status().unwrap().code().unwrap();
        }
        let mut ctx = breenish_js::Context::new();
        ctx.register_native("exit", record_exit);
        EXIT_CODE.store(-1, Ordering::SeqCst);
        ctx.eval(&builtin_wrap(line).unwrap()).unwrap_or_else(|_| panic!("{line:?} is not ECMAScript"));
        EXIT_CODE.load(Ordering::SeqCst)
    }

    #[test]
    fn exit_lines_exit_with_their_status() {
        for (line, status) in [("exit 0;", 0), ("exit 0", 0), ("exit (37)", 37), ("logout\t(1 + 2)", 3),
            ("exit 5 # why", 5), ("exit 4; exit 9", 4), ("exit (0 || 37)", 37), ("logout (1 && 9)", 9),
            ("exit 3 && echo x", 3), ("exit $(false; echo 3)", 3)] {
            assert_eq!(bsh_c_exit_status(line), status, "{line:?}");
        }
    }

    #[test]
    fn ctrl_c_ends_history_browsing() {
        history_js::with(|h| {
            for line in [&b"one"[..], b"two", b"three"] {
                h.add(line);
                h.finish();
            }
        });
        let mut editor = LineEditor::new();
        editor.set_buffer(b"draft");
        editor.history_up();
        editor.history_up();
        assert_eq!(editor.buffer, b"two");
        editor.cancel_line();
        assert!(editor.buffer.is_empty() && editor.cursor == 0);
        // Down after Ctrl+C does not bring back the cancelled draft.
        editor.history_down();
        assert!(editor.buffer.is_empty(), "Down restored {:?}", editor.buffer);
        // Up after Ctrl+C starts again from the newest entry.
        editor.history_up();
        assert_eq!(editor.buffer, b"three");
    }
}
