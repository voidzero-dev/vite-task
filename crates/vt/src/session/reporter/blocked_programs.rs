//! What the reporters print about the programs a task wasn't allowed to start,
//! because their file accesses can't be tracked. Only macOS has such programs.

use vt_graph::display::TaskDisplay;
use vt_str::Str;

/// How many programs a message lists. It only counts the others.
const MAX_LISTED: usize = 3;

/// The note under the output of a task that failed, or `None` if it had no
/// program blocked. It can't tell whether the task failed because of that.
/// `task` is the task to name, if any.
pub(super) fn format_note(programs: &[Str], task: Option<&TaskDisplay>) -> Option<Str> {
    if programs.is_empty() {
        return None;
    }
    let (listed, others) = programs.split_at(programs.len().min(MAX_LISTED));
    let mut list = Str::default();
    for program in listed {
        list.push_str(&vt_str::format!("    {program}\n"));
    }
    if !others.is_empty() {
        list.push_str(&vt_str::format!("    and {} more\n", others.len()));
    }
    let in_task = task.map_or_else(Str::default, |task| vt_str::format!(" in `{task}`"));
    Some(vt_str::format!(
        "vp blocked these programs{in_task} because macOS doesn't let it track them:
{list}  The task may have reported this as \"Permission denied\". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking."
    ))
}

/// The line in the detailed summary, or `None` if the task had no program
/// blocked.
pub(super) fn format_detail(programs: &[Str], succeeded: bool) -> Option<Str> {
    if programs.is_empty() {
        return None;
    }
    let (listed, others) = programs.split_at(programs.len().min(MAX_LISTED));
    let mut names: Vec<Str> = listed.iter().map(|program| vt_str::format!("`{program}`")).collect();
    if !others.is_empty() {
        names.push(vt_str::format!("{} more", others.len()));
    }
    let mut list = Str::default();
    for (index, name) in names.iter().enumerate() {
        list.push_str(match index {
            0 => "",
            _ if index == names.len() - 1 => " and ",
            _ => ", ",
        });
        list.push_str(name);
    }
    let them = if programs.len() == 1 { "it" } else { "them" };
    let line = vt_str::format!("→ Blocked {list}: macOS doesn't let vp track {them}.");
    Some(if succeeded {
        vt_str::format!("{line} The task succeeded without {them}.")
    } else {
        line
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::reporter::test_fixtures::test_task_display;

    fn programs(names: &[&str]) -> Vec<Str> {
        names.iter().copied().map(Str::from).collect()
    }

    #[test]
    fn note_lists_the_programs_and_what_to_do() {
        assert_eq!(
            format_note(&programs(&["/usr/bin/make"]), None).unwrap().as_str(),
            "\
vp blocked these programs because macOS doesn't let it track them:
    /usr/bin/make
  The task may have reported this as \"Permission denied\". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking."
        );
    }

    #[test]
    fn note_names_the_task_and_lists_three_programs() {
        let task = test_task_display("build");
        for (names, expected) in [
            (&["/a", "/b", "/c"][..], "    /a\n    /b\n    /c\n  The"),
            (&["/a", "/b", "/c", "/d", "/e"], "    /a\n    /b\n    /c\n    and 2 more\n  The"),
        ] {
            let note = format_note(&programs(names), Some(&task)).unwrap();
            let expected = vt_str::format!(
                "vp blocked these programs in `pkg#build` because macOS doesn't let it track them:\n{expected}"
            );
            assert!(note.as_str().starts_with(expected.as_str()), "{note}");
        }
    }

    #[test]
    fn detail_reads_as_a_sentence() {
        for (names, succeeded, expected) in [
            (
                &["/a"][..],
                true,
                "→ Blocked `/a`: macOS doesn't let vp track it. The task succeeded without it.",
            ),
            (
                &["/a", "/b"],
                true,
                "→ Blocked `/a` and `/b`: macOS doesn't let vp track them. The task succeeded without them.",
            ),
            (
                &["/a", "/b", "/c", "/d"],
                false,
                "→ Blocked `/a`, `/b`, `/c` and 1 more: macOS doesn't let vp track them.",
            ),
        ] {
            assert_eq!(format_detail(&programs(names), succeeded).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn nothing_blocked_prints_nothing() {
        assert_eq!(format_note(&[], None), None);
        assert_eq!(format_detail(&[], true), None);
    }
}
