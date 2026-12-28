//! Columns and sort order of a process listing (`Ctrl+W`).

use std::cmp::Ordering;

use f9_contracts::{PanelEntry, ProcessColumns};

use crate::buffer::str_display_width;
use crate::panels::{fit_path, format_column_size};

/// A column of the process listing, each of which can order it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProcessColumn {
    #[default]
    Name,
    Pid,
    ParentPid,
    Cpu,
    Memory,
    Threads,
    Owner,
    Path,
}

impl ProcessColumn {
    /// Column, sort menu label, command, header tag and shortcut, in display order.
    pub const SORTS: [(Self, &str, &str, char, Option<&str>); 8] = [
        (Self::Name, "&Name", "panel.sort_name", 'n', Some("Ctrl+F3")),
        (Self::Pid, "P&ID", "panel.sort_pid", 'i', None),
        (
            Self::ParentPid,
            "&Parent PID",
            "panel.sort_parent_pid",
            'p',
            None,
        ),
        (Self::Cpu, "&CPU", "panel.sort_cpu", 'c', None),
        (
            Self::Memory,
            "&Memory",
            "panel.sort_size",
            'm',
            Some("Ctrl+F6"),
        ),
        (Self::Threads, "&Threads", "panel.sort_threads", 't', None),
        (Self::Owner, "&Owner", "panel.sort_owner", 'o', None),
        (Self::Path, "Pat&h", "panel.sort_full_name", 'h', None),
    ];

    pub(crate) fn from_command(id: &str) -> Option<Self> {
        Self::SORTS.iter().find(|row| row.2 == id).map(|row| row.0)
    }

    /// Whether the largest values come first when the column is chosen.
    pub(crate) const fn starts_descending(self) -> bool {
        matches!(self, Self::Cpu | Self::Memory | Self::Threads)
    }

    pub(crate) fn tag(self, descending: bool) -> char {
        let tag = Self::SORTS
            .iter()
            .find(|row| row.0 == self)
            .map_or(' ', |row| row.3);
        if descending {
            tag.to_ascii_uppercase()
        } else {
            tag
        }
    }

    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Pid => "PID",
            Self::ParentPid => "PPID",
            Self::Cpu => "CPU%",
            Self::Memory => "Memory",
            Self::Threads => "Thr",
            Self::Owner => "Owner",
            Self::Path => "Path",
        }
    }

    pub(crate) const fn align_right(self) -> bool {
        !matches!(self, Self::Name | Self::Owner | Self::Path)
    }

    const fn width(self) -> u16 {
        match self {
            Self::Name => 15,
            Self::Pid | Self::ParentPid | Self::Cpu => 6,
            Self::Memory => 8,
            Self::Threads => 5,
            Self::Owner => 10,
            Self::Path => 20,
        }
    }

    /// Text of this column for `entry`; blank where macOS withholds the figure.
    pub(crate) fn value(self, entry: &PanelEntry, width: u16) -> String {
        let Some(process) = entry.process.as_deref() else {
            return String::new();
        };
        match self {
            Self::Name => process_name(entry).to_owned(),
            Self::Pid => process.pid.to_string(),
            Self::ParentPid => process.parent_pid.to_string(),
            Self::Cpu => process.cpu_tenths.map_or_else(String::new, |tenths| {
                format!("{}.{}", tenths / 10, tenths % 10)
            }),
            Self::Memory => process.memory_bytes.map_or_else(String::new, |bytes| {
                format_column_size(bytes, usize::from(width.saturating_sub(2)))
            }),
            Self::Threads => process
                .threads
                .map_or_else(String::new, |threads| threads.to_string()),
            Self::Owner => entry.owner.to_string(),
            Self::Path => {
                let room = width.saturating_sub(1);
                if str_display_width(&process.path) <= room {
                    process.path.to_string()
                } else {
                    fit_path(&process.path, "", room)
                }
            }
        }
    }

    pub(crate) fn compare(
        self,
        a: &PanelEntry,
        b: &PanelEntry,
        text: impl Fn(&str, &str) -> Ordering,
    ) -> Ordering {
        let empty = ProcessColumns::default();
        let left = a.process.as_deref().unwrap_or(&empty);
        let right = b.process.as_deref().unwrap_or(&empty);
        match self {
            Self::Name => text(process_name(a), process_name(b)),
            Self::Pid => Ordering::Equal,
            Self::ParentPid => left.parent_pid.cmp(&right.parent_pid),
            Self::Cpu => left.cpu_tenths.cmp(&right.cpu_tenths),
            Self::Memory => left.memory_bytes.cmp(&right.memory_bytes),
            Self::Threads => left.threads.cmp(&right.threads),
            Self::Owner => text(&a.owner, &b.owner),
            Self::Path => text(&left.path, &right.path),
        }
        .then_with(|| left.pid.cmp(&right.pid))
    }
}

/// The process name without the `[pid]` that keeps entry names unique.
pub(crate) fn process_name(entry: &PanelEntry) -> &str {
    entry
        .name
        .rsplit_once(" [")
        .map_or(entry.name.as_str(), |(name, _)| name)
}

/// Columns beside the name that fit `inner_width`, in display order with their widths.
/// The most telling ones are kept when the panel is narrow.
pub(crate) fn process_layout(inner_width: u16) -> Vec<(ProcessColumn, u16)> {
    use ProcessColumn::{Cpu, Memory, Name, Owner, ParentPid, Path, Pid, Threads};
    let mut room = inner_width.saturating_sub(Name.width());
    let mut chosen = Vec::new();
    for column in [Pid, Cpu, Memory, Threads, Owner, ParentPid, Path] {
        let needed = column.width() + 1;
        if needed > room {
            break;
        }
        room -= needed;
        chosen.push((column, column.width()));
    }
    // The path takes what is left after a wider name.
    let spare_for_name = room.min(8);
    if let Some(path) = chosen.iter_mut().find(|(column, _)| *column == Path) {
        path.1 += room - spare_for_name;
    }
    chosen.sort_by_key(|(column, _)| ProcessColumn::SORTS.iter().position(|row| row.0 == *column));
    chosen
}
