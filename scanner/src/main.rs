use howmanylines::{catalog, scan_directory, scan_if_changed, snapshot};
use std::{env, fs, io, path::Path, process::ExitCode};

fn remote(name: &str, url: &str) -> io::Result<String> {
    scan_if_changed(name, url, None)?.ok_or_else(|| io::Error::other("no snapshot"))
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, flag, list] if cmd == "scan" && flag == "--list" => {
            let programs = catalog::parse(&fs::read_to_string(list)?)?;
            let mut failed = 0;
            let mut sep = "";
            print!("[");
            for p in programs {
                match remote(&p.name, p.mirror.as_deref().unwrap_or(&p.url)) {
                    Ok(json) => {
                        print!("{sep}{json}");
                        sep = ",";
                    }
                    Err(e) => {
                        eprintln!("{}: {e}", p.name);
                        failed += 1;
                    }
                }
            }
            println!("]");
            if failed != 0 {
                return Err(format!("{failed} scans failed").into());
            }
        }
        [cmd, url]
            if cmd == "scan" && (url.starts_with("https://") || url.starts_with("http://")) =>
        {
            let name = url
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".git");
            println!("{}", remote(name, url)?);
        }
        [cmd, path] if cmd == "scan" => {
            let root = Path::new(path).canonicalize()?;
            let name = root.file_name().unwrap_or_default().to_string_lossy();
            println!("{}", snapshot(&name, None, &scan_directory(&root)?));
        }
        _ => return Err(
            "usage: howmanylines scan <directory|repo-url> | howmanylines scan --list programs.toml"
                .into(),
        ),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("howmanylines: {e}");
            ExitCode::FAILURE
        }
    }
}
