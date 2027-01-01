/// cp \[-r | -u\] `<src>` `<dst>`
///
/// Copies a file or, with `-r`, a folder. With `-u`, copies only the files of
/// the folder `<src>` that differ in `<dst>`, like an incremental tool that
/// leaves outputs that are up to date alone.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if let [flag, src, dst] = args
        && flag == "-u"
    {
        return copy_changed(src.as_ref(), dst.as_ref()).map_err(Into::into);
    }
    let (recursive, paths) = match args {
        [flag, src, dst] if flag == "-r" => (true, [src.as_str(), dst.as_str()]),
        [src, dst] => (false, [src.as_str(), dst.as_str()]),
        _ => return Err("Usage: vtt cp [-r | -u] <src> <dst>".into()),
    };

    let src = std::path::Path::new(paths[0]);
    let dst = std::path::Path::new(paths[1]);
    if src.is_dir() {
        if !recursive {
            return Err("copying a directory requires -r".into());
        }
        copy_dir_recursive(src, dst)?;
    } else {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

fn copy_changed(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let dst_path = dst.join(entry.file_name());
        let content = std::fs::read(entry.path())?;
        if std::fs::read(&dst_path).ok().as_ref() != Some(&content) {
            std::fs::write(dst_path, content)?;
        }
    }
    Ok(())
}

pub fn copy_dir_recursive(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}
