use anyhow::Result;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win;

pub fn run(root: PathBuf, verbose: bool, tray: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = tray;
        macos::run(root, verbose)
    }
    #[cfg(windows)]
    {
        win::run(root, verbose, tray)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (root, verbose, tray);
        anyhow::bail!(
            "Global keyboard expansion is not implemented on this platform; \
             use `trelay filter`, `trelay expand` or `trelay copy`"
        )
    }
}

pub fn doctor(open: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::doctor(open)
    }
    #[cfg(windows)]
    {
        win::doctor(open)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = open;
        println!("expansion: not implemented on this platform (use `trelay filter`)");
        Ok(())
    }
}
