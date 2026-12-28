//! Shell detection, quoting, and the hooks and hidden lines F9 gives the shell.

use std::path::Path;

pub(crate) const MARKER_OSC: &str = "9977";

/// Shell dialect that selects quoting and the sourced command script syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
    Posix,
}

impl ShellKind {
    /// Detects the dialect from the executable name of `program`.
    #[must_use]
    pub fn detect(program: &str) -> Self {
        let name = Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(program)
            .trim_start_matches('-');
        match name {
            "zsh" => Self::Zsh,
            "bash" => Self::Bash,
            "fish" => Self::Fish,
            _ => Self::Posix,
        }
    }

    fn source_command(self) -> &'static str {
        if self == Self::Fish { "source" } else { "." }
    }

    fn quote(self, text: &str) -> String {
        let mut quoted = String::with_capacity(text.len() + 2);
        quoted.push('\'');
        for ch in text.chars() {
            match (self, ch) {
                (Self::Fish, '\\') => quoted.push_str("\\\\"),
                (Self::Fish, '\'') => quoted.push_str("\\'"),
                (_, '\'') => quoted.push_str("'\\''"),
                _ => quoted.push(ch),
            }
        }
        quoted.push('\'');
        quoted
    }
}

/// Resolved shell program and arguments for a terminal session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLaunch {
    pub program: String,
    pub args: Vec<String>,
}

impl ShellLaunch {
    /// Resolves `configured` (empty selects `$SHELL`, then `/bin/sh`) and its arguments.
    /// Known shells start as login shells unless `configured_args` is non-empty.
    #[must_use]
    pub fn resolve(configured: &str, configured_args: &[String]) -> Self {
        let program = Some(configured.trim())
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .or_else(|| std::env::var("SHELL").ok().filter(|path| !path.is_empty()))
            .unwrap_or_else(|| "/bin/sh".to_owned());
        let args = if configured_args.is_empty() {
            match ShellKind::detect(&program) {
                ShellKind::Posix => Vec::new(),
                _ => vec!["-l".to_owned()],
            }
        } else {
            configured_args.to_vec()
        };
        Self { program, args }
    }

    #[must_use]
    pub fn kind(&self) -> ShellKind {
        ShellKind::detect(&self.program)
    }
}

/// `exit f9` at the prompt asks F9 to quit; anything else still leaves the shell.
fn posix_exit(quit: &str) -> String {
    format!(
        "__f9_exit() {{\n__f9_e=$?\ncase \"$#:$1\" in\n\
         1:f9|1:F9) {quit} ;;\n\
         0:) \\exit \"$__f9_e\" ;;\n\
         *) \\exit \"$@\" ;;\n\
         esac\n}}\n\
         alias exit=__f9_exit\n"
    )
}

/// Hooks installed once per shell. They report the status and directory before every prompt,
/// so F9 knows when a command ends and the panels can follow `cd`, and catch `exit f9`.
/// `token` keeps printed text from asking F9 to quit.
pub(crate) fn integration_script(kind: ShellKind, token: &str) -> String {
    let report = format!("printf '\\033]{MARKER_OSC};prompt;%s;%s\\007'");
    let command = format!("printf '\\033]{MARKER_OSC};command;%s\\007'");
    let quit = format!("printf '\\033]{MARKER_OSC};quit;{token}\\007'");
    match kind {
        ShellKind::Zsh => format!(
            "__f9_prompt() {{ local s=$?; {report} $s \"$PWD\"; return $s; }}\n\
             precmd_functions=(__f9_prompt ${{precmd_functions:#__f9_prompt}})\n\
             setopt HIST_IGNORE_SPACE\n\
             __f9_command() {{ {command} \"$1\"; }}\n\
             preexec_functions=(${{preexec_functions:#__f9_command}} __f9_command)\n\
             {}",
            posix_exit(&quit)
        ),
        ShellKind::Bash => format!(
            "case \":$HISTCONTROL:\" in *:ignorespace:*|*:ignoreboth:*) ;; \
             *) HISTCONTROL=ignorespace${{HISTCONTROL:+:$HISTCONTROL}} ;; esac\n\
             __f9_last() {{ local h; h=$(HISTTIMEFORMAT= builtin history 1); \
             if [[ $h =~ ^\\ *([0-9]+)\\ +(.*)$ ]]; then \
             __f9_hn=${{BASH_REMATCH[1]}}; __f9_hc=${{BASH_REMATCH[2]}}; fi; }}\n\
             __f9_last\n\
             __f9_prompt() {{ local s=$? n=$__f9_hn; __f9_last; \
             [[ $__f9_hn != \"$n\" ]] && {command} \"$__f9_hc\"; \
             {report} $s \"$PWD\"; return $s; }}\n\
             case \"$PROMPT_COMMAND\" in *__f9_prompt*) ;; \
             *) PROMPT_COMMAND=\"__f9_prompt${{PROMPT_COMMAND:+\n$PROMPT_COMMAND}}\" ;; esac\n\
             {}",
            posix_exit(&quit)
        ),
        ShellKind::Fish => format!(
            "set -q __f9_hooked; or begin\n\
             set -g __f9_hooked\n\
             function __f9_prompt --on-event fish_prompt\n\
             set -l s $status\n{report} $s $PWD\nend\n\
             function __f9_command --on-event fish_preexec\n{command} \"$argv[1]\"\nend\n\
             functions -q exit; and functions -c exit __f9_user_exit\n\
             function exit\n\
             set -l s $status\n\
             if test (count $argv) = 1; and contains -- $argv[1] f9 F9\n{quit}\n\
             else if functions -q __f9_user_exit\n__f9_user_exit $argv\n\
             else if test (count $argv) = 0\nbuiltin exit $s\n\
             else\nbuiltin exit $argv\nend\nend\nend\n"
        ),
        // `sh` is usually bash in POSIX mode; other shells report from the prompt itself.
        ShellKind::Posix => format!(
            "__f9_prompt() {{ __f9_s=$?; {report} $__f9_s \"$PWD\"; return $__f9_s; }}\n\
             if [ -n \"$BASH_VERSION\" ]; then PROMPT_COMMAND=__f9_prompt\n\
             else case \"$PS1\" in *__f9_prompt*) ;; *) PS1='$(__f9_prompt)'\"$PS1\" ;; esac\n\
             fi\n\
             {}",
            posix_exit(&quit)
        ),
    }
}

/// Interactive line whose echo is hidden until the next prompt: optionally sources `setup`
/// and moves to `directory`. It first clears a stray line; the space keeps it out of history.
pub(crate) fn compose_hidden(
    kind: ShellKind,
    setup: Option<&Path>,
    directory: Option<&Path>,
) -> Option<String> {
    let setup = match setup {
        Some(path) => format!("{} {}; ", kind.source_command(), kind.quote(path.to_str()?)),
        None => String::new(),
    };
    let cd = match directory {
        Some(dir) => format!("cd -- {}; ", kind.quote(dir.to_str()?)),
        None => String::new(),
    };
    Some(format!("{CLEAR_LINE} {setup}{cd}"))
}

/// Ctrl+E, Ctrl+U: empties the line in line editors and in canonical mode alike.
pub(crate) const CLEAR_LINE: &str = "\u{5}\u{15}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_dialect_and_resolves_login_arguments() {
        assert_eq!(ShellKind::detect("/bin/zsh"), ShellKind::Zsh);
        assert_eq!(ShellKind::detect("-bash"), ShellKind::Bash);
        assert_eq!(ShellKind::detect("/opt/homebrew/bin/fish"), ShellKind::Fish);
        assert_eq!(ShellKind::detect("/bin/sh"), ShellKind::Posix);

        let launch = ShellLaunch::resolve("/bin/zsh", &[]);
        assert_eq!(launch.args, ["-l"]);
        assert_eq!(launch.kind(), ShellKind::Zsh);
        assert!(ShellLaunch::resolve("/bin/sh", &[]).args.is_empty());
        let custom = ShellLaunch::resolve("/bin/bash", &["--norc".to_owned()]);
        assert_eq!(custom.args, ["--norc"]);
        assert!(!ShellLaunch::resolve("", &[]).program.is_empty());
    }

    #[test]
    fn quotes_per_dialect() {
        assert_eq!(ShellKind::Bash.quote("a'b c"), "'a'\\''b c'");
        assert_eq!(ShellKind::Fish.quote("a'b\\c"), "'a\\'b\\\\c'");
    }
}
