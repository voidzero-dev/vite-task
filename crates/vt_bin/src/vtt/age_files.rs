use std::time::{Duration, SystemTime};

/// Make files look two days old.
///
/// Usage: `vtt age-files --ext <suffix> <dir>`
///
/// Sets the modification time of every file under `<dir>`, recursively, whose
/// name ends with `<suffix>`. Tests use it for what the task cache does with
/// old archives, without knowing their names.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [flag, suffix, dir] = args else {
        return Err("Usage: vtt age-files --ext <suffix> <dir>".into());
    };
    if flag != "--ext" {
        return Err(format!("unexpected argument: {flag}").into());
    }
    let modified = SystemTime::now() - Duration::from_hours(48);
    set_modified(std::path::Path::new(dir), suffix, modified)
}

fn set_modified(
    dir: &std::path::Path,
    suffix: &str,
    modified: SystemTime,
) -> Result<(), Box<dyn std::error::Error>> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            set_modified(&entry.path(), suffix, modified)?;
        } else if entry.file_name().to_string_lossy().ends_with(suffix) {
            // Windows needs write access to set the time.
            std::fs::OpenOptions::new().write(true).open(entry.path())?.set_modified(modified)?;
        }
    }
    Ok(())
}
