use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Read},
    path::Path,
};

use dvd_p4_mpeg2::{StartCodeKind, StartCodeScanner};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os();
    let program = args.next().unwrap_or_default();
    let command = args.next();
    let path = args.next();

    match (command.as_deref(), path) {
        (Some(command), Some(path)) if command == "inspect-m2v" => {
            if args.next().is_some() {
                return Err("inspect-m2v accepts exactly one path".into());
            }
            inspect_m2v(Path::new(&path))
        }
        _ => {
            eprintln!(
                "usage: {} inspect-m2v PATH",
                Path::new(&program)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
            Err("invalid arguments".into())
        }
    }
}

fn inspect_m2v(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut scanner = StartCodeScanner::new();
    let mut buffer = vec![0_u8; 64 * 1_024];
    let mut count = 0_u64;

    loop {
        let read = read_retrying_interrupted(&mut file, &mut buffer)?;
        if read == 0 {
            break;
        }
        scanner.push(&buffer[..read], |start_code| {
            count += 1;
            println!(
                "{:#012x} code={:#04x} kind={}",
                start_code.prefix_offset,
                start_code.code,
                kind_name(start_code.kind())
            );
        });
    }

    if let Some(offset) = scanner.truncated_prefix_offset() {
        eprintln!("warning: truncated start-code prefix at {offset:#x}");
    }
    eprintln!("start_codes={count} bytes={}", scanner.position());
    Ok(())
}

fn read_retrying_interrupted(file: &mut File, dst: &mut [u8]) -> io::Result<usize> {
    loop {
        match file.read(dst) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

const fn kind_name(kind: StartCodeKind) -> &'static str {
    match kind {
        StartCodeKind::Picture => "picture",
        StartCodeKind::Slice => "slice",
        StartCodeKind::UserData => "user-data",
        StartCodeKind::SequenceHeader => "sequence-header",
        StartCodeKind::SequenceError => "sequence-error",
        StartCodeKind::Extension => "extension",
        StartCodeKind::SequenceEnd => "sequence-end",
        StartCodeKind::Group => "group",
        StartCodeKind::Other(_) => "other",
    }
}
