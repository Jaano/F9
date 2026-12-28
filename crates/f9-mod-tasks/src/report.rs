//! Text report about one process.

use std::fmt::Write;

use f9_platform::{
    ProcessInfo, ProcessSchedule, arguments_and_environment, inspect_process, open_descriptors,
    user_name, working_directory,
};

const UNAVAILABLE: &str = "(unavailable)";

fn field(out: &mut String, label: &str, value: impl std::fmt::Display) {
    let _ = writeln!(out, "  {:<19}{value}", format!("{label}:"));
}

fn section(out: &mut String, title: &str, lines: Option<&[String]>) {
    match lines {
        Some(lines) => {
            let _ = writeln!(out, "\n[{title} ({})]", lines.len());
            for line in lines {
                let _ = writeln!(out, "  {line}");
            }
        }
        None => {
            let _ = writeln!(out, "\n[{title}]\n  {UNAVAILABLE}");
        }
    }
}

fn bytes(value: u64) -> String {
    let digits = value.to_string();
    let mut exact = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            exact.push(',');
        }
        exact.push(digit);
    }
    for (shift, unit) in [(30, "GiB"), (20, "MiB"), (10, "KiB")] {
        if value >= 1 << shift {
            let scaled = value as f64 / (1_u64 << shift) as f64;
            return format!("{scaled:.1} {unit} ({exact} bytes)");
        }
    }
    format!("{exact} bytes")
}

fn duration(secs: u64) -> String {
    let clock = format!(
        "{:02}:{:02}:{:02}",
        secs % 86_400 / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    match secs / 86_400 {
        0 => clock,
        days => format!("{days}d {clock}"),
    }
}

fn cpu_time(ns: u64) -> String {
    let ms = ns / 1_000_000;
    format!("{}.{:03} s ({})", ms / 1000, ms % 1000, duration(ms / 1000))
}

/// Process states are numbered as in `sys/proc.h`.
fn status(code: u32) -> &'static str {
    match code {
        1 => "Idle",
        2 => "Running",
        3 => "Sleeping",
        4 => "Stopped",
        5 => "Zombie",
        _ => "Unknown",
    }
}

fn identity(out: &mut String, info: &ProcessInfo, schedule: Option<ProcessSchedule>) {
    out.push_str("\n[Identity]\n");
    field(out, "Name", &info.name);
    field(out, "PID", info.pid);
    if let Ok(parent) = inspect_process(info.ppid) {
        field(
            out,
            "Parent PID",
            format_args!("{} ({})", info.ppid, parent.name),
        );
    } else {
        field(out, "Parent PID", info.ppid);
    }
    field(out, "Process Group", info.pgid);
    field(
        out,
        "Owner",
        format_args!(
            "{} (uid={}, gid={})",
            user_name(info.uid),
            info.uid,
            info.gid
        ),
    );
    field(out, "Status", status(info.status));
    let started = schedule
        .filter(|s| s.start_sec > 0)
        .and_then(|s| jiff::Timestamp::from_second(s.start_sec).ok());
    field(
        out,
        "Nice",
        schedule.map_or_else(|| UNAVAILABLE.to_owned(), |s| s.nice.to_string()),
    );
    if let Some(started) = started {
        let local = started.to_zoned_datetime(jiff::tz::TimeZone::system());
        field(out, "Started", local.strftime("%Y-%m-%d %H:%M:%S"));
        let uptime = jiff::Timestamp::now().as_second() - started.as_second();
        field(out, "Uptime", duration(u64::try_from(uptime).unwrap_or(0)));
    } else {
        field(out, "Started", UNAVAILABLE);
        field(out, "Uptime", UNAVAILABLE);
    }
}

fn paths(out: &mut String, info: &ProcessInfo) {
    out.push_str("\n[Paths]\n");
    let or_unavailable = |path: Option<&std::path::Path>| {
        path.map_or_else(|| UNAVAILABLE.to_owned(), |p| p.display().to_string())
    };
    field(
        out,
        "Executable",
        or_unavailable(info.executable_path.as_deref()),
    );
    field(
        out,
        "Working Directory",
        or_unavailable(working_directory(info.pid).as_deref()),
    );
}

fn resources(out: &mut String, info: &ProcessInfo, cpu_tenths: Option<u32>) {
    out.push_str("\n[Resources]\n");
    if let Some(task) = info.task {
        field(out, "Resident Memory", bytes(task.rss_bytes));
        field(out, "Virtual Memory", bytes(task.virtual_bytes));
        field(out, "Threads", task.threads);
        field(out, "CPU Time", cpu_time(task.user_ns + task.system_ns));
        field(out, "CPU User", cpu_time(task.user_ns));
        field(out, "CPU System", cpu_time(task.system_ns));
        if let Some(tenths) = cpu_tenths {
            field(
                out,
                "CPU Usage",
                format_args!("{}.{}%", tenths / 10, tenths % 10),
            );
        }
        field(out, "Page Faults", task.faults);
        field(out, "Context Switches", task.context_switches);
        field(
            out,
            "System Calls",
            format_args!("{} BSD, {} Mach", task.unix_syscalls, task.mach_syscalls),
        );
    } else {
        for label in [
            "Resident Memory",
            "Virtual Memory",
            "Threads",
            "CPU Time",
            "Page Faults",
            "Context Switches",
            "System Calls",
        ] {
            field(out, label, UNAVAILABLE);
        }
    }
}

pub fn format(
    info: &ProcessInfo,
    schedule: Option<ProcessSchedule>,
    cpu_tenths: Option<u32>,
) -> String {
    let mut out = format!("Process Details: {} (PID {})\n", info.name, info.pid);

    identity(&mut out, info, schedule);
    paths(&mut out, info);
    resources(&mut out, info, cpu_tenths);

    let command = arguments_and_environment(info.pid);
    out.push_str("\n[Command Line]\n");
    match &command {
        Some((arguments, _)) => {
            for (index, argument) in arguments.iter().enumerate() {
                let _ = writeln!(out, "  argv[{index}] = {argument}");
            }
        }
        None => {
            let _ = writeln!(out, "  {UNAVAILABLE}");
        }
    }

    let descriptors = open_descriptors(info.pid);
    let descriptors = descriptors.as_ref();
    section(
        &mut out,
        "Open Sockets",
        descriptors.map(|d| d.sockets.as_slice()),
    );
    section(
        &mut out,
        "Open Files",
        descriptors.map(|d| d.files.as_slice()),
    );
    section(
        &mut out,
        "Environment Variables",
        command
            .as_ref()
            .map(|(_, environment)| environment.as_slice()),
    );
    out
}
