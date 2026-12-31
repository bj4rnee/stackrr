//! Stands in for Adobe DNG Converter in tests. Takes its arguments and does with each source what
//! `testraw::high_efficiency` wrote into it. Lists its runs in `runs.txt` next to itself.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    assert!(args.len() > 4 && args[0] == "-c" && args[1] == "-p0" && args[2] == "-d", "arguments {args:?}");
    let (out, files) = (Path::new(&args[3]), &args[4..]);
    let log = |line: String| {
        let path = std::env::current_exe().unwrap().with_file_name("runs.txt");
        std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(line.as_bytes()).unwrap();
    };
    let names: Vec<_> = files.iter().map(|f| Path::new(f).file_name().unwrap().to_string_lossy()).collect();
    log(format!("{}\n", names.join(" ")));
    eprintln!("*** GPU Warning: GPU3 disabled via cr_config at init time. ***");
    for (file, name) in files.iter().map(Path::new).zip(&names) {
        let source = std::fs::read(file).unwrap();
        let marker = b"#fake ";
        let at = source.windows(marker.len()).position(|w| w == marker).unwrap() + marker.len();
        let end = at + source[at..].iter().position(|&b| b == b'\n').unwrap();
        let dng = &source[end + 1..];
        let stem = file.file_stem().unwrap().to_string_lossy();
        let mut path = out.join(format!("{stem}.dng"));
        for n in 1.. {
            if !path.exists() {
                break;
            }
            path = out.join(format!("{stem}_{n}.dng"));
        }
        match &source[at..end] {
            b"convert" => std::fs::write(path, dng).unwrap(),
            b"slow" => {
                std::thread::sleep(Duration::from_millis(200));
                std::fs::write(path, dng).unwrap();
            }
            b"fail" => eprintln!("*** Error: Failed to convert '{name}' ***"),
            b"garbage" => std::fs::write(path, "not a DNG").unwrap(),
            b"refuse" => {
                eprintln!("*** Error: Invalid source file: \"{name}\" ***");
                std::process::exit(1);
            }
            b"crash" => {
                std::fs::write(path, vec![0; dng.len() / 2]).unwrap();
                std::process::abort();
            }
            b"hang" => {
                std::fs::write(path, vec![0; dng.len() / 2]).unwrap();
                std::thread::sleep(Duration::from_secs(3));
                log("woke up\n".into());
            }
            mode => panic!("mode {}", String::from_utf8_lossy(mode)),
        }
    }
}
