//! A directory of files, and commands run in it, for the host tests of the
//! manual-page commands.
#![allow(dead_code)]
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

pub struct Host(pub PathBuf);

/// A page with a NAME section.
pub fn page(names: &str, summary: &str) -> String {
    format!(".TH X 1\n.SH NAME\n{names} \\- {summary}\n.SH DESCRIPTION\nText.\n")
}

impl Host {
    pub fn new(test: &str) -> Self {
        let name = format!("wonderland-{test}-{}", std::process::id());
        let path = env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    pub fn path(&self, file: &str) -> String {
        self.0.join(file).to_str().unwrap().to_owned()
    }

    pub fn file(&self, name: &str, text: impl AsRef<[u8]>) -> &Self {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        self
    }

    pub fn directory(&self, name: &str) -> &Self {
        fs::create_dir_all(self.0.join(name)).unwrap();
        self
    }

    pub fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }

    pub fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }

    /// Move a file or directory's modification time, as an edit would.
    pub fn touch(&self, name: &str, seconds: u64) -> &Self {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        fs::File::open(self.0.join(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
        self
    }

    /// The status, standard output, and standard error of one command.
    pub fn run(&self, program: &str, args: &[&str]) -> (i32, String, String) {
        self.with(program, args, &[], b"")
    }

    pub fn with(
        &self,
        program: &str,
        args: &[&str],
        environment: &[(&str, &str)],
        input: &[u8],
    ) -> (i32, String, String) {
        let mut child = Command::new(Path::new(program))
            .args(args)
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("LC_ALL", "C.UTF-8")
            .envs(environment.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that does not read its input may have gone already.
        let _ = child.stdin.take().unwrap().write_all(input);
        let output = child.wait_with_output().unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    /// Check --help, --usage, --version, and the reply to a bad option, which
    /// bcapture does not record.
    pub fn conventions(&self, program: &str, name: &str) {
        let (status, help, _) = self.run(program, &["--help"]);
        assert!(help.starts_with(&format!("Usage: {name} ")) && status == 0);
        let (status, usage, _) = self.run(program, &["--usage"]);
        assert!(help.starts_with(&usage) && status == 0);
        let (status, version, _) = self.run(program, &["--version"]);
        assert!(version.starts_with(&format!("{name} (Wonderland) ")) && status == 0);
        let (status, out, err) = self.run(program, &["--nosuch"]);
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.starts_with(&format!("{name}: unrecognized option '--nosuch'\n")));
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
