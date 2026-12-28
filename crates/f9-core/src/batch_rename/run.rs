//! Carries out a rename plan: asks about taken names first, then renames in an order that
//! never overwrites by accident and leaves nothing under a temporary name.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use f9_contracts::{PanelError, PanelResult};

use super::name_key;
use crate::transfer_job::{
    Conflict, ConflictAnswer, FailureChoice, JobMonitor, Node, NodeKind, TransferRoute,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
const TEMP_PREFIX: &str = ".f9-rename-";

/// One rename of one path, as the elevated helper carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameStep {
    pub from: String,
    pub to: String,
    pub replace: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameFailure {
    pub original: String,
    pub intended: String,
    /// The name the item has now.
    pub current: String,
    pub error: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RenameReport {
    /// Old and new names.
    pub renamed: Vec<(String, String)>,
    pub skipped: usize,
    pub cancelled: bool,
    pub failures: Vec<RenameFailure>,
    /// What still has to run with administrator rights, in order.
    pub denied: Vec<RenameStep>,
    /// Original names of the items that were to be renamed and were not.
    pub unfinished: Vec<String>,
}

struct Item {
    node: Node,
    to: String,
    replace: bool,
    dropped: bool,
}

impl Item {
    fn moves(&self) -> bool {
        !self.dropped && self.to != self.node.name
    }
}

struct Move {
    item: usize,
    from: String,
    to: String,
    replace: bool,
    /// Moves of one cycle succeed or are undone together.
    cycle: Option<usize>,
}

struct Renamer<'a, R: TransferRoute + ?Sized> {
    route: &'a mut R,
    monitor: &'a dyn JobMonitor,
    folder: &'a str,
    case_sensitive: bool,
}

/// `name (2).ext` and so on.
fn numbered(name: &str, number: usize) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem} ({number}).{extension}"),
        _ => format!("{name} ({number})"),
    }
}

impl<R: TransferRoute + ?Sized> Renamer<'_, R> {
    fn key(&self, name: &str) -> String {
        name_key(name, self.case_sensitive)
    }

    fn path(&self, name: &str) -> String {
        self.route.join(self.folder, name)
    }

    fn existing(&mut self, name: &str) -> Option<Node> {
        let path = self.path(name);
        self.route.existing(&path)
    }

    fn free_name(&mut self, name: &str, taken: &HashMap<String, usize>) -> String {
        std::iter::once(name.to_owned())
            .chain((2..).map(|number| numbered(name, number)))
            .find(|candidate| {
                !taken.contains_key(&self.key(candidate)) && self.existing(candidate).is_none()
            })
            .unwrap_or_else(|| name.to_owned())
    }

    /// Settles every new name that is taken. `Err` when the user cancels.
    fn resolve(&mut self, items: &mut [Item], skipped: &mut usize) -> Result<(), ()> {
        let mut remembered: Option<ConflictAnswer> = None;
        loop {
            let mut dropped = false;
            let leaving: HashSet<String> = items
                .iter()
                .filter(|item| item.moves() && self.key(&item.to) != self.key(&item.node.name))
                .map(|item| self.key(&item.node.name))
                .collect();
            let mut claimed: HashMap<String, usize> = HashMap::new();
            for at in 0..items.len() {
                while items[at].moves() {
                    let new = self.key(&items[at].to);
                    if items[at].replace {
                        claimed.insert(new, at);
                        break;
                    }
                    let holder = if let Some(&other) = claimed.get(&new) {
                        Some(Node {
                            name: items[other].to.clone(),
                            path: self.path(&items[other].to),
                            ..items[other].node.clone()
                        })
                    } else if new == self.key(&items[at].node.name) || leaving.contains(&new) {
                        None
                    } else {
                        self.existing(&items[at].to.clone())
                    };
                    let Some(target) = holder else {
                        claimed.insert(new, at);
                        break;
                    };
                    let answer = remembered.clone().unwrap_or_else(|| {
                        let conflict = Conflict {
                            source: items[at].node.clone(),
                            target,
                            can_append: false,
                            can_resume: false,
                        };
                        let (answer, remember) = self.monitor.conflict(&conflict);
                        if remember {
                            remembered = Some(match &answer {
                                ConflictAnswer::Rename(_) => ConflictAnswer::Rename(String::new()),
                                other => other.clone(),
                            });
                        }
                        answer
                    });
                    match answer {
                        ConflictAnswer::Overwrite => items[at].replace = true,
                        ConflictAnswer::Rename(name) => {
                            items[at].to = if name.is_empty() {
                                self.free_name(&items[at].to.clone(), &claimed)
                            } else {
                                name
                            };
                        }
                        ConflictAnswer::Cancel => return Err(()),
                        _ => {
                            items[at].dropped = true;
                            *skipped += 1;
                            dropped = true;
                        }
                    }
                }
            }
            // A skipped item keeps its name, which may now be taken for another.
            if !dropped {
                return Ok(());
            }
        }
    }

    fn temporary(&mut self) -> String {
        loop {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("{TEMP_PREFIX}{}-{seq}", std::process::id());
            if self.existing(&name).is_none() {
                return name;
            }
        }
    }

    /// The renames in an order in which each new name is free, using a temporary name to
    /// open each cycle.
    fn order(&mut self, items: &[Item]) -> Vec<Move> {
        let mut pending: Vec<Move> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.moves())
            .map(|(at, item)| Move {
                item: at,
                from: item.node.name.clone(),
                to: item.to.clone(),
                replace: item.replace,
                cycle: None,
            })
            .collect();
        let mut out = Vec::new();
        let mut cycles: HashMap<usize, usize> = HashMap::new();
        while !pending.is_empty() {
            let holds: HashMap<String, usize> = pending
                .iter()
                .enumerate()
                .map(|(at, step)| (self.key(&step.from), at))
                .collect();
            // The move that must run before the one at `at`.
            let blocker = |renamer: &Self, at: usize| {
                let new = renamer.key(&pending[at].to);
                let holder = holds.get(&new).copied().filter(|&other| other != at);
                holder.or_else(|| {
                    pending[..at]
                        .iter()
                        .position(|step| renamer.key(&step.to) == new)
                })
            };
            if let Some(at) = (0..pending.len()).find(|&at| blocker(self, at).is_none()) {
                let mut step = pending.remove(at);
                step.cycle = cycles.get(&step.item).copied();
                out.push(step);
                continue;
            }
            // Everything waits for something, so following the blockers finds a cycle.
            let mut trail = vec![0];
            let start = loop {
                let Some(next) = blocker(self, trail[trail.len() - 1]) else {
                    break 0;
                };
                if let Some(start) = trail.iter().position(|&at| at == next) {
                    break start;
                }
                trail.push(next);
            };
            let cycle = out.len();
            for &at in &trail[start..] {
                cycles.insert(pending[at].item, cycle);
            }
            let first = trail[start];
            let temporary = self.temporary();
            out.push(Move {
                item: pending[first].item,
                from: std::mem::replace(&mut pending[first].from, temporary.clone()),
                to: temporary,
                replace: false,
                cycle: Some(cycle),
            });
        }
        out
    }

    fn rename(&mut self, node: &Node, from: &str, to: &str, replace: bool) -> PanelResult<()> {
        let source = Node {
            path: self.path(from),
            name: from.to_owned(),
            ..node.clone()
        };
        let target = self.path(to);
        if self.route.rename(&source, &target, replace)? {
            return Ok(());
        }
        // Some ends cannot rename onto an existing item, so it is removed first.
        if replace && let Some(existing) = self.route.existing(&target) {
            if existing.kind == NodeKind::Folder {
                return Err(PanelError::AlreadyExists(
                    "A folder cannot be replaced".to_owned(),
                ));
            }
            self.route.remove_target(&existing)?;
            if self.route.rename(&source, &target, false)? {
                return Ok(());
            }
        }
        Err(PanelError::Unsupported("rename here"))
    }
}

/// The state of the renames that are running.
struct Run<'a> {
    items: &'a [Item],
    moves: Vec<Move>,
    done: Vec<usize>,
    failed_items: HashSet<usize>,
    /// Items that could not go back, with the names they were given instead.
    spare: HashMap<usize, String>,
    errors: Vec<(usize, String)>,
    report: RenameReport,
}

impl Run<'_> {
    /// Whether the step ends its item, rather than parking it under a temporary name.
    fn is_final(&self, step: usize) -> bool {
        self.moves[step].to == self.items[self.moves[step].item].to
    }

    fn current_name(&self, item: usize) -> String {
        if let Some(name) = self.spare.get(&item) {
            return name.clone();
        }
        self.done
            .iter()
            .rev()
            .map(|&step| &self.moves[step])
            .find(|step| step.item == item)
            .map_or_else(
                || self.items[item].node.name.clone(),
                |step| step.to.clone(),
            )
    }

    /// The report, with each failed item under the name it ended up with.
    fn into_report(mut self) -> RenameReport {
        for (item, error) in std::mem::take(&mut self.errors) {
            let failure = RenameFailure {
                original: self.items[item].node.name.clone(),
                intended: self.items[item].to.clone(),
                current: self.current_name(item),
                error,
            };
            self.report.failures.push(failure);
        }
        self.report
    }

    /// Undoes the finished renames of `cycle`, newest first.
    fn roll_back<R: TransferRoute + ?Sized>(&mut self, renamer: &mut Renamer<'_, R>, cycle: usize) {
        for at in (0..self.done.len()).rev() {
            let step = &self.moves[self.done[at]];
            if step.cycle != Some(cycle) {
                continue;
            }
            let (item, from, to) = (step.item, step.from.clone(), step.to.clone());
            match renamer.rename(&self.items[item].node, &to, &from, false) {
                Ok(()) => {
                    self.done.remove(at);
                    let original = &self.items[item].node.name;
                    self.report.renamed.retain(|(old, _)| old != original);
                }
                Err(error) => self.errors.push((item, error.to_string())),
            }
        }
        let members: Vec<usize> = self
            .moves
            .iter()
            .filter(|step| step.cycle == Some(cycle))
            .map(|step| step.item)
            .collect();
        for item in members {
            self.rescue(renamer, item);
        }
    }

    /// Gives an item that could not go back a name the user can recognise.
    fn rescue<R: TransferRoute + ?Sized>(&mut self, renamer: &mut Renamer<'_, R>, item: usize) {
        let current = self.current_name(item);
        if !current.starts_with(TEMP_PREFIX) {
            return;
        }
        let node = &self.items[item].node;
        // Its own name may be the one that is refused, so others are tried too.
        let mut refused = HashMap::new();
        for _ in 0..3 {
            let spare = renamer.free_name(&node.name, &refused);
            if renamer.rename(node, &current, &spare, false).is_ok() {
                self.spare.insert(item, spare);
                break;
            }
            refused.insert(renamer.key(&spare), item);
        }
    }

    fn abandon_cycles<R: TransferRoute + ?Sized>(
        &mut self,
        renamer: &mut Renamer<'_, R>,
        at: usize,
    ) {
        // A cycle is open when some of its moves ran and others did not.
        let open: HashSet<usize> = self.moves[at..]
            .iter()
            .filter_map(|step| step.cycle)
            .collect();
        for cycle in open {
            self.roll_back(renamer, cycle);
        }
    }
}

/// Renames each `(item, new name)` inside `folder`. Skipped items keep their names; cancelling
/// while the questions are asked changes nothing. With `defer_denied`, items that need
/// administrator rights are left in [`RenameReport::denied`].
pub fn run_rename<R: TransferRoute + ?Sized>(
    route: &mut R,
    folder: &str,
    renames: Vec<(Node, String)>,
    case_sensitive: bool,
    defer_denied: bool,
    monitor: &dyn JobMonitor,
) -> RenameReport {
    let mut items: Vec<Item> = renames
        .into_iter()
        .map(|(node, to)| Item {
            node,
            to,
            replace: false,
            dropped: false,
        })
        .collect();
    let mut renamer = Renamer {
        route,
        monitor,
        folder,
        case_sensitive,
    };
    let wanted: Vec<usize> = (0..items.len()).filter(|&at| items[at].moves()).collect();
    monitor.on_total_ready(0, wanted.len());
    let mut report = RenameReport::default();
    if renamer.resolve(&mut items, &mut report.skipped).is_err() {
        report.cancelled = true;
        report.unfinished = wanted
            .iter()
            .map(|&at| items[at].node.name.clone())
            .collect();
        return report;
    }
    monitor.advance(0, report.skipped);
    let mut run = Run {
        moves: renamer.order(&items),
        items: &items,
        done: Vec::new(),
        failed_items: HashSet::new(),
        spare: HashMap::new(),
        errors: Vec::new(),
        report,
    };
    // Names that stay taken because their holder did not move.
    let mut held: HashSet<String> = HashSet::new();
    let mut skip_failures = false;
    let mut at = 0;
    while at < run.moves.len() {
        let (item, from, to, replace, cycle) = {
            let step = &run.moves[at];
            (
                step.item,
                step.from.clone(),
                step.to.clone(),
                step.replace,
                step.cycle,
            )
        };
        if run.failed_items.contains(&item) {
            at += 1;
            continue;
        }
        if monitor.is_cancelled() {
            run.abandon_cycles(&mut renamer, at);
            run.report.cancelled = true;
            break;
        }
        monitor.on_scan(&renamer.path(&from));
        let outcome = if held.contains(&renamer.key(&to)) && !replace {
            Err(PanelError::AlreadyExists(
                "The name is still taken".to_owned(),
            ))
        } else {
            renamer.rename(&items[item].node, &from, &to, replace)
        };
        let error = match outcome {
            Ok(()) => {
                run.done.push(at);
                if run.is_final(at) {
                    let original = items[item].node.name.clone();
                    run.report.renamed.push((original, to));
                    monitor.advance(0, 1);
                }
                at += 1;
                continue;
            }
            Err(PanelError::PermissionDenied(_)) if defer_denied => {
                run.abandon_cycles(&mut renamer, at);
                // The undone steps of an open cycle run again with the rest.
                let restart = cycle.map_or(at, |cycle| {
                    (0..at)
                        .find(|&step| run.moves[step].cycle == Some(cycle))
                        .unwrap_or(at)
                });
                run.report.denied = run.moves[restart..]
                    .iter()
                    .filter(|step| !run.failed_items.contains(&step.item))
                    .map(|step| RenameStep {
                        from: renamer.path(&step.from),
                        to: renamer.path(&step.to),
                        replace: step.replace,
                    })
                    .collect();
                break;
            }
            Err(error) => error.to_string(),
        };
        if !skip_failures {
            match monitor.failed(&renamer.path(&from), &error) {
                FailureChoice::Retry => continue,
                FailureChoice::Skip => {}
                FailureChoice::SkipAll => skip_failures = true,
                FailureChoice::Cancel => {
                    run.abandon_cycles(&mut renamer, at);
                    run.report.cancelled = true;
                    break;
                }
            }
        }
        run.errors.push((item, error));
        let members: Vec<usize> = cycle.map_or_else(
            || vec![item],
            |cycle| {
                run.roll_back(&mut renamer, cycle);
                run.moves
                    .iter()
                    .filter(|step| step.cycle == Some(cycle))
                    .map(|step| step.item)
                    .collect()
            },
        );
        for member in members {
            run.failed_items.insert(member);
            held.insert(renamer.key(&items[member].node.name));
        }
        at += 1;
    }
    let done: HashSet<&str> = run
        .report
        .renamed
        .iter()
        .map(|(old, _)| old.as_str())
        .collect();
    run.report.unfinished = wanted
        .iter()
        .map(|&at| items[at].node.name.clone())
        .filter(|name| !done.contains(name.as_str()))
        .collect();
    run.into_report()
}
