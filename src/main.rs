//! SigmaOS-apt-sortpkgs CLI entrypoint.

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let code = apt_sortpkgs::run(&argv);
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from((code & 0xff) as u8)
    }
}
