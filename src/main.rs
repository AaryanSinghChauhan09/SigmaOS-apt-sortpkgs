//! SigmaOS-apt-sortpkgs — sort a deb822 Packages/Sources index by
//! (Package, Version). Reads a file argument or stdin, writes sorted
//! output to stdout or `-o FILE`.

use std::io::{Read, Write};
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!("usage: apt-sortpkgs [-o OUTPUT] [INPUT]");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut input: Option<String> = None;
    let mut output: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                i += 1;
                match args.get(i) {
                    Some(p) => output = Some(p.clone()),
                    None => usage(),
                }
            }
            "-h" | "--help" => usage(),
            a if a.starts_with('-') => {
                eprintln!("apt-sortpkgs: unknown option: {a}");
                usage();
            }
            a => {
                if input.is_some() {
                    usage();
                }
                input = Some(a.to_string());
            }
        }
        i += 1;
    }

    let text = match &input {
        Some(path) if path != "-" => match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("apt-sortpkgs: cannot read {path}: {e}");
                return ExitCode::FAILURE;
            }
        },
        _ => {
            let mut buf = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("apt-sortpkgs: cannot read stdin: {e}");
                return ExitCode::FAILURE;
            }
            buf
        }
    };

    let sorted = match apt_sortpkgs::sort_packages(&text) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("apt-sortpkgs: {e}");
            return ExitCode::FAILURE;
        }
    };

    match &output {
        Some(path) => {
            if let Err(e) = std::fs::write(path, sorted) {
                eprintln!("apt-sortpkgs: cannot write {path}: {e}");
                return ExitCode::FAILURE;
            }
        }
        None => {
            let mut out = std::io::stdout().lock();
            if let Err(e) = out.write_all(sorted.as_bytes()) {
                eprintln!("apt-sortpkgs: write failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
