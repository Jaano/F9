use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use proptest::prelude::*;

use super::*;
use crate::transfer_job::{
    Conflict, ConflictAnswer, FailureChoice, JobMonitor, Node, ProtectedAnswer, Protection,
    TransferRoute, WriteMode,
};

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|&name| name.to_owned()).collect()
}

#[test]
fn detects_the_masks_names_share() {
    let cases: &[(&[&str], Option<&str>)] = &[
        (
            &[
                "seb_EE37_2020-10-15_2021-09-27.csv",
                "seb_EE37_2021-09-30_2022-09-23.csv",
            ],
            Some("seb_EE37_{date1:YYYY-MM-DD}_{date2:YYYY-MM-DD}.csv"),
        ),
        (
            &["example_29-02-2024.txt", "example_01-03-2025.txt"],
            Some("example_{date:DD-MM-YYYY}.txt"),
        ),
        (&["example_29-02-2023.txt", "example_01-03-2025.txt"], None),
        (&["IMG_001.jpg", "IMG_002.jpg"], Some("IMG_{n}.jpg")),
        (&["IMG_1_a.jpg", "IMG_2_b.jpg"], Some("IMG_{n}_{s}.jpg")),
        (&["N123.txt", "N124.txt"], Some("N{n}.txt")),
        (&["item1px.png", "item2px.png"], Some("item{n}px.png")),
        (&["AA.txt", "AB.txt"], Some("A{s}.txt")),
        (
            &["release_v1.2.0.zip", "release_v1.11.3.zip"],
            Some("release_v{n1}.{n2}.{n3}.zip"),
        ),
        (
            &["backup_1.tar.gz", "backup_2.tar.gz"],
            Some("backup_{n}.tar.gz"),
        ),
        (&[".env_local", ".env_test"], Some(".env_{s}")),
        (&["known_hosts.old", "known_hosts"], Some("known_hosts{s}")),
        (&["bazarr.log.1", "bazarr.log.2"], Some("bazarr.log.{n}")),
        (
            &[
                "sdc-kernel-errors.txt",
                "sdc-smart-after-20261102.txt",
                "sdc-smart-before-20261026.txt",
            ],
            Some("sdc-{s1}-{s2}.txt"),
        ),
        (
            &[
                "2026-12-01-hass-app_core_a.log",
                "2026-12-02-hass-app_addon_b.log",
            ],
            Some("{date:YYYY-MM-DD}-hass-app_{s1}_{s2}.log"),
        ),
        (&["001.jpg", "002.jpg"], None),
        (&["alpha.txt", "beta.txt"], None),
        (&["cat", "caterpillar"], None),
        (&["report_01.txt", "report_02.csv"], None),
        (&["only.txt"], None),
    ];
    for (files, expected) in cases {
        let found = SourcePattern::detect(&names(files));
        assert_eq!(
            found.as_ref().map(SourcePattern::mask),
            *expected,
            "{files:?}"
        );
    }
}

fn renamed(source: &SourcePattern, mask: &str, files: &[String]) -> Vec<String> {
    let mask = NewMask::parse(mask, source).unwrap_or_else(|error| panic!("{mask}: {error}"));
    files
        .iter()
        .enumerate()
        .map(|(row, name)| {
            mask.expand(source, row, name)
                .unwrap_or_else(|| "-".to_owned())
        })
        .collect()
}

#[test]
fn masks_build_new_names() {
    let files = names(&[
        "seb_2020-10-15_2021-09-27.csv",
        "seb_2021-09-30_2022-09-23.csv",
    ]);
    let dates = SourcePattern::detect(&files).unwrap();
    for (mask, first) in [
        (
            "S_{date2:DD.MM.YYYY}_{date1:YYYYMMDD}",
            "S_27.09.2021_20201015",
        ),
        ("S_YYYY.MM.DD_DD-MM-YYYY", "S_2020.10.15_27-09-2021"),
        (
            "{date2}_{c:+10}_{name}",
            "2021-09-27_11_seb_2020-10-15_2021-09-27.csv",
        ),
        (r"\{x\}_\YYYY-MM-DD_{date1}", "{x}_YYYY-MM-DD_2020-10-15"),
    ] {
        assert_eq!(renamed(&dates, mask, &files)[0], first);
    }
    for mask in [
        "",
        "{date3}",
        "S_YYYY-MM-DD",
        "{date1}_YYYY-MM-DD",
        "abc\\",
        "abc{n",
        "abc}",
        "a{}",
        "{n}",
        "{c:foo}",
        "{name:1}",
    ] {
        assert!(NewMask::parse(mask, &dates).is_err(), "{mask}");
    }

    let padded = names(&["IMG0007.jpg", "IMG0099.jpg"]);
    let numbers = SourcePattern::detect(&padded).unwrap();
    assert_eq!(renamed(&numbers, "{n:-1}|{n:+1}", &padded)[1], "0098|0100");

    let mixed = names(&["foo-bar-123.txt", "readme", "baz-qux-456.txt"]);
    let custom = SourcePattern::parse("{s1}-{s2}-{n}.txt", &mixed).unwrap();
    assert_eq!(
        renamed(&custom, "{n:+1}_{s2}_{s1}", &mixed),
        ["124_bar_foo", "-", "457_qux_baz"]
    );
    let tails = names(&["known_hosts", "known_hosts.old"]);
    let tail = SourcePattern::parse("known_hosts{s}", &tails).unwrap();
    assert_eq!(renamed(&tail, "ssh{s}", &tails), ["ssh", "ssh.old"]);
    for mask in [
        "",
        "a_{n",
        "{s}_{s}",
        "{n}{n1}",
        "{date}{date1}",
        "{n:+1}",
        "{what}",
        "a{name}",
    ] {
        assert!(SourcePattern::parse(mask, &files).is_err(), "{mask}");
    }
    assert!(dates.guide().starts_with("{date1}  First date"));
    assert!(SourcePattern::whole_names(2).guide().starts_with("{name}"));
}

#[test]
fn plan_marks_rows_and_allows_collisions() {
    let files = names(&["a_1.txt", "a_2.txt", "other"]);
    let existing = names(&["a_1.txt", "a_2.txt", "other", "B_2.txt"]);
    let source = SourcePattern::parse("a_{n}.txt", &files).unwrap();
    let plan =
        |mask: &str, sensitive| RenamePlan::build(&files, &existing, Ok(&source), mask, sensitive);
    let statuses = |plan: &RenamePlan| {
        plan.rows
            .iter()
            .map(|row| row.status.clone())
            .collect::<Vec<_>>()
    };

    let exists = plan("b_{n}.txt", false);
    assert_eq!(
        statuses(&exists),
        [RowStatus::Ready, RowStatus::Exists, RowStatus::Unmatched]
    );
    assert!(exists.can_rename());
    assert_eq!(
        exists.summary(),
        "3 selected · 2 changes · 1 collisions · 1 unmatched"
    );
    assert_eq!(plan("b_{n}.txt", true).rows[1].status, RowStatus::Ready);

    let same = plan("z", false);
    assert_eq!(same.rows[0].status, RowStatus::Duplicate);
    // The name of an item that is renamed away is free.
    assert_eq!(plan("a_{n:+1}.txt", false).rows[0].status, RowStatus::Ready);
    let unchanged = plan("a_{n}.txt", false);
    assert!(!unchanged.can_rename() && unchanged.rows[0].status == RowStatus::Unchanged);
    let invalid = plan("x/{n}", false);
    assert!(!invalid.can_rename() && invalid.problem().unwrap().contains("invalid"));
    assert!(plan("{bad}", false).error.is_some());
}

/// A folder in memory: each name holds the name it started with.
#[derive(Default)]
struct Folder {
    files: BTreeMap<String, String>,
    fail: Option<String>,
    once: bool,
    denied: bool,
}

impl Folder {
    fn new(list: &[&str]) -> Self {
        Self {
            files: list
                .iter()
                .map(|&name| (name.to_owned(), name.to_owned()))
                .collect(),
            ..Self::default()
        }
    }

    fn holds(&self) -> Vec<(&str, &str)> {
        self.files
            .iter()
            .map(|(name, content)| (name.as_str(), content.as_str()))
            .collect()
    }
}

fn node(name: &str) -> Node {
    Node {
        path: name.to_owned(),
        name: name.to_owned(),
        ..Node::default()
    }
}

impl TransferRoute for Folder {
    fn children(&mut self, _folder: &Node) -> PanelResult<Vec<Node>> {
        Ok(Vec::new())
    }

    fn existing(&mut self, path: &str) -> Option<Node> {
        self.files.contains_key(path).then(|| node(path))
    }

    fn join(&self, _folder: &str, name: &str) -> String {
        name.to_owned()
    }

    fn make_dir(&mut self, _from: &Node, _to: &str) -> PanelResult<()> {
        Ok(())
    }

    fn copy(
        &mut self,
        _from: &Node,
        _to: &str,
        _mode: WriteMode,
        _observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        Ok(())
    }

    fn remove_target(&mut self, target: &Node) -> PanelResult<()> {
        self.files.remove(&target.path);
        Ok(())
    }

    fn remove_source(&mut self, _node: &Node) -> PanelResult<()> {
        Ok(())
    }

    fn rename(&mut self, from: &Node, to: &str, replace: bool) -> PanelResult<bool> {
        if self.denied {
            return Err(PanelError::PermissionDenied(to.to_owned()));
        }
        if self.fail.as_deref() == Some(to) {
            if self.once {
                self.fail = None;
            }
            return Err(PanelError::Io("refused".to_owned()));
        }
        if !replace && self.files.contains_key(to) {
            return Err(PanelError::AlreadyExists(to.to_owned()));
        }
        let content = self
            .files
            .remove(&from.path)
            .ok_or_else(|| PanelError::NotFound(from.path.clone()))?;
        self.files.insert(to.to_owned(), content);
        Ok(true)
    }
}

#[derive(Default)]
struct Answers(Mutex<VecDeque<ConflictAnswer>>, Mutex<usize>);

impl Answers {
    fn of(list: &[ConflictAnswer]) -> Self {
        Self(Mutex::new(list.iter().cloned().collect()), Mutex::new(0))
    }
}

impl TransferObserver for Answers {
    fn on_scan(&self, _path: &str) {}
    fn on_total_ready(&self, _total_bytes: u64, _total_files: usize) {}
    fn on_file_start(&self, _source: &str, _destination: &str, _file_size: u64) {}
    fn on_bytes_transferred(&self, _delta: u64) {}
    fn on_file_complete(&self, _file_size: u64) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

impl JobMonitor for Answers {
    fn conflict(&self, _conflict: &Conflict) -> (ConflictAnswer, bool) {
        *self.1.lock().unwrap() += 1;
        let answer = self.0.lock().unwrap().pop_front();
        (answer.unwrap_or(ConflictAnswer::Cancel), false)
    }

    fn protected(&self, _node: &Node, _why: Protection) -> ProtectedAnswer {
        ProtectedAnswer::Cancel
    }

    fn failed(&self, _path: &str, _error: &str) -> FailureChoice {
        FailureChoice::Skip
    }

    fn advance(&self, _bytes: u64, _files: usize) {}
}

fn run(folder: &mut Folder, pairs: &[(&str, &str)], answers: &Answers) -> RenameReport {
    let renames = pairs
        .iter()
        .map(|&(from, to)| (node(from), to.to_owned()))
        .collect();
    run_rename(folder, "", renames, true, folder.denied, answers)
}

#[test]
fn renames_swaps_chains_and_asks_about_taken_names() {
    let none = Answers::default();
    let mut folder = Folder::new(&["a", "b", "c", "d"]);
    let report = run(
        &mut folder,
        &[("a", "b"), ("b", "c"), ("c", "a"), ("d", "e")],
        &none,
    );
    assert_eq!(report.renamed.len(), 4);
    assert_eq!(
        folder.holds(),
        [("a", "c"), ("b", "a"), ("c", "b"), ("e", "d")]
    );

    // A failure inside a cycle undoes the cycle and leaves no temporary name.
    let mut folder = Folder::new(&["a", "b"]);
    folder.fail = Some("b".to_owned());
    folder.once = true;
    let report = run(&mut folder, &[("a", "b"), ("b", "a")], &none);
    assert_eq!(folder.holds(), [("a", "a"), ("b", "b")]);
    assert_eq!(report.unfinished, ["a", "b"]);
    assert_eq!(report.failures[0].current, report.failures[0].original);

    // A skipped item keeps its name, so the item that wanted it is asked about too.
    let mut folder = Folder::new(&["a", "b", "x"]);
    let skip = Answers::of(&[ConflictAnswer::Skip, ConflictAnswer::Skip]);
    let report = run(&mut folder, &[("a", "b"), ("b", "x")], &skip);
    assert_eq!((report.skipped, *skip.1.lock().unwrap()), (2, 2));
    assert_eq!(folder.holds(), [("a", "a"), ("b", "b"), ("x", "x")]);

    let mut folder = Folder::new(&["a", "b", "x"]);
    let answers = Answers::of(&[
        ConflictAnswer::Overwrite,
        ConflictAnswer::Rename(String::new()),
    ]);
    run(&mut folder, &[("a", "x"), ("b", "x")], &answers);
    assert_eq!(folder.holds(), [("x", "a"), ("x (2)", "b")]);

    let mut folder = Folder::new(&["a", "x"]);
    let report = run(&mut folder, &[("a", "x")], &Answers::default());
    assert!(report.cancelled && folder.holds() == [("a", "a"), ("x", "x")]);

    let mut folder = Folder::new(&["a", "b"]);
    folder.denied = true;
    let report = run(&mut folder, &[("a", "b"), ("b", "a")], &none);
    let steps: Vec<_> = report
        .denied
        .iter()
        .map(|step| (step.from.as_str(), step.to.as_str()))
        .collect();
    assert_eq!(steps.len(), 3);
    assert_eq!((steps[0].0, steps[2].1), ("a", "b"));
    assert_eq!(steps[0].1, steps[2].0);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn detected_masks_rebuild_their_names(
        files in prop::collection::vec("[abv0-9_. é\\-{}\\\\]{1,14}", 2..6)
    ) {
        if let Some(source) = SourcePattern::detect(&files) {
            prop_assert_eq!(renamed(&source, source.mask(), &files), files);
        }
    }

    #[test]
    fn renaming_loses_nothing_and_leaves_no_temporary_name(
        targets in prop::collection::vec("[a-h]", 1..6),
        answers in prop::collection::vec(0_u8..3, 0..12),
        fail in prop::option::of("[a-h]"),
        once in any::<bool>(),
    ) {
        let start = ["a", "b", "c", "d", "e", "f"];
        let mut folder = Folder::new(&start);
        folder.fail = fail;
        folder.once = once;
        let pairs: Vec<(&str, &str)> = start
            .iter()
            .copied()
            .zip(targets.iter().map(String::as_str))
            .collect();
        let mut overwrites = 0;
        let answers: Vec<_> = answers
            .iter()
            .map(|answer| match answer {
                0 => ConflictAnswer::Skip,
                1 => ConflictAnswer::Rename(String::new()),
                _ => {
                    overwrites += 1;
                    ConflictAnswer::Overwrite
                }
            })
            .collect();
        run(&mut folder, &pairs, &Answers::of(&answers));
        prop_assert!(folder.files.keys().all(|name| !name.starts_with('.')));
        prop_assert!(folder.files.len() + overwrites >= start.len());
    }
}
