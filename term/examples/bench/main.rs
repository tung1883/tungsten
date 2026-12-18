//! Term core benchmark: `cargo run --release -p wezterm-term --example bench [scenario]`
//! PROFILE=1 with a scenario prints a sampled profile (build with --profile profiling).
#[cfg(windows)]
mod sampler;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use wezterm_term::color::ColorPalette;
use wezterm_term::{Terminal, TerminalConfiguration, TerminalSize};

struct Counting;
static INNER: System = System;
static LIVE: AtomicUsize = AtomicUsize::new(0);
/// live allocation count by size: 16-byte buckets below 1KiB, then one overflow bucket
static BUCKETS: [AtomicUsize; 65] = [const { AtomicUsize::new(0) }; 65];
fn bucket(size: usize) -> usize {
    (size / 16).min(64)
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size(), Ordering::Relaxed);
        BUCKETS[bucket(l.size())].fetch_add(1, Ordering::Relaxed);
        INNER.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        BUCKETS[bucket(l.size())].fetch_sub(1, Ordering::Relaxed);
        INNER.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n, Ordering::Relaxed);
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        BUCKETS[bucket(n)].fetch_add(1, Ordering::Relaxed);
        BUCKETS[bucket(l.size())].fetch_sub(1, Ordering::Relaxed);
        INNER.realloc(p, l, n)
    }
}
#[global_allocator]
static A: Counting = Counting;

#[derive(Debug)]
struct Cfg(usize);
impl TerminalConfiguration for Cfg {
    fn scrollback_size(&self) -> usize {
        self.0
    }
    fn color_palette(&self) -> ColorPalette {
        ColorPalette::default()
    }
}

fn term(scrollback: usize) -> Terminal {
    Terminal::new(
        TerminalSize { rows: 50, cols: 200, pixel_width: 1600, pixel_height: 800, dpi: 96 },
        Arc::new(Cfg(scrollback)),
        "bench",
        "0",
        Box::new(std::io::sink()),
    )
}

fn plain(mb: usize) -> Vec<u8> {
    let line = "The quick brown fox jumps over the lazy dog 0123456789 abcdefghijklmnopqrstuvwxyz\r\n";
    line.repeat(mb * 1024 * 1024 / line.len()).into_bytes()
}
fn colored(mb: usize) -> Vec<u8> {
    let mut s = String::new();
    let mut i = 0u32;
    while s.len() < mb * 1024 * 1024 {
        s += &format!(
            "\x1b[3{}m{:05}\x1b[0m \x1b[1;4{}mfoo bar baz\x1b[0m some trailing text here {}\r\n",
            i % 8, i, (i + 3) % 8, i * 7
        );
        i += 1;
    }
    s.into_bytes()
}
fn unicode(mb: usize) -> Vec<u8> {
    let line = "héllo wörld 漢字かな混じり文 ✓ ✗ → ░▒▓ the quick brown fox 🚀 end\r\n";
    line.repeat(mb * 1024 * 1024 / line.len()).into_bytes()
}
fn cursor_heavy(mb: usize) -> Vec<u8> {
    // TUI-like: absolute moves, short colored writes
    let mut s = String::new();
    let mut i = 0usize;
    while s.len() < mb * 1024 * 1024 {
        s += &format!("\x1b[{};{}H\x1b[38;5;{}m{}\x1b[0m", i % 50 + 1, (i * 7) % 180 + 1, i % 256, i % 1000);
        i += 1;
    }
    s.into_bytes()
}

fn run(name: &str, data: &[u8], chunk: usize) {
    if let Some(only) = std::env::args().nth(1) {
        if only != name {
            return;
        }
    }
    let reps = std::env::var("REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    let mut best = f64::MAX;
    #[cfg(windows)]
    let prof = std::env::var("PROFILE").ok().map(|_| sampler::Sampler::start());
    for _ in 0..reps {
        let mut t = term(10_000);
        let start = Instant::now();
        for c in data.chunks(chunk) {
            t.advance_bytes(c);
        }
        best = best.min(start.elapsed().as_secs_f64());
    }
    println!("{name:<12} {:>7.1} MB/s", data.len() as f64 / 1e6 / best);
    #[cfg(windows)]
    if let Some(p) = prof {
        p.report(25);
    }
}

/// parser alone, actions dropped: separates parse cost from grid cost
fn parse_only(name: &str, data: &[u8]) {
    let mut best = f64::MAX;
    for _ in 0..5 {
        let mut p = wezterm_escape_parser::parser::Parser::new();
        let mut n = 0usize;
        let start = Instant::now();
        for c in data.chunks(65536) {
            p.parse_runs(c, |a| {
                n += std::hint::black_box(&a) as *const _ as usize & 1;
            });
        }
        best = best.min(start.elapsed().as_secs_f64());
    }
    println!("{name:<12} {:>7.1} MB/s  (parse only)", data.len() as f64 / 1e6 / best);
}

fn memory() {
    let before = LIVE.load(Ordering::Relaxed);
    let mut t = term(100_000);
    let base = LIVE.load(Ordering::Relaxed) - before;
    let data = colored(40);
    let lines = data.iter().filter(|&&b| b == b'\n').count();
    for c in data.chunks(65536) {
        t.advance_bytes(c);
    }
    let used = LIVE.load(Ordering::Relaxed) - before - base - data.len();
    let kept = lines.min(100_000);
    println!(
        "scrollback   {:>7.1} MB for {kept} lines = {:.0} B/line (empty term {:.1} MB)",
        used as f64 / 1e6,
        used as f64 / kept as f64,
        base as f64 / 1e6
    );
    // live allocations by size (a line holds a few): where scrollback memory goes
    for (i, b) in BUCKETS.iter().enumerate() {
        let n = b.load(Ordering::Relaxed);
        if n >= kept / 2 {
            println!("  {:>4}..{:<4} B: {:>7} live", i * 16, i * 16 + 15, n);
        }
    }
}

fn main() {
    println!(
        "size_of Cell={} CellAttributes={}",
        std::mem::size_of::<wezterm_term::Cell>(),
        std::mem::size_of::<wezterm_term::CellAttributes>()
    );
    println!("size_of Line={}", std::mem::size_of::<wezterm_term::Line>());
    let (p, c, u, h) = (plain(64), colored(64), unicode(32), cursor_heavy(16));
    if std::env::args().nth(1).as_deref() == Some("memory") {
        return memory();
    }
    for chunk in [65536] {
        println!("-- chunk {chunk}");
        run("plain", &p, chunk);
        run("colored", &c, chunk);
        run("unicode", &u, chunk);
        run("cursor", &h, chunk);
        if std::env::args().nth(1).is_none() {
            parse_only("plain", &p);
            parse_only("colored", &c);
            parse_only("unicode", &u);
            parse_only("cursor", &h);
        }
    }
    if std::env::args().nth(1).is_none() {
        memory();
    }
}
