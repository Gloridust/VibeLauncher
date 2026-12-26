//! Per-user XDG autostart. The desktop entry is the source of truth.
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use vl_core::{
    desktop_entry::{self, DesktopEntry},
    paths,
};

pub const FLAG: &str = "--start-in-tray";
const MARKER: &str = "X-VibeLauncher-Autostart";

pub fn requested(args: &[String]) -> bool {
    args.len() == 1 && args[0] == FLAG
}

fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| paths::home_dir().join(".config"))
        .join("autostart/vibelauncher-tray.desktop")
}

fn active(entry: &DesktopEntry) -> bool {
    entry.main(MARKER).as_deref() == Some("true")
        && entry.main("Hidden").as_deref() != Some("true")
        && entry.main("X-GNOME-Autostart-enabled").as_deref() != Some("false")
        && entry
            .exec_args("Desktop Entry")
            .is_some_and(|args| args.len() == 2 && args[1] == FLAG)
}

pub fn enabled() -> bool {
    desktop_entry::read(&path()).is_some_and(|entry| active(&entry))
}

pub fn set(on: bool) -> anyhow::Result<()> {
    let exe = paths::gui_exe().unwrap_or(std::env::current_exe()?);
    write(&path(), &exe, on)
}

fn write(file: &Path, exe: &Path, on: bool) -> anyhow::Result<()> {
    match fs::read_to_string(file) {
        Ok(text) => {
            anyhow::ensure!(
                DesktopEntry::parse(&text).main(MARKER).as_deref() == Some("true"),
                "{}",
                file.display()
            );
            if !on {
                fs::remove_file(file)?;
                return Ok(());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !on {
                return Ok(());
            }
        }
        Err(e) => return Err(e.into()),
    }
    let exe = exe
        .to_str()
        .filter(|_| exe.is_absolute())
        .ok_or_else(|| anyhow::anyhow!("{}", exe.display()))?;
    let exec = desktop_entry::build_exec(&[exe.into(), FLAG.into()]);
    let entry =
        format!("[Desktop Entry]\nType=Application\nName=VibeLauncher\nExec={exec}\nTerminal=false\nStartupNotify=false\n{MARKER}=true\n");
    paths::write_atomic(file, entry.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_preserves_other_entries_and_quotes_paths() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "vl-autostart-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        fs::create_dir(&dir)?;
        let file = dir.join("vibelauncher-tray.desktop");
        let exe = Path::new("/opt/My Apps/VibeLauncher.AppImage");
        write(&file, exe, true)?;
        let entry = desktop_entry::read(&file).unwrap();
        assert!(active(&entry));
        assert_eq!(entry.exec_args("Desktop Entry").unwrap(), [exe.to_str().unwrap(), FLAG]);
        assert!(requested(&[FLAG.into()]));
        assert!(!requested(&["--choose-route".into(), FLAG.into()]));
        write(&file, exe, false)?;
        assert!(!file.exists());
        fs::write(&file, "[Desktop Entry]\nName=Other\n")?;
        assert!(write(&file, exe, false).is_err());
        assert!(write(&file, exe, true).is_err());
        assert_eq!(fs::read_to_string(&file)?, "[Desktop Entry]\nName=Other\n");
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
