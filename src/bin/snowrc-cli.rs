//! Console launcher: preserves terminal output, waits for the GUI-subsystem
//! executable's CLI operation and forwards its real exit status.
use std::process::{Command, Stdio};
fn main() {
    let result = (|| -> std::io::Result<i32> {
        let app = std::env::current_exe()?.with_file_name("SnowRC.exe");
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let mut command = Command::new(app);
        if args.is_empty() { command.arg("--help"); } else { command.args(args); }
        let status = command
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        Ok(status.code().unwrap_or(1))
    })();
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("SnowRC CLI: {error}. 请将 snowrc-cli.exe 与 SnowRC.exe 放在同一目录。");
            std::process::exit(1);
        }
    }
}
