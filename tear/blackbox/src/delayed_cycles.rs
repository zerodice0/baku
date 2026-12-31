//! Test-only Cycles delay and failure controls in the mounted runtime.

use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

fn check_failure(here: &Path) -> io::Result<()> {
    if here.with_file_name("fail").try_exists()? {
        return Err(io::Error::other("injected Cycles worker failure"));
    }
    Ok(())
}

fn delay_render(here: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // Only unsandboxed home renders can record outside the mounted runtime.
    if let Some(runtime) = env::var_os("BAKU_RUNTIME_DIR") {
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(PathBuf::from(runtime).join("cycles-invocations"))?;
        writeln!(log, "1")?;
    }
    let delay = fs::read_to_string(here.with_file_name("delay-ms"))?;
    thread::sleep(Duration::from_millis(delay.trim().parse()?));
    check_failure(here)?;
    Ok(())
}

fn serve(here: &Path, mut renderer: Command) -> Result<(), Box<dyn std::error::Error>> {
    let mut worker = renderer.stdin(Stdio::piped()).spawn()?;
    let mut requests = worker.stdin.take().expect("piped renderer stdin");
    let forward = (|| {
        let mut input = io::stdin().lock();
        let mut line = String::new();
        while input.read_line(&mut line)? != 0 {
            if line.contains("\"bsg_path\"") {
                delay_render(here)?;
            }
            requests.write_all(line.as_bytes())?;
            line.clear();
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    drop(requests);
    let status = worker.wait()?;
    forward?;
    if !status.success() {
        return Err(io::Error::other(status.to_string()).into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let here = env::current_exe()?;
    let mut args = env::args_os().skip(1).peekable();
    let probe = args.peek().is_some_and(|arg| {
        arg == "--version" || arg == "--help" || arg == "--list-devices" || arg == "--features"
    });
    let server = args.peek().is_some_and(|arg| arg == "--serve");
    let mut renderer = Command::new(here.with_file_name("ba-cycles-worker.real"));
    renderer.args(args);
    if !probe {
        delay_render(&here)?;
    }
    if server {
        return serve(&here, renderer);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(renderer.exec().into())
    }
    #[cfg(not(unix))]
    {
        let status = renderer.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(status.to_string()).into())
        }
    }
}
