use std::{collections::BTreeMap, path::Path};

/// Build like an incremental tool that keeps a state file and compares an
/// output with what is on disk before it writes it.
///
/// Usage: `vtt incremental-build <src-dir> <out-dir> <state-file>`
///
/// Each file `<src-dir>/<name>.<ext>` builds to `<out-dir>/<name>.out` with
/// the source's content, followed by `+<MODE>` when the `MODE` environment
/// variable is set. The state file lists what each output holds, one
/// `<name>=<content>` line per source. The tool skips a source whose output
/// the state file already lists with that content, without a look at the
/// output. For any other source it reads the output that is there, writes
/// the new one in place, and prints `wrote <out-dir>/<name>.out`.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [src_dir, out_dir, state_file] = args else {
        return Err("Usage: vtt incremental-build <src-dir> <out-dir> <state-file>".into());
    };

    let mut built: BTreeMap<String, String> = std::fs::read_to_string(state_file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, content)| (name.to_owned(), content.to_owned()))
        .collect();

    let mut sources: Vec<_> = std::fs::read_dir(src_dir)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    sources.sort_unstable();

    let mode = std::env::var("MODE").ok();
    std::fs::create_dir_all(out_dir)?;
    let mut changed = false;
    for source in sources {
        let Some(name) = source.file_stem().and_then(|name| name.to_str()) else { continue };
        let mut content = std::fs::read_to_string(&source)?.trim_end().to_owned();
        if let Some(mode) = &mode {
            content = format!("{content}+{mode}");
        }
        if built.get(name) == Some(&content) {
            continue;
        }
        let output = Path::new(out_dir).join(format!("{name}.out"));
        // The look at the output before the write. Nothing is there on the
        // first build.
        let _current = std::fs::read(&output);
        std::fs::write(&output, &content)?;
        println!("wrote {out_dir}/{name}.out");
        built.insert(name.to_owned(), content);
        changed = true;
    }

    if changed {
        let state: String = built
            .iter()
            .flat_map(|(name, content)| [name.as_str(), "=", content.as_str(), "\n"])
            .collect();
        std::fs::write(state_file, state)?;
    }
    Ok(())
}
