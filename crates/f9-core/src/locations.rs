//! `Alt+F1`/`Alt+F2` Location menu model: the other panel's folder, Home, mounted macOS
//! volumes, folder bookmarks, pinned `NetFS` sites, and the Task Manager, plus volume eject.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use f9_contracts::{BookmarkEntry, NetFsProtocol, NetFsSite, PanelError, PanelResult};
use f9_platform::{list_mounted_volumes, stat_volume};

const MAX_PATH_CELLS: usize = 48;
const MAX_COLUMN_CELLS: usize = 24;
const MAX_LINK_CELLS: usize = 64;

/// One row of the Location menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationItem {
    /// A titled separator; never chosen.
    Section(&'static str),
    /// The opposite panel's location, as that panel names it.
    OtherPanel {
        label: String,
    },
    Home(PathBuf),
    Volume {
        mount_point: String,
        device: String,
        total_bytes: u64,
        available_bytes: u64,
        read_only: bool,
    },
    Bookmark(BookmarkEntry),
    NetFsSite(NetFsSite),
    /// Asks for a server address.
    ConnectAddress,
    TasksPanel,
}

impl LocationItem {
    /// Only external volumes under `/Volumes/` can be ejected.
    #[must_use]
    pub fn is_ejectable(&self) -> bool {
        matches!(self, Self::Volume { mount_point, .. } if mount_point.starts_with("/Volumes/"))
    }
}

/// Builds the Location menu rows for a panel whose opposite panel shows `other_panel`.
#[must_use]
pub fn build_change_location_menu(
    other_panel: Option<String>,
    bookmarks: &[BookmarkEntry],
    sites: &[NetFsSite],
) -> Vec<LocationItem> {
    let mut items = Vec::new();
    if let Some(label) = other_panel {
        items.push(LocationItem::OtherPanel { label });
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        items.push(LocationItem::Home(home));
    }
    let volumes = list_mounted_volumes().unwrap_or_default();
    for vol in volumes.into_iter().filter(|vol| vol.is_browsable) {
        items.push(LocationItem::Volume {
            mount_point: vol.mount_point,
            device: vol.device_name,
            total_bytes: vol.total_bytes,
            available_bytes: vol.available_bytes,
            read_only: vol.is_readonly,
        });
    }
    if !bookmarks.is_empty() {
        items.push(LocationItem::Section("Bookmarks"));
        items.extend(bookmarks.iter().cloned().map(LocationItem::Bookmark));
    }
    let pinned: Vec<_> = sites.iter().filter(|site| site.pinned).cloned().collect();
    if !pinned.is_empty() {
        items.push(LocationItem::Section("Sites"));
        items.extend(pinned.into_iter().map(LocationItem::NetFsSite));
    }
    items.push(LocationItem::Section("System"));
    items.push(LocationItem::ConnectAddress);
    items.push(LocationItem::TasksPanel);
    items
}

/// Formats menu labels with `&` hotkeys: places get `path │ used/total │ status+device` columns.
#[must_use]
pub fn location_menu_labels(items: &[LocationItem], home: Option<&Path>) -> Vec<String> {
    let places: Vec<Option<[String; 4]>> =
        items.iter().map(|item| place_columns(item, home)).collect();
    let cells = |column: usize, floor: usize, cap: usize| {
        places
            .iter()
            .flatten()
            .map(|cols| cols[column].chars().count())
            .fold(floor, usize::max)
            .min(cap)
    };
    let path_w = cells(0, 4, MAX_PATH_CELLS);
    let used_w = cells(1, 0, MAX_COLUMN_CELLS);
    let total_w = cells(2, 0, MAX_COLUMN_CELLS);
    let size_w = if used_w == 0 { 0 } else { used_w + 1 + total_w }.min(MAX_COLUMN_CELLS);
    let info_w = cells(3, 4, MAX_COLUMN_CELLS);

    items
        .iter()
        .zip(&places)
        .map(|(item, place)| {
            if let Some([path, used, total, info]) = place {
                let hotkey = match item {
                    LocationItem::OtherPanel { .. } => Some('-'),
                    LocationItem::Home(_) => Some('~'),
                    LocationItem::Volume { mount_point, .. } if mount_point == "/" => Some('/'),
                    _ => None,
                };
                let prefix = hotkey.map_or_else(|| "  ".to_owned(), |key| format!("&{key} "));
                let mut columns = vec![format!("{:>path_w$}", truncate_start(path, path_w))];
                if size_w > 0 {
                    let size = if used.is_empty() {
                        String::new()
                    } else {
                        format!("{used:>used_w$}/{total:<total_w$}")
                    };
                    columns.push(format!("{:<size_w$}", truncate_center(&size, size_w)));
                }
                columns.push(format!("{:<info_w$}", truncate_center(info, info_w)));
                return prefix + &escape(&columns.join(" │ "));
            }
            match item {
                LocationItem::Section(title) => (*title).to_owned(),
                LocationItem::Bookmark(bookmark) => {
                    let prefix = bookmark
                        .hotkey
                        .map_or_else(|| "   ".to_owned(), |key| format!("&{key}  "));
                    prefix + &escape(&truncate_end(&bookmark.title, MAX_LINK_CELLS))
                }
                LocationItem::NetFsSite(site) => {
                    let url = site_url(site);
                    let label = if site.name.is_empty() {
                        url
                    } else {
                        format!("{}  [{url}]", site.name)
                    };
                    format!("   {}", escape(&truncate_end(&label, MAX_LINK_CELLS)))
                }
                LocationItem::ConnectAddress => "   Connect to Address\u{2026}".to_owned(),
                _ => "   Task Manager (Processes)".to_owned(),
            }
        })
        .collect()
}

fn place_columns(item: &LocationItem, home: Option<&Path>) -> Option<[String; 4]> {
    let (path, info) = match item {
        LocationItem::OtherPanel { label } => (label.clone(), "Other panel".to_owned()),
        LocationItem::Home(path) => (path.to_string_lossy().into_owned(), "Home".to_owned()),
        LocationItem::Volume {
            mount_point,
            device,
            total_bytes,
            available_bytes,
            read_only,
        } => {
            let status = if *read_only { '!' } else { ' ' };
            return Some([
                home_relative(mount_point, home),
                float_size(total_bytes.saturating_sub(*available_bytes)),
                float_size(*total_bytes),
                format!("{status}{device}"),
            ]);
        }
        _ => return None,
    };
    Some([
        home_relative(&path, home),
        String::new(),
        String::new(),
        info,
    ])
}

fn home_relative(path: &str, home: Option<&Path>) -> String {
    let Some(home) = home
        .map(Path::to_string_lossy)
        .filter(|home| home.len() > 1)
    else {
        return path.to_owned();
    };
    match path.strip_prefix(home.as_ref()) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

/// Sizes step units at 1000 but divide by 1024, with one decimal from 10 up: `865.3G`, `0.93T`.
fn float_size(bytes: u64) -> String {
    const UNITS: [char; 7] = ['B', 'K', 'M', 'G', 'T', 'P', 'E'];
    let mut unit = 0;
    let (mut step, mut divider) = (1_u128, 1_u128);
    while unit + 1 < UNITS.len() && u128::from(bytes) >= step * 1000 {
        step *= 1000;
        divider *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes}B");
    }
    #[allow(clippy::cast_precision_loss)]
    let value = bytes as f64 / divider as f64;
    if value >= 10.0 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        format!("{value:.2}{}", UNITS[unit])
    }
}

fn site_url(site: &NetFsSite) -> String {
    let scheme = match site.protocol {
        NetFsProtocol::Sftp => "sftp",
        NetFsProtocol::Ftp => "ftp",
        NetFsProtocol::Ftps => "ftps",
        NetFsProtocol::WebDav => "dav",
        NetFsProtocol::WebDavs => "davs",
        NetFsProtocol::Adb => "adb",
        NetFsProtocol::File => "file",
    };
    let user = site
        .username
        .as_deref()
        .filter(|user| !user.is_empty())
        .map_or_else(String::new, |user| format!("{user}@"));
    let port = site
        .port
        .map_or_else(String::new, |port| format!(":{port}"));
    format!("{scheme}://{user}{}{port}{}", site.host, site.remote_path)
}

fn escape(text: &str) -> String {
    text.replace('&', "&&")
}

fn truncate_start(text: &str, cells: usize) -> String {
    let len = text.chars().count();
    if len <= cells {
        return text.to_owned();
    }
    let kept: String = text.chars().skip(len + 1 - cells).collect();
    format!("…{kept}")
}

fn truncate_end(text: &str, cells: usize) -> String {
    if text.chars().count() <= cells {
        return text.to_owned();
    }
    let kept: String = text.chars().take(cells.saturating_sub(1)).collect();
    format!("{kept}…")
}

fn truncate_center(text: &str, cells: usize) -> String {
    let len = text.chars().count();
    if len <= cells {
        return text.to_owned();
    }
    let keep = cells.saturating_sub(1);
    let head: String = text.chars().take(keep - keep / 2).collect();
    let tail: String = text.chars().skip(len - keep / 2).collect();
    format!("{head}…{tail}")
}

/// Ejects the disk behind an external volume, or unmounts a network share.
///
/// # Errors
/// Returns [`PanelError::Unsupported`] if `mount_point` is `/` or not under `/Volumes/`,
/// or [`PanelError::Io`] if ejecting or unmounting fails.
pub fn eject_volume(mount_point: &str) -> PanelResult<()> {
    if !mount_point.starts_with("/Volumes/") || mount_point == "/Volumes/" {
        return Err(PanelError::Unsupported(
            "only external volumes under /Volumes/ can be ejected",
        ));
    }
    let device = stat_volume(Path::new(mount_point))
        .map(|vol| vol.device_name)
        .unwrap_or_default();
    let (program, verb) = unmount_command(&device);
    let output = Command::new(program)
        .args(verb)
        .arg(mount_point)
        .output()
        .map_err(|e| PanelError::Io(format!("{program}: {e}")))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(PanelError::Io(stderr.trim().to_owned()))
    }
}

/// `diskutil` only finds disks; network shares such as `//user@host/share` need `umount`.
fn unmount_command(device: &str) -> (&'static str, Option<&'static str>) {
    if device.starts_with("/dev/") {
        ("/usr/sbin/diskutil", Some("eject"))
    } else {
        ("/sbin/umount", None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_location_menu_rows_in_f2old_order_and_columns() {
        let bookmarks = vec![BookmarkEntry {
            title: "R&D".to_owned(),
            location: "/Users/me/R&D".to_owned(),
            hotkey: Some('1'),
        }];
        let items = build_change_location_menu(Some("/tmp".to_owned()), &bookmarks, &[]);
        assert_eq!(
            items[0],
            LocationItem::OtherPanel {
                label: "/tmp".to_owned()
            }
        );
        assert!(matches!(items[1], LocationItem::Home(_)));
        assert!(
            items.iter().any(
                |i| matches!(i, LocationItem::Volume { mount_point, .. } if mount_point == "/")
            )
        );
        assert_eq!(items[items.len() - 3], LocationItem::Section("System"));
        assert_eq!(items[items.len() - 2], LocationItem::ConnectAddress);
        assert_eq!(items.last(), Some(&LocationItem::TasksPanel));

        let home = PathBuf::from("/Users/me");
        let rows = vec![
            LocationItem::OtherPanel {
                label: "/Users/me/Projects/F9".to_owned(),
            },
            LocationItem::Home(home.clone()),
            LocationItem::Volume {
                mount_point: "/".to_owned(),
                device: "/dev/disk3s1s1".to_owned(),
                total_bytes: 1_000_000_000_000,
                available_bytes: 70_900_000_000,
                read_only: true,
            },
            LocationItem::Volume {
                mount_point: "/Volumes/Archive".to_owned(),
                device: "/dev/disk5s1".to_owned(),
                total_bytes: 811_500_000,
                available_bytes: 78_000_000,
                read_only: false,
            },
            LocationItem::Section("Bookmarks"),
            LocationItem::Bookmark(bookmarks[0].clone()),
            LocationItem::Section("System"),
            LocationItem::ConnectAddress,
            LocationItem::TasksPanel,
        ];
        assert_eq!(
            location_menu_labels(&rows, Some(&home)),
            [
                "&-    ~/Projects/F9 │               │ Other panel    ",
                "&~                ~ │               │ Home           ",
                "&/                / │ 865.3G/0.91T  │ !/dev/disk3s1s1",
                "  /Volumes/Archive │ 699.5M/773.9M │  /dev/disk5s1  ",
                "Bookmarks",
                "&1  R&&D",
                "System",
                "   Connect to Address\u{2026}",
                "   Task Manager (Processes)",
            ]
        );
        assert!(rows[3].is_ejectable() && !rows[2].is_ejectable());
        assert!(matches!(eject_volume("/"), Err(PanelError::Unsupported(_))));
        assert_eq!(
            unmount_command("/dev/disk5s1"),
            ("/usr/sbin/diskutil", Some("eject"))
        );
        assert_eq!(
            unmount_command("//alice@hass/app_configs"),
            ("/sbin/umount", None)
        );
    }
}
