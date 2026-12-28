//! Copy, Move and Delete with administrator rights: the transfer engine drives the helper one
//! small step at a time.

use std::path::{Path, PathBuf};

use f9_core::{
    ExistingPolicy, JobMonitor, JobReport, Node, NodeKind, TransferItem, TransferOptions,
    TransferRoute, WriteMode, run_delete, run_transfer,
};
use f9_platform::UF_IMMUTABLE_FLAG;
use f9_sudo_helper::{SudoClient, SudoDirEntry, SudoRequest, SudoResponse};

use super::transfer_route::{join, partial_sibling};
use super::{PanelError, PanelResult, TransferObserver};

/// What an elevated job does.
pub(super) enum ElevatedWork {
    Transfer {
        pairs: Vec<(PathBuf, PathBuf)>,
        is_move: bool,
        existing: ExistingPolicy,
        confirm_read_only: bool,
    },
    Delete {
        paths: Vec<PathBuf>,
        wipe_passes: Option<u8>,
    },
}

struct ElevatedRoute {
    client: SudoClient,
    wipe_passes: Option<u8>,
}

fn node(path: String, entry: SudoDirEntry) -> Node {
    let kind = if entry.is_symlink {
        NodeKind::Link
    } else if entry.is_dir {
        NodeKind::Folder
    } else {
        NodeKind::File
    };
    Node {
        path,
        name: entry.name,
        kind,
        size: if kind == NodeKind::Folder {
            0
        } else {
            entry.size
        },
        modified: Some(entry.mtime_sec),
        read_only: entry.mode & 0o200 == 0 || entry.bsd_flags & UF_IMMUTABLE_FLAG != 0,
    }
}

impl ElevatedRoute {
    fn send(&mut self, request: &SudoRequest) -> PanelResult<SudoResponse> {
        match self.client.send(request) {
            Ok(SudoResponse::Error { message }) => Err(PanelError::Io(message)),
            Ok(response) => Ok(response),
            Err(error) => Err(PanelError::Io(format!("sudo helper IPC error: {error}"))),
        }
    }

    fn run(&mut self, request: &SudoRequest) -> PanelResult<()> {
        self.send(request).map(|_| ())
    }

    fn stat(&mut self, path: &str) -> PanelResult<Option<Node>> {
        match self.send(&SudoRequest::Stat { path: path.into() })? {
            SudoResponse::Entries { mut entries } => {
                Ok(entries.pop().map(|entry| node(path.to_owned(), entry)))
            }
            other => Err(PanelError::Io(format!("unexpected response: {other:?}"))),
        }
    }

    fn copy_file(
        &mut self,
        from: &Node,
        to: &Path,
        replace: bool,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        let part = partial_sibling(to);
        let mut offset = 0;
        let result = loop {
            if observer.is_cancelled() {
                break Err(PanelError::Cancelled);
            }
            let chunk = SudoRequest::CopyChunk {
                src: PathBuf::from(&from.path),
                part: part.clone(),
                offset,
            };
            match self.send(&chunk) {
                Ok(SudoResponse::Copied { bytes: 0 }) => {
                    break self.run(&SudoRequest::CommitFile {
                        src: PathBuf::from(&from.path),
                        part: part.clone(),
                        dst: to.to_path_buf(),
                        replace,
                    });
                }
                Ok(SudoResponse::Copied { bytes }) => {
                    offset += bytes;
                    observer.on_bytes_transferred(bytes);
                }
                Ok(other) => break Err(PanelError::Io(format!("unexpected response: {other:?}"))),
                Err(error) => break Err(error),
            }
        };
        if result.is_err() {
            let _ = self.run(&SudoRequest::RemoveFile { path: part });
        }
        result
    }

    fn remove_tree(&mut self, node: &Node) -> PanelResult<()> {
        if node.kind == NodeKind::Folder {
            for child in self.children(node)? {
                self.remove_tree(&child)?;
            }
        }
        self.remove_source(node)
    }
}

impl TransferRoute for ElevatedRoute {
    fn children(&mut self, folder: &Node) -> PanelResult<Vec<Node>> {
        let request = SudoRequest::ListDirectory {
            path: PathBuf::from(&folder.path),
        };
        match self.send(&request)? {
            SudoResponse::Entries { mut entries } => {
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(entries
                    .into_iter()
                    .map(|entry| node(join(&folder.path, &entry.name), entry))
                    .collect())
            }
            other => Err(PanelError::Io(format!("unexpected response: {other:?}"))),
        }
    }

    fn existing(&mut self, path: &str) -> Option<Node> {
        self.stat(path).ok().flatten()
    }

    fn join(&self, folder: &str, name: &str) -> String {
        join(folder, name)
    }

    fn overlaps(&mut self, from: &Node, to: &str) -> bool {
        to == from.path || (from.kind == NodeKind::Folder && Path::new(to).starts_with(&from.path))
    }

    fn make_dir(&mut self, _from: &Node, to: &str) -> PanelResult<()> {
        self.run(&SudoRequest::MkdirAll {
            path: to.into(),
            mode: 0o755,
        })
    }

    fn finish_dir(&mut self, from: &Node, to: &str) -> PanelResult<()> {
        self.run(&SudoRequest::FinishDir {
            src: PathBuf::from(&from.path),
            dst: to.into(),
        })
    }

    fn copy(
        &mut self,
        from: &Node,
        to: &str,
        mode: WriteMode,
        observer: &dyn TransferObserver,
    ) -> PanelResult<()> {
        let replace = mode == WriteMode::Replace;
        observer.on_file_start(&from.path, to, from.size);
        if from.kind == NodeKind::Link {
            self.run(&SudoRequest::CopyLink {
                src: PathBuf::from(&from.path),
                dst: to.into(),
                replace,
            })?;
            observer.on_bytes_transferred(from.size);
        } else {
            self.copy_file(from, Path::new(to), replace, observer)?;
        }
        observer.on_file_complete(from.size);
        Ok(())
    }

    fn remove_target(&mut self, target: &Node) -> PanelResult<()> {
        self.remove_tree(target)
    }

    fn remove_source(&mut self, node: &Node) -> PanelResult<()> {
        let path = PathBuf::from(&node.path);
        self.run(&match (node.kind, self.wipe_passes) {
            (NodeKind::Folder, _) => SudoRequest::RemoveDir { path },
            (_, Some(passes)) => SudoRequest::SecureWipe { path, passes },
            _ => SudoRequest::RemoveFile { path },
        })
    }

    fn rename(&mut self, from: &Node, to: &str, replace: bool) -> PanelResult<bool> {
        let request = SudoRequest::MoveRename {
            src: PathBuf::from(&from.path),
            dst: to.into(),
            replace,
        };
        Ok(self.send(&request)? != SudoResponse::CrossDevice)
    }
}

/// Runs `work` on the worker thread. The error names the items that could not be read at all.
pub(super) fn run_elevated(
    client: SudoClient,
    work: ElevatedWork,
    monitor: &dyn JobMonitor,
) -> (JobReport, Option<String>) {
    let mut route = ElevatedRoute {
        client,
        wipe_passes: None,
    };
    let mut unreadable = Vec::new();
    let mut source =
        |route: &mut ElevatedRoute, path: &Path| match route.stat(&path.to_string_lossy()) {
            Ok(Some(node)) => Some(node),
            Ok(None) => {
                unreadable.push(format!("{}: not found", path.display()));
                None
            }
            Err(error) => {
                unreadable.push(format!("{}: {error}", path.display()));
                None
            }
        };
    let report = match work {
        ElevatedWork::Transfer {
            pairs,
            is_move,
            existing,
            confirm_read_only,
        } => {
            let items: Vec<_> = pairs
                .into_iter()
                .filter_map(|(from, to)| {
                    Some(TransferItem {
                        from: source(&mut route, &from)?,
                        to: to.to_string_lossy().into_owned(),
                    })
                })
                .collect();
            let options = TransferOptions {
                is_move,
                existing,
                confirm_read_only,
                ..TransferOptions::default()
            };
            run_transfer(&mut route, &items, options, monitor)
        }
        ElevatedWork::Delete { paths, wipe_passes } => {
            route.wipe_passes = wipe_passes;
            let nodes: Vec<_> = paths
                .iter()
                .filter_map(|path| source(&mut route, path))
                .collect();
            run_delete(
                &mut route,
                &nodes,
                true,
                TransferOptions::default(),
                monitor,
            )
        }
    };
    let error = (!unreadable.is_empty()).then(|| unreadable.join("\n"));
    (report, error)
}
