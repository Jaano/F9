//! The panel shell: its session, what it asks of F9, and the root shell of elevation.

mod root_shell;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use f9_contracts::{KeyCode, Modifiers};
use f9_mod_terminal::{ShellLaunch, TerminalEvent, TerminalSession};
use f9_tui::{
    Button, Dialog, DialogKind, PanelSide, PromptIdentity, Rect, TerminalViewAction, WidgetId,
    WidgetKind,
};

use root_shell::start_root_shell;

use crate::context::Context;
use crate::events::Event;
use crate::host::{HostCall, PasteTarget};

const POST_COMMAND_HOOK: &str = "post-command.sh";
const RESPAWN_MIN_UPTIME: Duration = Duration::from_secs(1);

/// User, short host name, home folder, and root status for the fallback panel prompt.
pub(crate) fn prompt_identity() -> PromptIdentity {
    let mut host = [0_u8; 256];
    // SAFETY: `host` is writable for its full length, and `gethostname` NUL-terminates on success.
    let host = if unsafe { libc::gethostname(host.as_mut_ptr().cast(), host.len()) } == 0 {
        let end = host
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(host.len());
        let name = String::from_utf8_lossy(&host[..end]).into_owned();
        name.split('.').next().unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    PromptIdentity {
        user: std::env::var("USER").unwrap_or_default(),
        host,
        home: std::env::var("HOME").unwrap_or_default(),
        // SAFETY: `geteuid` has no preconditions or side effects.
        root: unsafe { libc::geteuid() } == 0,
    }
}

/// The panel shell session and the state that outlives a single command.
#[derive(Debug, Default)]
pub(crate) struct Terminal {
    session: Option<TerminalSession>,
    /// Panel side and folder a panel command started from, to follow the shell back.
    run_origin: Option<(PanelSide, PathBuf)>,
    /// The panels were showing when the running panel command started; they return when it ends.
    return_to_panels: bool,
    clipboard: TerminalClipboardGate,
    exit_tip_shown: bool,
}

/// Permission state for OSC 52 clipboard writes requested from inside the terminal.
#[derive(Debug, Default)]
struct TerminalClipboardGate {
    allowed_for_command: bool,
    queue: VecDeque<String>,
    prompting: Option<String>,
}

impl Terminal {
    /// Has a shell running, started in `folder` when there is none.
    pub(crate) fn ensure(&mut self, cx: &mut Context, folder: &Path) {
        if self
            .session
            .as_ref()
            .is_some_and(TerminalSession::has_exited)
        {
            if self
                .session
                .as_ref()
                .is_some_and(TerminalSession::is_elevated)
            {
                self.drop_elevation(cx);
            } else {
                self.restart_shell(cx, folder, None);
            }
        }
        if self.session.is_none() {
            let (cwd, launch) = shell_start(cx, folder);
            let (cols, rows) = cx.shell.terminal_size();
            let mut session = TerminalSession::spawn_shell(cols, rows, &cwd, &launch)
                .unwrap_or_else(|_| TerminalSession::headless(cols, rows));
            configure(&mut session, cx);
            self.session = Some(session);
        }
        self.sync_elevation(cx, folder);
    }

    /// Starts a new shell inside the existing terminal session after the previous one exited.
    fn restart_shell(&mut self, cx: &mut Context, folder: &Path, exit_code: Option<i32>) {
        let (cwd, launch) = shell_start(cx, folder);
        let Some(term) = self.session.as_mut() else {
            return;
        };
        let exited = exit_code.map(|code| format!("Shell exited with status {code}. "));
        let mut message = match term.respawn_shell(&cwd, &launch) {
            Ok(()) => format!(
                "{}Started a new shell in {}.",
                exited.unwrap_or_default(),
                cwd.display()
            ),
            Err(error) => format!(
                "{}Could not start a new shell: {error}",
                exited.unwrap_or_default()
            ),
        };
        if !self.exit_tip_shown {
            self.exit_tip_shown = true;
            message.push_str(" Type 'exit f9' to quit F9.");
        }
        term.write_notice(&message);
        cx.shell.set_status(message);
    }

    /// Takes the shell's output into the terminal view and acts on what it reports.
    pub(crate) fn poll(&mut self, cx: &mut Context, folder: &Path) {
        self.sync_elevation(cx, folder);
        let mut events = Vec::new();
        if let Some(term) = &mut self.session {
            term.poll_output();
            events = term.take_events();
            cx.shell.terminal_view_mut().program_running = term.program_running();
            let (cols, rows) = cx.shell.terminal_size();
            cx.shell.terminal_view_mut().resize(cols, rows);
            term.resize(cols, rows);
            let colors = cx.shell.palette().user_screen;
            term.set_default_colors(colors.fg, colors.bg);
            let meta = term.render_to_grid(&mut cx.shell.terminal_view_mut().grid);
            cx.shell.terminal_view_mut().title = if term.is_elevated() {
                format!("root: {}", meta.title)
            } else {
                meta.title
            };
            cx.shell.terminal_view_mut().cursor_col = meta.cursor_col;
            cx.shell.terminal_view_mut().cursor_row = meta.cursor_row;
            cx.shell.terminal_view_mut().cursor_visible = meta.cursor_visible;
            cx.shell.terminal_view_mut().cursor_shape = meta.cursor_shape;
            cx.shell.terminal_view_mut().alt_screen = meta.alt_screen;
            cx.shell.terminal_view_mut().bracketed_paste = meta.bracketed_paste;
        }
        for event in events {
            self.handle_event(cx, folder, event);
        }
    }

    /// Keeps the idle shell in the active local folder while the panels are visible and shows
    /// its prompt on the panel command line. `dir` is that folder, unless the active panel
    /// shows something else.
    pub(crate) fn sync_prompt(&mut self, cx: &mut Context, dir: Option<&Path>) {
        let elevated = self.is_elevated(cx);
        cx.shell.command_line_mut().set_elevated(elevated);
        let Some(term) = self.session.as_mut() else {
            cx.shell.set_command_dir(None);
            cx.shell.command_line_mut().set_shell_prompt(None);
            return;
        };
        if cx.shell.terminal_visible() {
            let _ = term.retry_follow();
        }
        // Commands typed over a virtual panel run in the shell's own folder, so its prompt stays.
        let prompt = if let Some(dir) = dir {
            if !cx.shell.terminal_visible() {
                let _ = term.auto_follow(dir);
            }
            cx.shell.set_command_dir(None);
            term.prompt_for(dir)
        } else {
            cx.shell
                .set_command_dir(term.cwd().map(|cwd| cwd.display().to_string()));
            term.current_prompt()
        };
        cx.shell.command_line_mut().set_shell_prompt(prompt);
    }

    fn handle_event(&mut self, cx: &mut Context, folder: &Path, event: TerminalEvent) {
        match event {
            TerminalEvent::QuitRequested => cx.emit(Event::QuitRequested),
            TerminalEvent::CommandFinished {
                command,
                exit_code,
                cwd,
                detached,
            } => {
                if self.is_elevated(cx) {
                    cx.sudo.keep_alive();
                }
                self.clipboard.allowed_for_command = false;
                if std::mem::take(&mut self.return_to_panels) {
                    if cx.shell.terminal_visible() {
                        cx.shell.set_terminal_visible(false);
                    } else {
                        cx.emit(Event::ForgetCoveredTerminal);
                    }
                }
                let origin = self.run_origin.take();
                if let (Some(cwd), Some((side, from))) = (&cwd, &origin) {
                    cx.emit(Event::CommandLeftShellIn {
                        side: *side,
                        from: from.clone(),
                        to: cwd.clone(),
                    });
                }
                let hook_dir = cwd.or_else(|| origin.map(|(_, dir)| dir));
                run_post_command_hook(cx, &command, exit_code, hook_dir.as_deref());
                if detached {
                    let title = if exit_code == 0 {
                        "F9: command finished"
                    } else {
                        "F9: command failed"
                    };
                    cx.queue_host_call(HostCall::Notify {
                        title: title.to_owned(),
                        body: format!("{command}\nExit status {exit_code}"),
                    });
                }
            }
            TerminalEvent::ShellExited { exit_code, uptime } => {
                self.clipboard.allowed_for_command = false;
                self.run_origin = None;
                self.return_to_panels = false;
                if self
                    .session
                    .as_ref()
                    .is_some_and(TerminalSession::is_elevated)
                {
                    self.drop_elevation(cx);
                    cx.shell
                        .set_status("Root shell ended; administrator elevation dropped");
                } else if uptime >= RESPAWN_MIN_UPTIME {
                    self.restart_shell(cx, folder, Some(exit_code));
                } else {
                    let message = format!(
                        "Shell exited with status {exit_code} right after starting. \
                         A new shell starts on the next command or keystroke."
                    );
                    if let Some(term) = self.session.as_mut() {
                        term.write_notice(&message);
                    }
                    cx.shell.set_status(message);
                }
            }
            TerminalEvent::DirectoryChanged(dir) => cx.emit(Event::ShellEnteredFolder(dir)),
            TerminalEvent::CommandEntered(command) => {
                if self.is_elevated(cx) {
                    cx.sudo.keep_alive();
                }
                cx.shell.command_line_mut().record_history(&command);
                cx.persist_command_history();
            }
            TerminalEvent::ClipboardWrite(text) => {
                if self.clipboard.allowed_for_command {
                    cx.set_clipboard_text(text);
                } else {
                    self.clipboard.queue.push_back(text);
                }
            }
        }
    }

    pub(crate) fn pump_clipboard(&mut self, cx: &mut Context) {
        let dialog_open = cx.shell.dialogs().is_open();
        let gate = &mut self.clipboard;
        if gate.prompting.is_some() {
            if dialog_open {
                return;
            }
            gate.prompting = None;
        }
        if dialog_open {
            return;
        }
        let Some(text) = gate.queue.pop_front() else {
            return;
        };
        let preview: String = text
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .take(56)
            .collect();
        let mut dialog =
            Dialog::new("Terminal Clipboard", 68, 9).with_kind(DialogKind::TerminalClipboard);
        dialog.add_widget(
            WidgetId("prompt"),
            Rect::new(1, 1, 64, 1),
            WidgetKind::Label(format!(
                "A program in the terminal wants to copy {} characters:",
                text.chars().count()
            )),
        );
        dialog.add_widget(
            WidgetId("preview"),
            Rect::new(1, 2, 64, 1),
            WidgetKind::Label(preview),
        );
        dialog.add_widget(
            WidgetId("once"),
            Rect::new(2, 5, 16, 1),
            WidgetKind::Button(Button::new("&Allow once").default_button()),
        );
        dialog.add_widget(
            WidgetId("command"),
            Rect::new(20, 5, 30, 1),
            WidgetKind::Button(Button::new("Allow until &command ends")),
        );
        dialog.add_widget(
            WidgetId("block"),
            Rect::new(52, 5, 12, 1),
            WidgetKind::Button(Button::new("&Block").cancel_button()),
        );
        gate.prompting = Some(text);
        cx.shell.dialogs_mut().push(dialog);
    }

    pub(crate) fn answer_clipboard(&mut self, cx: &mut Context, choice: &str) {
        let Some(text) = self.clipboard.prompting.take() else {
            return;
        };
        match choice {
            "once" => cx.set_clipboard_text(text),
            "command" => {
                cx.set_clipboard_text(text);
                self.clipboard.allowed_for_command = self
                    .session
                    .as_ref()
                    .is_some_and(TerminalSession::is_command_running);
            }
            _ => {}
        }
    }

    pub(crate) fn handle_action(
        &mut self,
        cx: &mut Context,
        folder: &Path,
        action: TerminalViewAction,
    ) {
        match action {
            TerminalViewAction::OpenTranscript { edit } => cx.emit(Event::OpenTranscript { edit }),
            TerminalViewAction::Scroll(rows) => {
                if let Some(term) = &mut self.session {
                    term.scroll_back(rows);
                }
            }
            TerminalViewAction::PasteClipboard => cx.request_paste(PasteTarget::Terminal),
            TerminalViewAction::SendKey { code, modifiers } => {
                self.ensure(cx, folder);
                if let Some(term) = &mut self.session {
                    let _ = term.send_key(code, modifiers);
                }
            }
            TerminalViewAction::SendText(text) => {
                self.ensure(cx, folder);
                if let Some(term) = &mut self.session {
                    let _ = term.send_text(&text);
                }
            }
            TerminalViewAction::PasteConfirmed(text) => {
                self.ensure(cx, folder);
                if let Some(term) = &mut self.session {
                    let _ = term.send_paste(&text);
                }
            }
            TerminalViewAction::Background => {
                let detached = self
                    .session
                    .as_mut()
                    .is_some_and(TerminalSession::detach_command);
                if detached {
                    cx.shell.set_terminal_visible(false);
                    cx.shell.set_status("Command continues in the background");
                } else if let Some(term) = &mut self.session {
                    let chord = Modifiers {
                        control: true,
                        option: true,
                        ..Modifiers::NONE
                    };
                    let _ = term.send_key(KeyCode::Char('z'), chord);
                }
            }
            TerminalViewAction::Terminate => {
                if let Some(term) = &mut self.session {
                    let _ = term.terminate_foreground();
                }
            }
            TerminalViewAction::TogglePanels
            | TerminalViewAction::OpenScreens
            | TerminalViewAction::OpenCommandHistory
            | TerminalViewAction::OpenFolderHistory
            | TerminalViewAction::AppCommand(_)
            | TerminalViewAction::None => {}
        }
    }

    /// Whether a command or program of the user's is running in the root shell.
    /// Whether the shell has something that waits on time rather than output.
    pub(crate) fn needs_poll(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(TerminalSession::needs_poll)
    }

    pub(crate) fn root_shell_holds_work(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|term| term.is_elevated() && term.holds_work())
    }

    /// Starts a root shell while elevation is on, and leaves it when elevation is off. Waits
    /// while the user's shell is busy.
    pub(crate) fn sync_elevation(&mut self, cx: &mut Context, folder: &Path) {
        let elevated = cx.sudo.is_active();
        let Some(term) = self.session.as_ref() else {
            return;
        };
        if elevated == term.is_elevated() {
            return;
        }
        if !elevated {
            self.leave_root_shell(cx);
            return;
        }
        if !term.has_shell() || term.holds_work() {
            return;
        }
        let Some(socket) = cx.sudo.socket_path().map(Path::to_path_buf) else {
            return;
        };
        let (folder, launch) = shell_start(cx, folder);
        let Some(term) = self.session.as_mut() else {
            return;
        };
        let folder = term.cwd().map_or(folder, Path::to_path_buf);
        match term.enter_elevated(&folder, &launch, |request| {
            start_root_shell(&socket, request)
        }) {
            Ok(()) => {
                term.write_notice(
                    "Administrator Elevation is on: this is a root shell. 'exit' ends it.",
                );
                self.forget_shell_commands();
            }
            Err(error) => {
                cx.sudo.shutdown();
                cx.shell.report_error(
                    "Error",
                    format!("Cannot start a root shell: {error}. Administrator elevation dropped."),
                );
            }
        }
    }

    fn leave_root_shell(&mut self, _cx: &mut Context) {
        let Some(term) = self.session.as_mut().filter(|term| term.is_elevated()) else {
            return;
        };
        term.leave_elevated();
        term.write_notice("Administrator Elevation is off: this is your shell again.");
        self.forget_shell_commands();
    }

    /// Drops what belonged to the command of the shell that left the screen.
    fn forget_shell_commands(&mut self) {
        self.run_origin = None;
        self.return_to_panels = false;
        self.clipboard.allowed_for_command = false;
    }

    /// Returns to the user's shell, then ends the elevated session.
    pub(crate) fn drop_elevation(&mut self, cx: &mut Context) {
        self.leave_root_shell(cx);
        cx.sudo.shutdown();
    }

    /// Whether commands run as root.
    pub(crate) fn is_elevated(&self, cx: &Context) -> bool {
        self.session
            .as_ref()
            .map_or_else(|| cx.sudo.is_active(), TerminalSession::is_elevated)
    }

    pub(crate) fn apply_settings(&mut self, cx: &Context) {
        if let Some(term) = &mut self.session {
            configure(term, cx);
        }
    }

    /// Returns whether there is a shell to tell.
    pub(crate) fn resize(&mut self, cx: &Context) -> bool {
        let Some(term) = self.session.as_mut() else {
            return false;
        };
        let (cols, rows) = cx.shell.terminal_size();
        term.resize(cols, rows);
        true
    }

    pub(crate) fn follow(&mut self, dir: &Path) {
        if let Some(term) = &mut self.session {
            let _ = term.follow_dir(dir);
        }
    }

    /// Ends the command or program in the foreground.
    pub(crate) fn terminate_foreground(&mut self) {
        if let Some(term) = &mut self.session {
            let _ = term.terminate_foreground();
        }
    }

    /// Runs `command` from the panel folder `origin`, which it follows back from.
    pub(crate) fn run_command(
        &mut self,
        cx: &mut Context,
        folder: &Path,
        origin: Option<(PanelSide, PathBuf)>,
        command: &str,
    ) {
        self.ensure(cx, folder);
        // While elevation is on, nothing runs in the user's shell.
        let elevating = cx.sudo.is_active();
        let dir = origin.as_ref().map(|(_, dir)| dir.as_path());
        let accepted = self.session.as_mut().is_some_and(|term| {
            !(elevating && term.has_shell() && !term.is_elevated())
                && term.run_command(dir, command).unwrap_or(false)
        });
        if accepted {
            self.run_origin = origin;
            self.return_to_panels = !cx.shell.terminal_visible();
        } else {
            cx.shell
                .report_error("Error", "Terminal is busy or unavailable");
        }
        cx.shell.set_terminal_visible(true);
    }

    /// Everything the shell has printed, or `None` without a shell.
    pub(crate) fn transcript(&mut self) -> Option<String> {
        let term = self.session.as_mut()?;
        term.poll_output();
        Some(term.transcript())
    }
}

/// The folder and command a new shell starts with.
fn shell_start(cx: &Context, folder: &Path) -> (PathBuf, ShellLaunch) {
    let cwd = if folder.is_dir() {
        folder.to_path_buf()
    } else {
        std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
    };
    let launch = ShellLaunch::resolve(
        &cx.settings.terminal.shell_path,
        &cx.settings.terminal.shell_args,
    );
    (cwd, launch)
}

fn configure(session: &mut TerminalSession, cx: &Context) {
    let settings = &cx.settings.terminal;
    session.set_scrollback_limit(settings.scrollback_lines);
    session.set_command_separator(settings.command_separator);
    session.set_option_as_meta(settings.alt_as_meta);
    session.set_bracketed_pastes(settings.bracketed_paste);
}

fn run_post_command_hook(cx: &Context, command: &str, exit_code: i32, dir: Option<&Path>) {
    let hook = cx.config_store.paths().config_dir.join(POST_COMMAND_HOOK);
    if !hook.is_file() {
        return;
    }
    let mut process = Command::new(hook);
    process
        .arg(command)
        .arg(exit_code.to_string())
        .env("F9_COMMAND", command)
        .env("F9_EXIT_STATUS", exit_code.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = dir.filter(|dir| dir.is_dir()) {
        process.current_dir(dir);
    }
    if let Ok(mut child) = process.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

#[cfg(test)]
impl Terminal {
    pub(crate) const fn session(&self) -> Option<&TerminalSession> {
        self.session.as_ref()
    }

    pub(crate) const fn session_mut(&mut self) -> Option<&mut TerminalSession> {
        self.session.as_mut()
    }

    pub(crate) fn set_session(&mut self, session: TerminalSession) {
        self.session = Some(session);
    }

    pub(crate) fn clipboard_queue_is_empty(&self) -> bool {
        self.clipboard.queue.is_empty() && self.clipboard.prompting.is_none()
    }
}
