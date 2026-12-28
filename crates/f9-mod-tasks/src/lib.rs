//! Statically compiled macOS process panel module (`f9-mod-tasks`, `Ctrl+W`).
//!
//! Lists live macOS processes via `f9_platform`, reports on one for `F3`/`Ctrl+Q`
//! (as virtual text files via `download`), and signals selected ones on `F8`
//! (`delete` with `custom_delete_confirm = true`).

#![forbid(unsafe_code)]

mod report;

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, ModuleClass, ModuleDescriptor, PanelCapabilities,
    PanelEntry, PanelError, PanelInfo, PanelResult, PanelSession, ProcessColumns, TransferObserver,
};
use f9_platform::{
    ProcessInfo, inspect_process, list_pids, process_exists, process_schedule, terminate_process,
    user_name,
};

/// CPU times closer together than this say too little, so the earlier figures stand.
const MIN_SAMPLE: Duration = Duration::from_millis(250);
/// How long `terminate` waits for signalled processes to leave before the list is read again.
const EXIT_WAIT: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
struct CpuSamples {
    taken: Option<Instant>,
    used_ns: HashMap<i32, u64>,
    tenths: HashMap<i32, u32>,
}

impl CpuSamples {
    fn update(&mut self, processes: &[ProcessInfo]) {
        let now = Instant::now();
        let elapsed = self.taken.map(|taken| now.duration_since(taken));
        if elapsed.is_some_and(|elapsed| elapsed < MIN_SAMPLE) {
            return;
        }
        let used_ns: HashMap<i32, u64> = processes
            .iter()
            .filter_map(|p| p.task.map(|task| (p.pid, task.user_ns + task.system_ns)))
            .collect();
        self.tenths = elapsed.map_or_else(HashMap::new, |elapsed| {
            used_ns
                .iter()
                .filter_map(|(pid, used)| {
                    let delta = used.checked_sub(*self.used_ns.get(pid)?)?;
                    let tenths = u128::from(delta) * 1000 / elapsed.as_nanos().max(1);
                    Some((*pid, u32::try_from(tenths).unwrap_or(u32::MAX)))
                })
                .collect()
        });
        self.used_ns = used_ns;
        self.taken = Some(now);
    }
}

/// A process that could not be signalled, with the reason.
#[derive(Debug)]
pub struct KillFailure {
    pub name: String,
    pub error: std::io::Error,
}

/// Active macOS Task Manager virtual panel session (`Ctrl+W`).
#[derive(Debug, Default, Clone)]
pub struct TaskManagerSession {
    cpu: Arc<Mutex<CpuSamples>>,
}

impl TaskManagerSession {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn cpu(&self) -> MutexGuard<'_, CpuSamples> {
        self.cpu.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The report for the `F3` Viewer and `Ctrl+Q` `QuickView` of the row `name`.
    #[must_use]
    pub fn report_for_entry(&self, name: &str) -> Option<String> {
        let pid = Self::parse_pid_from_entry(name)?;
        let info = inspect_process(pid).ok()?;
        let cpu = self.cpu().tenths.get(&pid).copied();
        Some(report::format(&info, process_schedule(pid), cpu))
    }

    /// Parses the PID from a Task Manager entry name (`"sleep [12345]"` -> `12345`).
    #[must_use]
    pub fn parse_pid_from_entry(name: &str) -> Option<i32> {
        name.strip_suffix(']')?.rsplit_once('[')?.1.parse().ok()
    }

    fn entry(info: &ProcessInfo, cpu_tenths: Option<u32>, owner: &str) -> PanelEntry {
        let path = info
            .executable_path
            .as_deref()
            .map_or_else(String::new, |p| p.display().to_string());
        let task = info.task;
        PanelEntry {
            name: format!("{} [{}]", info.name, info.pid).into(),
            size: task.map_or(0, |t| t.rss_bytes),
            packed_size: task.map_or(0, |t| t.virtual_bytes),
            mode: 0o444,
            owner: owner.into(),
            process: Some(Box::new(ProcessColumns {
                pid: info.pid,
                parent_pid: info.ppid,
                cpu_tenths,
                memory_bytes: task.map(|t| t.rss_bytes),
                threads: task.map(|t| t.threads),
                path: path.into(),
            })),
            ..PanelEntry::default()
        }
    }

    /// Sends `SIGTERM`, or `SIGKILL` with `force`, to every named process and returns the
    /// ones it could not signal.
    pub fn terminate(&self, names: &[String], force: bool) -> Vec<KillFailure> {
        let mut failures = Vec::new();
        let mut signalled = Vec::new();
        for name in names {
            let result = Self::parse_pid_from_entry(name)
                .ok_or_else(|| std::io::Error::other("not a process"))
                .and_then(|pid| terminate_process(pid, force).map(|()| pid));
            match result {
                Ok(pid) => signalled.push(pid),
                Err(error) => failures.push(KillFailure {
                    name: name.clone(),
                    error,
                }),
            }
        }
        let deadline = Instant::now() + EXIT_WAIT;
        while Instant::now() < deadline && signalled.iter().any(|&pid| process_exists(pid)) {
            thread::sleep(Duration::from_millis(10));
        }
        failures
    }
}

impl PanelSession for TaskManagerSession {
    fn info(&self) -> PanelInfo {
        PanelInfo {
            module_id: "tasks",
            display_name: "Task Manager".to_owned(),
            host_file: None,
            cur_dir: "tasks://localhost".to_owned(),
            format: "Tasks".to_owned(),
            panel_title: "Processes (Ctrl+W)".to_owned(),
            add_dots: false,
            use_filter: true,
            use_sort_groups: false,
            use_highlighting: false,
            real_names: false,
        }
    }

    fn capabilities(&self) -> PanelCapabilities {
        PanelCapabilities {
            can_copy_out: true,
            can_move_out: false,
            can_copy_in: false,
            can_move_in: false,
            can_rename: false,
            can_delete: true,
            can_make_directory: false,
            custom_delete_confirm: true,
            copy: CopyCapabilities::none(),
            links: LinkCapabilities::none(),
        }
    }

    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
        let pids = list_pids().map_err(|e| PanelError::Io(e.to_string()))?;
        // A process can exit between the listing and its inspection.
        let processes: Vec<ProcessInfo> = pids
            .into_iter()
            .filter_map(|pid| inspect_process(pid).ok())
            .collect();
        let mut cpu = self.cpu();
        cpu.update(&processes);
        let mut owners: HashMap<u32, String> = HashMap::new();
        Ok(processes
            .into_iter()
            .map(|info| {
                let owner = owners
                    .entry(info.uid)
                    .or_insert_with(|| user_name(info.uid));
                let tenths = cpu.tenths.get(&info.pid).copied();
                Self::entry(&info, tenths, owner)
            })
            .collect())
    }

    fn set_directory(&mut self, _dir: &str) -> PanelResult<()> {
        Ok(())
    }

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        _move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        fs::create_dir_all(dest_dir).map_err(|e| PanelError::Io(e.to_string()))?;
        for name in names {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                return Err(PanelError::Cancelled);
            }
            let Some(pid) = Self::parse_pid_from_entry(name) else {
                continue;
            };
            let report = self
                .report_for_entry(name)
                .ok_or_else(|| PanelError::NotFound(name.clone()))?;
            let out_path = dest_dir.join(format!("pid_{pid}.txt"));
            if let Some(obs) = observer {
                obs.on_file_start(name, &out_path.display().to_string(), report.len() as u64);
            }
            fs::write(&out_path, report.as_bytes()).map_err(|e| PanelError::Io(e.to_string()))?;
            if let Some(obs) = observer {
                obs.on_bytes_transferred(report.len() as u64);
                obs.on_file_complete(report.len() as u64);
            }
        }
        Ok(())
    }

    fn upload(
        &self,
        _src_dir: &Path,
        _names: &[String],
        _move_items: bool,
        _observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        Err(PanelError::Unsupported("upload into Task Manager"))
    }

    fn delete(&self, names: &[String], observer: Option<&dyn TransferObserver>) -> PanelResult<()> {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        match self.terminate(names, false).into_iter().next() {
            None => Ok(()),
            Some(failure) => Err(PanelError::Io(format!(
                "{}: {}",
                failure.name, failure.error
            ))),
        }
    }

    fn location_key(&self) -> String {
        "tasks://localhost".to_owned()
    }
}

pub const fn descriptor() -> ModuleDescriptor {
    let _ = f9_platform::descriptor();
    ModuleDescriptor {
        id: "tasks",
        class: ModuleClass::Panel,
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    fn busy_child() -> (Child, i32) {
        let child = Command::new("/usr/bin/yes")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/yes");
        let pid = i32::try_from(child.id()).expect("pid fits i32");
        (child, pid)
    }

    fn row(entries: &[PanelEntry], pid: i32) -> PanelEntry {
        entries
            .iter()
            .find(|e| e.process.as_ref().is_some_and(|p| p.pid == pid))
            .cloned()
            .expect("spawned child must appear in the listing")
    }

    fn exits(child: &mut Child) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if child.try_wait().expect("try_wait").is_some() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    }

    #[test]
    fn lists_live_processes_inspects_and_terminates_child_process() {
        let (mut first, first_pid) = busy_child();
        let (mut second, second_pid) = busy_child();

        let session = TaskManagerSession::new();
        let entries = session.list_directory().expect("list live macOS processes");
        let target = row(&entries, first_pid);
        assert_eq!(target.name, format!("yes [{first_pid}]"));
        let columns = target.process.as_deref().expect("columns");
        assert_eq!(columns.path, "/usr/bin/yes");
        assert_eq!(columns.cpu_tenths, None);
        assert!(columns.memory_bytes.is_some_and(|bytes| bytes > 0));
        assert!(!target.owner.is_empty());
        // Root's processes are listed without the counters macOS withholds.
        assert_eq!(row(&entries, 1).owner, "root");

        thread::sleep(MIN_SAMPLE + Duration::from_millis(50));
        let again = session.list_directory().expect("second listing");
        let columns = row(&again, first_pid).process.expect("columns");
        assert!(columns.cpu_tenths.is_some_and(|tenths| tenths > 0));

        // The report behind F3, Ctrl+Q and copying a row out.
        let tmp = std::env::temp_dir().join(format!("f9-tasks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let target_name = target.name.to_string();
        session
            .download(std::slice::from_ref(&target_name), &tmp, false, None)
            .expect("download process info");
        let report = fs::read_to_string(tmp.join(format!("pid_{first_pid}.txt"))).expect("report");
        for expected in [
            format!("PID:               {first_pid}"),
            "[Identity]".to_owned(),
            "[Paths]".to_owned(),
            "Executable:        /usr/bin/yes".to_owned(),
            "[Resources]".to_owned(),
            "argv[0] = /usr/bin/yes".to_owned(),
            "[Open Sockets (0)]".to_owned(),
            "[Open Files".to_owned(),
            "[Environment Variables".to_owned(),
        ] {
            assert!(
                report.contains(&expected),
                "{expected} missing in\n{report}"
            );
        }
        let launchd = session.report_for_entry("launchd [1]").expect("launchd");
        assert!(
            launchd.contains("Working Directory: (unavailable)"),
            "{launchd}"
        );
        let _ = fs::remove_dir_all(&tmp);

        // Every process is tried, and the failure is named.
        let second_name = row(&again, second_pid).name.to_string();
        let failures = session.terminate(&["launchd [1]".to_owned(), target_name], false);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name, "launchd [1]");
        assert!(exits(&mut first), "SIGTERM did not end {first_pid}");
        assert!(session.terminate(&[second_name], true).is_empty());
        assert!(exits(&mut second), "SIGKILL did not end {second_pid}");
    }
}
