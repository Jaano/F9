//! CLI argument parser supporting `-e` (Editor), `-v` (Viewer), `-d` (Diff),
//! pipe-command stdin modes (`-`), `-u <profile>`, and `f9edit` symlink invocation.

use std::path::{Path, PathBuf};

/// Resolved initial workspace launch mode for an F9 process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    Panels {
        left_dir: Option<PathBuf>,
        right_dir: Option<PathBuf>,
    },
    Viewer {
        path: PathBuf,
    },
    Editor {
        path: PathBuf,
        line: Option<usize>,
    },
    Diff {
        left: PathBuf,
        right: PathBuf,
    },
    PipeViewer,
    PipeEditor,
}

/// Parsed command-line options for F9 / `f9edit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    pub mode: LaunchMode,
    pub profile_override: Option<String>,
    pub invoked_as_f9edit: bool,
}

impl CliOptions {
    /// Parses `argv` (including `argv[0]`) and a `stdin_is_piped` hint.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn parse<S: AsRef<str>>(argv: &[S], stdin_is_piped: bool) -> Self {
        let invoked_as_f9edit = argv
            .first()
            .and_then(|s| Path::new(s.as_ref()).file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("f9edit"));

        let mut profile_override: Option<String> = None;
        let mut edit_target: Option<String> = None;
        let mut view_target: Option<String> = None;
        let mut diff_targets: Option<(String, String)> = None;
        let mut explicit_line: Option<usize> = None;
        let mut force_stdin = false;
        let mut positionals: Vec<String> = Vec::new();

        let tail_args: Vec<&str> = argv.iter().skip(1).map(AsRef::as_ref).collect();
        let mut i = 0;
        while i < tail_args.len() {
            let arg = tail_args[i];
            match arg {
                "-u" | "--profile" if i + 1 < tail_args.len() => {
                    profile_override = Some(tail_args[i + 1].to_owned());
                    i += 2;
                }
                "-e" | "--edit" if i + 1 < tail_args.len() => {
                    let next = tail_args[i + 1];
                    if let Some(line_str) = next.strip_prefix('+') {
                        explicit_line = line_str.parse::<usize>().ok();
                        if i + 2 < tail_args.len() {
                            edit_target = Some(tail_args[i + 2].to_owned());
                            i += 3;
                            continue;
                        }
                    }
                    edit_target = Some(next.to_owned());
                    i += 2;
                }
                "-v" | "--view" if i + 1 < tail_args.len() => {
                    view_target = Some(tail_args[i + 1].to_owned());
                    i += 2;
                }
                "-d" | "--diff" if i + 2 < tail_args.len() => {
                    diff_targets = Some((tail_args[i + 1].to_owned(), tail_args[i + 2].to_owned()));
                    i += 3;
                }
                "-" => {
                    force_stdin = true;
                    i += 1;
                }
                _ if arg.starts_with('+') && arg[1..].chars().all(|c| c.is_ascii_digit()) => {
                    explicit_line = arg[1..].parse::<usize>().ok();
                    i += 1;
                }
                _ if arg.starts_with("--") => {
                    // Ignore shell/benchmark flags handled by Swift AppMain.
                    i += 1;
                }
                _ => {
                    positionals.push(arg.to_owned());
                    i += 1;
                }
            }
        }

        let mode = if let Some((l, r)) = diff_targets {
            LaunchMode::Diff {
                left: PathBuf::from(l),
                right: PathBuf::from(r),
            }
        } else if let Some(target) = edit_target {
            if target == "-" {
                LaunchMode::PipeEditor
            } else {
                let (path, inline_line) = split_path_and_line(&target);
                LaunchMode::Editor {
                    path,
                    line: explicit_line.or(inline_line),
                }
            }
        } else if let Some(target) = view_target {
            if target == "-" {
                LaunchMode::PipeViewer
            } else {
                LaunchMode::Viewer {
                    path: PathBuf::from(target),
                }
            }
        } else if invoked_as_f9edit {
            if force_stdin || (positionals.is_empty() && stdin_is_piped) {
                LaunchMode::PipeEditor
            } else if let Some(first) = positionals.first() {
                let (path, inline_line) = split_path_and_line(first);
                LaunchMode::Editor {
                    path,
                    line: explicit_line.or(inline_line),
                }
            } else {
                LaunchMode::PipeEditor
            }
        } else if force_stdin || (positionals.is_empty() && stdin_is_piped) {
            LaunchMode::PipeViewer
        } else {
            LaunchMode::Panels {
                left_dir: positionals.first().map(PathBuf::from),
                right_dir: positionals.get(1).map(PathBuf::from),
            }
        };

        Self {
            mode,
            profile_override,
            invoked_as_f9edit,
        }
    }
}

fn split_path_and_line(raw: &str) -> (PathBuf, Option<usize>) {
    if let Some((prefix, suffix)) = raw.rsplit_once(':') {
        if !prefix.is_empty() && !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(line) = suffix.parse::<usize>() {
                return (PathBuf::from(prefix), Some(line));
            }
        }
    }
    (PathBuf::from(raw), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_editor_viewer_diff_pipe_and_f9edit_invocations() {
        let ed = CliOptions::parse(&["f9", "-e", "+42", "src/main.rs"], false);
        assert_eq!(
            ed.mode,
            LaunchMode::Editor {
                path: PathBuf::from("src/main.rs"),
                line: Some(42),
            }
        );

        let f9edit = CliOptions::parse(
            &["/Applications/f9.app/Contents/MacOS/f9edit", "foo.rs:17"],
            false,
        );
        assert!(f9edit.invoked_as_f9edit);
        assert_eq!(
            f9edit.mode,
            LaunchMode::Editor {
                path: PathBuf::from("foo.rs"),
                line: Some(17),
            }
        );

        let vw = CliOptions::parse(&["f9", "-v", "README.md", "-u", "work"], false);
        assert_eq!(vw.profile_override.as_deref(), Some("work"));
        assert_eq!(
            vw.mode,
            LaunchMode::Viewer {
                path: PathBuf::from("README.md"),
            }
        );

        let diff = CliOptions::parse(&["f9", "-d", "a.rs", "b.rs"], false);
        assert_eq!(
            diff.mode,
            LaunchMode::Diff {
                left: PathBuf::from("a.rs"),
                right: PathBuf::from("b.rs"),
            }
        );

        let piped = CliOptions::parse(&["f9"], true);
        assert_eq!(piped.mode, LaunchMode::PipeViewer);

        let piped_edit = CliOptions::parse(&["f9edit", "-"], false);
        assert_eq!(piped_edit.mode, LaunchMode::PipeEditor);

        let panels = CliOptions::parse(&["f9", "/tmp/a", "/tmp/b"], false);
        assert_eq!(
            panels.mode,
            LaunchMode::Panels {
                left_dir: Some(PathBuf::from("/tmp/a")),
                right_dir: Some(PathBuf::from("/tmp/b")),
            }
        );
    }
}
