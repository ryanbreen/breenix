use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "freebsd"
        && env::var("HOST") != env::var("TARGET")
    {
        // A cross-built runner cannot ask Cargo on the guest to identify
        // its artifacts. Bind the names and checked bytes at build time.
        println!("cargo:rerun-if-env-changed=BREPLAY_PACKAGES");
        for path in [
            "freebsd.py",
            "../../scripts/host_safety.py",
            "../../userland",
            "../../libs",
        ] {
            println!("cargo:rerun-if-changed={path}");
        }
        let records = Command::new("python3")
            .args(["-B", "freebsd.py"])
            .args(
                env::var("BREPLAY_PACKAGES")
                    .expect("set BREPLAY_PACKAGES")
                    .split_whitespace(),
            )
            .output()
            .unwrap();
        eprint!("{}", String::from_utf8_lossy(&records.stderr));
        assert!(records.status.success(), "FreeBSD host safety check failed");
        std::fs::write(
            PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("checked"),
            records.stdout,
        )
        .unwrap();
        println!("cargo:rustc-cfg=cross_freebsd");
    }
    println!("cargo:rustc-check-cfg=cfg(cross_freebsd)");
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
