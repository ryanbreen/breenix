//! The working directory, which the shell names by the path the user took.
use crate::{
    ast::Bytes,
    builtins::{letters, write_out},
    shell::{is_current, Flow, Shell},
};
use bu_diag::file_error;
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}

fn physical() -> io::Result<Bytes> {
    Ok(env::current_dir()?.into_os_string().into_vec())
}

/// Remove dot components from an absolute path, as `cd -L` does. A component
/// before `..` must be a directory.
fn canonical(full: &[u8]) -> io::Result<Bytes> {
    let mut parts: Vec<&[u8]> = Vec::new();
    let spell = |parts: &[&[u8]]| [b"/", &parts.join(&b'/')[..]].concat();
    for part in full.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if !parts.is_empty() && !fs::metadata(path(&spell(&parts)))?.is_dir() {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    Ok(spell(&parts))
}

pub fn cd(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, operands) = match letters(shell, args, b"LPe", "[-L|-P [-e]] [dir]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let follow = letters.iter().rfind(|b| b"LP".contains(b)) == Some(&b'P');
    let fail = |shell: &Shell, reason: &str| {
        shell.error(&[b"cd: ", reason.as_bytes()].concat());
        Ok(1)
    };
    if operands.len() > 1 {
        return fail(shell, "too many arguments");
    }
    let mut announce = false;
    let target = match operands.first() {
        None => match shell.value(b"HOME") {
            Some(home) if home.is_empty() => return Ok(0),
            Some(home) => home,
            None => return fail(shell, "HOME not set"),
        },
        Some(word) if word == b"-" => match shell.value(b"OLDPWD") {
            Some(old) => {
                announce = true;
                old
            }
            None => return fail(shell, "OLDPWD not set"),
        },
        Some(word) => word.clone(),
    };
    let first = target.split(|&b| b == b'/').next().unwrap_or_default();
    let mut tries = Vec::new();
    if !matches!(first, b"" | b"." | b"..") {
        let list = shell.value(b"CDPATH").unwrap_or_default();
        for entry in list.split(|&b| b == b':').filter(|_| !list.is_empty()) {
            if entry.is_empty() {
                tries.push((target.clone(), false));
            } else {
                let slash: &[u8] = if entry.ends_with(b"/") { b"" } else { b"/" };
                tries.push(([entry, slash, &target].concat(), true));
            }
        }
    }
    let found = tries.into_iter().find(|(full, _)| path(full).is_dir());
    let (directory, named) = found.unwrap_or_else(|| (target.clone(), false));
    let old = shell.value(b"PWD");
    // A script can unset PWD. OLDPWD still names the directory it was in.
    let before = old.is_none().then(|| physical().ok()).flatten();
    let moved = change(&directory, old.as_deref(), follow);
    let new = match moved {
        Ok(new) => new,
        Err(error) => {
            let subject = [b"cd: ", &target[..]].concat();
            shell.error_about(&subject, &file_error(&error));
            return Ok(1);
        }
    };
    let text = [&new[..], b"\n"].concat();
    let old = old.or(before);
    let set = old.is_none_or(|old| export(shell, b"OLDPWD", old)) & export(shell, b"PWD", new);
    if announce || named {
        write_out(shell, b"cd", &text)?;
    }
    Ok((!set).into())
}

/// Set a variable of the environment, as `cd` does.
fn export(shell: &mut Shell, name: &[u8], value: Bytes) -> bool {
    let set = shell.try_assign(name, value);
    if set {
        shell.variable(name).export = true;
    }
    set
}

/// Change directory and return the new value of `PWD`.
fn change(directory: &[u8], old: Option<&[u8]>, follow: bool) -> io::Result<Bytes> {
    if directory.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    if follow {
        env::set_current_dir(path(directory))?;
        return physical();
    }
    let full = match old {
        _ if directory.starts_with(b"/") => directory.to_vec(),
        Some(old) if old.starts_with(b"/") => [old, b"/", directory].concat(),
        _ => [&physical()?[..], b"/", directory].concat(),
    };
    let new = canonical(&full)?;
    // The short form can fit where the full path is too long.
    env::set_current_dir(path(&new)).or_else(|error| {
        if error.kind() == io::ErrorKind::InvalidFilename {
            env::set_current_dir(path(directory))
        } else {
            Err(error)
        }
    })?;
    Ok(new)
}

pub fn logical(shell: &Shell) -> io::Result<Bytes> {
    shell
        .value(b"PWD")
        .filter(|pwd| is_current(pwd))
        .map_or_else(physical, Ok)
}

pub fn pwd(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, _) = match letters(shell, args, b"LP", "[-LP]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let current = if letters.last() == Some(&b'P') {
        physical()
    } else {
        logical(shell)
    };
    let directory = match current {
        Ok(directory) => directory,
        Err(error) => {
            shell.error_about(b"pwd", &file_error(&error));
            return Ok(1);
        }
    };
    write_out(shell, b"pwd", &[&directory[..], b"\n"].concat())
}
