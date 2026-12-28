//! The Copy, Move and Delete engine. It runs on a worker thread and asks its [`JobMonitor`]
//! about existing files and failures.

use std::collections::HashSet;

use f9_contracts::{PanelError, PanelResult, TransferObserver};

use crate::FileMask;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NodeKind {
    #[default]
    File,
    Folder,
    Link,
}

/// One item of either end of a transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
    pub path: String,
    pub name: String,
    pub kind: NodeKind,
    pub size: u64,
    /// Seconds since the Unix epoch, when the panel knows them.
    pub modified: Option<i64>,
    pub read_only: bool,
}

/// How a file is written to its destination.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WriteMode {
    #[default]
    Create,
    Replace,
    Append,
    Resume,
}

/// What to do with destinations that already exist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExistingPolicy {
    #[default]
    Ask,
    Overwrite,
    Skip,
    Rename,
    Append,
    Resume,
    Newer,
}

/// An existing destination the user has to decide about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub source: Node,
    pub target: Node,
    pub can_append: bool,
    pub can_resume: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictAnswer {
    Overwrite,
    Skip,
    /// A new name in the same folder; empty picks a free one.
    Rename(String),
    Append,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedAnswer {
    Yes,
    All,
    Skip,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureChoice {
    Retry,
    Skip,
    SkipAll,
    Cancel,
}

/// Why a delete needs confirmation before it goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    ReadOnly,
    NotEmpty,
}

/// The two ends of a transfer, or the one end of a delete.
pub trait TransferRoute {
    /// The items inside a source folder.
    fn children(&mut self, folder: &Node) -> PanelResult<Vec<Node>>;
    /// The destination item at `path`, if there is one.
    fn existing(&mut self, path: &str) -> Option<Node>;
    fn join(&self, folder: &str, name: &str) -> String;
    /// Whether `to` names `from` itself under another letter case, so that a move renames it.
    fn same_entry(&mut self, from: &Node, to: &str) -> bool {
        let _ = (from, to);
        false
    }
    /// Whether `to` is `from` itself or lies inside it.
    fn overlaps(&mut self, from: &Node, to: &str) -> bool {
        let _ = (from, to);
        false
    }
    fn make_dir(&mut self, from: &Node, to: &str) -> PanelResult<()>;
    /// Runs after the contents of a folder, to copy its metadata.
    fn finish_dir(&mut self, from: &Node, to: &str) -> PanelResult<()> {
        let _ = (from, to);
        Ok(())
    }
    fn copy(
        &mut self,
        from: &Node,
        to: &str,
        mode: WriteMode,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()>;
    /// Removes a destination of another kind that the user chose to replace.
    fn remove_target(&mut self, target: &Node) -> PanelResult<()>;
    /// Removes a source file, or a source folder that is empty.
    fn remove_source(&mut self, node: &Node) -> PanelResult<()>;
    /// Moves without copying. `Ok(false)` when this end cannot.
    fn rename(&mut self, from: &Node, to: &str, replace: bool) -> PanelResult<bool> {
        let _ = (from, to, replace);
        Ok(false)
    }
    fn can_append(&self) -> bool {
        false
    }
}

/// Watches a job and answers its questions. Each question blocks the job.
pub trait JobMonitor: TransferObserver {
    fn conflict(&self, conflict: &Conflict) -> (ConflictAnswer, bool);
    fn protected(&self, node: &Node, why: Protection) -> ProtectedAnswer;
    fn failed(&self, path: &str, error: &str) -> FailureChoice;
    /// Counts items that need no further work, such as skipped or renamed ones.
    fn advance(&self, bytes: u64, files: usize);
}

#[derive(Debug, Clone, Default)]
pub struct TransferOptions {
    pub is_move: bool,
    pub existing: ExistingPolicy,
    pub confirm_read_only: bool,
    pub filter: Option<FileMask>,
    /// Leave items that need administrator rights in [`JobReport::denied`] without asking.
    pub defer_denied: bool,
}

/// One selected item and where it goes.
#[derive(Debug, Clone)]
pub struct TransferItem {
    pub from: Node,
    pub to: String,
}

#[derive(Debug, Clone, Default)]
pub struct JobReport {
    pub completed: usize,
    pub skipped: usize,
    pub cancelled: bool,
    /// Items that need administrator rights, with their destinations.
    pub denied: Vec<(Node, String)>,
    /// Names of the selected items that were not wholly processed.
    pub unfinished: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Totals {
    bytes: u64,
    files: usize,
}

/// Why the current item stopped.
struct Cancelled;

type Step = Result<bool, Cancelled>;

struct Job<'a, R: TransferRoute + ?Sized> {
    route: &'a mut R,
    monitor: &'a dyn JobMonitor,
    options: TransferOptions,
    remembered: Option<ConflictAnswer>,
    skip_failures: bool,
    all_protected: HashSet<u8>,
    report: JobReport,
    /// Path of the item whose move only changes its letter case.
    renaming: Option<String>,
}

impl<R: TransferRoute + ?Sized> Job<'_, R> {
    fn check(&self) -> Result<(), Cancelled> {
        if self.monitor.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    /// Runs `action` until it succeeds or the user gives up on it. `Ok(false)` means given up;
    /// `denied` receives whether the system refused access.
    fn attempt(
        &mut self,
        path: &str,
        mut action: impl FnMut(&mut R, &dyn JobMonitor) -> PanelResult<()>,
        denied: &mut bool,
    ) -> Step {
        loop {
            self.check()?;
            let error = match action(self.route, self.monitor) {
                Ok(()) => return Ok(true),
                Err(PanelError::Cancelled) => return Err(Cancelled),
                Err(PanelError::PermissionDenied(_)) if self.options.defer_denied => {
                    *denied = true;
                    return Ok(false);
                }
                Err(error) => error,
            };
            if !self.skip_failures {
                match self.monitor.failed(path, &error.to_string()) {
                    FailureChoice::Retry => continue,
                    FailureChoice::Skip => {}
                    FailureChoice::SkipAll => self.skip_failures = true,
                    FailureChoice::Cancel => return Err(Cancelled),
                }
            }
            self.report.skipped += 1;
            return Ok(false);
        }
    }

    fn target(&mut self, node: &Node, to: &str) -> Option<Node> {
        if self.renaming.as_deref() == Some(node.path.as_str()) {
            None
        } else {
            self.route.existing(to)
        }
    }

    fn measure(&mut self, node: &Node) -> Totals {
        if self.monitor.is_cancelled() {
            return Totals::default();
        }
        if node.kind != NodeKind::Folder {
            let wanted = self.wanted(node);
            return Totals {
                bytes: if wanted { node.size } else { 0 },
                files: usize::from(wanted),
            };
        }
        self.monitor.on_scan(&node.path);
        let mut totals = Totals::default();
        for child in self.route.children(node).unwrap_or_default() {
            let inner = self.measure(&child);
            totals.bytes += inner.bytes;
            totals.files += inner.files;
        }
        totals
    }

    fn wanted(&self, node: &Node) -> bool {
        self.options
            .filter
            .as_ref()
            .is_none_or(|filter| filter.is_match(&node.name))
    }

    /// Transfers `node` to `to`. `Ok(true)` when nothing of it was left out.
    fn transfer(&mut self, node: &Node, to: &str, totals: Option<Totals>) -> Step {
        self.check()?;
        if node.kind == NodeKind::Folder {
            self.folder(node, to, totals)
        } else {
            self.file(node, to)
        }
    }

    fn folder(&mut self, node: &Node, to: &str, totals: Option<Totals>) -> Step {
        let mut to = to.to_owned();
        let mut existing = self.target(node, &to);
        while let Some(target) = existing.clone()
            && target.kind != NodeKind::Folder
        {
            match self.resolve(node, &target) {
                ConflictAnswer::Overwrite => {
                    let mut denied = false;
                    if !self.attempt(&to, |route, _| route.remove_target(&target), &mut denied)? {
                        return Ok(false);
                    }
                    existing = None;
                }
                ConflictAnswer::Rename(name) => {
                    to = self.renamed(&to, &name);
                    existing = self.route.existing(&to);
                }
                ConflictAnswer::Cancel => return Err(Cancelled),
                _ => return Ok(self.skip(totals.unwrap_or_default())),
            }
        }
        if existing.is_none() && self.options.is_move && self.options.filter.is_none() {
            let mut moved = false;
            let mut denied = false;
            let attempted = self.attempt(
                &node.path,
                |route, _| {
                    moved = route.rename(node, &to, false)?;
                    Ok(())
                },
                &mut denied,
            )?;
            if moved {
                let totals = totals.unwrap_or_default();
                self.monitor.advance(totals.bytes, totals.files);
                return Ok(true);
            }
            if !attempted {
                return Ok(self.give_up(node, &to, denied));
            }
        }
        if existing.is_none() {
            let mut denied = false;
            if !self.attempt(&to, |route, _| route.make_dir(node, &to), &mut denied)? {
                return Ok(self.give_up(node, &to, denied));
            }
        }
        let mut children = Vec::new();
        let mut denied = false;
        let listed = self.attempt(
            &node.path,
            |route, _| {
                children = route.children(node)?;
                Ok(())
            },
            &mut denied,
        )?;
        if !listed {
            return Ok(self.give_up(node, &to, denied));
        }
        let mut whole = true;
        for child in children {
            let destination = self.route.join(&to, &child.name);
            whole &= self.transfer(&child, &destination, None)?;
        }
        let mut denied = false;
        self.attempt(&to, |route, _| route.finish_dir(node, &to), &mut denied)?;
        if whole && self.options.is_move {
            let mut denied = false;
            whole = self.attempt(
                &node.path,
                |route, _| route.remove_source(node),
                &mut denied,
            )?;
        }
        Ok(whole)
    }

    fn file(&mut self, node: &Node, to: &str) -> Step {
        let size = Totals {
            bytes: node.size,
            files: 1,
        };
        if !self.wanted(node) {
            return Ok(false);
        }
        let mut to = to.to_owned();
        let mut mode = WriteMode::Create;
        let mut replaced = None;
        while let Some(target) = self.target(node, &to) {
            match self.resolve(node, &target) {
                ConflictAnswer::Skip => return Ok(self.skip(size)),
                ConflictAnswer::Cancel => return Err(Cancelled),
                ConflictAnswer::Rename(name) => {
                    to = self.renamed(&to, &name);
                    continue;
                }
                ConflictAnswer::Overwrite => mode = WriteMode::Replace,
                ConflictAnswer::Append => mode = WriteMode::Append,
                ConflictAnswer::Resume => mode = WriteMode::Resume,
            }
            if target.read_only
                && self.options.confirm_read_only
                && !self.allowed(&target, Protection::ReadOnly)?
            {
                return Ok(self.skip(size));
            }
            replaced = Some(target);
            break;
        }
        if let Some(target) = replaced
            && target.kind == NodeKind::Folder
        {
            let mut denied = false;
            if !self.attempt(&to, |route, _| route.remove_target(&target), &mut denied)? {
                return Ok(self.give_up(node, &to, denied));
            }
            mode = WriteMode::Create;
        }
        if self.options.is_move && matches!(mode, WriteMode::Create | WriteMode::Replace) {
            let mut moved = false;
            let mut denied = false;
            let attempted = self.attempt(
                &node.path,
                |route, _| {
                    moved = route.rename(node, &to, mode == WriteMode::Replace)?;
                    Ok(())
                },
                &mut denied,
            )?;
            if moved {
                self.monitor.advance(size.bytes, size.files);
                self.report.completed += 1;
                return Ok(true);
            }
            if !attempted {
                return Ok(self.give_up(node, &to, denied));
            }
        }
        let mut denied = false;
        let copied = self.attempt(
            &node.path,
            |route, monitor| route.copy(node, &to, mode, monitor),
            &mut denied,
        )?;
        if !copied {
            return Ok(self.give_up(node, &to, denied));
        }
        self.report.completed += 1;
        if self.options.is_move {
            let mut denied = false;
            return self.attempt(
                &node.path,
                |route, _| route.remove_source(node),
                &mut denied,
            );
        }
        Ok(true)
    }

    fn give_up(&mut self, node: &Node, to: &str, denied: bool) -> bool {
        if denied {
            self.report.denied.push((node.clone(), to.to_owned()));
        }
        false
    }

    fn skip(&mut self, totals: Totals) -> bool {
        self.monitor.advance(totals.bytes, totals.files);
        self.report.skipped += 1;
        false
    }

    /// The answer for an existing `target`, from the options, an earlier answer or the user.
    fn resolve(&mut self, source: &Node, target: &Node) -> ConflictAnswer {
        let files = source.kind != NodeKind::Folder && target.kind != NodeKind::Folder;
        let can_append = files && self.route.can_append();
        let can_resume = can_append && target.size < source.size;
        let newer = || match (source.modified, target.modified) {
            (Some(new), Some(old)) if new <= old => ConflictAnswer::Skip,
            _ => ConflictAnswer::Overwrite,
        };
        let answer = match self.options.existing {
            ExistingPolicy::Ask => {
                if let Some(answer) = self.remembered.clone() {
                    answer
                } else {
                    let conflict = Conflict {
                        source: source.clone(),
                        target: target.clone(),
                        can_append,
                        can_resume,
                    };
                    let (answer, remember) = self.monitor.conflict(&conflict);
                    if remember {
                        self.remembered = Some(match &answer {
                            ConflictAnswer::Rename(_) => ConflictAnswer::Rename(String::new()),
                            other => other.clone(),
                        });
                    }
                    answer
                }
            }
            ExistingPolicy::Overwrite => ConflictAnswer::Overwrite,
            ExistingPolicy::Skip => ConflictAnswer::Skip,
            ExistingPolicy::Rename => ConflictAnswer::Rename(String::new()),
            ExistingPolicy::Append => ConflictAnswer::Append,
            ExistingPolicy::Resume => ConflictAnswer::Resume,
            ExistingPolicy::Newer => newer(),
        };
        match answer {
            ConflictAnswer::Append if !can_append => ConflictAnswer::Skip,
            ConflictAnswer::Resume if !can_resume => ConflictAnswer::Skip,
            other => other,
        }
    }

    /// `to` with its last part replaced by `name`, or by the first free numbered name.
    fn renamed(&mut self, to: &str, name: &str) -> String {
        let (folder, old) = to.rsplit_once('/').unwrap_or(("", to));
        let place = |job: &Self, name: &str| {
            if to.contains('/') {
                job.route.join(folder, name)
            } else {
                name.to_owned()
            }
        };
        if !name.is_empty() && name != old {
            return place(self, name);
        }
        let (stem, extension) = match old.rfind('.') {
            Some(dot) if dot > 0 => old.split_at(dot),
            _ => (old, ""),
        };
        let mut number = 2;
        loop {
            let candidate = place(self, &format!("{stem} ({number}){extension}"));
            if self.route.existing(&candidate).is_none() {
                return candidate;
            }
            number += 1;
        }
    }

    fn allowed(&mut self, node: &Node, why: Protection) -> Result<bool, Cancelled> {
        if self.all_protected.contains(&(why as u8)) {
            return Ok(true);
        }
        match self.monitor.protected(node, why) {
            ProtectedAnswer::Yes => Ok(true),
            ProtectedAnswer::All => {
                self.all_protected.insert(why as u8);
                Ok(true)
            }
            ProtectedAnswer::Skip => Ok(false),
            ProtectedAnswer::Cancel => Err(Cancelled),
        }
    }

    /// Removes `node` and everything in it. `Ok(true)` when nothing was kept.
    fn delete(&mut self, node: &Node, confirmed: bool) -> Step {
        self.check()?;
        if node.read_only
            && self.options.confirm_read_only
            && !self.allowed(node, Protection::ReadOnly)?
        {
            self.report.skipped += 1;
            return Ok(false);
        }
        if node.kind == NodeKind::Folder {
            let mut children = Vec::new();
            let mut denied = false;
            let listed = self.attempt(
                &node.path,
                |route, _| {
                    children = route.children(node)?;
                    Ok(())
                },
                &mut denied,
            )?;
            if !listed {
                return Ok(self.give_up(node, "", denied));
            }
            if !confirmed
                && !children.is_empty()
                && self.options.confirm_read_only
                && !self.allowed(node, Protection::NotEmpty)?
            {
                self.report.skipped += 1;
                return Ok(false);
            }
            let mut whole = true;
            for child in children {
                whole &= self.delete(&child, true)?;
            }
            if !whole {
                return Ok(false);
            }
        }
        self.monitor.on_scan(&node.path);
        let mut denied = false;
        let removed = self.attempt(
            &node.path,
            |route, _| route.remove_source(node),
            &mut denied,
        )?;
        if !removed {
            return Ok(self.give_up(node, "", denied));
        }
        if node.kind != NodeKind::Folder {
            self.monitor.advance(node.size, 1);
        }
        self.report.completed += 1;
        Ok(true)
    }
}

fn job<'a, R: TransferRoute + ?Sized>(
    route: &'a mut R,
    monitor: &'a dyn JobMonitor,
    options: TransferOptions,
) -> Job<'a, R> {
    Job {
        route,
        monitor,
        options,
        remembered: None,
        skip_failures: false,
        all_protected: HashSet::new(),
        report: JobReport::default(),
        renaming: None,
    }
}

/// Copies or moves `items`. A scan finds the totals before the first file.
pub fn run_transfer<R: TransferRoute + ?Sized>(
    route: &mut R,
    items: &[TransferItem],
    options: TransferOptions,
    monitor: &dyn JobMonitor,
) -> JobReport {
    let mut job = job(route, monitor, options);
    let totals: Vec<_> = items.iter().map(|item| job.measure(&item.from)).collect();
    let bytes = totals.iter().map(|total| total.bytes).sum();
    let files = totals.iter().map(|total| total.files).sum();
    monitor.on_total_ready(bytes, files);
    for (index, (item, total)) in items.iter().zip(totals).enumerate() {
        let renaming = job.options.is_move
            && job.options.filter.is_none()
            && job.route.same_entry(&item.from, &item.to);
        job.renaming = renaming.then(|| item.from.path.clone());
        let done = if !renaming && job.route.overlaps(&item.from, &item.to) {
            let error = "The destination is the source itself or lies inside it";
            match monitor.failed(&item.from.path, error) {
                FailureChoice::Cancel => Err(Cancelled),
                _ => Ok(job.skip(total)),
            }
        } else {
            job.transfer(&item.from, &item.to, Some(total))
        };
        match done {
            Ok(true) => {}
            Ok(false) => job.report.unfinished.push(item.from.name.clone()),
            Err(Cancelled) => {
                job.report.cancelled = true;
                let rest = items[index..].iter().map(|item| item.from.name.clone());
                job.report.unfinished.extend(rest);
                break;
            }
        }
    }
    job.report
}

/// Removes `nodes`. With `recurse`, folder contents are counted first and removed one by one;
/// without it each item is one removal, as a move to the Trash is.
pub fn run_delete<R: TransferRoute + ?Sized>(
    route: &mut R,
    nodes: &[Node],
    recurse: bool,
    options: TransferOptions,
    monitor: &dyn JobMonitor,
) -> JobReport {
    let mut job = job(route, monitor, options);
    if recurse {
        let totals: Vec<_> = nodes.iter().map(|node| job.measure(node)).collect();
        monitor.on_total_ready(
            totals.iter().map(|total| total.bytes).sum(),
            totals.iter().map(|total| total.files).sum(),
        );
    } else {
        monitor.on_total_ready(0, nodes.len());
    }
    for (index, node) in nodes.iter().enumerate() {
        let done = if recurse {
            job.delete(node, false)
        } else {
            monitor.on_scan(&node.path);
            let mut denied = false;
            job.attempt(
                &node.path,
                |route, _| route.remove_source(node),
                &mut denied,
            )
            .map(|removed| {
                if removed {
                    monitor.advance(0, 1);
                    job.report.completed += 1;
                    true
                } else {
                    job.give_up(node, "", denied)
                }
            })
        };
        match done {
            Ok(true) => {}
            Ok(false) => job.report.unfinished.push(node.name.clone()),
            Err(Cancelled) => {
                job.report.cancelled = true;
                let rest = nodes[index..].iter().map(|node| node.name.clone());
                job.report.unfinished.extend(rest);
                break;
            }
        }
    }
    job.report
}
