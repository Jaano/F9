//! Extracts private shell-integration OSC markers from the PTY byte stream.

use std::path::PathBuf;

use crate::shell::MARKER_OSC;

const MAX_MARKER_LEN: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Marker {
    Prompt {
        status: i32,
        cwd: Option<PathBuf>,
    },
    Command(String),
    /// `exit f9` was run; carries the session's token.
    Quit(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Bytes(Vec<u8>),
    Marker(Marker),
}

/// Stateful splitter that survives markers broken across read boundaries.
#[derive(Debug, Default)]
pub(crate) struct MarkerScanner {
    pending: Vec<u8>,
}

fn prefix() -> Vec<u8> {
    format!("\x1b]{MARKER_OSC};").into_bytes()
}

fn parse(payload: &[u8]) -> Option<Marker> {
    let text = std::str::from_utf8(payload).ok()?;
    let mut parts = text.splitn(3, ';');
    match parts.next()? {
        "prompt" => {
            let status = parts.next()?.parse().ok()?;
            let cwd = parts
                .next()
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from);
            Some(Marker::Prompt { status, cwd })
        }
        "command" => Some(Marker::Command(text.strip_prefix("command;")?.to_owned())),
        "quit" => Some(Marker::Quit(parts.next()?.to_owned())),
        _ => None,
    }
}

impl MarkerScanner {
    /// Splits `input` into pass-through bytes and markers, preserving their order.
    pub(crate) fn push(&mut self, input: &[u8]) -> Vec<Segment> {
        let prefix = prefix();
        let mut segments = Vec::new();
        let mut plain = Vec::new();
        for &byte in input {
            if self.pending.is_empty() {
                if byte == 0x1b {
                    self.pending.push(byte);
                } else {
                    plain.push(byte);
                }
                continue;
            }
            self.pending.push(byte);
            let len = self.pending.len();
            if len <= prefix.len() {
                if self.pending == prefix[..len] {
                    continue;
                }
                Self::reject(&mut self.pending, &mut plain);
                continue;
            }
            let terminated_by_bel = byte == 0x07;
            let terminated_by_st = byte == b'\\' && self.pending[len - 2] == 0x1b;
            if terminated_by_bel || terminated_by_st {
                let end = len - if terminated_by_st { 2 } else { 1 };
                let marker = parse(&self.pending[prefix.len()..end]);
                self.pending.clear();
                if !plain.is_empty() {
                    segments.push(Segment::Bytes(std::mem::take(&mut plain)));
                }
                if let Some(marker) = marker {
                    segments.push(Segment::Marker(marker));
                }
            } else if len > MAX_MARKER_LEN {
                plain.append(&mut self.pending);
            }
        }
        if !plain.is_empty() {
            segments.push(Segment::Bytes(plain));
        }
        segments
    }

    fn reject(pending: &mut Vec<u8>, plain: &mut Vec<u8>) {
        let last = pending.pop();
        plain.append(pending);
        match last {
            Some(0x1b) => pending.push(0x1b),
            Some(byte) => plain.push(byte),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flatten(segments: &[Segment]) -> (Vec<u8>, Vec<Marker>) {
        let mut bytes = Vec::new();
        let mut markers = Vec::new();
        for segment in segments {
            match segment {
                Segment::Bytes(chunk) => bytes.extend_from_slice(chunk),
                Segment::Marker(marker) => markers.push(marker.clone()),
            }
        }
        (bytes, markers)
    }

    #[test]
    fn extracts_markers_across_chunk_boundaries_and_keeps_other_escapes() {
        let mut scanner = MarkerScanner::default();
        let stream =
            b"a\x1b[31mb\x1b]9977;quit;ab12\x07c\x1b]0;title\x07d\x1b]9977;prompt;3;/tmp/a;b\x1b\\e\x1b]9977;command;ls -l; cd a\x07";
        let mut bytes = Vec::new();
        let mut markers = Vec::new();
        for chunk in stream.chunks(3) {
            let (b, m) = flatten(&scanner.push(chunk));
            bytes.extend(b);
            markers.extend(m);
        }
        assert_eq!(bytes, b"a\x1b[31mbc\x1b]0;title\x07de");
        assert_eq!(
            markers,
            [
                Marker::Quit("ab12".to_owned()),
                Marker::Prompt {
                    status: 3,
                    cwd: Some(PathBuf::from("/tmp/a;b")),
                },
                Marker::Command("ls -l; cd a".to_owned()),
            ]
        );
    }

    #[test]
    fn rejects_unknown_payloads_and_oversized_candidates() {
        let mut scanner = MarkerScanner::default();
        let (bytes, markers) =
            flatten(&scanner.push(b"x\x1b]9977;bogus\x07y\x1b\x1b]9977;prompt;0;\x07"));
        assert_eq!(bytes, b"xy\x1b");
        assert_eq!(
            markers,
            [Marker::Prompt {
                status: 0,
                cwd: None
            }]
        );

        let mut long = b"\x1b]9977;".to_vec();
        long.extend(std::iter::repeat_n(b'z', MAX_MARKER_LEN + 8));
        let (bytes, markers) = flatten(&scanner.push(&long));
        assert!(markers.is_empty());
        assert!(bytes.starts_with(b"\x1b]9977;zzz"));
    }
}
