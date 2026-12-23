//! Term core benchmark: `cargo run --release -p wezterm-term --example bench [scenario]`
//! PROFILE=1 with a scenario prints a sampled profile (build with --profile profiling).
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use wezterm_escape_parser::parser::{ActionSink, Parser};
use wezterm_escape_parser::Action;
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
        TerminalSize {
            rows: 50,
            cols: 200,
            pixel_width: 1600,
            pixel_height: 800,
            dpi: 96,
        },
        Arc::new(Cfg(scrollback)),
        "bench",
        "0",
        Box::new(std::io::sink()),
    )
}

fn plain(mb: usize) -> Vec<u8> {
    let line =
        "The quick brown fox jumps over the lazy dog 0123456789 abcdefghijklmnopqrstuvwxyz\r\n";
    line.repeat(mb * 1024 * 1024 / line.len()).into_bytes()
}
fn colored(mb: usize) -> Vec<u8> {
    let mut s = String::new();
    let mut i = 0u32;
    while s.len() < mb * 1024 * 1024 {
        s +=
            &format!(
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
        s += &format!(
            "\x1b[{};{}H\x1b[38;5;{}m{}\x1b[0m",
            i % 50 + 1,
            (i * 7) % 180 + 1,
            i % 256,
            i % 1000
        );
        i += 1;
    }
    s.into_bytes()
}

/// Full-screen app redraws: private modes around each frame, moves and erases
fn tui(mb: usize) -> Vec<u8> {
    let mut s = String::new();
    let mut frame = 0usize;
    while s.len() < mb * 1024 * 1024 {
        s += "\x1b[?2026h\x1b[?25l\x1b[H";
        for row in 0..50 {
            s += &format!(
                "\x1b[{};1H\x1b[?7l\x1b[38;2;{};120;200m{:>4} | value {:<20}\x1b[0m\x1b[K\x1b[?7h",
                row + 1,
                (row * 5 + frame) % 256,
                row,
                frame * 31 + row
            );
        }
        s += "\x1b[?25h\x1b[?2026l";
        frame += 1;
    }
    s.into_bytes()
}
/// Hyperlinks and shell-integration marks, as `ls --hyperlink` and prompts emit
fn links(mb: usize) -> Vec<u8> {
    let mut s = String::new();
    let mut i = 0usize;
    while s.len() < mb * 1024 * 1024 {
        s += &format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07\x1b]8;;file://host/home/user/project/src/file{i}.rs\x1b\\file{i}.rs\x1b]8;;\x1b\\\r\n\x1b]0;title {i}\x07\x1b]133;D;0\x07"
        );
        i += 1;
    }
    s.into_bytes()
}

/// Everything visible about the end state, to show builds agree
fn digest(t: &Terminal) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.screen().for_each_phys_line(|_, line| {
        for cell in line.visible_cells() {
            cell.str().hash(&mut h);
            format!("{:?}", cell.attrs()).hash(&mut h);
        }
        line.last_cell_was_wrapped().hash(&mut h);
    });
    let c = t.cursor_pos();
    (c.x, c.y).hash(&mut h);
    t.get_title().hash(&mut h);
    h.finish()
}

/// What the GUI does: the mux parses into a list of actions, then applies it
struct Collect(Vec<Action>);
impl ActionSink for Collect {
    fn action(&mut self, action: Action) {
        action.append_to(&mut self.0);
    }
    fn text(&mut self, text: &str) {
        if let Some(Action::PrintString(prior)) = self.0.last_mut() {
            prior.push_str(text);
        } else {
            self.0.push(Action::PrintString(text.to_string()));
        }
    }
}

fn run(name: &str, data: &[u8], chunk: usize) {
    let reps = std::env::var("REPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    for mux in [false, true] {
        let mut best = f64::MAX;
        let mut sum = 0;
        for _ in 0..reps {
            let mut t = term(10_000);
            let mut parser = Parser::new();
            let start = Instant::now();
            for c in data.chunks(chunk) {
                if mux {
                    let mut actions = Collect(vec![]);
                    parser.parse_runs_sink(c, &mut actions);
                    t.perform_actions(actions.0);
                } else {
                    t.advance_bytes(c);
                }
            }
            best = best.min(start.elapsed().as_secs_f64());
            sum = digest(&t);
        }
        let path = if mux { "mux" } else { "direct" };
        println!(
            "{name} {path} {:.1} {sum:016x}",
            data.len() as f64 / 1e6 / best
        );
    }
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
    if std::env::args().nth(1).as_deref() == Some("memory") {
        return memory();
    }
    let sets = [
        ("plain", plain(32)),
        ("colored", colored(32)),
        ("unicode", unicode(16)),
        ("cursor", cursor_heavy(16)),
        ("tui", tui(16)),
        ("links", links(16)),
    ];
    let only = std::env::args().nth(1);
    for (name, data) in &sets {
        if only.as_deref().map_or(false, |o| o != *name) {
            continue;
        }
        run(name, data, 65536);
    }
}
