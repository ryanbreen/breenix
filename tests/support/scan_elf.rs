use std::fs;
use std::path::PathBuf;
use std::process::Command;

pub struct ScanElf(PathBuf);

impl ScanElf {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("breenix-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    pub fn assemble(&self, target: &str, symbol: &str, contents: &str) -> PathBuf {
        let source = self.0.join("fixture.s");
        let elf = self.0.join("fixture.o");
        fs::write(
            &source,
            format!(".text\n.globl {symbol}\n{symbol}:\n  ret\n.section .rodata\n.asciz \"{contents}\"\n"),
        )
        .unwrap();
        let assembled = Command::new("clang")
            .args(["-target", target, "-Werror", "-c"])
            .arg(&source)
            .arg("-o")
            .arg(&elf)
            .output()
            .expect("assemble a scan fixture");
        assert!(assembled.status.success(), "{}", String::from_utf8_lossy(&assembled.stderr));
        elf
    }
}

impl Drop for ScanElf {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
