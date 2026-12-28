//! Live PTY + `alacritty_terminal` VT/ANSI/Kitty session isolated from F9 themes and PUA glyphs.

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Point};
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode, point_to_viewport};
use alacritty_terminal::vte::ansi::{
    Color as AnsiColor, CursorShape, CursorStyle, Handler, Mode, NamedColor, PrivateMode,
    Processor, Rgb as AnsiRgb,
};
use f9_contracts::wake::wake;
use f9_contracts::{
    CellGrid, CustomGlyph, InputCursorShape, KeyCode, Modifiers, PromptCell, RgbColor, TextCell,
    cell_flags,
};
use portable_pty::{CommandBuilder, MasterPty, PtyPair, PtySize, native_pty_system};

use crate::keys::{encode_key_for_pty, format_paste_bytes, without_meta};
use crate::markers::{Marker, MarkerScanner, Segment};
use crate::shell::{
    CLEAR_LINE, MARKER_OSC, ShellKind, ShellLaunch, compose_hidden, integration_script,
};

const DEFAULT_FG: RgbColor = RgbColor::rgb(0xE6, 0xE6, 0xE6);
const DEFAULT_BG: RgbColor = RgbColor::rgb(0x10, 0x12, 0x16);
const READY_QUIET: Duration = Duration::from_millis(150);
const READY_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a shell that has reported no prompt yet may take to run the line that installs the
/// hooks. A line typed during a slow start waits in the terminal, so typing it again would show
/// every copy.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const BUSY_GRACE: Duration = Duration::from_millis(400);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_DRAIN: Duration = Duration::from_millis(300);
const MODE_RESET: &str =
    "\x1b[?1049l\x1b[?2004l\x1b[?1l\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[0m";
const INTERRUPT_QUIET: Duration = Duration::from_millis(750);
const PROMPT_QUIET: Duration = Duration::from_millis(60);
/// How long after input or output the quiet periods above can still run out.
const SETTLE: Duration = Duration::from_secs(1);
const MAX_CLIPBOARD_BYTES: usize = 1 << 20;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Shell-integration notification produced while polling PTY output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// `cwd` is set only for a successful foreground command.
    CommandFinished {
        command: String,
        exit_code: i32,
        cwd: Option<PathBuf>,
        detached: bool,
    },
    /// OSC 52 clipboard write requested by the shell or a program inside it.
    ClipboardWrite(String),
    /// The shell process ended; `uptime` is how long it ran.
    ShellExited { exit_code: i32, uptime: Duration },
    /// A command typed in the terminal moved the shell to this directory.
    DirectoryChanged(PathBuf),
    /// A command typed at the shell prompt, for the command history.
    CommandEntered(String),
    /// `exit f9` was run at the shell prompt.
    QuitRequested,
}

#[derive(Debug)]
struct ShellPrompt {
    cells: Vec<PromptCell>,
    cwd: Option<PathBuf>,
}

#[derive(Debug)]
struct RunState {
    command: String,
    directory: Option<PathBuf>,
    detached: bool,
    /// The command line has been sent to the shell.
    typed: bool,
    queued_at: Instant,
}

/// Metadata snapshot produced alongside rendering a terminal frame into [`CellGrid`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalFrameMeta {
    pub title: String,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    /// Shape a program asked for (DECSCUSR); `None` leaves the user's caret setting.
    pub cursor_shape: Option<InputCursorShape>,
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub app_cursor: bool,
}

/// No escape sequence can select a hollow block, so it marks the default cursor style.
const DEFAULT_CURSOR_SHAPE: CursorShape = CursorShape::HollowBlock;

fn term_config(scrolling_history: usize) -> TermConfig {
    TermConfig {
        scrolling_history,
        default_cursor_style: CursorStyle {
            shape: DEFAULT_CURSOR_SHAPE,
            blinking: false,
        },
        ..TermConfig::default()
    }
}

#[derive(Debug, Clone, Copy)]
struct GridDimensions {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug, Clone)]
struct TerminalEventSink {
    title: Arc<Mutex<String>>,
    pending_pty_writes: Arc<Mutex<Vec<String>>>,
    grid_size: Arc<Mutex<(u16, u16)>>,
    clipboard_writes: Arc<Mutex<Vec<String>>>,
    default_fg: RgbColor,
    default_bg: RgbColor,
}

impl TerminalEventSink {
    fn new(
        initial_title: &str,
        cols: u16,
        rows: u16,
        fg_color: RgbColor,
        bg_color: RgbColor,
    ) -> Self {
        Self {
            title: Arc::new(Mutex::new(initial_title.to_owned())),
            pending_pty_writes: Arc::new(Mutex::new(Vec::new())),
            grid_size: Arc::new(Mutex::new((cols, rows))),
            clipboard_writes: Arc::new(Mutex::new(Vec::new())),
            default_fg: fg_color,
            default_bg: bg_color,
        }
    }

    fn title(&self) -> String {
        self.title
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn set_grid_size(&self, cols: u16, rows: u16) {
        if let Ok(mut guard) = self.grid_size.lock() {
            *guard = (cols, rows);
        }
    }

    fn take_pty_writes(&self) -> Vec<String> {
        self.pending_pty_writes
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    fn take_clipboard_writes(&self) -> Vec<String> {
        self.clipboard_writes
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    fn push_pty_write(&self, text: String) {
        if !text.is_empty() {
            if let Ok(mut guard) = self.pending_pty_writes.lock() {
                guard.push(text);
            }
        }
    }

    fn color_for_index(&self, index: usize) -> AnsiRgb {
        let rgb = if index == NamedColor::Foreground as usize
            || index == NamedColor::BrightForeground as usize
        {
            self.default_fg
        } else if index == NamedColor::Background as usize {
            self.default_bg
        } else if index == NamedColor::Cursor as usize {
            self.default_fg
        } else if let Ok(idx) = u8::try_from(index) {
            xterm_256_color(idx)
        } else {
            self.default_fg
        };
        AnsiRgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        }
    }
}

/// Answers terminal queries in hidden output, which shells such as fish block on, and
/// drops everything else.
struct QueryResponder<'a>(&'a mut Term<TerminalEventSink>);

impl Handler for QueryResponder<'_> {
    fn identify_terminal(&mut self, intermediate: Option<char>) {
        self.0.identify_terminal(intermediate);
    }

    fn device_status(&mut self, kind: usize) {
        self.0.device_status(kind);
    }

    fn report_mode(&mut self, mode: Mode) {
        self.0.report_mode(mode);
    }

    fn report_private_mode(&mut self, mode: PrivateMode) {
        self.0.report_private_mode(mode);
    }

    fn report_keyboard_mode(&mut self) {
        self.0.report_keyboard_mode();
    }

    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        self.0.dynamic_color_sequence(prefix, index, terminator);
    }

    fn text_area_size_pixels(&mut self) {
        self.0.text_area_size_pixels();
    }

    fn text_area_size_chars(&mut self) {
        self.0.text_area_size_chars();
    }
}

impl EventListener for TerminalEventSink {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(new_title) => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = new_title;
                }
            }
            Event::ResetTitle => {
                if let Ok(mut guard) = self.title.lock() {
                    "Terminal".clone_into(&mut guard);
                }
            }
            Event::PtyWrite(text) => {
                self.push_pty_write(text);
            }
            Event::ClipboardStore(_, text) => {
                if text.len() <= MAX_CLIPBOARD_BYTES {
                    if let Ok(mut guard) = self.clipboard_writes.lock() {
                        guard.push(text);
                    }
                }
            }
            Event::ColorRequest(index, formatter) => {
                let rgb = self.color_for_index(index);
                self.push_pty_write(formatter(rgb));
            }
            Event::TextAreaSizeRequest(formatter) => {
                let (cols, rows) = self.grid_size.lock().map_or((80, 24), |g| *g);
                let size = WindowSize {
                    num_lines: rows,
                    num_cols: cols,
                    cell_width: 9,
                    cell_height: 18,
                };
                self.push_pty_write(formatter(size));
            }
            _ => {}
        }
    }
}

/// A shell that F9 did not fork itself, such as a root shell.
pub trait ShellProcess: Send {
    fn process_id(&self) -> u32;
    /// The exit status, once the process has ended.
    fn exit_status(&mut self) -> Option<i32>;
    /// Ends the shell; it has exited when this returns.
    fn end(&mut self);
    /// Asks a process group of the shell to terminate; returns whether it was told to.
    fn terminate_group(&self, group: i32) -> bool;
}

/// What it takes to start a root shell on a terminal the session holds.
#[derive(Debug, Clone)]
pub struct ElevatedShellRequest {
    pub tty: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// The prompt hooks, to be written where only the shell's user can change them.
    pub hooks: String,
}

/// A started root shell and the file its prompt hooks were written to.
pub struct ElevatedShell {
    pub process: Box<dyn ShellProcess>,
    pub hooks: PathBuf,
}

impl fmt::Debug for ElevatedShell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ElevatedShell")
            .field("pid", &self.process.process_id())
            .field("hooks", &self.hooks)
            .finish()
    }
}

enum ShellChild {
    Forked(Box<dyn portable_pty::Child + Send + Sync>),
    Elevated(Box<dyn ShellProcess>),
}

impl ShellChild {
    fn process_id(&self) -> Option<u32> {
        match self {
            Self::Forked(child) => child.process_id(),
            Self::Elevated(shell) => Some(shell.process_id()),
        }
    }

    fn exit_status(&mut self) -> Option<i32> {
        match self {
            Self::Forked(child) => child
                .try_wait()
                .ok()
                .flatten()
                .map(|status| i32::try_from(status.exit_code()).unwrap_or(i32::MAX)),
            Self::Elevated(shell) => shell.exit_status(),
        }
    }

    fn end(&mut self) {
        match self {
            Self::Forked(child) => {
                let _ = child.kill();
            }
            Self::Elevated(shell) => shell.end(),
        }
    }
}

struct PtyProcess {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: ShellChild,
    rx: mpsc::Receiver<Vec<u8>>,
}

/// The user's shell while a root shell has the screen.
/// Whether the shell has reported a prompt, which shows that its hooks work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Startup {
    Pending,
    Done,
}

struct ParkedShell {
    pty: PtyProcess,
    kind: ShellKind,
    integrated: bool,
    synced_cwd: Option<PathBuf>,
    line_dirty: bool,
    used: bool,
    startup: Startup,
}

/// Embedded terminal session combining `alacritty_terminal` and `portable-pty`.
///
/// Strictly isolated from F9 UI themes: renders with standard ANSI 16/256/24-bit colors
/// and scrubs `U+E000..=U+E0FF` theme PUA codepoints before writing into `CellGrid`.
#[allow(clippy::struct_excessive_bools)]
pub struct TerminalSession {
    cols: u16,
    rows: u16,
    term: Term<TerminalEventSink>,
    processor: Processor,
    hidden_processor: Processor,
    events: TerminalEventSink,
    pty: Option<PtyProcess>,
    default_fg: RgbColor,
    default_bg: RgbColor,
    synced_cwd: Option<PathBuf>,
    kind: ShellKind,
    scanner: MarkerScanner,
    run: Option<RunState>,
    suppress_output: bool,
    notices: VecDeque<TerminalEvent>,
    line_dirty: bool,
    separator: bool,
    option_as_meta: bool,
    bracketed_pastes: bool,
    saw_output: bool,
    last_output: Instant,
    last_input: Instant,
    spawned_at: Instant,
    session_id: u64,
    /// Proves that a quit request comes from the hooks F9 installed.
    token: String,
    busy_since: Option<Instant>,
    exited: bool,
    child_exit_seen: Option<Instant>,
    hidden_since: Option<Instant>,
    integrated: bool,
    failed_follow: Option<PathBuf>,
    /// Folder a move was asked for while the shell couldn't take a hidden line.
    pending_follow: Option<PathBuf>,
    prompt_lines: Option<usize>,
    prompt_dirty: bool,
    prompt: Option<ShellPrompt>,
    /// The user typed into the shell or ran a command in it.
    used: bool,
    startup: Startup,
    parked: Option<Box<ParkedShell>>,
    elevated_hooks: Option<PathBuf>,
}

impl fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalSession")
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("title", &self.events.title())
            .field("has_pty", &self.pty.is_some())
            .finish_non_exhaustive()
    }
}

fn shell_args(launch: &ShellLaunch) -> Vec<&str> {
    let mut args: Vec<&str> = launch.args.iter().map(String::as_str).collect();
    if launch.kind() == ShellKind::Zsh {
        args.extend(["-o", "histignorespace"]);
    }
    args
}

/// The variables that describe F9's terminal to a program.
fn terminal_env() -> [(&'static str, String); 5] {
    [
        ("TERM", "xterm-256color".to_owned()),
        ("COLORTERM", "truecolor".to_owned()),
        ("TERM_PROGRAM", "f9".to_owned()),
        ("COLORFGBG", color_fg_bg(DEFAULT_FG, DEFAULT_BG).to_owned()),
        (
            "HISTCONTROL",
            history_control(std::env::var("HISTCONTROL").ok()),
        ),
    ]
}

/// The environment `sudo -s` on macOS would give the shell.
fn elevated_env(program: &str) -> Vec<(String, String)> {
    const KEPT: &[&str] = &[
        "BLOCKSIZE",
        "CHARSET",
        "DISPLAY",
        "EDITOR",
        "HOME",
        "LANG",
        "LANGUAGE",
        "LSCOLORS",
        "MAIL",
        "PATH",
        "SSH_AUTH_SOCK",
        "TZ",
        "VISUAL",
        "XAUTHORITY",
        "XAUTHORIZATION",
        "__CF_USER_TEXT_ENCODING",
    ];
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| KEPT.contains(&name.as_str()) || name.starts_with("LC_"))
        .collect();
    let user = std::env::var("USER").unwrap_or_default();
    env.extend(
        terminal_env()
            .into_iter()
            .chain([
                ("USER", "root".to_owned()),
                ("LOGNAME", "root".to_owned()),
                ("SHELL", program.to_owned()),
                ("SUDO_USER", user),
            ])
            .map(|(name, value)| (name.to_owned(), value)),
    );
    env
}

fn open_pair(cols: u16, rows: u16) -> io::Result<PtyPair> {
    native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| io::Error::other(e.to_string()))
}

fn connect_pty(master: Box<dyn MasterPty + Send>, child: ShellChild) -> io::Result<PtyProcess> {
    let mut reader = master
        .try_clone_reader()
        .map_err(|e| io::Error::other(e.to_string()))?;
    let writer = master
        .take_writer()
        .map_err(|e| io::Error::other(e.to_string()))?;

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::Builder::new()
        .name("f9-pty-reader".to_owned())
        .spawn(move || {
            let mut buf = [0_u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        wake();
                    }
                }
            }
            // The end of the output is how a shell that exits silently is noticed.
            drop(tx);
            wake();
        })?;

    Ok(PtyProcess {
        master,
        writer,
        child,
        rx,
    })
}

fn open_pty(
    cols: u16,
    rows: u16,
    cwd: &Path,
    program: &str,
    args: &[&str],
) -> io::Result<PtyProcess> {
    let pair = open_pair(cols, rows)?;
    let mut cmd = CommandBuilder::new(program);
    for arg in args {
        cmd.arg(arg);
    }
    cmd.cwd(cwd);
    for (name, value) in terminal_env() {
        cmd.env(name, value);
    }
    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| io::Error::other(e.to_string()))?;
    drop(pair.slave);
    connect_pty(pair.master, ShellChild::Forked(child))
}

fn script_dir(session_id: u64) -> PathBuf {
    std::env::temp_dir().join(format!("f9-terminal-{}-{session_id}", std::process::id()))
}

fn history_control(existing: Option<String>) -> String {
    match existing.filter(|value| !value.is_empty()) {
        Some(value) if value.contains("ignorespace") || value.contains("ignoreboth") => value,
        Some(value) => format!("ignorespace:{value}"),
        None => "ignorespace".to_owned(),
    }
}

fn color_fg_bg(fg: RgbColor, bg: RgbColor) -> &'static str {
    let luma = |color: RgbColor| {
        u32::from(color.r) * 299 + u32::from(color.g) * 587 + u32::from(color.b) * 114
    };
    if luma(bg) < luma(fg) { "15;0" } else { "0;15" }
}

impl TerminalSession {
    /// Creates an in-memory VT/ANSI terminal emulator without spawning a child shell (ideal for tests).
    #[must_use]
    pub fn headless(cols: u16, rows: u16) -> Self {
        let cols = cols.max(20);
        let rows = rows.max(4);
        let fg_color = DEFAULT_FG;
        let bg_color = DEFAULT_BG;
        let events = TerminalEventSink::new("Terminal", cols, rows, fg_color, bg_color);
        let dims = GridDimensions {
            cols: usize::from(cols),
            rows: usize::from(rows),
        };
        let term = Term::new(
            term_config(TermConfig::default().scrolling_history),
            &dims,
            events.clone(),
        );
        Self {
            cols,
            rows,
            term,
            processor: Processor::new(),
            hidden_processor: Processor::new(),
            events,
            pty: None,
            default_fg: fg_color,
            default_bg: bg_color,
            synced_cwd: None,
            kind: ShellKind::Posix,
            scanner: MarkerScanner::default(),
            run: None,
            suppress_output: false,
            notices: VecDeque::new(),
            line_dirty: false,
            separator: true,
            option_as_meta: true,
            bracketed_pastes: true,
            saw_output: false,
            last_output: Instant::now(),
            last_input: Instant::now(),
            spawned_at: Instant::now(),
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            token: format!("{:016x}", RandomState::new().build_hasher().finish()),
            busy_since: None,
            exited: false,
            child_exit_seen: None,
            hidden_since: None,
            integrated: true,
            failed_follow: None,
            pending_follow: None,
            prompt_lines: None,
            prompt_dirty: false,
            prompt: None,
            used: false,
            startup: Startup::Pending,
            parked: None,
            elevated_hooks: None,
        }
    }

    /// Spawns a live interactive shell inside a PTY at `cwd`.
    pub fn spawn_shell(cols: u16, rows: u16, cwd: &Path, launch: &ShellLaunch) -> io::Result<Self> {
        let args = shell_args(launch);
        Self::spawn_command(cols, rows, cwd, &launch.program, &args)
    }

    /// Spawns an arbitrary command (`program` + `args`) inside a live PTY at `cwd`.
    pub fn spawn_command(
        cols: u16,
        rows: u16,
        cwd: &Path,
        program: &str,
        args: &[&str],
    ) -> io::Result<Self> {
        let mut session = Self::headless(cols, rows);
        session.pty = Some(open_pty(session.cols, session.rows, cwd, program, args)?);
        session.synced_cwd = Some(cwd.to_path_buf());
        session.kind = ShellKind::detect(program);
        session.integrated = false;
        Ok(session)
    }

    /// Replaces an exited shell with a new one at `cwd`, keeping the screen and scrollback.
    pub fn respawn_shell(&mut self, cwd: &Path, launch: &ShellLaunch) -> io::Result<()> {
        let args = shell_args(launch);
        let pty = open_pty(self.cols, self.rows, cwd, &launch.program, &args)?;
        self.reset_shell_state();
        self.pty = Some(pty);
        self.kind = launch.kind();
        self.synced_cwd = Some(cwd.to_path_buf());
        Ok(())
    }

    /// Forgets what was known about the shell process that had the screen.
    fn reset_shell_state(&mut self) {
        self.scanner = MarkerScanner::default();
        self.run = None;
        self.suppress_output = false;
        self.line_dirty = false;
        self.saw_output = false;
        self.spawned_at = Instant::now();
        self.busy_since = None;
        self.exited = false;
        self.child_exit_seen = None;
        self.hidden_since = None;
        self.integrated = false;
        self.failed_follow = None;
        self.pending_follow = None;
        self.prompt_lines = None;
        self.prompt_dirty = false;
        self.prompt = None;
        self.used = false;
        self.startup = Startup::Pending;
    }

    /// Whether a shell process is attached.
    #[must_use]
    pub fn has_shell(&self) -> bool {
        self.pty.is_some()
    }

    /// Whether the screen belongs to a root shell.
    #[must_use]
    pub fn is_elevated(&self) -> bool {
        self.parked.is_some()
    }

    /// Whether something waits on time, so that [`Self::poll_output`] is due again although no
    /// output arrives.
    #[must_use]
    pub fn needs_poll(&self) -> bool {
        if self.pty.is_none() {
            return false;
        }
        let waiting_to_run = self
            .run
            .as_ref()
            .is_some_and(|run| !run.typed || run.command.trim_start().starts_with("exec "));
        let starting =
            self.startup == Startup::Pending && self.spawned_at.elapsed() < STARTUP_TIMEOUT;
        waiting_to_run
            || starting
            || self.hidden_since.is_some()
            || self.child_exit_seen.is_some()
            || self.last_input.max(self.last_output).elapsed() < SETTLE
    }

    /// Whether the shell has a command or program of the user's, which leaving it would strand.
    #[must_use]
    pub fn holds_work(&self) -> bool {
        self.run.is_some() || (self.used && (self.is_alt_screen() || !self.shell_is_idle()))
    }

    /// Parks the user's shell and starts a root shell in `cwd` on the same screen; `start` runs
    /// it. Fails while the user's shell holds work.
    pub fn enter_elevated(
        &mut self,
        cwd: &Path,
        launch: &ShellLaunch,
        start: impl FnOnce(ElevatedShellRequest) -> io::Result<ElevatedShell>,
    ) -> io::Result<()> {
        if self.pty.is_none() || self.parked.is_some() || self.holds_work() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let pair = open_pair(self.cols, self.rows)?;
        let tty = pair
            .master
            .tty_name()
            .ok_or_else(|| io::Error::other("the terminal has no device name"))?;
        let kind = launch.kind();
        let shell = start(ElevatedShellRequest {
            tty,
            program: PathBuf::from(&launch.program),
            args: shell_args(launch).into_iter().map(str::to_owned).collect(),
            cwd: cwd.to_path_buf(),
            env: elevated_env(&launch.program),
            hooks: integration_script(kind, &self.token),
        })?;
        drop(pair.slave);
        let root = connect_pty(pair.master, ShellChild::Elevated(shell.process))?;
        let Some(pty) = self.pty.take() else {
            return Err(io::Error::other("there is no shell to leave"));
        };
        let parked = ParkedShell {
            pty,
            kind: self.kind,
            integrated: self.integrated,
            synced_cwd: self.synced_cwd.take(),
            line_dirty: self.line_dirty,
            used: self.used,
            startup: self.startup,
        };
        if !self.cursor_at_line_start() {
            self.feed_local("\r\n");
        }
        self.reset_shell_state();
        self.pty = Some(root);
        self.kind = kind;
        self.synced_cwd = Some(cwd.to_path_buf());
        self.parked = Some(Box::new(parked));
        self.elevated_hooks = Some(shell.hooks);
        Ok(())
    }

    /// Ends the root shell and puts the user's shell back, moved to the root shell's folder.
    pub fn leave_elevated(&mut self) {
        let Some(parked) = self.parked.take() else {
            return;
        };
        let folder = self.synced_cwd.take();
        self.elevated_hooks = None;
        // Ended first: closing the terminal types a newline, which would run a half-typed line.
        if let Some(mut root) = self.pty.take() {
            root.child.end();
        }
        self.reset_shell_state();
        self.feed_local(MODE_RESET);
        if !self.cursor_at_line_start() {
            self.feed_local("\r\n");
        }
        let _ = parked.pty.master.resize(PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        self.last_input = Instant::now();
        self.pty = Some(parked.pty);
        self.kind = parked.kind;
        self.integrated = parked.integrated;
        self.synced_cwd = parked.synced_cwd;
        self.line_dirty = parked.line_dirty;
        self.used = parked.used;
        self.startup = parked.startup;
        self.saw_output = true;
        if let Some(folder) = folder {
            // The line also makes the shell draw its prompt again.
            if self.line_dirty || !self.shell_is_idle() || self.send_hidden(Some(&folder)).is_err()
            {
                self.pending_follow = Some(folder);
            }
        }
    }

    /// Returns whether the shell process ended and no replacement was spawned yet.
    #[must_use]
    pub fn has_exited(&self) -> bool {
        self.exited
    }

    /// Prints an F9 status line into the terminal output without sending it to the shell.
    pub fn write_notice(&mut self, text: &str) {
        if !self.cursor_at_line_start() {
            self.feed_local("\r\n");
        }
        let text = text.replace(|ch: char| ch.is_control(), " ");
        self.feed_local(&format!("\x1b[1m{text}\x1b[0m\r\n"));
    }

    /// Feeds raw VT/ANSI output bytes directly into the `alacritty_terminal` state machine
    /// and flushes any generated terminal query responses (DA1, DSR, OSC color) to the PTY.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.ingest(bytes);
        self.flush_pty_responses();
    }

    /// Drains any pending terminal query replies generated in headless mode (for tests).
    pub fn take_pending_pty_writes(&self) -> Vec<String> {
        self.events.take_pty_writes()
    }

    fn flush_pty_responses(&mut self) {
        if self.pty.is_none() {
            return;
        }
        let replies = self.events.take_pty_writes();
        for reply in replies {
            let _ = self.write_bytes(reply.as_bytes());
        }
    }

    /// Non-blocking drain of all available PTY output bytes into the terminal grid.
    /// Automatically writes terminal query responses (`Event::PtyWrite`, `ColorRequest`,
    /// `TextAreaSizeRequest`) back to the PTY so shells like `fish` never time out on DA1.
    /// Returns the total byte count processed.
    pub fn poll_output(&mut self) -> usize {
        let mut total = 0;
        let mut chunks = Vec::new();
        let mut reader_done = false;
        if let Some(pty) = &self.pty {
            loop {
                match pty.rx.try_recv() {
                    Ok(chunk) => {
                        total += chunk.len();
                        chunks.push(chunk);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        reader_done = true;
                        break;
                    }
                }
            }
        }
        if total > 0 {
            self.saw_output = true;
            self.last_output = Instant::now();
        }
        for chunk in chunks {
            self.ingest(&chunk);
        }
        self.flush_pty_responses();
        for text in self.events.take_clipboard_writes() {
            self.notices.push_back(TerminalEvent::ClipboardWrite(text));
        }
        self.detect_exit(reader_done);
        self.advance_run();
        self.capture_prompt();
        total
    }

    fn detect_exit(&mut self, reader_done: bool) {
        let Some(pty) = &mut self.pty else {
            return;
        };
        let Some(exit_code) = pty.child.exit_status() else {
            return;
        };
        let seen = *self.child_exit_seen.get_or_insert_with(Instant::now);
        if !reader_done && seen.elapsed() < EXIT_DRAIN {
            return;
        }
        let uptime = self.spawned_at.elapsed();
        self.pty = None;
        self.exited = true;
        self.child_exit_seen = None;
        self.busy_since = None;
        if self.hidden_since.take().is_some() {
            self.suppress_output = false;
        }
        if self.run.is_some() {
            self.finish_run(exit_code, None);
        }
        self.feed_local(MODE_RESET);
        self.notices
            .push_back(TerminalEvent::ShellExited { exit_code, uptime });
    }

    fn ingest(&mut self, bytes: &[u8]) {
        for segment in self.scanner.push(bytes) {
            match segment {
                Segment::Bytes(chunk) => {
                    if self.suppress_output {
                        self.hidden_processor
                            .advance(&mut QueryResponder(&mut self.term), &chunk);
                    } else {
                        if let Some(lines) = self.prompt_lines.as_mut() {
                            *lines += chunk.split(|&byte| byte == b'\n').count() - 1;
                        }
                        self.prompt_dirty = true;
                        self.processor.advance(&mut self.term, &chunk);
                    }
                }
                Segment::Marker(Marker::Prompt { status, cwd }) => self.on_prompt(status, cwd),
                Segment::Marker(Marker::Command(command)) => self.on_typed_command(&command),
                Segment::Marker(Marker::Quit(token)) => {
                    if token == self.token {
                        self.notices.push_back(TerminalEvent::QuitRequested);
                    }
                }
            }
        }
    }

    /// F9's own hidden lines start with a space, like commands kept out of shell history.
    fn on_typed_command(&mut self, command: &str) {
        let command = command.trim_end();
        if self.hidden_since.is_none()
            && self.run.is_none()
            && !command.starts_with(char::is_whitespace)
            && !command.is_empty()
            && !command.contains(&format!("]{MARKER_OSC};"))
        {
            self.notices
                .push_back(TerminalEvent::CommandEntered(command.to_owned()));
        }
    }

    fn on_prompt(&mut self, status: i32, cwd: Option<PathBuf>) {
        let hidden = self.hidden_since.take().is_some();
        if hidden {
            self.clear_prompt_area();
            self.suppress_output = false;
        }
        self.startup = Startup::Done;
        self.prompt_lines = Some(0);
        self.prompt_dirty = true;
        if !hidden && self.run.as_ref().is_some_and(|run| run.typed) {
            self.finish_run(status, cwd);
            return;
        }
        let Some(cwd) = cwd else {
            return;
        };
        let unchanged = self
            .synced_cwd
            .as_deref()
            .is_some_and(|synced| same_dir(synced, &cwd));
        if hidden && !unchanged {
            self.failed_follow = self.synced_cwd.take();
        } else if !hidden && !unchanged && self.run.is_none() {
            self.notices
                .push_back(TerminalEvent::DirectoryChanged(cwd.clone()));
        }
        self.synced_cwd = Some(cwd);
    }

    /// Erases the prompt a hidden line replaces, so only its redrawn prompt remains.
    fn clear_prompt_area(&mut self) {
        let up = self
            .prompt_lines
            .unwrap_or(0)
            .min(usize::from(self.rows.saturating_sub(1)));
        let up = if up > 0 {
            format!("\x1b[{up}A")
        } else {
            String::new()
        };
        self.feed_local(&format!("\r{up}\x1b[J"));
    }

    fn capture_prompt(&mut self) {
        if !self.prompt_dirty
            || self.pty.is_none()
            || self.run.is_some()
            || self.hidden_since.is_some()
            || self.suppress_output
            || self.line_dirty
            || self.is_alt_screen()
            || self.last_output.elapsed() < PROMPT_QUIET
            || self.prompt_lines.is_none()
            || !self.shell_is_idle()
        {
            return;
        }
        self.prompt_dirty = false;
        let grid = self.term.grid();
        let point = grid.cursor.point;
        let row = &grid[point.line];
        let mut cells = Vec::with_capacity(point.column.0);
        for col in 0..point.column.0.min(grid.columns()) {
            let cell = &row[Column(col)];
            if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                continue;
            }
            let explicit = |color: AnsiColor, default: NamedColor| {
                (color != AnsiColor::Named(default))
                    .then(|| resolve_ansi_color(color, self.default_fg, self.default_bg))
            };
            let mut fg = explicit(cell.fg, NamedColor::Foreground);
            let mut bg = explicit(cell.bg, NamedColor::Background);
            if cell.flags.contains(CellFlags::INVERSE) {
                (fg, bg) = (
                    Some(bg.unwrap_or(self.default_bg)),
                    Some(fg.unwrap_or(self.default_fg)),
                );
            }
            let ch = if CustomGlyph::is_custom_glyph(cell.c as u32) {
                ' '
            } else {
                cell.c
            };
            cells.push(PromptCell {
                ch,
                fg,
                bg,
                flags: text_flags(cell.flags),
            });
        }
        let cwd = self.synced_cwd.clone();
        self.prompt = (!cells.is_empty()).then_some(ShellPrompt { cells, cwd });
    }

    /// Returns the last zsh or fish prompt when it belongs to `dir` or a move there is under
    /// way; `None` means the host should draw its own prompt. bash and POSIX shells always get
    /// the host prompt.
    #[must_use]
    pub fn prompt_for(&self, dir: &Path) -> Option<&[PromptCell]> {
        if !matches!(self.kind, ShellKind::Zsh | ShellKind::Fish) {
            return None;
        }
        let prompt = self.prompt.as_ref()?;
        let is_dir = |cwd: Option<&Path>| cwd.is_some_and(|cwd| same_dir(cwd, dir));
        let moving = is_dir(self.synced_cwd.as_deref())
            && (self.hidden_since.is_some() || self.prompt_dirty);
        (is_dir(prompt.cwd.as_deref()) || moving).then_some(prompt.cells.as_slice())
    }

    /// Returns the last zsh or fish prompt while the shell is still in the folder it shows.
    #[must_use]
    pub fn current_prompt(&self) -> Option<&[PromptCell]> {
        self.prompt_for(self.synced_cwd.as_deref()?)
    }

    /// Returns the shell's folder as last reported by a prompt, command or follow.
    #[must_use]
    pub fn cwd(&self) -> Option<&Path> {
        self.synced_cwd.as_deref()
    }

    fn feed_local(&mut self, text: &str) {
        self.processor.advance(&mut self.term, text.as_bytes());
    }

    fn cursor_at_line_start(&self) -> bool {
        self.term.grid().cursor.point.column.0 == 0
    }

    fn finish_run(&mut self, status: i32, cwd: Option<PathBuf>) {
        let Some(run) = self.run.take() else {
            return;
        };
        if !self.cursor_at_line_start() {
            self.feed_local("\r\n");
        }
        if self.separator {
            let color = if status == 0 { 32 } else { 33 };
            let rule = "\u{2500}".repeat(usize::from(self.cols));
            self.feed_local(&format!("\x1b[{color}m{rule}\x1b[0m\r\n"));
        }
        if let Some(dir) = &cwd {
            self.synced_cwd = Some(dir.clone());
        }
        self.notices.push_back(TerminalEvent::CommandFinished {
            command: run.command,
            exit_code: status,
            cwd,
            detached: run.detached,
        });
    }

    fn shell_is_idle(&self) -> bool {
        let Some(pty) = &self.pty else {
            return false;
        };
        match (pty.master.process_group_leader(), pty.child.process_id()) {
            (Some(foreground), Some(shell)) => i64::from(foreground) == i64::from(shell),
            _ => false,
        }
    }

    fn shell_is_ready(&self) -> bool {
        (self.saw_output && self.last_output.elapsed() >= READY_QUIET)
            || self.spawned_at.elapsed() >= READY_TIMEOUT
    }

    fn track_busy(&mut self) {
        if self.pty.is_none() || self.shell_is_idle() {
            self.busy_since = None;
        } else if self.busy_since.is_none() {
            self.busy_since = Some(Instant::now());
        }
    }

    fn shell_is_busy(&self) -> bool {
        self.busy_since
            .is_some_and(|since| since.elapsed() >= BUSY_GRACE)
    }

    fn advance_run(&mut self) {
        self.track_busy();
        let patience = match self.startup {
            Startup::Done => READY_TIMEOUT,
            Startup::Pending => STARTUP_TIMEOUT,
        };
        if self
            .hidden_since
            .is_some_and(|since| since.elapsed() >= patience)
        {
            // The hooks are gone or never loaded; install them again next time.
            self.hidden_since = None;
            self.suppress_output = false;
            self.integrated = false;
        }
        let Some(run) = &self.run else {
            return;
        };
        if run.typed {
            // `exec` replaces the shell and its hooks, so no prompt reports the end.
            if run.command.trim_start().starts_with("exec ")
                && self.shell_is_idle()
                && self.last_output.elapsed() >= INTERRUPT_QUIET
            {
                self.integrated = false;
                self.finish_run(0, None);
            }
            return;
        }
        // A starting shell runs the programs of its own configuration.
        let gave_up = match self.startup {
            Startup::Done => run.queued_at.elapsed() >= QUEUE_TIMEOUT || self.shell_is_busy(),
            Startup::Pending => run.queued_at.elapsed() >= STARTUP_TIMEOUT,
        };
        if gave_up {
            self.finish_run(1, None);
            return;
        }
        if self.hidden_since.is_some() || !self.shell_is_ready() || !self.shell_is_idle() {
            return;
        }
        let wanted = run.directory.clone();
        let synced = wanted.as_deref().is_none_or(|dir| {
            self.synced_cwd
                .as_deref()
                .is_some_and(|cwd| same_dir(cwd, dir))
        });
        if synced && self.integrated {
            self.type_run();
            return;
        }
        if wanted.is_some() && self.failed_follow == wanted {
            let dir = wanted.unwrap_or_default();
            self.write_notice(&format!("F9: cannot enter {}", dir.display()));
            self.finish_run(1, None);
            return;
        }
        let dir = wanted.or_else(|| self.synced_cwd.clone());
        if self.send_hidden(dir.as_deref()).is_err() {
            self.finish_run(1, None);
        }
    }

    /// Types the queued command at the prompt, as the user would.
    fn type_run(&mut self) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.typed = true;
        self.used = true;
        let command = run.command.replace("\r\n", "\n");
        let multiline = command.contains('\n');
        let body = if self.is_bracketed_paste() && (multiline || command.contains('\t')) {
            format_paste_bytes(&command, true)
        } else if multiline {
            // One compound command, so only one prompt follows it.
            let lines = command.replace('\t', " ").replace('\n', "\r");
            format!("{{\r{lines}\r}}").into_bytes()
        } else {
            command.replace('\t', " ").into_bytes()
        };
        let mut line = CLEAR_LINE.as_bytes().to_vec();
        line.extend(body);
        line.push(b'\r');
        self.line_dirty = false;
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
        }
        if self.write_bytes(&line).is_err() {
            self.finish_run(1, None);
        }
    }

    fn write_integration(&self) -> Option<PathBuf> {
        if let Some(hooks) = &self.elevated_hooks {
            return Some(hooks.clone());
        }
        let dir = script_dir(self.session_id);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .ok()?;
        let path = dir.join("integration.sh");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .ok()?;
        let body = integration_script(self.kind, &self.token);
        file.write_all(body.as_bytes()).ok()?;
        Some(path)
    }

    /// Sends the line that installs missing hooks and moves to `dir`, hiding its echo.
    fn send_hidden(&mut self, dir: Option<&Path>) -> io::Result<bool> {
        let synced = dir.is_none() || self.synced_cwd.as_deref() == dir;
        let setup = if self.integrated {
            None
        } else {
            self.integrated = true;
            self.write_integration()
        };
        let cd = dir.filter(|_| !synced);
        let Some(line) = compose_hidden(self.kind, setup.as_deref(), cd) else {
            return Ok(false);
        };
        if let Some(dir) = dir {
            self.synced_cwd = Some(dir.to_path_buf());
        }
        self.hidden_since = Some(Instant::now());
        self.suppress_output = true;
        self.write_bytes(format!("{line}\r").as_bytes())?;
        Ok(true)
    }

    /// Runs `command` in the live shell after `cd` to `directory`; returns `false` when the
    /// shell is unavailable or busy with another command or foreground program.
    /// Completion is reported through [`Self::take_events`].
    pub fn run_command(&mut self, directory: Option<&Path>, command: &str) -> io::Result<bool> {
        if self.pty.is_none() || self.run.is_some() || command.trim().is_empty() {
            return Ok(false);
        }
        if self.shell_is_busy() || self.is_alt_screen() {
            return Ok(false);
        }
        self.pending_follow = None;
        self.failed_follow = None;
        self.run = Some(RunState {
            command: command.trim_end_matches(['\n', '\r']).to_owned(),
            directory: directory.map(Path::to_path_buf),
            detached: false,
            typed: false,
            queued_at: Instant::now(),
        });
        self.advance_run();
        Ok(true)
    }

    /// Returns whether a panel command is queued or running in the shell.
    #[must_use]
    pub fn is_command_running(&self) -> bool {
        self.run.is_some()
    }

    /// Returns whether a program other than the idle shell owns the terminal.
    #[must_use]
    pub fn program_running(&self) -> bool {
        self.pty.is_some() && (self.run.is_some() || self.is_alt_screen() || !self.shell_is_idle())
    }

    /// Marks the running panel command as hidden from the user; returns whether one exists.
    pub fn detach_command(&mut self) -> bool {
        self.run.as_mut().map(|run| run.detached = true).is_some()
    }

    /// Terminates the foreground process group; interrupts the shell itself when it is the
    /// foreground. Returns whether a signal was delivered.
    pub fn terminate_foreground(&mut self) -> io::Result<bool> {
        let Some(pty) = &self.pty else {
            return Ok(false);
        };
        let (Some(foreground), Some(shell)) =
            (pty.master.process_group_leader(), pty.child.process_id())
        else {
            return Ok(false);
        };
        if i64::from(foreground) == i64::from(shell) {
            self.write_user_input(&[0x03])?;
            return Ok(true);
        }
        if let ShellChild::Elevated(root) = &pty.child {
            return Ok(root.terminate_group(foreground));
        }
        Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{foreground}")])
            .status()
            .map(|status| status.success())
    }

    /// Enables the colored rule printed after each finished panel command.
    pub fn set_command_separator(&mut self, enabled: bool) {
        self.separator = enabled;
    }

    /// Whether Option sends an ESC prefix; otherwise it has no effect on characters.
    pub fn set_option_as_meta(&mut self, enabled: bool) {
        self.option_as_meta = enabled;
    }

    /// Whether pasted text is marked as such for programs that ask for it.
    pub fn set_bracketed_pastes(&mut self, enabled: bool) {
        self.bracketed_pastes = enabled;
    }

    /// Drains shell-integration events accumulated by [`Self::poll_output`].
    pub fn take_events(&mut self) -> Vec<TerminalEvent> {
        self.notices.drain(..).collect()
    }

    /// Writes raw bytes to the live PTY stdin.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.last_input = Instant::now();
        let Some(pty) = &mut self.pty else {
            return Ok(());
        };
        pty.writer.write_all(bytes)?;
        pty.writer.flush()
    }

    /// Encodes and forwards a key event to the PTY.
    /// Returns `Ok(false)` if the chord belongs to F9 app controls (e.g., `Command` chords).
    pub fn send_key(&mut self, code: KeyCode, modifiers: Modifiers) -> io::Result<bool> {
        let app_cursor = self.is_app_cursor();
        let modifiers = if self.option_as_meta {
            modifiers
        } else {
            without_meta(code, modifiers)
        };
        let Some(bytes) = encode_key_for_pty(code, modifiers, app_cursor) else {
            return Ok(false);
        };
        self.write_user_input(&bytes)?;
        Ok(true)
    }

    /// Forwards UTF-8 text (e.g., IME commit) directly to PTY stdin.
    pub fn send_text(&mut self, text: &str) -> io::Result<()> {
        self.write_user_input(text.as_bytes())
    }

    /// Safely pastes clipboard text into PTY, wrapping in bracketed paste when requested by the app.
    pub fn send_paste(&mut self, text: &str) -> io::Result<()> {
        let bytes = format_paste_bytes(text, self.bracketed_pastes && self.is_bracketed_paste());
        self.write_user_input(&bytes)
    }

    /// Submits a command line followed by carriage return into the live shell PTY.
    pub fn run_shell_line(&mut self, command: &str) -> io::Result<()> {
        let mut line = command.as_bytes().to_vec();
        line.push(b'\r');
        self.write_user_input(&line)
    }

    /// Moves an idle shell to `dir` without leaving lines on screen, installing the prompt hook
    /// on first use; returns whether a line was sent. Skips busy shells, shells with a half-typed
    /// line, full-screen apps, unquotable paths, and a directory the shell just failed to enter.
    pub fn follow_dir(&mut self, dir: &Path) -> io::Result<bool> {
        let synced = self.synced_cwd.as_deref() == Some(dir);
        if (synced && self.integrated) || self.failed_follow.as_deref() == Some(dir) {
            self.pending_follow = None;
            return Ok(false);
        }
        self.failed_follow = None;
        if self.pty.is_none() || dir.to_string_lossy().chars().any(char::is_control) {
            return Ok(false);
        }
        if self.run.is_some()
            || self.hidden_since.is_some()
            || self.line_dirty
            || self.is_alt_screen()
            || !self.shell_is_ready()
            || !self.shell_is_idle()
        {
            self.pending_follow = Some(dir.to_path_buf());
            return Ok(false);
        }
        self.pending_follow = None;
        self.send_hidden(Some(dir))
    }

    /// Finishes a [`Self::follow_dir`] the shell was too busy for, or installs the prompt and
    /// command hooks; use it each frame while the terminal is shown. Typing cancels the move.
    pub fn retry_follow(&mut self) -> io::Result<bool> {
        let dir = self.pending_follow.clone().or_else(|| {
            (!self.integrated)
                .then(|| self.synced_cwd.clone())
                .flatten()
        });
        match dir {
            Some(dir) => self.follow_dir(&dir),
            None => Ok(false),
        }
    }

    #[must_use]
    pub const fn hooks_installed(&self) -> bool {
        self.integrated
    }

    /// Keeps the shell in `dir` while its directory is known; a shell without a prompt hook
    /// loses track after commands typed in the terminal, which are never undone.
    pub fn auto_follow(&mut self, dir: &Path) -> io::Result<bool> {
        if self.synced_cwd.is_none() {
            return Ok(false);
        }
        self.follow_dir(dir)
    }

    fn write_user_input(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.pending_follow = None;
        self.used |= !bytes.is_empty();
        // A slow start may be asking for this input, so show what it printed from now on.
        if !bytes.is_empty() && self.startup == Startup::Pending {
            self.suppress_output = false;
        }
        for &byte in bytes {
            self.line_dirty = !matches!(byte, b'\r' | b'\n' | 0x03 | 0x04);
        }
        if !bytes.is_empty() {
            self.prompt_lines = None;
        }
        if !bytes.is_empty() && self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
        }
        self.write_bytes(bytes)
    }

    /// Colors for cells that name none, taken from the theme.
    pub fn set_default_colors(&mut self, fg: RgbColor, bg: RgbColor) {
        self.default_fg = fg;
        self.default_bg = bg;
    }

    pub fn set_scrollback_limit(&mut self, lines: usize) {
        self.term.set_options(term_config(lines));
    }

    /// Scrolls the viewport by terminal rows. Positive values visit older output.
    pub fn scroll_back(&mut self, rows: i32) {
        self.term.scroll_display(Scroll::Delta(rows));
    }

    /// Copies the retained terminal buffer as plain text, independently of the current viewport.
    pub fn transcript(&self) -> String {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term
            .bounds_to_string(start, end)
            .trim_end_matches('\n')
            .replace(|ch: char| CustomGlyph::is_custom_glyph(ch as u32), " ")
    }

    /// Resizes both the `alacritty_terminal` grid and the backing PTY.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(20);
        let rows = rows.max(4);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.events.set_grid_size(cols, rows);
        let dims = GridDimensions {
            cols: usize::from(cols),
            rows: usize::from(rows),
        };
        self.term.resize(dims);
        if let Some(pty) = &self.pty {
            let _ = pty.master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    #[must_use]
    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    #[must_use]
    pub fn is_bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    #[must_use]
    pub fn is_app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    #[must_use]
    pub fn is_child_exited(&mut self) -> bool {
        let Some(pty) = &mut self.pty else {
            return false;
        };
        pty.child.exit_status().is_some()
    }

    /// Renders the isolated terminal viewport into `grid` using standard ANSI/256/24-bit colors
    /// and scrubbing `U+E000..=U+E0FF` F9 theme PUA glyphs so theme chrome can never leak in.
    pub fn render_to_grid(&self, grid: &mut CellGrid) -> TerminalFrameMeta {
        let content = self.term.renderable_content();
        let cursor = content.cursor;
        let mode = content.mode;
        let display_offset = content.display_offset;
        let cols = grid.cols();
        let rows = grid.rows();

        let blank = TextCell {
            codepoint: ' ' as u32,
            fg: self.default_fg,
            bg: self.default_bg,
            flags: 0,
            grapheme_id: 0,
        };
        for r in 0..rows {
            for c in 0..cols {
                grid.set(c, r, blank);
            }
        }

        for indexed in content.display_iter {
            let Some(point) = point_to_viewport(display_offset, indexed.point) else {
                continue;
            };
            if point.line >= usize::from(rows) || point.column.0 >= usize::from(cols) {
                continue;
            }
            let row = point.line as u16;
            let col = point.column.0 as u16;
            let cell = indexed.cell;
            let raw_ch = cell.c;
            // Strict PUA isolation: never allow F9 theme PUA range U+E000..=U+E0FF inside terminal output.
            let ch = if CustomGlyph::is_custom_glyph(raw_ch as u32) {
                ' '
            } else {
                raw_ch
            };

            let mut fg = resolve_ansi_color(cell.fg, self.default_fg, self.default_bg);
            let mut bg = resolve_ansi_color(cell.bg, self.default_fg, self.default_bg);
            if cell.flags.contains(CellFlags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }

            let mut flags = text_flags(cell.flags);
            if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                flags |= cell_flags::WIDE_CONTINUATION;
            }

            grid.set(
                col,
                row,
                TextCell {
                    codepoint: ch as u32,
                    fg,
                    bg,
                    flags,
                    grapheme_id: 0,
                },
            );
        }

        let cursor_col = u16::try_from(cursor.point.column.0)
            .unwrap_or(0)
            .min(cols.saturating_sub(1));
        let mut cursor_row = u16::try_from(cursor.point.line.0.max(0))
            .unwrap_or(0)
            .min(rows.saturating_sub(1));
        let cursor_visible = display_offset == 0 && mode.contains(TermMode::SHOW_CURSOR);

        if display_offset == 0 && !mode.contains(TermMode::ALT_SCREEN) {
            cursor_row += align_to_bottom(grid, blank, cursor_row);
        }

        let cursor_shape = match cursor.shape {
            CursorShape::Block => Some(InputCursorShape::Block),
            CursorShape::Underline | CursorShape::Beam => Some(InputCursorShape::Underline),
            CursorShape::HollowBlock | CursorShape::Hidden => None,
        };

        TerminalFrameMeta {
            title: self.events.title(),
            cursor_col,
            cursor_row,
            cursor_visible: cursor_visible && cursor.shape != CursorShape::Hidden,
            cursor_shape,
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            app_cursor: mode.contains(TermMode::APP_CURSOR),
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if let Some(pty) = &mut self.pty {
            pty.child.end();
        }
        if let Some(parked) = &mut self.parked {
            parked.pty.child.end();
        }
        let _ = fs::remove_dir_all(script_dir(self.session_id));
    }
}

/// Moves the used rows of the shell screen to the bottom so the prompt stays above the key bar;
/// returns the shift.
fn align_to_bottom(grid: &mut CellGrid, blank: TextCell, cursor_row: u16) -> u16 {
    let (cols, rows) = (grid.cols(), grid.rows());
    let width = usize::from(cols);
    let last_used = (0..rows)
        .rev()
        .find(|&r| {
            let start = usize::from(r) * width;
            grid.cells()[start..start + width]
                .iter()
                .any(|cell| *cell != blank)
        })
        .map_or(cursor_row, |r| r.max(cursor_row));
    let shift = rows.saturating_sub(1).saturating_sub(last_used);
    if shift > 0 {
        for r in (0..rows).rev() {
            for c in 0..cols {
                let cell = if r >= shift {
                    grid.cells()[usize::from(r - shift) * width + usize::from(c)]
                } else {
                    blank
                };
                grid.set(c, r, cell);
            }
        }
    }
    shift
}

fn text_flags(flags: CellFlags) -> u16 {
    [
        (CellFlags::BOLD, cell_flags::BOLD),
        (CellFlags::ITALIC, cell_flags::ITALIC),
        (CellFlags::UNDERLINE, cell_flags::UNDERLINE),
        (CellFlags::STRIKEOUT, cell_flags::STRIKETHROUGH),
    ]
    .into_iter()
    .filter(|(terminal, _)| flags.contains(*terminal))
    .fold(0, |acc, (_, text)| acc | text)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs::canonicalize(a), fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

fn resolve_ansi_color(color: AnsiColor, fg_default: RgbColor, bg_default: RgbColor) -> RgbColor {
    match color {
        AnsiColor::Spec(rgb) => RgbColor::rgb(rgb.r, rgb.g, rgb.b),
        AnsiColor::Indexed(idx) => xterm_256_color(idx),
        AnsiColor::Named(named) => match named {
            NamedColor::Black => RgbColor::rgb(0x1D, 0x1F, 0x21),
            NamedColor::Red => RgbColor::rgb(0xCC, 0x66, 0x66),
            NamedColor::Green => RgbColor::rgb(0xB5, 0xBD, 0x68),
            NamedColor::Yellow => RgbColor::rgb(0xF0, 0xC6, 0x74),
            NamedColor::Blue => RgbColor::rgb(0x81, 0xA2, 0xBE),
            NamedColor::Magenta => RgbColor::rgb(0xB2, 0x94, 0xBB),
            NamedColor::Cyan => RgbColor::rgb(0x8A, 0xBE, 0xB7),
            NamedColor::White => RgbColor::rgb(0xC5, 0xC8, 0xC6),
            NamedColor::BrightBlack | NamedColor::DimBlack => RgbColor::rgb(0x66, 0x66, 0x66),
            NamedColor::BrightRed | NamedColor::DimRed => RgbColor::rgb(0xFF, 0x6E, 0x6E),
            NamedColor::BrightGreen | NamedColor::DimGreen => RgbColor::rgb(0x98, 0xE0, 0x24),
            NamedColor::BrightYellow | NamedColor::DimYellow => RgbColor::rgb(0xFF, 0xE7, 0x92),
            NamedColor::BrightBlue | NamedColor::DimBlue => RgbColor::rgb(0x66, 0xD9, 0xEF),
            NamedColor::BrightMagenta | NamedColor::DimMagenta => RgbColor::rgb(0xAE, 0x81, 0xFF),
            NamedColor::BrightCyan | NamedColor::DimCyan => RgbColor::rgb(0xA1, 0xEF, 0xE4),
            NamedColor::BrightWhite | NamedColor::DimWhite => RgbColor::rgb(0xFF, 0xFF, 0xFF),
            NamedColor::Foreground
            | NamedColor::BrightForeground
            | NamedColor::DimForeground
            | NamedColor::Cursor => fg_default,
            NamedColor::Background => bg_default,
        },
    }
}

fn xterm_256_color(idx: u8) -> RgbColor {
    match idx {
        0 => RgbColor::rgb(0x00, 0x00, 0x00),
        1 => RgbColor::rgb(0x80, 0x00, 0x00),
        2 => RgbColor::rgb(0x00, 0x80, 0x00),
        3 => RgbColor::rgb(0x80, 0x80, 0x00),
        4 => RgbColor::rgb(0x00, 0x00, 0x80),
        5 => RgbColor::rgb(0x80, 0x00, 0x80),
        6 => RgbColor::rgb(0x00, 0x80, 0x80),
        7 => RgbColor::rgb(0xC0, 0xC0, 0xC0),
        8 => RgbColor::rgb(0x80, 0x80, 0x80),
        9 => RgbColor::rgb(0xFF, 0x00, 0x00),
        10 => RgbColor::rgb(0x00, 0xFF, 0x00),
        11 => RgbColor::rgb(0xFF, 0xFF, 0x00),
        12 => RgbColor::rgb(0x00, 0x00, 0xFF),
        13 => RgbColor::rgb(0xFF, 0x00, 0xFF),
        14 => RgbColor::rgb(0x00, 0xFF, 0xFF),
        15 => RgbColor::rgb(0xFF, 0xFF, 0xFF),
        16..=231 => {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            RgbColor::rgb(level(r), level(g), level(b))
        }
        232..=255 => {
            let gray = 8 + (idx - 232) * 10;
            RgbColor::rgb(gray, gray, gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn headless_vt_renders_truecolor_alt_screen_and_scrubs_theme_pua() {
        let mut session = TerminalSession::headless(80, 24);
        // Enter alt screen, enable bracketed paste, print 24-bit truecolor text + theme PUA U+E001
        session.feed_bytes(
            b"\x1b[?1049h\x1b[?2004h\x1b]0;vim demo.rs\x07\x1b[38;2;255;128;64mHello\x1b[0m \xee\x80\x81World",
        );

        let mut grid = CellGrid::new(80, 24);
        let meta = session.render_to_grid(&mut grid);
        assert!(meta.alt_screen);
        assert!(meta.bracketed_paste);
        assert_eq!(meta.title, "vim demo.rs");

        // Verify truecolor on 'H' and scrubbed PUA glyph (zero U+E000..=U+E0FF leakage)
        let h_cell = grid.cells()[0];
        assert_eq!(h_cell.codepoint, 'H' as u32);
        assert_eq!(h_cell.fg, RgbColor::rgb(255, 128, 64));
        session.set_default_colors(RgbColor::rgb(1, 2, 3), RgbColor::rgb(4, 5, 6));
        session.render_to_grid(&mut grid);
        assert_eq!(grid.cells()[0].bg, RgbColor::rgb(4, 5, 6));

        for cell in grid.cells() {
            assert!(
                !CustomGlyph::is_custom_glyph(cell.codepoint),
                "Terminal CellGrid must never contain theme PUA codepoint U+{:04X}",
                cell.codepoint
            );
        }
    }

    #[test]
    fn terminal_scrollback_renders_retained_rows_and_exports_logical_lines() {
        let mut session = TerminalSession::headless(20, 4);
        session.set_scrollback_limit(8);
        let mut grid = CellGrid::new(20, 4);
        session.feed_bytes(b"first\r\n$ ");
        assert_eq!(session.render_to_grid(&mut grid).cursor_row, 3);
        assert_eq!(grid.cells()[2 * 20].codepoint, 'f' as u32);
        assert_eq!(grid.cells()[0].codepoint, ' ' as u32);
        session.feed_bytes(b"\r\n");
        for i in 0..15 {
            session.feed_bytes(format!("row-{i:02}\r\n").as_bytes());
        }
        let row: fn(&CellGrid) -> String = |grid| {
            grid.cells()[..20]
                .iter()
                .filter_map(|cell| char::from_u32(cell.codepoint))
                .collect()
        };
        assert!(session.render_to_grid(&mut grid).cursor_visible);
        assert!(row(&grid).starts_with("row-12"));
        for (sequence, shape) in [
            (&b""[..], None),
            (b"\x1b[2 q", Some(InputCursorShape::Block)),
            (b"\x1b[6 q", Some(InputCursorShape::Underline)),
            (b"\x1b[0 q", None),
        ] {
            session.feed_bytes(sequence);
            assert_eq!(session.render_to_grid(&mut grid).cursor_shape, shape);
        }

        session.scroll_back(4);
        assert!(!session.render_to_grid(&mut grid).cursor_visible);
        assert!(row(&grid).starts_with("row-08"));
        session.feed_bytes(b"row-15\r\n");
        session.render_to_grid(&mut grid);
        assert!(row(&grid).starts_with("row-08"));
        assert!(session.transcript().starts_with("row-05\n"));
        assert!(session.transcript().ends_with("row-15"));

        session.scroll_back(100);
        session.render_to_grid(&mut grid);
        assert!(row(&grid).starts_with("row-05"));
        session.send_text("typed").expect("return to live output");
        assert!(session.render_to_grid(&mut grid).cursor_visible);
        assert!(row(&grid).starts_with("row-13"));

        session.feed_bytes(
            "\x1b[?1049h\x1b[H\x1b[31m01234567890123456789漢字e\u{301}\u{E001}X\x1b[0m".as_bytes(),
        );
        session.scroll_back(4);
        assert!(session.render_to_grid(&mut grid).alt_screen);
        assert_eq!(session.transcript(), "01234567890123456789漢字e\u{301} X");
        session.feed_bytes(b"\x1b[?1049l");
        assert!(session.transcript().starts_with("row-05\n"));
    }

    #[test]
    fn live_pty_executes_shell_command_and_renders_output() {
        let cwd = std::env::temp_dir();
        let mut session = TerminalSession::spawn_command(
            80,
            24,
            &cwd,
            "/bin/sh",
            &["-c", "printf '\\033[32mF9_PTY_OK\\033[0m\\n'"],
        )
        .expect("spawn /bin/sh PTY");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut grid = CellGrid::new(80, 24);
        let mut found = false;
        while Instant::now() < deadline {
            session.poll_output();
            let _ = session.render_to_grid(&mut grid);
            let screen: String = grid
                .cells()
                .iter()
                .filter_map(|cell| char::from_u32(cell.codepoint))
                .collect();
            if screen.contains("F9_PTY_OK") {
                found = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(found, "Expected live PTY output 'F9_PTY_OK'");
    }

    #[test]
    fn hidden_follow_mirrors_prompt_and_reports_typed_cd_in_every_installed_shell() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let target = root.join(format!("f9 follow {} (it's)", std::process::id()));
        let sub = target.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let visible_lines = |session: &TerminalSession| {
            session
                .transcript()
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        };
        let captured = |s: &TerminalSession, dir: &Path| {
            s.prompt
                .as_ref()
                .filter(|p| !s.prompt_dirty && p.cwd.as_deref().is_some_and(|c| same_dir(c, dir)))
                .map(|p| p.cells.iter().map(|cell| cell.ch).collect::<String>())
        };
        for (program, args) in installed_shells() {
            let launch = ShellLaunch {
                program: program.clone(),
                args,
            };
            let mirrors = matches!(launch.kind(), ShellKind::Zsh | ShellKind::Fish);
            let mut session = TerminalSession::spawn_shell(100, 24, &root, &launch).unwrap();
            session.follow_dir(&root).unwrap();
            assert!(
                settle(&mut session, &|s| s.follow_dir(&target).unwrap()),
                "{program}"
            );
            assert!(!session.follow_dir(&target).unwrap(), "{program}");
            assert!(
                settle(&mut session, &|s| captured(s, &target).is_some()),
                "{program}: {}",
                session.transcript()
            );
            let prompt = captured(&session, &target).unwrap();
            assert_eq!(session.prompt_for(&target).is_some(), mirrors, "{program}");
            let lines = visible_lines(&session);
            let transcript = session.transcript();
            assert_eq!(
                transcript
                    .lines()
                    .rfind(|line| !line.trim().is_empty())
                    .map(str::trim_end),
                Some(prompt.trim_end()),
                "{program}: {transcript}"
            );
            assert!(
                !transcript.contains("cd --")
                    && !transcript.contains("9977")
                    && !transcript.contains("integration.sh"),
                "{program}: {transcript}"
            );
            for dir in [&root, &target] {
                assert!(
                    settle(&mut session, &|s| s.follow_dir(dir).unwrap()),
                    "{program}"
                );
                assert!(
                    settle(&mut session, &|s| captured(s, dir).is_some()),
                    "{program}"
                );
            }
            assert!(captured(&session, &sub).is_none(), "{program}");
            assert_eq!(
                visible_lines(&session),
                lines,
                "{program}: {}",
                session.transcript()
            );

            session.run_shell_line("cd sub").unwrap();
            let moved = settle(&mut session, &|s| {
                s.take_events()
                    .contains(&TerminalEvent::DirectoryChanged(sub.clone()))
            });
            assert!(moved, "{program}: {}", session.transcript());
            assert!(
                settle(&mut session, &|s| captured(s, &sub).is_some()),
                "{program}"
            );
            assert_eq!(session.prompt_for(&sub).is_some(), mirrors, "{program}");
            assert!(!session.follow_dir(&sub).unwrap(), "{program}");
        }
        let _ = std::fs::remove_dir_all(&target);
    }

    fn settle(session: &mut TerminalSession, done: &dyn Fn(&mut TerminalSession) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if done(session) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            session.poll_output();
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn collect_events(
        session: &mut TerminalSession,
        done: impl Fn(&[TerminalEvent]) -> bool,
    ) -> Vec<TerminalEvent> {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut events = Vec::new();
        while Instant::now() < deadline && !done(&events) {
            session.poll_output();
            events.extend(session.take_events());
            thread::sleep(Duration::from_millis(15));
        }
        events
    }

    fn finished(events: &[TerminalEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, TerminalEvent::CommandFinished { .. }))
    }

    fn installed_shells() -> Vec<(String, Vec<String>)> {
        let candidates: [(&str, &[&str]); 5] = [
            ("/bin/sh", &[]),
            ("/bin/bash", &["--norc", "--noprofile"]),
            ("/bin/zsh", &["-f"]),
            ("/opt/homebrew/bin/fish", &["--no-config"]),
            ("/usr/local/bin/fish", &["--no-config"]),
        ];
        candidates
            .iter()
            .filter(|(program, _)| Path::new(program).exists())
            .map(|(program, args)| {
                (
                    (*program).to_owned(),
                    args.iter().map(|a| (*a).to_owned()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn panel_command_reports_status_and_directory_in_every_installed_shell() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let base = root.join(format!("f9 it's run {}", std::process::id()));
        let sub = base.join("sub dir");
        std::fs::create_dir_all(&sub).unwrap();
        thread::scope(|scope| {
            for (program, args) in installed_shells() {
                let (root, base, sub) = (&root, &base, &sub);
                scope.spawn(move || {
                    let launch = ShellLaunch {
                        program: program.clone(),
                        args: args.clone(),
                    };
                    let args = args.join(" ");
                    let mut session = TerminalSession::spawn_shell(100, 24, root, &launch).unwrap();

                    assert!(
                        session
                            .run_command(Some(base), "cd 'sub dir'\necho F9_OUT_3")
                            .unwrap(),
                        "{program}"
                    );
                    assert!(!session.run_command(Some(base), "true").unwrap());
                    let events = collect_events(&mut session, finished);
                    let TerminalEvent::CommandFinished { exit_code, cwd, .. } = events.last().unwrap()
                    else {
                        panic!("{program}: no completion in {events:?}");
                    };
                    assert_eq!(
                        (*exit_code, cwd.as_deref()),
                        (0, Some(sub.as_path())),
                        "{program}"
                    );
                    let transcript = session.transcript();
                    assert!(
                        transcript.contains("echo F9_OUT_3"),
                        "{program}: {transcript}"
                    );
                    assert!(
                        transcript.lines().any(|line| line.trim() == "F9_OUT_3"),
                        "{program}: {transcript}"
                    );
                    assert!(
                        !transcript.contains("9977") && !transcript.contains("integration.sh"),
                        "{program}: {transcript}"
                    );

                    let mut run = |command: &str| {
                        assert!(session.run_command(Some(base), command).unwrap());
                        collect_events(&mut session, finished)
                    };
                    for (command, status) in [("sleep 0.2 &", 0), ("echo failing; sh -c 'exit 7'", 7)] {
                        let events = run(command);
                        assert!(
                            matches!(
                                events.last(),
                                Some(TerminalEvent::CommandFinished { exit_code, cwd: Some(cwd), .. })
                                    if *exit_code == status && cwd == base
                            ),
                            "{program}: {events:?}"
                        );
                    }
                    let events = run("  exit   F9 ");
                    assert!(
                        events.contains(&TerminalEvent::QuitRequested),
                        "{program}: {events:?}"
                    );

                    // Typed at the prompt it asks to quit; typed into a program it is only text.
                    session.run_shell_line("exit f9").unwrap();
                    let quit = |events: &[TerminalEvent]| events.contains(&TerminalEvent::QuitRequested);
                    assert!(quit(&collect_events(&mut session, quit)), "{program}");
                    assert!(
                        session
                            .run_command(Some(base), "read F9_LINE; echo got $F9_LINE")
                            .unwrap()
                    );
                    assert!(settle(&mut session, &|s| !s.shell_is_idle()
                        || s.last_output.elapsed() > Duration::from_millis(500)));
                    session.run_shell_line("exit f9").unwrap();
                    let events = collect_events(&mut session, finished);
                    assert!(!quit(&events), "{program}: {events:?}");
                    assert!(
                        session.transcript().contains("got exit f9"),
                        "{program}: {}",
                        session.transcript()
                    );

                    for command in [format!("exec {program} {args}"), "true".to_owned()] {
                        assert!(session.run_command(Some(base), &command).unwrap());
                        let events = collect_events(&mut session, finished);
                        assert!(
                            matches!(
                                events.last(),
                                Some(TerminalEvent::CommandFinished { exit_code: 0, .. })
                            ),
                            "{program}: {events:?}"
                        );
                    }

                    session.run_command(Some(base), "wait; exit 3").unwrap();
                    let events = collect_events(&mut session, |events| {
                        events
                            .iter()
                            .any(|event| matches!(event, TerminalEvent::ShellExited { .. }))
                    });
                    assert!(
                        events.iter().any(|event| matches!(
                            event,
                            TerminalEvent::CommandFinished { exit_code: 3, .. }
                        )) && events
                            .iter()
                            .any(|event| matches!(event, TerminalEvent::ShellExited { exit_code: 3, .. })),
                        "{program}: {events:?}"
                    );
                });
            }
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn running_command_can_be_detached_terminated_and_survives_shell_exit() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let mut session = TerminalSession::spawn_command(100, 24, &root, "/bin/sh", &[]).unwrap();
        session.set_command_separator(false);
        assert!(session.run_command(Some(&root), "sleep 30").unwrap());
        assert!(session.is_command_running());
        assert!(session.detach_command());
        assert!(settle(&mut session, &|s| !s.shell_is_idle()));
        assert!(!session.follow_dir(&root.join("elsewhere")).unwrap());
        assert!(session.terminate_foreground().unwrap());
        let events = collect_events(&mut session, finished);
        assert!(
            matches!(
                events.last(),
                Some(TerminalEvent::CommandFinished { detached: true, exit_code, .. })
                    if *exit_code != 0
            ),
            "{events:?}"
        );
        assert!(!session.is_command_running());

        assert!(session.run_command(Some(&root), "exit 3").unwrap());
        let events = collect_events(&mut session, |events| {
            events
                .iter()
                .any(|e| matches!(e, TerminalEvent::ShellExited { .. }))
        });
        assert!(
            matches!(
                events.as_slice(),
                [
                    ..,
                    TerminalEvent::CommandFinished { exit_code: 3, .. },
                    TerminalEvent::ShellExited { exit_code: 3, .. }
                ]
            ),
            "{events:?}"
        );
        assert!(session.has_exited());
        assert!(!session.run_command(Some(&root), "true").unwrap());
        assert!(session.send_text("ignored").is_ok());

        let launch = ShellLaunch {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "echo; sleep 4; exec /bin/sh".to_owned()],
        };
        session.respawn_shell(&root, &launch).unwrap();
        session.write_notice("Shell restarted");
        assert!(!session.has_exited());
        assert!(session.run_command(Some(&root), "echo F9_AGAIN").unwrap());
        let events = collect_events(&mut session, finished);
        assert!(
            matches!(
                events.last(),
                Some(TerminalEvent::CommandFinished { exit_code: 0, .. })
            ),
            "{events:?}"
        );
        let transcript = session.transcript();
        assert!(transcript.contains("Shell restarted"), "{transcript}");
        assert!(!transcript.contains("integration.sh"), "{transcript}");
        assert!(
            transcript.lines().any(|line| line.trim() == "F9_AGAIN"),
            "{transcript}"
        );
    }

    #[test]
    fn half_typed_line_blocks_directory_follow_and_osc52_is_reported() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let mut session = TerminalSession::spawn_command(100, 24, &root, "/bin/sh", &[]).unwrap();
        thread::sleep(Duration::from_millis(150));
        session.send_text("ec").unwrap();
        assert!(!session.follow_dir(&root.join("elsewhere")).unwrap());
        session
            .send_key(
                KeyCode::Char('u'),
                Modifiers {
                    control: true,
                    ..Modifiers::NONE
                },
            )
            .unwrap();
        session.send_key(KeyCode::Enter, Modifiers::NONE).unwrap();
        let elsewhere = root.join("elsewhere");
        assert!(settle(&mut session, &|s| s.follow_dir(&elsewhere).unwrap()));
        assert!(settle(&mut session, &|s| s.hidden_since.is_none()));

        session.feed_bytes(b"\x1b]52;c;aGVsbG8=\x07");
        session.poll_output();
        assert_eq!(
            session.take_events(),
            [TerminalEvent::ClipboardWrite("hello".to_owned())]
        );
    }

    #[test]
    fn responds_to_terminal_queries_also_in_hidden_output() {
        let mut session = TerminalSession::headless(80, 24);
        for (hidden, input) in [
            (false, &b"\x1b[c\x1b[6n\x1b]11;?\x07"[..]),
            (true, &b"hidden\x1b[0c\x1b[6n\x1b]11;?\x1b\\"[..]),
        ] {
            session.suppress_output = hidden;
            session.feed_bytes(input);
            let replies = session.take_pending_pty_writes();
            let combined = replies.concat();
            assert!(combined.contains("\x1b[?6c"), "{replies:?}");
            assert!(combined.contains("\x1b[1;1R"), "{replies:?}");
            assert!(combined.contains("\x1b]11;rgb:"), "{replies:?}");
        }
    }
}
