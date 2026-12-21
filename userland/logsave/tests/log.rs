use std::fs;
use std::io::{self, Write};
use std::process::{Command, Stdio};

#[test]
fn stdin_log_contents() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("logsave-{}.log", std::process::id()));
    for (args, expected) in [
        (
            &[][..],
            "Log of stdin\n\none\x01skip\x02two\n\n----------------\n",
        ),
        (
            &["-a", "-s"][..],
            "old\nLog of stdin\n\nonetwo\n\n----------------\n",
        ),
    ] {
        fs::File::create_new(&path)?.write_all(b"old\n")?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_logsave"))
            .args(args)
            .arg(&path)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = b"one\x01skip\x02two\n";
        child.stdin.take().unwrap().write_all(input)?;
        let output = child.wait_with_output()?;
        let log = fs::read_to_string(&path)?;
        fs::remove_file(&path)?;
        assert!(output.status.success());
        assert_eq!(output.stdout, input);
        let mut lines: Vec<_> = log.split_inclusive('\n').collect();
        let header = usize::from(!args.is_empty());
        for i in [header + 5, header + 1] {
            let time = lines.remove(i);
            assert_eq!(time.len(), 25);
            assert_eq!(time.matches(':').count(), 2);
        }
        assert_eq!(lines.concat(), expected);
    }
    Ok(())
}
