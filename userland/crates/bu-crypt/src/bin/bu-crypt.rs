//! Exercise modular settings directly against the mkpasswd captures.
#![forbid(unsafe_code)]
use std::os::unix::ffi::OsStrExt;
fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args_os().collect();
    let [_, setting, password] = args.as_slice() else {
        return Err("expected a setting and password");
    };
    let setting = setting.to_str().ok_or("invalid setting")?;
    println!("{}", bu_crypt::crypt(password.as_bytes(), setting)?);
    Ok(())
}
