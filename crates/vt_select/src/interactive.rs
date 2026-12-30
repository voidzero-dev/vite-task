use std::io::{Write, stdout};

use crossterm::{
    cursor::{self, MoveToColumn},
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    style::{Attribute, Color, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use rustc_hash::FxHashMap;
use unicode_segmentation::UnicodeSegmentation;
use vt_str::Str;

use crate::{RenderState, SelectItem, fuzzy::fuzzy_match};

/// Prefix width for root-level items (`"  › "` or `"    "`).
const ROOT_PREFIX_WIDTH: usize = 4;
/// Prefix width for grouped items (`"    › "` or `"      "`).
const GROUP_PREFIX_WIDTH: usize = 6;

struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> anyhow::Result<Self> {
        terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

/// A row in the flattened display list.
pub enum DisplayRow {
    /// Non-selectable group header line.
    Header(Str),
    /// Selectable item. `item_index` is the index into the original `items` slice.
    Item { item_index: usize },
}

impl DisplayRow {
    pub const fn is_item(&self) -> bool {
        matches!(self, Self::Item { .. })
    }
}

/// Filter, group, and flatten items into display rows.
///
/// Pipeline: fuzzy match → group by `SelectItem::group` (current-package first)
/// → insert header rows at group boundaries.
pub fn build_display_rows(items: &[SelectItem], query: &str) -> Vec<DisplayRow> {
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    let mut filtered = fuzzy_match(query, &labels);
    group_filtered(items, &mut filtered);

    let mut rows = Vec::new();
    let mut current_group: Option<Option<&str>> = None;
    for &item_idx in &filtered {
        let group = items[item_idx].group.as_deref();
        if current_group != Some(group) {
            current_group = Some(group);
            if let Some(g) = group {
                rows.push(DisplayRow::Header(Str::from(g)));
            }
        }
        rows.push(DisplayRow::Item { item_index: item_idx });
    }
    rows
}

/// Reorder `filtered` so items are grouped by `SelectItem::group`.
///
/// Groups are ordered by the position of their best-matching item in the
/// original fuzzy-scored `filtered` list. Items with `group: None`
/// (current-package tasks) are always placed first.
fn group_filtered(items: &[SelectItem], filtered: &mut [usize]) {
    // Number the groups by first appearance, which preserves fuzzy rank, with
    // the current-package group (None) always first.
    let mut group_ranks: FxHashMap<Option<&str>, usize> = FxHashMap::default();
    group_ranks.insert(None, 0);
    for &idx in filtered.iter() {
        let next_rank = group_ranks.len();
        group_ranks.entry(items[idx].group.as_deref()).or_insert(next_rank);
    }
    // The sort is stable, so items keep their fuzzy order within a group.
    filtered.sort_by_cached_key(|&idx| group_ranks[&items[idx].group.as_deref()]);
}

struct State<'a> {
    items: &'a [SelectItem],
    /// Flattened display rows (headers + items): the single source of truth
    /// after filtering + grouping.
    display_rows: Vec<DisplayRow>,
    /// Cached count of selectable items in `display_rows`.
    item_count: usize,
    #[expect(
        clippy::disallowed_types,
        reason = "crossterm key events push chars one at a time; String is natural here"
    )]
    query: String,
    /// Index among selectable items (0 = first Item row, 1 = second, etc.).
    selected: usize,
    /// Index into `display_rows` — first visible row.
    scroll_offset: usize,
    /// Max visible lines (display rows) in the viewport.
    page_size: usize,
    /// Number of lines rendered in the last frame (for clearing).
    rendered_lines: u16,
}

impl<'a> State<'a> {
    fn new(items: &'a [SelectItem], initial_query: Option<&str>, page_size: usize) -> Self {
        let query = initial_query.unwrap_or_default().to_owned();
        let display_rows = build_display_rows(items, &query);
        let item_count = display_rows.iter().filter(|r| r.is_item()).count();
        Self {
            items,
            display_rows,
            item_count,
            query,
            selected: 0,
            scroll_offset: 0,
            page_size,
            rendered_lines: 0,
        }
    }

    fn refilter(&mut self) {
        self.display_rows = build_display_rows(self.items, &self.query);
        self.item_count = self.display_rows.iter().filter(|r| r.is_item()).count();
        self.selected = 0;
        self.scroll_offset = 0;
    }

    /// Find the display row index for the Nth selectable item.
    fn display_row_of_selected(&self) -> Option<usize> {
        let mut count = 0;
        for (i, row) in self.display_rows.iter().enumerate() {
            if row.is_item() {
                if count == self.selected {
                    return Some(i);
                }
                count += 1;
            }
        }
        None
    }

    /// Get the original item index for the currently selected item.
    fn selected_item_index(&self) -> Option<usize> {
        let row_idx = self.display_row_of_selected()?;
        match &self.display_rows[row_idx] {
            DisplayRow::Item { item_index } => Some(*item_index),
            DisplayRow::Header(_) => None,
        }
    }

    /// Ensure the selected item is within the visible viewport.
    fn ensure_selected_visible(&mut self) {
        let Some(row_idx) = self.display_row_of_selected() else {
            self.scroll_offset = 0;
            return;
        };
        if row_idx < self.scroll_offset {
            // If the selected item is a first item in a group, also show the header above it
            self.scroll_offset =
                if row_idx > 0 && matches!(self.display_rows[row_idx - 1], DisplayRow::Header(_)) {
                    row_idx - 1
                } else {
                    row_idx
                };
        } else if row_idx >= self.scroll_offset + self.page_size {
            self.scroll_offset = row_idx + 1 - self.page_size;
        }
    }

    fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            self.ensure_selected_visible();
        }
    }

    fn move_down(&mut self) {
        if self.item_count > 0 && self.selected < self.item_count - 1 {
            self.selected += 1;
            self.ensure_selected_visible();
        }
    }

    fn visible_display_rows(&self) -> std::ops::Range<usize> {
        let end = (self.scroll_offset + self.page_size).min(self.display_rows.len());
        self.scroll_offset..end
    }

    /// Count selectable items (not headers) beyond the visible window.
    fn hidden_item_count(&self) -> usize {
        let visible_end = (self.scroll_offset + self.page_size).min(self.display_rows.len());
        self.display_rows[visible_end..].iter().filter(|r| r.is_item()).count()
    }
}

/// Interactive-only rendering parameters.
struct InteractiveRender<'a> {
    /// Which selectable item is highlighted (0-based among `Item` rows).
    selected: usize,
    /// Prompt line text rendered above the list.
    prompt: &'a str,
    /// Current search text rendered after the prompt.
    query: &'a str,
    /// Which slice of `display_rows` to show.
    visible_row_range: std::ops::Range<usize>,
    /// Number of selectable items beyond the visible range.
    hidden_count: usize,
    /// Terminal width in columns, used for description truncation and soft wrapping.
    max_line_width: usize,
}

/// Truncate a description string to fit within `max_chars`, appending ellipsis if needed.
fn truncate_desc<'a>(desc: &'a str, max_chars: usize, buf: &'a mut Str) -> &'a str {
    let char_count = desc.chars().count();
    if char_count <= max_chars {
        return desc;
    }
    let take = max_chars.saturating_sub(1); // room for "…"
    #[expect(clippy::disallowed_types, reason = "intermediate collect for char truncation")]
    let prefix: std::string::String = desc.chars().take(take).collect();
    *buf = vt_str::format!("{prefix}\u{2026}");
    buf.as_str()
}

/// Count the physical rows occupied by one line of visible text, excluding its final CRLF.
fn wrapped_rows(columns: usize, parts: &[&str]) -> usize {
    let columns = columns.max(1);
    let mut rows = 1;
    let mut column = 0;
    for part in parts {
        for grapheme in console::strip_ansi_codes(part).graphemes(true) {
            match grapheme {
                "\r\n" => {
                    rows += 1;
                    column = 0;
                }
                "\n" => {
                    rows += 1;
                    column = column.min(columns - 1);
                }
                "\r" => column = 0,
                "\t" => column = ((column / 8 + 1) * 8).min(columns - 1),
                _ => {
                    let width = console::measure_text_width(grapheme).min(columns);
                    // A full row wraps only when the next visible character is written.
                    if column + width > columns {
                        rows += 1;
                        column = 0;
                    }
                    column += width;
                }
            }
        }
    }
    rows
}

/// Render the interactive terminal UI (`\r\n` line endings, prompt + query,
/// aligned descriptions truncated to `max_line_width`, group headers,
/// highlight marker, pagination footer, and empty-search hint).
///
/// Returns the number of physical terminal rows written.
fn render_interactive_items(
    writer: &mut impl Write,
    items: &[SelectItem],
    display_rows: &[DisplayRow],
    header: Option<&str>,
    interactive: &InteractiveRender<'_>,
) -> anyhow::Result<usize> {
    const LINE_ENDING: &str = "\r\n";

    let rows = |parts: &[&str]| wrapped_rows(interactive.max_line_width, parts);
    let mut lines = 0;

    // Header (e.g. error message)
    if let Some(header) = header {
        write!(writer, "{header}{LINE_ENDING}")?;
        lines += rows(&[header]);
    }

    // Print " " separator before query only when query is non-empty,
    // to avoid a trailing space that Windows ConPTY would strip.
    let separator = if interactive.query.is_empty() { "" } else { " " };
    let prompt = interactive.prompt;
    let query = interactive.query;
    write!(writer, "{prompt}{separator}{query}{LINE_ENDING}{LINE_ENDING}")?;
    lines += rows(&[prompt, separator, query]) + 1;

    // Single pre-pass: compute has_groups, max_name_width, has_items, and
    // item_ordinal (count of Item rows before the visible range) together.
    let mut has_groups = false;
    let mut max_name_width = 0usize;
    let mut has_items = false;
    let mut item_ordinal = 0usize;
    for (i, row) in display_rows.iter().enumerate() {
        match row {
            DisplayRow::Header(_) => has_groups = true,
            DisplayRow::Item { item_index } => {
                has_items = true;
                let w = items[*item_index].display_name.chars().count();
                if w > max_name_width {
                    max_name_width = w;
                }
                if i < interactive.visible_row_range.start {
                    item_ordinal += 1;
                }
            }
        }
    }

    // Compute the absolute column where commands start.
    // All items — root and grouped — align their descriptions to the same column.
    let max_prefix = if has_groups { GROUP_PREFIX_WIDTH } else { ROOT_PREFIX_WIDTH };
    // command_col = max_prefix + max_name_width + " "
    let command_col = max_prefix + max_name_width + 1;

    // Render visible display rows
    for row in display_rows.get(interactive.visible_row_range.clone()).unwrap_or_default() {
        match row {
            DisplayRow::Header(group_name) => {
                write!(
                    writer,
                    "    {dim}{name}{reset}{LINE_ENDING}",
                    dim = SetAttribute(Attribute::Dim),
                    name = group_name,
                    reset = SetAttribute(Attribute::Reset),
                )?;
                lines += rows(&["    ", group_name]);
            }
            DisplayRow::Item { item_index } => {
                let item = &items[*item_index];
                let is_selected = interactive.selected == item_ordinal;
                item_ordinal += 1;
                let is_in_group = item.group.is_some();

                let name = item.display_name.as_str();
                let name_width = name.chars().count();
                let prefix_width = if is_in_group { GROUP_PREFIX_WIDTH } else { ROOT_PREFIX_WIDTH };

                // Padding after name to align all commands at `command_col`.
                let name_padding = command_col - prefix_width - name_width - 1;
                let max_desc_chars = interactive.max_line_width.saturating_sub(command_col);

                let mut truncated = Str::default();
                let display_desc =
                    truncate_desc(item.description.as_str(), max_desc_chars, &mut truncated);

                let prefix = match (is_selected, is_in_group) {
                    (true, true) => "  \u{203a}   ",
                    (true, false) => "  \u{203a} ",
                    (false, true) => "      ",
                    (false, false) => "    ",
                };
                let details = vt_str::format!("{:>pad$} {display_desc}", "", pad = name_padding);
                let reset = SetAttribute(Attribute::Reset);
                let dark_grey = SetForegroundColor(Color::DarkGrey);
                if is_selected {
                    let blue = SetForegroundColor(Color::Blue);
                    let bold = SetAttribute(Attribute::Bold);
                    write!(
                        writer,
                        "{dark_grey}{prefix}{reset}{blue}{bold}{name}{reset}{dark_grey}{details}{reset}{LINE_ENDING}",
                    )?;
                } else {
                    write!(writer, "{prefix}{name}{dark_grey}{details}{reset}{LINE_ENDING}")?;
                }
                lines += rows(&[prefix, name, &details]);
            }
        }
    }

    // Footer: hidden items count
    if interactive.hidden_count > 0 {
        let footer = vt_str::format!("  (\u{2026}{} more)", interactive.hidden_count);
        write!(writer, "{footer}{LINE_ENDING}")?;
        lines += rows(&[&footer]);
    }

    // Empty state
    if !has_items {
        const HINT: &str = "  No matching tasks. Press Escape to clear search.";
        write!(writer, "{HINT}{LINE_ENDING}")?;
        lines += rows(&[HINT]);
    }

    writer.flush()?;
    Ok(lines)
}

/// Render flat non-interactive output (`\n` line endings, no prompt, no cursor,
/// no group headers, no truncation).
pub fn render_non_interactive_items(
    writer: &mut impl Write,
    items: &[SelectItem],
    display_rows: &[DisplayRow],
    header: Option<&str>,
) -> anyhow::Result<()> {
    // Header (e.g. error message)
    if let Some(header) = header {
        writeln!(writer, "{header}")?;
    }

    // When there are no matching items, this loop writes nothing so only the
    // header is printed — avoids showing a redundant "No matching tasks." line
    // after a "not found" header.
    for row in display_rows {
        if let DisplayRow::Item { item_index } = row {
            let item = &items[*item_index];
            writeln!(writer, "  {}: {}", item.display_name, item.description)?;
        }
    }

    writer.flush()?;
    Ok(())
}

fn render(
    stdout: &mut impl Write,
    state: &mut State<'_>,
    header: Option<&str>,
    prompt: &str,
) -> anyhow::Result<()> {
    // Move cursor up to clear previous render
    if state.rendered_lines > 0 {
        crossterm::execute!(
            stdout,
            cursor::MoveUp(state.rendered_lines),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown),
        )?;
    }

    // Query terminal width on each render to handle resize
    let max_line_width = terminal::size().map_or(80, |(w, _)| w as usize);

    let lines = render_interactive_items(
        stdout,
        state.items,
        &state.display_rows,
        header,
        &InteractiveRender {
            selected: state.selected,
            prompt,
            query: &state.query,
            visible_row_range: state.visible_display_rows(),
            hidden_count: state.hidden_item_count(),
            max_line_width,
        },
    )?;

    state.rendered_lines = u16::try_from(lines).unwrap_or(u16::MAX);
    Ok(())
}

pub fn run(
    params: &super::SelectParams<'_>,
    mut after_render: impl FnMut(&RenderState<'_>),
) -> anyhow::Result<super::SelectOutcome> {
    if params.items.is_empty() {
        anyhow::bail!("No tasks available");
    }

    let _guard = RawModeGuard::enable()?;
    // Hide cursor while the widget is active
    let mut out = stdout();
    crossterm::execute!(out, cursor::Hide)?;

    let mut state = State::new(params.items, params.query, params.page_size);

    // Initial render
    render(&mut out, &mut state, params.header, params.prompt)?;
    after_render(&RenderState { query: &state.query, selected_index: state.selected });

    loop {
        let ev = event::read()?;
        match ev {
            Event::Key(KeyEvent { code, modifiers, kind: KeyEventKind::Press, .. }) => match code {
                KeyCode::Esc => {
                    // Clear the search query and reset the filter
                    state.query.clear();
                    state.refilter();
                }
                KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
                    cleanup(&mut out, &state)?;
                    return Ok(super::SelectOutcome::Cancelled);
                }
                KeyCode::Enter => {
                    let Some(idx) = state.selected_item_index() else {
                        continue;
                    };
                    cleanup(&mut out, &state)?;
                    return Ok(super::SelectOutcome::Selected(idx));
                }
                KeyCode::Up => {
                    state.move_up();
                }
                KeyCode::Down => {
                    state.move_down();
                }
                KeyCode::Char(c) => {
                    state.query.push(c);
                    state.refilter();
                }
                KeyCode::Backspace => {
                    state.query.pop();
                    state.refilter();
                }
                _ => continue,
            },
            _ => continue,
        }

        render(&mut out, &mut state, params.header, params.prompt)?;
        after_render(&RenderState { query: &state.query, selected_index: state.selected });
    }
}

/// Clear the widget output and restore cursor.
fn cleanup(stdout: &mut impl Write, state: &State<'_>) -> anyhow::Result<()> {
    if state.rendered_lines > 0 {
        crossterm::execute!(
            stdout,
            cursor::MoveUp(state.rendered_lines),
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown),
        )?;
    }
    crossterm::execute!(stdout, cursor::Show)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    const TASK_PROMPT: &str = "Select a task (\u{2191}/\u{2193}, Enter to run, type to search):";

    use super::*;

    fn make_items(items: &[(&str, &str)]) -> Vec<SelectItem> {
        items
            .iter()
            .map(|(label, desc)| SelectItem {
                label: (*label).into(),
                display_name: (*label).into(),
                description: (*desc).into(),
                group: None,
            })
            .collect()
    }

    /// Create items with explicit groups: (label, `display_name`, description, group)
    fn make_grouped_items(items: &[(&str, &str, &str, Option<&str>)]) -> Vec<SelectItem> {
        items
            .iter()
            .map(|(label, display_name, desc, group)| SelectItem {
                label: (*label).into(),
                display_name: (*display_name).into(),
                description: (*desc).into(),
                group: group.map(Str::from),
            })
            .collect()
    }

    /// Strip ANSI escape sequences from output for easier assertions.
    #[expect(clippy::disallowed_types, reason = "test helper building arbitrary output string")]
    fn strip_ansi(s: &str) -> String {
        let mut result = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                // Skip until we hit a letter (end of escape sequence)
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                result.push(c);
            }
        }
        result
    }

    #[expect(clippy::disallowed_types, reason = "test helper building arbitrary output string")]
    fn render_non_interactive_to_string(
        items: &[SelectItem],
        query: Option<&str>,
        header: Option<&str>,
    ) -> String {
        let mut buf = Vec::new();
        crate::print_list(&mut buf, &crate::PrintListParams { items, query, header }).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[expect(clippy::disallowed_types, reason = "test helper building arbitrary output string")]
    fn render_interactive_to_string(
        items: &[SelectItem],
        query: &str,
        max_line_width: usize,
    ) -> String {
        let display_rows = build_display_rows(items, query);
        let len = display_rows.len();
        let mut buf = Vec::new();
        render_interactive_items(
            &mut buf,
            items,
            &display_rows,
            None,
            &InteractiveRender {
                selected: 0,
                prompt: TASK_PROMPT,
                query,
                visible_row_range: 0..len,
                hidden_count: 0,
                max_line_width,
            },
        )
        .unwrap();
        strip_ansi(&String::from_utf8(buf).unwrap())
    }

    #[test]
    fn wide_search_text_wraps_before_the_last_column() {
        assert_eq!(wrapped_rows(3, &["ab", "界XX"]), 3);
        assert_eq!(wrapped_rows(3, &["a", "\x1b[31m界\x1b[0m"]), 1);
    }

    #[test]
    fn counts_wrapped_prompt_rows_for_clearing() {
        let items = make_items(&[("test", "echo test")]);
        let display_rows = build_display_rows(&items, "test");
        for (columns, expected_rows) in [(40, 4), (54, 4), (55, 3), (80, 3)] {
            let rows = render_interactive_items(
                &mut std::io::sink(),
                &items,
                &display_rows,
                None,
                &InteractiveRender {
                    selected: 0,
                    prompt: TASK_PROMPT,
                    query: "test",
                    visible_row_range: 0..display_rows.len(),
                    hidden_count: 0,
                    max_line_width: columns,
                },
            )
            .unwrap();
            assert_eq!(rows, expected_rows, "terminal width: {columns}");
        }
    }

    #[test]
    fn truncates_long_description() {
        let items = make_items(&[("build", "a really long command that exceeds the width limit")]);
        // "  › build " (4 + 5 + 1 = 10) + desc (20) = 30
        let output = render_interactive_to_string(&items, "", 30);
        let line = output.lines().nth(2).unwrap();
        assert!(
            line.chars().count() <= 30,
            "line should be at most 30 chars, got {}: {line:?}",
            line.chars().count()
        );
        assert!(line.contains('\u{2026}'), "truncated line should contain ellipsis: {line:?}");
    }

    #[test]
    fn does_not_truncate_short_description() {
        let items = make_items(&[("build", "echo ok")]);
        let output = render_interactive_to_string(&items, "", 80);
        let line = output.lines().nth(2).unwrap();
        assert!(!line.contains('\u{2026}'), "short line should not be truncated: {line:?}");
        assert!(line.contains("echo ok"), "full description should appear: {line:?}");
    }

    #[test]
    fn non_interactive_does_not_truncate_long_description() {
        let long_desc = "x".repeat(500);
        let items = make_items(&[("build", &long_desc)]);
        let output = render_non_interactive_to_string(&items, None, None);
        let line = output.lines().next().unwrap();
        assert_eq!(line, vt_str::format!("  build: {long_desc}").as_str());
    }

    #[test]
    fn non_interactive_renders_flat_list_without_group_headers() {
        let items = make_grouped_items(&[
            ("app#build", "app#build", "echo build app", Some("app (packages/app)")),
            ("build", "build", "echo build lib", None),
        ]);
        let output = render_non_interactive_to_string(&items, None, None);
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines, vec!["  build: echo build lib", "  app#build: echo build app"]);
    }

    #[test]
    fn non_interactive_empty_match_prints_only_header() {
        let items = make_items(&[("build", "echo build")]);
        let output =
            render_non_interactive_to_string(&items, Some("zzz"), Some("Task \"zzz\" not found."));
        assert_eq!(output, "Task \"zzz\" not found.\n");
    }

    #[test]
    fn non_interactive_filtered_query_prints_header_and_matching_items() {
        let items = make_items(&[
            ("build", "echo build"),
            ("build:watch", "echo watch"),
            ("lint", "echo lint"),
        ]);
        let output = render_non_interactive_to_string(
            &items,
            Some("bld"),
            Some("Task \"bld\" not found. Did you mean:"),
        );
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(
            lines,
            vec![
                "Task \"bld\" not found. Did you mean:",
                "  build: echo build",
                "  build:watch: echo watch",
            ]
        );
    }

    #[test]
    fn each_line_fits_within_max_width() {
        let items = make_items(&[
            ("build", "tsc -p tsconfig.build.json && echo done"),
            ("lint", "oxlint --fix"),
            ("test", "vitest run --reporter=verbose --coverage"),
        ]);
        let max_width = 40;
        let output = render_interactive_to_string(&items, "", max_width);
        for line in output.lines().skip(2) {
            assert!(
                line.chars().count() <= max_width,
                "line exceeds max width {max_width}: ({}) {line:?}",
                line.chars().count()
            );
        }
    }

    #[test]
    fn truncation_preserves_label() {
        let items = make_items(&[("my-task", "very long description here")]);
        // prefix(4) + label(7) + sep(1) = 12 => max_desc = 20 - 12 = 8 chars
        let output = render_interactive_to_string(&items, "", 20);
        let line = output.lines().nth(2).unwrap();
        assert!(line.contains("my-task"), "label should always be preserved: {line:?}");
    }

    #[test]
    fn interactive_style_matches_vp_selector_marker_and_indent() {
        let items = make_items(&[("build", "echo build"), ("lint", "echo lint")]);
        let output = render_interactive_to_string(&items, "", 80);
        let mut lines = output.lines();
        let prompt = lines.next().unwrap();
        let spacer = lines.next().unwrap();
        let selected = lines.next().unwrap();
        let unselected = lines.next().unwrap();
        assert_eq!(prompt, "Select a task (\u{2191}/\u{2193}, Enter to run, type to search):");
        assert_eq!(spacer, "");
        assert_eq!(selected, "  \u{203a} build echo build");
        assert_eq!(unselected, "    lint  echo lint");
    }

    #[test]
    fn interactive_commands_are_aligned() {
        let items =
            make_items(&[("build", "echo build"), ("lint", "echo lint"), ("test", "vitest run")]);
        let output = render_interactive_to_string(&items, "", 80);
        let item_lines: Vec<&str> = output.lines().skip(2).collect();
        // max_name_width = 5 ("build")
        // prefix(4) + max_name(5) + padding + " " + desc
        assert_eq!(item_lines[0], "  \u{203a} build echo build");
        assert_eq!(item_lines[1], "    lint  echo lint");
        assert_eq!(item_lines[2], "    test  vitest run");
    }

    #[test]
    fn interactive_truncation_accounts_for_padding() {
        let items = make_items(&[
            ("build", "a really long command that exceeds the width limit"),
            ("lint", "short"),
        ]);
        // max_name_width = 5, prefix(4) + max_name(5) + sep(1) = 10
        // max_line_width = 30 => max_desc = 30 - 11 = 19 chars
        let output = render_interactive_to_string(&items, "", 30);
        for line in output.lines().skip(2) {
            assert!(
                line.chars().count() <= 30,
                "line exceeds 30 chars: ({}) {line:?}",
                line.chars().count()
            );
        }
        let build_line = output.lines().nth(2).unwrap();
        assert!(
            build_line.contains('\u{2026}'),
            "long description should be truncated: {build_line:?}"
        );
    }

    #[test]
    fn interactive_tree_view_with_groups() {
        let items = make_grouped_items(&[
            ("build", "build", "echo build app", None),
            ("lint", "lint", "echo lint app", None),
            ("lib#build", "build", "echo build lib", Some("lib (packages/lib)")),
            ("lib#lint", "lint", "echo lint lib", Some("lib (packages/lib)")),
        ]);
        let output = render_interactive_to_string(&items, "", 80);
        let item_lines: Vec<&str> = output.lines().skip(2).collect();
        // max_name=5, has_groups → max_prefix=6, command_col=12
        // Root items get extra padding to align with grouped items
        assert_eq!(item_lines[0], "  \u{203a} build   echo build app");
        assert_eq!(item_lines[1], "    lint    echo lint app");
        // Group header
        assert_eq!(item_lines[2], "    lib (packages/lib)");
        // Grouped items (indented by 2 more, less padding)
        assert_eq!(item_lines[3], "      build echo build lib");
        assert_eq!(item_lines[4], "      lint  echo lint lib");
    }

    #[test]
    fn interactive_tree_view_alignment_across_groups() {
        let items = make_grouped_items(&[
            ("build", "build", "echo build", None),
            ("typecheck", "typecheck", "echo tc", None),
            ("lib#build", "build", "echo build lib", Some("lib")),
        ]);
        let output = render_interactive_to_string(&items, "", 80);
        let item_lines: Vec<&str> = output.lines().skip(2).collect();
        // max_name=9, has_groups → max_prefix=6, command_col=16
        // All commands start at column 16 regardless of indent level
        assert_eq!(item_lines[0], "  \u{203a} build       echo build");
        assert_eq!(item_lines[1], "    typecheck   echo tc");
        assert_eq!(item_lines[2], "    lib");
        assert_eq!(item_lines[3], "      build     echo build lib");
    }

    #[test]
    fn interactive_tree_view_truncation_with_groups() {
        let items = make_grouped_items(&[
            ("build", "build", "a really long command that exceeds the limit", None),
            (
                "lib#build",
                "build",
                "another really long command that exceeds the limit",
                Some("lib"),
            ),
        ]);
        let output = render_interactive_to_string(&items, "", 30);
        for line in output.lines().skip(2) {
            if !line.is_empty() {
                assert!(
                    line.chars().count() <= 30,
                    "line exceeds 30 chars: ({}) {line:?}",
                    line.chars().count()
                );
            }
        }
    }

    #[test]
    fn display_rows_built_correctly() {
        let items = make_grouped_items(&[
            ("build", "build", "echo build", None),
            ("lib#build", "build", "echo build lib", Some("lib")),
            ("lib#lint", "lint", "echo lint lib", Some("lib")),
            ("app#build", "build", "echo build app", Some("app")),
        ]);
        let rows = build_display_rows(&items, "");
        assert_eq!(rows.len(), 6); // 4 items + 2 headers ("lib", "app")
        assert!(matches!(&rows[0], DisplayRow::Item { item_index: 0 }));
        assert!(matches!(&rows[1], DisplayRow::Header(h) if h.as_str() == "lib"));
        assert!(matches!(&rows[2], DisplayRow::Item { item_index: 1 }));
        assert!(matches!(&rows[3], DisplayRow::Item { item_index: 2 }));
        assert!(matches!(&rows[4], DisplayRow::Header(h) if h.as_str() == "app"));
        assert!(matches!(&rows[5], DisplayRow::Item { item_index: 3 }));
    }

    /// Mirrors the E2E scenario: items sorted alphabetically by package name
    /// (app before lib), with lib being the current package (group: None).
    /// Verifies that None-group items come first despite appearing later in input.
    #[test]
    fn display_rows_none_group_first_when_not_first_in_input() {
        let items = make_grouped_items(&[
            // app items first (alphabetically before lib)
            ("app#build", "app#build", "echo build app", Some("app (packages/app)")),
            ("app#lint", "app#lint", "echo lint app", Some("app (packages/app)")),
            // lib items (current package, group: None)
            ("build", "build", "echo build lib", None),
            ("lint", "lint", "echo lint lib", None),
            // root items
            ("root#check", "root#check", "echo check", Some("root (workspace root)")),
        ]);
        let rows = build_display_rows(&items, "");
        // None-group (lib) should come first, then app, then root
        assert!(
            matches!(&rows[0], DisplayRow::Item { item_index: 2 }),
            "first item should be lib build (idx 2)"
        );
        assert!(
            matches!(&rows[1], DisplayRow::Item { item_index: 3 }),
            "second item should be lib lint (idx 3)"
        );
        assert!(matches!(&rows[2], DisplayRow::Header(h) if h.as_str() == "app (packages/app)"));
        assert!(matches!(&rows[3], DisplayRow::Item { item_index: 0 }));
        assert!(matches!(&rows[4], DisplayRow::Item { item_index: 1 }));
        assert!(matches!(&rows[5], DisplayRow::Header(h) if h.as_str() == "root (workspace root)"));
        assert!(matches!(&rows[6], DisplayRow::Item { item_index: 4 }));
    }

    /// Straightforward reference for `group_filtered`: collect the groups in
    /// order of appearance, then scan every match once per group.
    fn group_filtered_by_scanning(items: &[SelectItem], filtered: &[usize]) -> Vec<usize> {
        let mut groups = vec![None];
        for &idx in filtered {
            let group = items[idx].group.as_deref();
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
        groups
            .iter()
            .flat_map(|&group| {
                filtered.iter().copied().filter(move |&idx| items[idx].group.as_deref() == group)
            })
            .collect()
    }

    #[test]
    fn group_filtered_orders_groups_by_best_match() {
        let items = make_grouped_items(&[
            ("a#build", "a#build", "", Some("a")),
            ("b#build", "b#build", "", Some("b")),
            ("build", "build", "", None),
            ("a#lint", "a#lint", "", Some("a")),
            ("b#lint", "b#lint", "", Some("b")),
            ("lint", "lint", "", None),
        ]);
        let group = |ranked: &[usize]| {
            let mut filtered = ranked.to_vec();
            group_filtered(&items, &mut filtered);
            filtered
        };
        // Interleaved groups; None appears last but is placed first.
        assert_eq!(group(&[4, 0, 1, 3, 5, 2]), [5, 2, 4, 1, 0, 3]);
        // No None among the matches.
        assert_eq!(group(&[3, 1, 0]), [3, 0, 1]);
        // Only None.
        assert_eq!(group(&[5, 2]), [5, 2]);
        assert_eq!(group(&[]), [] as [usize; 0]);
    }

    /// Every assignment of up to six items to four groups, matched in several orders.
    #[test]
    fn group_filtered_matches_scanning_every_group() {
        const GROUPS: [Option<&str>; 4] = [None, Some("a"), Some("b"), Some("")];
        for len in 0..=6 {
            for assignment in 0..GROUPS.len().pow(len) {
                let items: Vec<SelectItem> = (0..len)
                    .map(|i| SelectItem {
                        label: "task".into(),
                        display_name: "task".into(),
                        description: "".into(),
                        group: GROUPS[assignment / GROUPS.len().pow(i) % GROUPS.len()]
                            .map(Str::from),
                    })
                    .collect();
                let in_order: Vec<usize> = (0..items.len()).collect();
                let reversed: Vec<usize> = in_order.iter().rev().copied().collect();
                // Odd indices before even ones, without index 0.
                let shuffled: Vec<usize> =
                    (1..items.len()).step_by(2).chain((2..items.len()).step_by(2)).collect();
                for ranked in [in_order, reversed, shuffled] {
                    let mut grouped = ranked.clone();
                    group_filtered(&items, &mut grouped);
                    assert_eq!(
                        grouped,
                        group_filtered_by_scanning(&items, &ranked),
                        "ranked: {ranked:?}, groups: {:?}",
                        items.iter().map(|item| item.group.as_deref()).collect::<Vec<_>>()
                    );
                }
            }
        }
    }

    /// Enough items per group that an unstable sort would reorder them.
    #[test]
    fn group_filtered_keeps_fuzzy_order_within_large_groups() {
        const GROUPS: [Option<&str>; 4] = [Some("a"), Some("b"), None, Some("c")];
        let items: Vec<SelectItem> = (0..1000)
            .map(|i| SelectItem {
                label: "task".into(),
                display_name: "task".into(),
                description: "".into(),
                group: GROUPS[i % GROUPS.len()].map(Str::from),
            })
            .collect();
        // 7 and 1000 are coprime, so this visits every item once, out of order.
        let ranked: Vec<usize> = (0..items.len()).map(|i| (i * 7 + 3) % items.len()).collect();
        let mut grouped = ranked.clone();
        group_filtered(&items, &mut grouped);
        assert_eq!(grouped, group_filtered_by_scanning(&items, &ranked));
    }
}
