//! Folder facts for the Info panel: git status, `.editorconfig` and the description file.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use f9_contracts::{InfoRow, InfoSection};

/// File names that describe a folder, in order of preference; `ReadMe.*` takes any extension.
const DESCRIPTIONS: [&str; 5] = [
    "dirinfo",
    "file_id.diz",
    "descript.ion",
    "readme.*",
    "read.me",
];
const DESCRIPTION_BYTES: u64 = 64 * 1024;
const DESCRIPTION_LINES: usize = 500;
const CHANGE_LIMIT: usize = 200;
const EDITORCONFIG_KEYS: [&str; 6] = [
    "indent_style",
    "indent_size",
    "end_of_line",
    "charset",
    "trim_trailing_whitespace",
    "insert_final_newline",
];

/// The text of the folder's description file under its name.
#[must_use]
pub fn description_section(dir: &Path) -> Option<InfoSection> {
    let names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let name = DESCRIPTIONS.iter().find_map(|wanted| {
        names
            .iter()
            .filter(|name| {
                let name = name.to_ascii_lowercase();
                wanted
                    .strip_suffix('*')
                    .map_or_else(|| name == *wanted, |stem| name.starts_with(stem))
            })
            .min()
    })?;
    let mut bytes = Vec::new();
    fs::File::open(dir.join(name))
        .ok()?
        .take(DESCRIPTION_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let rows = String::from_utf8_lossy(&bytes)
        .lines()
        .take(DESCRIPTION_LINES)
        .map(|line| InfoRow::Text(line.replace('\t', "    ")))
        .collect();
    Some(InfoSection {
        title: name.clone(),
        rows,
    })
}

/// Whether the file is marked as the outermost one, and its `[*]` properties.
fn parse_editorconfig(text: &str) -> (bool, BTreeMap<String, String>) {
    let mut root = false;
    let mut section = None;
    let mut any_file = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name == "*");
        } else if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().to_ascii_lowercase();
            match section {
                None => root |= key == "root" && value == "true",
                Some(true) => {
                    any_file.insert(key, value);
                }
                Some(false) => {}
            }
        }
    }
    (root, any_file)
}

/// The `.editorconfig` files that apply in `dir` and what they set for every file.
#[must_use]
pub fn editorconfig_section(dir: &Path) -> Option<InfoSection> {
    let mut found = Vec::new();
    for ancestor in dir.ancestors() {
        if let Ok(text) = fs::read_to_string(ancestor.join(".editorconfig")) {
            let (root, properties) = parse_editorconfig(&text);
            found.push((ancestor, properties));
            if root {
                break;
            }
        }
    }
    let (nearest, _) = found.first()?;
    let (root, _) = found.last()?;
    let shown = |path: &Path| path.to_string_lossy().into_owned();
    let mut rows = Vec::new();
    if nearest != root {
        rows.push(InfoRow::Path("Nearest".to_owned(), shown(nearest)));
    }
    rows.push(InfoRow::Path("Root".to_owned(), shown(root)));
    let mut merged = BTreeMap::new();
    for (_, properties) in found.iter().rev() {
        merged.extend(properties.clone());
    }
    rows.extend(EDITORCONFIG_KEYS.iter().filter_map(|key| {
        let value = merged.get(*key)?;
        Some(InfoRow::Field(format!("[*] {key}"), value.clone()))
    }));
    Some(InfoSection {
        title: "EditorConfig".to_owned(),
        rows,
    })
}

/// Commits reachable from `tip` but not from `base`.
fn commits_ahead(repo: &gix::Repository, tip: gix::ObjectId, base: gix::ObjectId) -> Option<usize> {
    let walk = repo.rev_walk([tip]).with_hidden([base]).all().ok()?;
    Some(walk.take_while(Result::is_ok).count())
}

fn upstream_distance(repo: &gix::Repository) -> Option<String> {
    let branch = repo.head_name().ok()??;
    let upstream = repo
        .branch_remote_tracking_ref_name(branch.as_ref(), gix::remote::Direction::Fetch)?
        .ok()?;
    let local = repo.head_id().ok()?.detach();
    let remote = repo
        .find_reference(upstream.as_ref())
        .ok()?
        .peel_to_id()
        .ok()?
        .detach();
    Some(format!(
        "ahead {}, behind {}",
        commits_ahead(repo, local, remote)?,
        commits_ahead(repo, remote, local)?
    ))
}

/// Short status codes of changed paths, staged first as in `git status -s`.
fn changes(
    repo: &gix::Repository,
    interrupt: Arc<AtomicBool>,
) -> Option<BTreeMap<String, [char; 2]>> {
    use gix::diff::index::ChangeRef;
    use gix::status::Item;
    use gix::status::index_worktree::iter::Summary;

    let items = repo
        .status(gix::progress::Discard)
        .ok()?
        .should_interrupt_owned(interrupt)
        .into_iter(Vec::new())
        .ok()?;
    let mut paths = BTreeMap::new();
    for item in items.filter_map(Result::ok) {
        let path = item.location().to_string();
        let (column, code) = match &item {
            Item::TreeIndex(change) => (
                0,
                match change {
                    ChangeRef::Addition { .. } => 'A',
                    ChangeRef::Deletion { .. } => 'D',
                    ChangeRef::Modification { .. } => 'M',
                    ChangeRef::Rewrite { .. } => 'R',
                },
            ),
            Item::IndexWorktree(change) => (
                1,
                match change.summary() {
                    Some(Summary::Added) => '?',
                    Some(Summary::Removed) => 'D',
                    Some(Summary::Modified) => 'M',
                    Some(Summary::TypeChange) => 'T',
                    Some(Summary::Renamed | Summary::Copied) => 'R',
                    Some(Summary::Conflict) => 'U',
                    Some(Summary::IntentToAdd) => 'A',
                    None => continue,
                },
            ),
        };
        let codes = paths.entry(path).or_insert([' ', ' ']);
        codes[column] = code;
        if code == '?' || code == 'U' {
            codes[0] = code;
        }
    }
    Some(paths)
}

/// Branch, distance from upstream and changed files of the repository holding `dir`.
/// Setting `interrupt` abandons the scan.
#[must_use]
pub fn git_section(dir: &Path, interrupt: Arc<AtomicBool>) -> Option<InfoSection> {
    let repo = gix::discover(dir).ok()?;
    let workdir = repo.workdir()?;
    let branch = match repo.head_name().ok()? {
        Some(name) => name.shorten().to_string(),
        None => format!("detached at {}", repo.head_id().ok()?.shorten().ok()?),
    };
    let mut rows = vec![
        InfoRow::Path(
            "Repository".to_owned(),
            workdir.to_string_lossy().into_owned(),
        ),
        InfoRow::Field("Branch".to_owned(), branch),
    ];
    if let Some(distance) = upstream_distance(&repo) {
        rows.push(InfoRow::Field("Upstream".to_owned(), distance));
    }
    match changes(&repo, interrupt) {
        Some(paths) if paths.is_empty() => {
            rows.push(InfoRow::Text("No changes".to_owned()));
        }
        Some(paths) => {
            let hidden = paths.len().saturating_sub(CHANGE_LIMIT);
            rows.extend(
                paths
                    .into_iter()
                    .take(CHANGE_LIMIT)
                    .map(|(path, [staged, work])| InfoRow::Text(format!("{staged}{work} {path}"))),
            );
            if hidden > 0 {
                rows.push(InfoRow::Text(format!("… {hidden} more")));
            }
        }
        None => rows.push(InfoRow::Text("Status is not available".to_owned())),
    }
    Some(InfoSection {
        title: "Git status".to_owned(),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_folder_facts() {
        let dir = std::env::temp_dir().join(format!("f9-folder-info-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let inner = dir.join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(
            dir.join(".editorconfig"),
            "root = true\n[*]\nindent_style = space\nindent_size = 4\n[*.md]\nindent_size = 8\n",
        )
        .unwrap();
        fs::write(inner.join(".editorconfig"), "# local\n[*]\nindent_size=2\n").unwrap();
        fs::write(inner.join("README.md"), "\ttitle\n").unwrap();

        let config = editorconfig_section(&inner).unwrap();
        assert_eq!(
            config.rows[2..],
            [
                InfoRow::Field("[*] indent_style".into(), "space".into()),
                InfoRow::Field("[*] indent_size".into(), "2".into()),
            ]
        );
        let description = description_section(&inner).unwrap();
        assert_eq!(description.title, "README.md");
        assert_eq!(description.rows, [InfoRow::Text("    title".into())]);
        assert!(description_section(&dir).is_none());

        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(&dir)
                .args(["-c", "user.name=F9", "-c", "user.email=f9@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        git(&["remote", "add", "origin", "."]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&["branch", "-q", "--set-upstream-to=origin/main"]);
        git(&["commit", "-qm", "second", "--allow-empty"]);
        fs::write(inner.join("README.md"), "changed\n").unwrap();
        fs::write(dir.join("staged.txt"), "staged\n").unwrap();
        git(&["add", "staged.txt"]);
        fs::write(dir.join("new.txt"), "new\n").unwrap();

        let status = git_section(&inner, Arc::default()).unwrap();
        assert_eq!(
            status.rows[1..],
            [
                InfoRow::Field("Branch".into(), "main".into()),
                InfoRow::Field("Upstream".into(), "ahead 1, behind 0".into()),
                InfoRow::Text(" M inner/README.md".into()),
                InfoRow::Text("?? new.txt".into()),
                InfoRow::Text("A  staged.txt".into()),
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
