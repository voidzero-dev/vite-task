/// Print the files that `<list>` names, one path per line. The files a run
/// reads depend on the list's content, so a task with this command can have
/// several selectors under one command.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let [list] = args else {
        return Err("Usage: vtt print-listed <list>".into());
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for file in std::fs::read_to_string(list)?.lines().map(str::trim) {
        if file.is_empty() {
            continue;
        }
        match std::fs::read(file) {
            Ok(content) => out.write_all(&content)?,
            Err(_) => eprintln!("{file}: not found"),
        }
    }
    Ok(())
}
