//! Statistical Rust micro-benchmark suite & allocator churn check.
//!
//! Run with: `cargo bench --manifest-path F9/Cargo.toml -p f9-ffi --bench runtime_benches`
//!
//! Exits with an error when a median exceeds its budget.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::hint::black_box;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use f9_app::F9Runtime;
use f9_contracts::{CompactString, InputEvent, KeyCode, Modifiers, PanelEntry};
use f9_core::{ConfigStore, FileMask, grep_bytes_line};
use f9_mod_doc::{RopeDocument, SparseByteBuffer};
use f9_syntax_grammars::SyntaxTree;
use f9_tui::{DocumentMode, DoubleBuffer, FileListState, Rect, fill_rect};

/// Largest median each workload may take, in milliseconds. The headroom allows for shared
/// macOS runners, so only a real regression fails.
const BUDGETS_MS: [(&str, f64); 12] = [
    ("double_buffer_render_and_swap_100x30", 1.0),
    ("rope_5k_lines_insert_delete_undo_redo", 5.0),
    ("sparse_buffer_1gib_open_and_read_4k", 50.0),
    ("syntax_highlight_rust_180_lines", 30.0),
    // One typed character in the editor, within a display frame.
    ("editor_keystroke_1mib_rust", 16.0),
    ("editor_keystroke_1mib_rust_incomplete", 16.0),
    ("file_mask_match_10k_entries", 10.0),
    ("allocator_churn_10k_panel_entries", 25.0),
    // The sequential sort the parallel one is compared with.
    ("baseline_100k_seq_lowercase_sort", 2_500.0),
    ("panel_100k_compact_par_sort_and_filter", 500.0),
    ("grep_8mib_memchr_case_sensitive", 25.0),
    ("grep_8mib_aho_corasick_nocase", 25.0),
];

/// Workloads whose median was over budget.
static OVER_BUDGET: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn bench_stats(name: &str, iters: usize, mut f: impl FnMut()) {
    let (_, budget_ms) = BUDGETS_MS
        .iter()
        .find(|(workload, _)| *workload == name)
        .unwrap_or_else(|| panic!("{name} has no budget"));
    // Warmup
    for _ in 0..3 {
        f();
    }
    let mut samples: Vec<Duration> = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed());
    }
    samples.sort_unstable();
    let total_ns: u128 = samples.iter().map(Duration::as_nanos).sum();
    let mean_us = (total_ns as f64) / (iters as f64) / 1000.0;
    let median_us = samples[iters / 2].as_nanos() as f64 / 1000.0;
    let p95_us = samples[(iters * 95) / 100].as_nanos() as f64 / 1000.0;
    println!(
        "{name:<42} mean={mean_us:9.2} us | median={median_us:9.2} us | p95={p95_us:9.2} us ({iters} iters, budget {budget_ms} ms)"
    );
    if median_us > budget_ms * 1000.0 {
        OVER_BUDGET.lock().expect("budget list").push(format!(
            "{name}: median {:.3} ms is over its budget of {budget_ms} ms",
            median_us / 1000.0
        ));
    }
}

fn main() {
    println!("=== F9 Rust Core Runtime Micro-Benchmarks ===");

    // 1. CellGrid + DoubleBuffer diff/swap (100x30)
    let mut db = DoubleBuffer::new(100, 30);
    let rect = Rect::new(0, 0, 100, 30);
    let mut tick: u8 = 0;
    bench_stats("double_buffer_render_and_swap_100x30", 500, || {
        tick = tick.wrapping_add(1);
        let ch = if tick % 2 == 0 { 'A' } else { 'B' };
        let fg = f9_contracts::RgbColor::rgb(255, 255, 255);
        let bg = f9_contracts::RgbColor::rgb(0x52, 0x4F, 0xFE);
        fill_rect(db.back_mut(), rect, ch, fg, bg, 0);
        let dirty = db.swap();
        black_box(dirty.len());
    });

    // 2. RopeDocument 5,000-line open + edit + undo/redo
    let mut big_text = String::with_capacity(256 * 1024);
    for i in 0..5000 {
        let _ = writeln!(
            big_text,
            "pub fn generated_item_{i}(x: usize) -> usize {{ x + {i} }}"
        );
    }
    bench_stats("rope_5k_lines_insert_delete_undo_redo", 100, || {
        let mut doc = RopeDocument::from_text(&big_text);
        doc.insert(1024, "// inserted benchmark line\n");
        let _ = doc.delete(1024, 1051);
        assert!(doc.undo());
        assert!(doc.redo());
        black_box(doc.byte_len());
    });

    // 3. SparseByteBuffer 1 GiB sparse file open + random read + search
    let tmp = std::env::temp_dir().join(format!("f9-bench-1gb-{}.bin", std::process::id()));
    let _ = fs::remove_file(&tmp);
    {
        let f = File::create(&tmp).expect("create sparse");
        f.set_len(1024 * 1024 * 1024).expect("set 1 GiB len");
    }
    bench_stats("sparse_buffer_1gib_open_and_read_4k", 100, || {
        let mut s = SparseByteBuffer::open(&tmp).expect("open 1 GiB");
        let slice = s.read_slice(512 * 1024 * 1024, 4096).expect("read mid");
        black_box(slice.len());
    });
    let _ = fs::remove_file(&tmp);

    // 4. Tree-sitter parse, colors and outline of Rust source
    let sample_rs = "pub struct Engine {\n    pub workers: usize,\n}\n\npub fn run(n: usize) -> usize {\n    let mut total = 0;\n    for i in 0..n { total += i; }\n    total\n}\n".repeat(20);
    let sample_rs: Arc<str> = Arc::from(sample_rs);
    let run_to_end = || false;
    bench_stats("syntax_highlight_rust_180_lines", 50, || {
        let mut tree = SyntaxTree::new("rust").expect("rust grammar");
        assert!(tree.update(Arc::clone(&sample_rs), &run_to_end));
        let spans = tree.spans(&run_to_end).expect("spans");
        let outline = tree.outline(&run_to_end).expect("outline");
        black_box(spans.len() + outline.len());
    });

    bench_editor_keystrokes();

    // 5. FileMask glob match across 10,000 filenames
    let mask = FileMask::parse("*.rs,*.toml,*.swift", false).expect("parse mask");
    let names: Vec<String> = (0..10_000)
        .map(|i| match i % 5 {
            0 => format!("module_{i}.rs"),
            1 => format!("config_{i}.toml"),
            2 => format!("view_{i}.swift"),
            3 => format!("asset_{i}.png"),
            _ => format!("notes_{i}.txt"),
        })
        .collect();
    bench_stats("file_mask_match_10k_entries", 50, || {
        let count = names.iter().filter(|n| mask.is_match(n)).count();
        black_box(count);
    });

    // 6. Allocator churn check (10k PanelEntry CompactString alloc + sort + drop)
    bench_stats("allocator_churn_10k_panel_entries", 40, || {
        let mut entries: Vec<PanelEntry> = (0..10_000)
            .map(|i| PanelEntry {
                name: CompactString::from(format!("entry_{:05}.rs", 10_000 - i)),
                size: (i as u64) * 512,
                is_dir: i % 20 == 0,
                ..PanelEntry::default()
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        black_box(entries.first().map(|e| e.size));
    });

    bench_large_dir_and_grep_suite(&mask);

    let over = OVER_BUDGET.lock().expect("budget list");
    for line in over.iter() {
        eprintln!("{line}");
    }
    if !over.is_empty() {
        std::process::exit(1);
    }
}

/// About `bytes` of Rust source; `broken` leaves a call in the first line open, which makes the
/// parser's error recovery slow.
fn rust_source(bytes: usize, broken: bool) -> String {
    let mut text = String::with_capacity(bytes + 128);
    if broken {
        text.push_str("fn broken() { foo(\n");
    }
    let mut i = 0;
    while text.len() < bytes {
        let _ = writeln!(
            text,
            "pub fn generated_item_{i}(x: usize) -> usize {{\n    x + {i} // item\n}}"
        );
        i += 1;
    }
    text
}

/// One typed character in the editor, with the frame that follows it.
fn bench_editor_keystrokes() {
    let root = std::env::temp_dir().join(format!("f9-bench-editor-{}", std::process::id()));
    fs::create_dir_all(&root).expect("bench folder");
    for (name, broken) in [
        ("editor_keystroke_1mib_rust", false),
        ("editor_keystroke_1mib_rust_incomplete", true),
    ] {
        let path = root.join(format!("{name}.rs"));
        fs::write(&path, rust_source(1024 * 1024, broken)).expect("bench source");
        let mut runtime = F9Runtime::with_config_store(
            100,
            30,
            None,
            root.clone(),
            root.clone(),
            ConfigStore::from_root(root.join("config")),
        );
        assert!(runtime.open_document(&path, DocumentMode::Editor, None));
        bench_stats(name, 40, || {
            runtime.handle_input(&InputEvent::Key {
                code: KeyCode::Char('a'),
                modifiers: Modifiers::NONE,
            });
            runtime.step_frame();
        });
    }
    let _ = fs::remove_dir_all(&root);
}

fn bench_large_dir_and_grep_suite(mask: &FileMask) {
    // 7. 100k-entry directory sort + filter (CompactString + rayon par_sort_by vs sequential lowercase)
    let entries_100k: Vec<PanelEntry> = (0..100_000)
        .map(|i| {
            let ext = match i % 5 {
                0 => "rs",
                1 => "toml",
                2 => "swift",
                3 => "md",
                _ => "txt",
            };
            let prefix = if i % 2 == 0 { "File" } else { "file" };
            PanelEntry {
                name: CompactString::from(format!("{prefix}_{:06}.{ext}", 100_000 - i)),
                size: (i as u64) * 128,
                is_dir: i % 50 == 0,
                ..PanelEntry::default()
            }
        })
        .collect();
    bench_stats("baseline_100k_seq_lowercase_sort", 10, || {
        let mut cloned: Vec<(String, bool)> = entries_100k
            .iter()
            .map(|e| (e.name.to_string(), e.is_dir))
            .collect();
        cloned.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
        });
        black_box(cloned.first().map(|e| e.0.len()));
    });
    let mut panel_state = FileListState::new("/bench");
    bench_stats("panel_100k_compact_par_sort_and_filter", 10, || {
        panel_state.set_entries("/bench", entries_100k.clone());
        let matched = panel_state
            .visible_entries
            .iter()
            .filter(|e| mask.is_match(&e.name))
            .count();
        black_box(matched);
    });

    // 8. 8 MiB content grep (memchr::memmem case-sensitive & aho-corasick ASCII case-insensitive)
    let mut haystack = "lorem ipsum dolor sit amet consectetur adipiscing elit 0123456789\n"
        .as_bytes()
        .repeat(128 * 1024); // ~8.3 MiB
    haystack.extend_from_slice(b"needle_target_MATCH_at_end_of_8mib_buffer\n");
    bench_stats("grep_8mib_memchr_case_sensitive", 20, || {
        let line = grep_bytes_line(&haystack, "MATCH_at_end", true);
        assert!(line.is_some());
        black_box(line);
    });
    bench_stats("grep_8mib_aho_corasick_nocase", 20, || {
        let line = grep_bytes_line(&haystack, "match_at_end", false);
        assert!(line.is_some());
        black_box(line);
    });

    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut ru) } == 0 {
        let rss_mib = (ru.ru_maxrss as f64) / (1024.0 * 1024.0);
        println!("peak_rss_mib={rss_mib:.2} MiB (after 100k PanelEntry + 8 MiB grep)");
    }
}
