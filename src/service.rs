use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use typerelay_client::sync::Sync;

fn paths(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let run = root.join("run");
    (run.join("trelay.pid"), run.join("trelay.log"), run)
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

struct PidGuard(PathBuf);

impl Drop for PidGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn spawn_detached(root: &Path, sync_interval: u64, verbose: bool) -> Result<()> {
    let (pidfile, logfile, run) = paths(root);
    fs::create_dir_all(&run)?;
    if let Some(pid) = read_pid(&pidfile) {
        if alive(pid) {
            bail!("already running (pid {pid}); use `trelay daemon stop`");
        }
        let _ = fs::remove_file(&pidfile);
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&logfile)
        .with_context(|| format!("Cannot open {}", logfile.display()))?;
    let errors = log.try_clone()?;
    let executable = std::env::current_exe().context("Cannot locate the trelay binary")?;
    let mut command = Command::new(executable);
    command
        .arg("--root")
        .arg(root)
        .arg("daemon")
        .arg("child")
        .arg("--sync-interval")
        .arg(sync_interval.to_string());
    if verbose {
        command.arg("--verbose");
    }
    command.stdin(Stdio::null()).stdout(log).stderr(errors);

    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }

    command.spawn().context("Cannot start the daemon")?;
    for _ in 0..40 {
        if let Some(pid) = read_pid(&pidfile)
            && alive(pid)
        {
            println!("trelay daemon started (pid {pid})");
            println!("log: {}", logfile.display());
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let tail = tail_lines(&logfile, 20);
    bail!(
        "daemon exited during startup; check {}\n{tail}",
        logfile.display()
    )
}

pub fn start(root: &Path, sync_interval: u64, verbose: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    if launch_agent_path().is_file() {
        launchctl(&[
            "bootstrap",
            &format!("gui/{}", uid()),
            &launch_agent_path().to_string_lossy(),
        ])
        .ok();
        launchctl(&["kickstart", "-k", &format!("gui/{}/{}", uid(), LABEL)])?;
        println!("trelay daemon started (launchd label {LABEL})");
        return Ok(());
    }
    spawn_detached(root, sync_interval, verbose)
}

pub fn stop(root: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    if launch_agent_path().is_file() {
        launchctl(&["bootout", &format!("gui/{}/{}", uid(), LABEL)]).ok();
        let _ = fs::remove_file(root.join("run/trelay.pid"));
        println!("trelay daemon stopped ({LABEL})");
        return Ok(());
    }
    stop_pid(root)
}

pub fn status(root: &Path) -> Result<()> {
    let (pidfile, logfile, _) = paths(root);
    println!("log: {}", logfile.display());
    #[cfg(target_os = "macos")]
    if launch_agent_path().is_file() {
        println!("launchd: {}", LABEL);
    }
    match read_pid(&pidfile) {
        Some(pid) if alive(pid) => println!("running (pid {pid})"),
        Some(pid) => println!("not running (stale pid {pid})"),
        None => println!("not running"),
    }
    Ok(())
}

pub fn logs(root: &Path, lines: usize) -> Result<()> {
    let (_, logfile, _) = paths(root);
    println!("{}", logfile.display());
    let text = fs::read_to_string(&logfile).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    for line in &all[start..] {
        println!("{line}");
    }
    Ok(())
}

fn tail_lines(path: &Path, lines: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    all[start..].join("\n")
}

fn stop_pid(root: &Path) -> Result<()> {
    let (pidfile, _, _) = paths(root);
    let Some(pid) = read_pid(&pidfile) else {
        println!("trelay daemon is not running");
        return Ok(());
    };
    if !alive(pid) {
        let _ = fs::remove_file(&pidfile);
        println!("trelay daemon was not running; removed the stale pid file");
        return Ok(());
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status()
            .context("Cannot stop the daemon")?;
    }
    for _ in 0..50 {
        if !alive(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = fs::remove_file(&pidfile);
    println!("trelay daemon stopped (pid {pid})");
    Ok(())
}

pub fn child(root: &Path, sync_interval: u64, verbose: bool) -> Result<()> {
    let (pidfile, logfile, run) = paths(root);
    fs::create_dir_all(&run)?;
    fs::write(&pidfile, std::process::id().to_string())?;
    let _guard = PidGuard(pidfile.clone());

    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&logfile)?;
        unsafe {
            libc::dup2(file.as_raw_fd(), 1);
            libc::dup2(file.as_raw_fd(), 2);
        }
        std::mem::forget(file);
    }

    if sync_interval > 0 {
        let root = root.to_path_buf();
        std::thread::spawn(move || sync_loop(root, sync_interval));
    }

    match crate::daemon::run(root.to_path_buf(), verbose, true) {
        Ok(()) => Ok(()),
        Err(error) => {
            eprintln!("trelay: keyboard expansion unavailable: {error:#}");
            if sync_interval == 0 {
                return Err(error);
            }
            eprintln!("trelay: continuing in sync-only mode");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }
}

fn sync_loop(root: PathBuf, interval: u64) {
    loop {
        if root.join("sync/credentials.json").is_file() {
            match Sync::new(root.clone(), root.join("snippets")) {
                Ok(sync) => match sync.cycle() {
                    Ok(()) => eprintln!("trelay: sync completed"),
                    Err(error) => eprintln!("trelay: sync failed: {error:#}"),
                },
                Err(error) => eprintln!("trelay: cannot open sync state: {error:#}"),
            }
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

// ---- macOS LaunchAgent, installed by the port ----------------------------

#[cfg(target_os = "macos")]
const LABEL: &str = "de.asdfghasdfgh.trelay";

#[cfg(target_os = "macos")]
fn uid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(target_os = "macos")]
fn launch_agent_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

#[cfg(target_os = "macos")]
fn launchctl(arguments: &[&str]) -> Result<()> {
    let status = Command::new("/bin/launchctl")
        .args(arguments)
        .status()
        .context("Cannot run launchctl")?;
    if !status.success() {
        bail!("launchctl {} failed", arguments.join(" "));
    }
    Ok(())
}
