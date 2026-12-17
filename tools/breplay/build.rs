use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return;
    }
    println!("cargo:rerun-if-changed=src/native.c");
    let obj = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("native.o");
    assert!(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-c", "src/native.c", "-o"])
        .arg(&obj)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-arg-bin=breplay={}", obj.display());
}
