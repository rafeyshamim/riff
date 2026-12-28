//! `riff --help | true`: nobody reads the output any more. riff must end
//! quietly (killed by SIGPIPE, like other Unix tools), not with a panic.

use std::{
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
};

#[test]
fn ends_quietly_when_nobody_reads_the_output() {
    for flag in ["--help", "--version"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = Command::new(env!("CARGO_BIN_EXE_riff"))
            .arg(flag)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stderr), "", "riff {flag}");
        assert_eq!(output.status.signal(), Some(libc::SIGPIPE), "riff {flag}: {}", output.status);
    }
}
