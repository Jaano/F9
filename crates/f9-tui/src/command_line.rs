//! Interactive panel `CommandLine` rendered above the `F1..F10` keybar, supporting
//! live text entry, filename insertion (`Ctrl+Enter`), `Tab` completion, and history recall.

use f9_contracts::{CellGrid, DEFAULT_PROMPT_FORMAT, PromptCell};

use crate::buffer::{Rect, char_display_width, fill_rect, put_str_clipped};
use crate::chrome::ThemePalette;
use crate::widgets::{char_to_byte_index, input_viewport, next_word_boundary, prev_word_boundary};

const MAX_UNDO_HISTORY: usize = 128;

/// Values the `$u`, `$n`, `$#`, `$p`, and `$w` prompt-format codes expand to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptIdentity {
    pub user: String,
    pub host: String,
    pub home: String,
    pub root: bool,
}

/// Expands `$` codes in `format` for the folder `dir`; unknown codes expand to nothing.
#[must_use]
pub fn expand_prompt_format(format: &str, dir: &str, identity: &PromptIdentity) -> String {
    let home_relative = || match dir.strip_prefix(identity.home.as_str()) {
        Some(rest) if !identity.home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => dir.to_owned(),
    };
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            out.push(ch);
            continue;
        }
        match chars.next().map(|code| code.to_ascii_lowercase()) {
            Some('p') => out.push_str(&home_relative()),
            Some('r') => out.push_str(dir),
            Some('w') => {
                let short = home_relative();
                let name = short.rsplit('/').find(|part| !part.is_empty());
                out.push_str(name.unwrap_or("/"));
            }
            Some('u') => out.push_str(&identity.user),
            Some('n') => out.push_str(&identity.host),
            Some('#') => out.push(if identity.root { '#' } else { '$' }),
            Some('g') => out.push('>'),
            Some('s') => out.push(' '),
            Some('$') => out.push('$'),
            _ => {}
        }
    }
    out
}

/// Stateful panel command line model supporting macOS selection, undo/redo, and word navigation.
#[derive(Debug, Clone, Default)]
pub struct CommandLineState {
    pub prompt_dir: String,
    pub input: String,
    pub cursor: usize,
    scroll_offset: usize,
    pub selection_anchor: Option<usize>,
    pub history: Vec<String>,
    history_cursor: Option<usize>,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
    shell_prompt: Option<Vec<PromptCell>>,
    prompt_format: String,
    prompt_identity: PromptIdentity,
    elevated: bool,
}

impl CommandLineState {
    #[must_use]
    pub fn new(prompt_dir: impl Into<String>) -> Self {
        Self {
            prompt_dir: prompt_dir.into(),
            input: String::new(),
            cursor: 0,
            scroll_offset: 0,
            selection_anchor: None,
            history: Vec::new(),
            history_cursor: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            shell_prompt: None,
            prompt_format: DEFAULT_PROMPT_FORMAT.to_owned(),
            prompt_identity: PromptIdentity::default(),
            elevated: false,
        }
    }

    /// Sets the format and identity of the prompt shown while the shell's prompt is unavailable.
    pub fn set_prompt_format(&mut self, format: &str, identity: PromptIdentity) {
        format.clone_into(&mut self.prompt_format);
        self.prompt_identity = identity;
    }

    pub fn set_prompt_dir(&mut self, dir: impl Into<String>) {
        self.prompt_dir = dir.into();
    }

    /// Marks the prompt while commands run as root, whatever the prompt itself shows.
    pub fn set_elevated(&mut self, elevated: bool) {
        self.elevated = elevated;
    }

    /// Shows the shell's own prompt in place of the formatted fallback; `None` restores the latter.
    /// Returns whether the prompt changed.
    pub fn set_shell_prompt(&mut self, prompt: Option<&[PromptCell]>) -> bool {
        if self.shell_prompt.as_deref() == prompt {
            return false;
        }
        self.shell_prompt = prompt.map(<[PromptCell]>::to_vec);
        true
    }

    fn fallback_prompt(&self, theme_name: &str) -> Vec<PromptCell> {
        let text = if self.prompt_dir.is_empty() {
            format!("f9 [{theme_name}] > ")
        } else {
            expand_prompt_format(&self.prompt_format, &self.prompt_dir, &self.prompt_identity)
        };
        text.chars()
            .map(|ch| PromptCell {
                ch,
                fg: None,
                bg: None,
                flags: 0,
            })
            .collect()
    }

    fn render_prompt(
        cells: &[PromptCell],
        grid: &mut CellGrid,
        rect: Rect,
        palette: &ThemePalette,
    ) -> u16 {
        let max_width = usize::from(rect.width / 2).max(16);
        let width = |cells: &[PromptCell]| -> usize {
            cells
                .iter()
                .map(|cell| usize::from(char_display_width(cell.ch)))
                .sum()
        };
        let mut start = 0;
        let mut x = rect.x;
        if width(cells) > max_width {
            while start < cells.len() && width(&cells[start..]) > max_width.saturating_sub(3) {
                start += 1;
            }
            x = put_str_clipped(
                grid,
                rect,
                x,
                rect.y,
                "...",
                palette.command_line.fg,
                palette.command_line.bg,
                0,
            );
        }
        let mut text = [0_u8; 4];
        for cell in &cells[start..] {
            x = put_str_clipped(
                grid,
                rect,
                x,
                rect.y,
                cell.ch.encode_utf8(&mut text),
                cell.fg.unwrap_or(palette.command_line.fg),
                cell.bg.unwrap_or(palette.command_line.bg),
                cell.flags,
            );
        }
        x
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.input.is_empty()
    }

    /// Returns the ordered `(start_char, end_char)` selection range if non-empty.
    #[must_use]
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        let len = self.input.chars().count();
        let a = anchor.min(len);
        let c = self.cursor.min(len);
        match a.cmp(&c) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some((a, c)),
            std::cmp::Ordering::Greater => Some((c, a)),
        }
    }

    /// Returns the currently selected substring, if any.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        let (lo, hi) = self.selection_range()?;
        let start = self.char_to_byte(lo);
        let end = self.char_to_byte(hi);
        self.input.get(start..end)
    }

    /// Returns the selected substring if active, or the full command line input otherwise (`Cmd+C`).
    #[must_use]
    pub fn copy_selection_or_all(&self) -> String {
        self.selected_text()
            .map_or_else(|| self.input.clone(), str::to_owned)
    }

    /// Selects the entire command line text (`Cmd+A`).
    pub fn select_all(&mut self) {
        let len = self.input.chars().count();
        if len == 0 {
            self.selection_anchor = None;
            self.cursor = 0;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = len;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    fn push_undo_snapshot(&mut self) {
        let snap = (self.input.clone(), self.cursor);
        if self.undo_stack.last() != Some(&snap) {
            self.undo_stack.push(snap);
            if self.undo_stack.len() > MAX_UNDO_HISTORY {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
    }

    fn delete_selection_internal(&mut self) -> bool {
        let Some((lo, hi)) = self.selection_range() else {
            self.selection_anchor = None;
            return false;
        };
        let start = self.char_to_byte(lo);
        let end = self.char_to_byte(hi);
        self.input.drain(start..end);
        self.cursor = lo;
        self.selection_anchor = None;
        self.history_cursor = None;
        true
    }

    /// Cuts the selected text (or entire command line if no selection is active) and returns it (`Cmd+X`).
    pub fn cut_selection_or_all(&mut self) -> Option<String> {
        if self.input.is_empty() {
            return None;
        }
        if let Some(selected) = self.selected_text().map(str::to_owned) {
            self.push_undo_snapshot();
            self.delete_selection_internal();
            return Some(selected);
        }
        self.push_undo_snapshot();
        let all = std::mem::take(&mut self.input);
        self.cursor = 0;
        self.selection_anchor = None;
        self.history_cursor = None;
        Some(all)
    }

    /// Reverts the last command line edit (`Cmd+Z`).
    pub fn undo(&mut self) -> bool {
        let Some((prev_input, prev_cur)) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push((self.input.clone(), self.cursor));
        self.input = prev_input;
        self.cursor = prev_cur.min(self.input.chars().count());
        self.selection_anchor = None;
        self.history_cursor = None;
        true
    }

    /// Re-applies an undone command line edit (`Cmd+Shift+Z`).
    pub fn redo(&mut self) -> bool {
        let Some((next_input, next_cur)) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push((self.input.clone(), self.cursor));
        self.input = next_input;
        self.cursor = next_cur.min(self.input.chars().count());
        self.selection_anchor = None;
        self.history_cursor = None;
        true
    }

    fn move_cursor_to(&mut self, target: usize, extend_selection: bool) {
        let len = self.input.chars().count();
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor.min(len));
            }
        } else {
            self.selection_anchor = None;
        }
        self.cursor = target.min(len);
        if self.selection_anchor == Some(self.cursor) {
            self.selection_anchor = None;
        }
    }

    pub fn set_input(&mut self, text: impl Into<String>) {
        self.push_undo_snapshot();
        self.input = text.into();
        self.cursor = self.input.chars().count();
        self.selection_anchor = None;
        self.history_cursor = None;
    }

    pub fn clear(&mut self) {
        if !self.input.is_empty() {
            self.push_undo_snapshot();
        }
        self.input.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.history_cursor = None;
    }

    pub fn insert_char(&mut self, ch: char) {
        self.push_undo_snapshot();
        let _ = self.delete_selection_internal();
        let byte_idx = self.char_to_byte(self.cursor);
        self.input.insert(byte_idx, ch);
        self.cursor += 1;
        self.history_cursor = None;
    }

    pub fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        let _ = self.delete_selection_internal();
        let byte_idx = self.char_to_byte(self.cursor);
        self.input.insert_str(byte_idx, s);
        self.cursor += s.chars().count();
        self.history_cursor = None;
    }

    /// Inserts a focused filename (shell-quoted if it contains spaces) at the cursor (`Ctrl+Enter`).
    pub fn insert_filename(&mut self, name: &str) {
        let quoted = if name.contains(' ') {
            format!("\"{name}\" ")
        } else {
            format!("{name} ")
        };
        self.insert_str(&quoted);
    }

    pub fn backspace(&mut self) -> bool {
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        if self.cursor == 0 {
            return false;
        }
        self.push_undo_snapshot();
        let end = self.char_to_byte(self.cursor);
        let start = self.char_to_byte(self.cursor - 1);
        self.input.drain(start..end);
        self.cursor -= 1;
        self.history_cursor = None;
        true
    }

    pub fn delete(&mut self) -> bool {
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        let len = self.input.chars().count();
        if self.cursor >= len {
            return false;
        }
        self.push_undo_snapshot();
        let start = self.char_to_byte(self.cursor);
        let end = self.char_to_byte(self.cursor + 1);
        self.input.drain(start..end);
        self.history_cursor = None;
        true
    }

    /// Deletes the word before the cursor (or active selection) (`Option+Backspace`).
    pub fn delete_word_left(&mut self) -> bool {
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        let target = prev_word_boundary(&self.input, self.cursor);
        if target >= self.cursor {
            return false;
        }
        self.push_undo_snapshot();
        let start = self.char_to_byte(target);
        let end = self.char_to_byte(self.cursor);
        self.input.drain(start..end);
        self.cursor = target;
        self.history_cursor = None;
        true
    }

    /// Deletes from the start of the command line to the cursor (or active selection) (`Cmd+Backspace`).
    pub fn delete_to_line_start(&mut self) -> bool {
        if self.selection_range().is_some() {
            self.push_undo_snapshot();
            return self.delete_selection_internal();
        }
        if self.cursor == 0 {
            return false;
        }
        self.push_undo_snapshot();
        let end = self.char_to_byte(self.cursor);
        self.input.drain(0..end);
        self.cursor = 0;
        self.history_cursor = None;
        true
    }

    pub fn move_left(&mut self) {
        if let Some((lo, _)) = self.selection_range() {
            self.move_cursor_to(lo, false);
        } else {
            self.move_cursor_to(self.cursor.saturating_sub(1), false);
        }
    }

    pub fn move_right(&mut self) {
        if let Some((_, hi)) = self.selection_range() {
            self.move_cursor_to(hi, false);
        } else {
            let len = self.input.chars().count();
            self.move_cursor_to((self.cursor + 1).min(len), false);
        }
    }

    pub fn move_left_selecting(&mut self) {
        self.move_cursor_to(self.cursor.saturating_sub(1), true);
    }

    pub fn move_right_selecting(&mut self) {
        let len = self.input.chars().count();
        self.move_cursor_to((self.cursor + 1).min(len), true);
    }

    pub fn move_home(&mut self) {
        self.move_cursor_to(0, false);
    }

    pub fn move_end(&mut self) {
        let len = self.input.chars().count();
        self.move_cursor_to(len, false);
    }

    pub fn move_line_start(&mut self, extend_selection: bool) {
        self.move_cursor_to(0, extend_selection);
    }

    pub fn move_line_end(&mut self, extend_selection: bool) {
        let len = self.input.chars().count();
        self.move_cursor_to(len, extend_selection);
    }

    pub fn move_word_left(&mut self, extend_selection: bool) {
        let target = prev_word_boundary(&self.input, self.cursor);
        self.move_cursor_to(target, extend_selection);
    }

    pub fn move_word_right(&mut self, extend_selection: bool) {
        let target = next_word_boundary(&self.input, self.cursor);
        self.move_cursor_to(target, extend_selection);
    }

    /// Recalls the previous command from history (`Ctrl+E`).
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        let next_idx = match self.history_cursor {
            None => 0,
            Some(i) => (i + 1).min(self.history.len() - 1),
        };
        self.history_cursor = Some(next_idx);
        self.input.clone_from(&self.history[next_idx]);
        self.cursor = self.input.chars().count();
        self.selection_anchor = None;
    }

    /// Recalls the next (newer) command from history (`Ctrl+X`).
    pub fn history_next(&mut self) {
        let Some(cur) = self.history_cursor else {
            return;
        };
        self.push_undo_snapshot();
        if cur == 0 {
            self.history_cursor = None;
            self.input.clear();
            self.cursor = 0;
        } else {
            let next_idx = cur - 1;
            self.history_cursor = Some(next_idx);
            self.input.clone_from(&self.history[next_idx]);
            self.cursor = self.input.chars().count();
        }
        self.selection_anchor = None;
    }

    /// Completes the trailing token against `candidates` (case-insensitive prefix match).
    pub fn complete(&mut self, candidates: &[String]) -> bool {
        let prefix_start = self
            .input
            .rfind(char::is_whitespace)
            .map_or(0, |idx| idx + 1);
        let token = &self.input[prefix_start..];
        if token.is_empty() {
            return false;
        }
        let lower_token = token.to_ascii_lowercase();
        let Some(hit) = candidates
            .iter()
            .find(|c| c.to_ascii_lowercase().starts_with(&lower_token))
        else {
            return false;
        };
        let replacement = if hit.contains(' ') {
            format!("\"{hit}\"")
        } else {
            hit.clone()
        };
        self.push_undo_snapshot();
        self.input.replace_range(prefix_start.., &replacement);
        self.cursor = self.input.chars().count();
        self.selection_anchor = None;
        true
    }

    /// Takes the non-empty trimmed command string, records it at the front of in-memory history,
    /// and clears the input buffer.
    pub fn take_submission(&mut self) -> Option<String> {
        let trimmed = self.input.trim().to_owned();
        self.clear();
        if trimmed.is_empty() {
            return None;
        }
        self.record_history(&trimmed);
        Some(trimmed)
    }

    /// Puts `command` at the front of the history; use it for commands typed in the terminal.
    pub fn record_history(&mut self, command: &str) {
        self.history.retain(|h| h != command);
        self.history.insert(0, command.to_owned());
        self.history.truncate(256);
    }

    /// Renders the shell or fallback prompt and the input; returns the insertion point.
    pub fn render(
        &mut self,
        grid: &mut CellGrid,
        row: u16,
        palette: &ThemePalette,
    ) -> Option<(u16, u16)> {
        let cols = grid.cols();
        let rect = Rect::new(0, row, cols, 1);
        fill_rect(
            grid,
            rect,
            ' ',
            palette.command_line.fg,
            palette.command_line.bg,
            0,
        );

        let mut prompt_rect = rect;
        if self.elevated {
            let end = put_str_clipped(
                grid,
                rect,
                rect.x,
                rect.y,
                "[root]",
                palette.command_line.bg,
                palette.command_line.fg,
                0,
            );
            prompt_rect.x = end.saturating_add(1);
            prompt_rect.width = rect.width.saturating_sub(prompt_rect.x - rect.x);
        }
        let input_x = match &self.shell_prompt {
            Some(cells) => Self::render_prompt(cells, grid, prompt_rect, palette),
            None => Self::render_prompt(
                &self.fallback_prompt(&palette.name),
                grid,
                prompt_rect,
                palette,
            ),
        };

        let input_width = cols.saturating_sub(input_x);
        if input_width == 0 {
            return None;
        }
        let selection = self.selection_range();
        let (visible, cursor_col) = input_viewport(
            &self.input,
            self.cursor,
            &mut self.scroll_offset,
            input_width,
        );
        if let Some((sel_lo, sel_hi)) = selection {
            let b0 = char_to_byte_index(visible, sel_lo.saturating_sub(self.scroll_offset));
            let b1 = char_to_byte_index(visible, sel_hi.saturating_sub(self.scroll_offset));
            let x1 = put_str_clipped(
                grid,
                rect,
                input_x,
                row,
                &visible[..b0],
                palette.command_line.fg,
                palette.command_line.bg,
                0,
            );
            let x2 = put_str_clipped(
                grid,
                rect,
                x1,
                row,
                &visible[b0..b1],
                palette.dialog_edit_selected.fg,
                palette.dialog_edit_selected.bg,
                0,
            );
            put_str_clipped(
                grid,
                rect,
                x2,
                row,
                &visible[b1..],
                palette.command_line.fg,
                palette.command_line.bg,
                0,
            );
        } else {
            put_str_clipped(
                grid,
                rect,
                input_x,
                row,
                visible,
                palette.command_line.fg,
                palette.command_line.bg,
                0,
            );
        }
        Some((input_x + cursor_col, row))
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map_or(self.input.len(), |(b, _)| b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_completes_recalls_history_and_inserts_filenames() {
        let mut cmd = CommandLineState::new("/Users/alice/Projects/f9");
        cmd.insert_str("edit Car");
        let candidates = vec!["Cargo.toml".to_owned(), "README.md".to_owned()];
        assert!(cmd.complete(&candidates));
        assert_eq!(cmd.input, "edit Cargo.toml");

        let submitted = cmd.take_submission().expect("submitted");
        assert_eq!(submitted, "edit Cargo.toml");
        assert!(cmd.is_empty());

        cmd.history_prev();
        assert_eq!(cmd.input, "edit Cargo.toml");
        cmd.history_next();
        assert!(cmd.is_empty());

        cmd.insert_filename("my file.txt");
        assert_eq!(cmd.input, "\"my file.txt\" ");

        let palette = ThemePalette::nu8_default();
        let mut grid = CellGrid::new(40, 2);
        let cell = |grid: &CellGrid, col: usize| grid.cells()[40 + col];
        let row_text = |grid: &CellGrid| -> String {
            (0..40)
                .map(|col| char::from_u32(cell(grid, col).codepoint).unwrap())
                .collect()
        };
        let identity = PromptIdentity {
            user: "me".to_owned(),
            host: "mac".to_owned(),
            home: "/Users/alice".to_owned(),
            root: false,
        };
        let expand = |format: &str, dir: &str, root: bool| {
            let identity = PromptIdentity {
                root,
                ..identity.clone()
            };
            expand_prompt_format(format, dir, &identity)
        };
        assert_eq!(
            expand("$p$# ", "/Users/alice/Projects/f9", false),
            "~/Projects/f9$ "
        );
        assert_eq!(expand("$r$G$x$$", "/Users/alicex", true), "/Users/alicex>$");
        assert_eq!(expand("$w $#$s", "/Users/alice", true), "~ # ");
        assert_eq!(expand("$w", "/", false), "/");
        cmd.set_prompt_format(f9_contracts::DEFAULT_PROMPT_FORMAT, identity.clone());
        cmd.render(&mut grid, 1, &palette);
        assert!(row_text(&grid).starts_with("me@mac f9 % \"my"));
        let green = f9_contracts::RgbColor::rgb(0, 200, 0);
        let prompt: Vec<PromptCell> = "me@mac f9 % "
            .chars()
            .map(|ch| PromptCell {
                ch,
                fg: (ch == 'm').then_some(green),
                bg: None,
                flags: 0,
            })
            .collect();
        assert!(cmd.set_shell_prompt(Some(&prompt)));
        assert!(!cmd.set_shell_prompt(Some(&prompt)));
        cmd.input.clear();
        cmd.cursor = 0;
        assert_eq!(cmd.render(&mut grid, 1, &palette), Some((12, 1)));
        assert_eq!(row_text(&grid).trim_end(), "me@mac f9 %");
        assert_eq!(cell(&grid, 0).fg, green);
        assert_eq!(cell(&grid, 1).fg, palette.command_line.fg);
        let long: Vec<PromptCell> = prompt.iter().cycle().take(30).copied().collect();
        cmd.set_shell_prompt(Some(&long));
        assert_eq!(cmd.render(&mut grid, 1, &palette), Some((20, 1)));
        assert!(row_text(&grid).starts_with("..."));
        assert!(cmd.set_shell_prompt(None));
        cmd.set_prompt_format("$r> ", identity);
        cmd.render(&mut grid, 1, &palette);
        assert!(row_text(&grid).starts_with("...ice/Projects/f9> "));
    }
}
