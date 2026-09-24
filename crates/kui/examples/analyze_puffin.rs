//! Offline analyzer for `.puffin` profile captures.
//!
//! Reads a saved capture and prints a table of per-scope timing statistics
//! aggregated across every frame and every thread, sorted by total time
//! descending. Use to compare two captures (before/after a perf change) or
//! to identify the biggest contributors to a frame.
//!
//! Run on a saved capture:
//! ```bash
//! cargo run --release \
//!     --example analyze_puffin \
//!     --features profile-with-puffin \
//!     -- path/to/Profiling.puffin
//! ```
//!
//! Save a capture from `puffin_viewer` via File → Save (`Cmd+S` on macOS).

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use puffin::{FrameView, NanoSecond, Reader, ScopeCollection, Stream};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("usage: analyze_puffin <file.puffin>");
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    let path = PathBuf::from(&args[0]);

    let view = match load(&path) {
        Ok(view) => view,
        Err(err) => {
            eprintln!("Failed to load {}: {err}", path.display());
            std::process::exit(1);
        }
    };

    let scope_collection = view.scope_collection();
    let mut samples: HashMap<String, Vec<NanoSecond>> = HashMap::new();
    let mut frame_count = 0usize;
    let mut frame_durations: Vec<NanoSecond> = Vec::new();

    let mut threads: HashMap<String, usize> = HashMap::new();
    for frame in view.all_uniq() {
        frame_count += 1;
        let Ok(unpacked) = frame.unpacked() else {
            continue;
        };
        // Compute frame duration from the CPU streams recorded by KUI.
        let mut cpu_lo = NanoSecond::MAX;
        let mut cpu_hi = NanoSecond::MIN;
        for (thread_info, stream_info) in &unpacked.thread_streams {
            *threads.entry(thread_info.name.clone()).or_default() += stream_info.num_scopes;
            if thread_info.name != "GPU" {
                cpu_lo = cpu_lo.min(stream_info.range_ns.0);
                cpu_hi = cpu_hi.max(stream_info.range_ns.1);
            }
            walk_scopes(&stream_info.stream, scope_collection, 0, &mut samples);
        }
        if cpu_lo < cpu_hi {
            frame_durations.push(cpu_hi - cpu_lo);
        }
    }

    print_summary(&path, frame_count, &frame_durations, &threads, &samples);
}

fn load(path: &PathBuf) -> std::io::Result<FrameView> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    FrameView::read(&mut reader).map_err(|e| std::io::Error::other(e.to_string()))
}

/// Recursive scope walk: at each level, build a Reader at `offset`, read the
/// sibling chain, recurse into children.
fn walk_scopes(
    stream: &Stream,
    scope_collection: &ScopeCollection,
    offset: u64,
    out: &mut HashMap<String, Vec<NanoSecond>>,
) {
    let reader = if offset == 0 {
        Reader::from_start(stream)
    } else {
        match Reader::with_offset(stream, offset) {
            Ok(reader) => reader,
            Err(_) => return,
        }
    };
    let Ok(scopes) = reader.read_top_scopes() else {
        return;
    };
    for scope in scopes {
        let name = resolve_scope_name(scope_collection, scope.id);
        out.entry(name).or_default().push(scope.record.duration_ns);
        if scope.child_begin_position < scope.child_end_position {
            walk_scopes(stream, scope_collection, scope.child_begin_position, out);
        }
    }
}

fn resolve_scope_name(scope_collection: &ScopeCollection, id: puffin::ScopeId) -> String {
    if let Some(details) = scope_collection.fetch_by_id(&id) {
        if let Some(name) = details.scope_name.as_ref() {
            return name.to_string();
        }
        if !details.function_name.is_empty() {
            return details.function_name.to_string();
        }
    }
    format!("<scope id {}>", id.0)
}

fn print_summary(
    path: &Path,
    frame_count: usize,
    frame_durations: &[NanoSecond],
    threads: &HashMap<String, usize>,
    samples: &HashMap<String, Vec<NanoSecond>>,
) {
    println!("Capture: {}", path.display());
    println!("Frames:  {frame_count}");

    println!("Threads in capture (with scope-instance totals):");
    let mut threads_sorted: Vec<(&String, &usize)> = threads.iter().collect();
    threads_sorted.sort_by(|a, b| b.1.cmp(a.1));
    for (name, count) in threads_sorted {
        println!("  {name:<40} {count:>10} scopes");
    }

    if let Some(stats) = Stats::from(frame_durations) {
        println!();
        println!("Frame duration (whole frame, ns ranges across threads):");
        print_stats_row("  frame", &stats);
    }

    let mut entries: Vec<(&String, Stats)> = samples
        .iter()
        .filter_map(|(name, values)| Stats::from(values).map(|s| (name, s)))
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.1.total));

    println!();
    println!(
        "{:<46} {:>8} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "scope", "count", "total ms", "p50 μs", "p95 μs", "p99 μs", "max μs", "mean μs"
    );
    println!("{}", "-".repeat(116));
    for (name, stats) in entries {
        print_stats_row(name, &stats);
    }
}

fn print_stats_row(name: &str, stats: &Stats) {
    println!(
        "{:<46} {:>8} {:>10.3} {:>10.3} {:>10.3} {:>10.3} {:>10.3} {:>10.3}",
        truncate(name, 46),
        stats.count,
        stats.total as f64 / 1_000_000.0,
        stats.p50 as f64 / 1_000.0,
        stats.p95 as f64 / 1_000.0,
        stats.p99 as f64 / 1_000.0,
        stats.max as f64 / 1_000.0,
        stats.mean as f64 / 1_000.0,
    );
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}…", &s[..max.saturating_sub(1)])
    }
}

#[derive(Debug, Clone, Copy)]
struct Stats {
    count: usize,
    total: NanoSecond,
    mean: NanoSecond,
    p50: NanoSecond,
    p95: NanoSecond,
    p99: NanoSecond,
    max: NanoSecond,
}

impl Stats {
    fn from(values: &[NanoSecond]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        let mut sorted: Vec<NanoSecond> = values.to_vec();
        sorted.sort_unstable();
        let count = sorted.len();
        let total: NanoSecond = sorted.iter().copied().sum();
        let mean = total / count as NanoSecond;
        let p50 = sorted[count / 2];
        let p95 = sorted[((count * 95) / 100).min(count - 1)];
        let p99 = sorted[((count * 99) / 100).min(count - 1)];
        let max = *sorted.last().unwrap();
        Some(Self {
            count,
            total,
            mean,
            p50,
            p95,
            p99,
            max,
        })
    }
}
