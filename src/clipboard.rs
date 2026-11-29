use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let candidate = dir.join(format!("{name}.exe"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn write_stdin(mut command: Command, text: &str) -> Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("Cannot start clipboard command")?;
    child
        .stdin
        .take()
        .context("Clipboard command has no stdin")?
        .write_all(text.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "Clipboard command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn read_stdout(mut command: Command) -> Result<String> {
    let output = command.output().context("Cannot start clipboard command")?;
    if !output.status.success() {
        bail!(
            "Clipboard command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("Clipboard is not valid UTF-8")
}

/// Copy text to the system clipboard using the platform tool that is installed.
pub fn copy(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(tool) = find("pbcopy") {
        return write_stdin(Command::new(tool), text);
    }

    #[cfg(windows)]
    {
        clipboard_win::set_clipboard(clipboard_win::formats::Unicode, text)
            .map_err(|error| anyhow::anyhow!("clipboard write failed: {error}"))?;
        return Ok(());
    }

    if let Some(tool) = find("wl-copy") {
        return write_stdin(Command::new(tool), text);
    }
    if let Some(tool) = find("xclip") {
        let mut command = Command::new(tool);
        command.args(["-selection", "clipboard"]);
        return write_stdin(command, text);
    }
    if let Some(tool) = find("xsel") {
        let mut command = Command::new(tool);
        command.args(["--clipboard", "--input"]);
        return write_stdin(command, text);
    }
    if let Some(tool) = find("pbcopy") {
        return write_stdin(Command::new(tool), text);
    }

    bail!(
        "No clipboard tool found; install wl-clipboard, xclip or xsel (macOS and Windows ship pbcopy/clip)"
    )
}

/// Read the system clipboard as text.
pub fn paste() -> Result<String> {
    #[cfg(target_os = "macos")]
    if let Some(tool) = find("pbpaste") {
        return read_stdout(Command::new(tool));
    }

    #[cfg(windows)]
    {
        return clipboard_win::get_clipboard(clipboard_win::formats::Unicode)
            .map_err(|error| anyhow::anyhow!("clipboard read failed: {error}"));
    }

    if let Some(tool) = find("wl-paste") {
        let mut command = Command::new(tool);
        command.arg("--no-newline");
        return read_stdout(command);
    }
    if let Some(tool) = find("xclip") {
        let mut command = Command::new(tool);
        command.args(["-selection", "clipboard", "-o"]);
        return read_stdout(command);
    }
    if let Some(tool) = find("xsel") {
        let mut command = Command::new(tool);
        command.args(["--clipboard", "--output"]);
        return read_stdout(command);
    }
    if let Some(tool) = find("pbpaste") {
        return read_stdout(Command::new(tool));
    }

    bail!(
        "No clipboard tool found; install wl-clipboard, xclip or xsel (macOS and Windows ship pbpaste/PowerShell)"
    )
}

/// Best-effort description for `trelay doctor`.
pub fn backend() -> String {
    #[cfg(target_os = "macos")]
    {
        if find("pbcopy").is_some() && find("pbpaste").is_some() {
            return "pbcopy/pbpaste".into();
        }
    }
    #[cfg(windows)]
    {
        return "native (clipboard-win)".into();
    }
    for (name, label) in [
        ("wl-copy", "wl-clipboard"),
        ("xclip", "xclip"),
        ("xsel", "xsel"),
        ("pbcopy", "pbcopy/pbpaste"),
    ] {
        if find(name).is_some() {
            return label.into();
        }
    }
    "none".into()
}
