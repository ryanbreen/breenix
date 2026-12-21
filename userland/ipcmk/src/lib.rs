//! ipcmk(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, process::ExitCode};

const NAME: &str = "ipcmk";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("shmem", Some('M'), Required),
            Spec::new("posix-shmem", Some('m'), Required),
            Spec::new("queue", Some('Q'), Flag),
            Spec::new("posix-mqueue", Some('q'), Flag),
            Spec::new("semaphore", Some('S'), Required),
            Spec::new("posix-semaphore", Some('s'), Flag),
            Spec::new("name", Some('n'), Required),
            Spec::new("mode", Some('p'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: ipcmk [-M SIZE] [-Q] [-S COUNT] [-p MODE]\nRequest a shared memory segment (-M), a message queue (-Q), or a semaphore set (-S).\nUse octal permissions with -p.\nThe default is 0644.\nNamed POSIX objects (-m, -q, and -s) require -n NAME.\nObjects outlive this command.\nRemove unneeded ones with ipcrm.\n-M ARG,--shmem ARG\n-m ARG,--posix-shmem ARG\n-Q,--queue\n-q,--posix-mqueue\n-S ARG,--semaphore ARG\n-s,--posix-semaphore\n-n ARG,--name ARG\n-p ARG,--mode ARG\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let mut mode = 0o644;
    let mut name = None;
    let mut objects = [None; 6];
    for o in p.options {
        let value = o.value.unwrap_or_default();
        let text = value.to_str().unwrap_or("");
        let bad = |label: &str, suffix: &str| -> ! {
            let mut m = OsString::from(format!("failed to parse {label}: '"));
            m.push(value);
            m.push("'");
            m.push(suffix);
            fail(m)
        };
        match o.name {
            "mode" => {
                mode = u32::from_str_radix(text, 8)
                    .ok()
                    .filter(|n| *n <= 0o777)
                    .unwrap_or_else(|| fail("failed to parse mode: Success"))
            }
            "name" => name = Some(value),
            "shmem" | "posix-shmem" => {
                let Some(bu_human::BlockSize::Fixed(n, _)) = bu_human::parse(text) else {
                    bad("size", ": Invalid argument")
                };
                objects[usize::from(o.name == "posix-shmem")] = Some(
                    u64::try_from(n.get())
                        .unwrap_or_else(|_| bad("size", ": Numerical result out of range")),
                )
            }
            "queue" => objects[2] = Some(0),
            "posix-mqueue" => objects[3] = Some(0),
            "semaphore" => {
                objects[4] = Some(
                    text.parse::<u32>()
                        .ok()
                        .filter(|&n| n > 0 && n <= i32::MAX as u32)
                        .unwrap_or_else(|| bad("elements", "")) as u64,
                )
            }
            "posix-semaphore" => objects[5] = Some(0),
            _ => unreachable!(),
        }
    }
    if objects.iter().all(Option::is_none) || !p.operands.is_empty() {
        fail("bad usage\nTry 'ipcmk --help' for more information.")
    }
    if name.is_none() && (objects[1].is_some() || objects[3].is_some() || objects[5].is_some()) {
        fail("name is required for POSIX IPC\nTry 'ipcmk --help' for more information.")
    }
    for (i, size) in objects
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s?)))
    {
        let what = ["Shared memory", "Message queue", "Semaphore"][i / 2];
        if i % 2 == 0 {
            #[cfg(target_os = "breenix")]
            let result = {
                use bu_machine::process::{ipc_create, Ipc};
                ipc_create([Ipc::Memory, Ipc::Queue, Ipc::Semaphore][i / 2], size, mode)
            };
            #[cfg(not(target_os = "breenix"))]
            let result = bu_sys::util::private_ipc(
                (i == 0).then_some(size),
                (i == 4).then_some(size as i32),
                mode,
            );
            let id = result.unwrap_or_else(|e| {
                fail(format!(
                    "create {} failed: {}",
                    what.to_ascii_lowercase(),
                    bu_run::file_error(&e)
                ))
            });
            println!("{what} id: {id}");
        } else {
            #[cfg(target_os = "linux")]
            {
                use std::io::Write;
                let n = name.unwrap().as_encoded_bytes();
                let c = std::ffi::CString::new(n).unwrap();
                bu_sys::util::named_ipc(&c, (i == 1).then_some(size), i == 5, mode)
                    .unwrap_or_else(|e| fail(bu_run::file_error(&e)));
                if std::io::stdout()
                    .lock()
                    .write_all(&[format!("POSIX {what} name: ").as_bytes(), n, b"\n"].concat())
                    .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            #[cfg(not(target_os = "linux"))]
            fail("POSIX IPC: Operation not supported")
        }
    }
    ExitCode::SUCCESS
}
