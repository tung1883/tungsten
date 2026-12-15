//! Additions on top of the normal pane rendering: the line number gutter with
//! command results, scroll bar marks, the sticky command header, pinned lines,
//! secret masking, drawing over the window and smooth scrolling.
use crate::overlay::CopyOverlay;
use crate::quad::TripleLayerQuadAllocator;
use crate::selection::{SelectionCoordinate, SelectionRange};
use crate::termwindow::render::RenderScreenLineParams;
use ::window::WindowOps;
use anyhow::Context;
use config::keyassignment::KeyAssignment;
use config::ConfigHandle;
use mux::pane::{Pane, PaneId};
use mux::renderable::RenderableDimensions;
use mux::tab::PositionedPane;
use regex::{Regex, RegexSet};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use termwiz::cell::CellAttributes;
use termwiz::color::{ColorAttribute, SrgbaTuple};
use termwiz::surface::SEQ_ZERO;
use wezterm_term::{CommandMark, Line, SemanticType, StableRowIndex};
use window::color::LinearRgba;

// just the mark; the run time goes at the right end of the command line
const STATUS_CELLS: usize = 2;
const NUMBER_CELLS: usize = 5;
const MAX_PINNED: usize = 8;
const SCROLL_TIME: Duration = Duration::from_millis(70);
const MAX_SCROLL_ROWS: isize = 3;
const PEN_COLOURS: [(u8, u8, u8, u8); 4] = [
    (255, 70, 70, 255),
    (255, 220, 0, 255),
    (60, 220, 90, 255),
    (255, 255, 255, 255),
];

/// Flipped by the ToggleLineGutter key, without reloading the configuration
static GUTTER_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Set while the command line is open: line numbers are needed to use it
static GUTTER_PEEK: AtomicBool = AtomicBool::new(false);

pub fn toggle_gutter() {
    GUTTER_HIDDEN.fetch_xor(true, Ordering::Relaxed);
}

/// The mask setting, flipped by a key without reloading the configuration
static MASK_FLIPPED: AtomicBool = AtomicBool::new(false);

pub fn toggle_mask() {
    MASK_FLIPPED.fetch_xor(true, Ordering::Relaxed);
}

pub fn masking(config: &ConfigHandle) -> bool {
    config.mask_secrets ^ MASK_FLIPPED.load(Ordering::Relaxed)
}

/// How many cells the gutter takes from the left of the window
pub fn gutter_cells(config: &ConfigHandle) -> usize {
    if GUTTER_PEEK.load(Ordering::Relaxed) {
        let status = if config.gutter_command_status {
            STATUS_CELLS
        } else {
            0
        };
        return NUMBER_CELLS + status;
    }
    if GUTTER_HIDDEN.load(Ordering::Relaxed) {
        return 0;
    }
    let mut cells = 0;
    if config.line_number_gutter {
        cells += NUMBER_CELLS;
    }
    if config.gutter_command_status {
        cells += STATUS_CELLS;
    }
    cells
}

/// A line number as typed on the command line
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum At {
    Line(isize),
    Last,
}

#[derive(Debug, PartialEq)]
pub struct LineCommand {
    pub from: At,
    pub to: Option<At>,
    pub yank: bool,
    /// open copy mode there, to carry on selecting with the keyboard
    pub select: bool,
}

/// `42`, `$`, `12,30` (or `12-30`), each optionally followed by `y` or `v`
pub fn parse_command(text: &str) -> Option<LineCommand> {
    let text = text.trim();
    let (range, yank, select) = if let Some(range) = text.strip_suffix('y') {
        (range.trim_end(), true, false)
    } else if let Some(range) = text.strip_suffix('v') {
        (range.trim_end(), false, true)
    } else {
        (text, false, false)
    };
    let at = |s: &str| match s.trim() {
        "$" => Some(At::Last),
        n => n.parse().ok().map(At::Line),
    };
    let (from, to) = if range == "%" {
        (At::Line(1), Some(At::Last))
    } else {
        match range.split_once(|c| c == ',' || c == '-') {
            Some((a, b)) => (at(a)?, Some(at(b)?)),
            None => (at(range)?, None),
        }
    };
    Some(LineCommand {
        from,
        to,
        yank,
        select,
    })
}

/// True when the cursor sits at a shell prompt with nothing typed yet. Needs
/// the shell to mark its prompt with OSC 133.
pub fn at_empty_prompt(pane: &Arc<dyn Pane>) -> bool {
    if pane.is_alt_screen_active() {
        return false;
    }
    let cursor = pane.get_cursor_position();
    let (_, lines) = pane.get_lines(cursor.y..cursor.y + 1);
    let line = match lines.first() {
        Some(line) => line,
        None => return false,
    };
    let mut prompt = false;
    for cell in line.visible_cells() {
        let blank = cell.str() == " ";
        match cell.attrs().semantic_type() {
            SemanticType::Prompt => prompt = true,
            // typed text, to either side of the cursor
            SemanticType::Input if !blank => return false,
            _ => {}
        }
        if cell.cell_index() >= cursor.x && !blank {
            return false;
        }
    }
    prompt
}

#[derive(Default)]
pub struct CommandLine {
    pub active: bool,
    text: String,
    error: bool,
}

#[derive(Default)]
pub struct Extras {
    pub command: CommandLine,
    pinned: HashMap<PaneId, Vec<Line>>,
    scroll: Option<(PaneId, f32, Instant)>,
    pub draw: ScreenDraw,
}

#[derive(Default)]
pub struct ScreenDraw {
    pub active: bool,
    pen: usize,
    strokes: Vec<(usize, Vec<(f32, f32)>)>,
    pressed: bool,
}

impl ScreenDraw {
    pub fn toggle(&mut self) {
        *self = if self.active {
            Self::default()
        } else {
            Self {
                active: true,
                ..Self::default()
            }
        };
    }

    /// Returns false for keys that mean nothing here; they are still swallowed
    pub fn key(&mut self, c: char) -> bool {
        match c {
            '1'..='4' => self.pen = c as usize - '1' as usize,
            'z' => {
                self.strokes.pop();
            }
            'c' => self.strokes.clear(),
            '\u{1b}' | 'q' => *self = Self::default(),
            _ => return false,
        }
        true
    }

    pub fn press(&mut self, x: f32, y: f32) {
        self.pressed = true;
        self.strokes.push((self.pen, vec![(x, y)]));
    }

    pub fn moved(&mut self, x: f32, y: f32) -> bool {
        match self.strokes.last_mut() {
            Some((_, points)) if self.pressed => {
                points.push((x, y));
                true
            }
            _ => false,
        }
    }

    pub fn release(&mut self) {
        self.pressed = false;
    }
}

/// All the patterns at once, to reject ordinary lines in a single pass
static ANY_SECRET: LazyLock<RegexSet> =
    LazyLock::new(|| RegexSet::new(SECRETS.iter().map(|re| re.as_str())).expect("valid patterns"));

static SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        // when there is a capture group, only that part is hidden
        r"\b(sk-[A-Za-z0-9_\-]{16,})",
        r"\b(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
        r"\b((?:AKIA|ASIA)[0-9A-Z]{16})\b",
        r"\b(xox[abprs]-[A-Za-z0-9\-]{10,})",
        r"\b(AIza[0-9A-Za-z_\-]{30,})",
        r"\b(eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,})",
        r"(?i)\bbearer\s+([A-Za-z0-9._~+/\-]{16,}=*)",
        r#"(?i)(?:password|passwd|secret|token|api[_\-]?key|access[_\-]?key)["']?\s*[=:]\s*["']?([^\s"',;$(){}\[\]]{6,})"#,
        r"://[^/\s:@]+:([^/\s@]{3,})@",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid pattern"))
    .collect()
});

/// The line with anything that looks like a secret turned into dots,
/// or None when there is nothing to hide
pub fn mask_secrets(line: &Line) -> Option<Line> {
    let mut text = String::new();
    // byte offset in `text` of each cell
    let mut cells = vec![];
    for cell in line.visible_cells() {
        cells.push((text.len(), cell.cell_index()));
        text.push_str(cell.str());
    }
    let matched = ANY_SECRET.matches(&text);
    if !matched.matched_any() {
        return None;
    }
    let mut hidden: Vec<Range<usize>> = vec![];
    for re in matched.iter().map(|i| &SECRETS[i]) {
        for found in re.captures_iter(&text) {
            if let Some(m) = found.get(1) {
                hidden.push(m.range());
            }
        }
    }
    if hidden.is_empty() {
        return None;
    }
    let mut masked = line.clone();
    let seqno = line.current_seqno();
    let attrs: Vec<(usize, CellAttributes)> = line
        .visible_cells()
        .zip(&cells)
        .filter(|(_, (at, _))| hidden.iter().any(|r| r.contains(at)))
        .map(|(cell, &(_, idx))| (idx, cell.attrs().clone()))
        .collect();
    for (idx, attr) in attrs {
        masked.set_cell_grapheme(idx, "•", 1, attr, seqno);
    }
    // the cached shape belongs to the unmasked text
    masked.clear_appdata();
    Some(masked)
}

fn rgb(r: u8, g: u8, b: u8) -> LinearRgba {
    LinearRgba::with_srgba(r, g, b, 255)
}

fn coloured(r: u8, g: u8, b: u8) -> CellAttributes {
    let mut attr = CellAttributes::default();
    attr.set_foreground(ColorAttribute::TrueColorWithDefaultFallback(SrgbaTuple(
        r as f32 / 255.,
        g as f32 / 255.,
        b as f32 / 255.,
        1.,
    )));
    attr
}

/// The pane under an overlay such as copy mode, whose cursor is the shell's
/// and which knows the commands. An overlay reports the same pane id.
pub fn shell_pane(pane: &Arc<dyn Pane>) -> Arc<dyn Pane> {
    mux::Mux::get()
        .get_pane(pane.pane_id())
        .unwrap_or_else(|| Arc::clone(pane))
}

fn mark_at(marks: &[CommandMark], row: StableRowIndex) -> Option<&CommandMark> {
    marks
        .binary_search_by_key(&row, |m| m.row)
        .ok()
        .map(|i| &marks[i])
}

fn short_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60. {
        format!("{:.1}s", secs)
    } else if secs < 3600. {
        format!("{}m{:02}s", d.as_secs() / 60, d.as_secs() % 60)
    } else {
        format!("{}h{:02}m", d.as_secs() / 3600, d.as_secs() / 60 % 60)
    }
}

impl crate::TermWindow {
    /// Draws one line of cells at a pixel position
    fn paint_text_line(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pane: &Arc<dyn Pane>,
        line: &Line,
        x: f32,
        y: f32,
    ) -> anyhow::Result<()> {
        let palette = pane.palette();
        let cell_width = self.render_metrics.cell_size.width as f32;
        let cols = line.len().max(1);
        let gl_state = self.render_state.as_ref().unwrap();
        let white_space = gl_state.util_sprites.white_space.texture_coords();
        let filled_box = gl_state.util_sprites.filled_box.texture_coords();
        let default_bg = palette
            .resolve_bg(ColorAttribute::Default)
            .to_linear()
            .mul_alpha(0.);
        let dims = RenderableDimensions {
            cols,
            physical_top: 0,
            scrollback_rows: 0,
            scrollback_top: 0,
            viewport_rows: 1,
            dpi: self.terminal_size.dpi,
            pixel_height: self.render_metrics.cell_size.height as usize,
            pixel_width: self.terminal_size.pixel_width,
            reverse_video: false,
        };
        self.render_screen_line(
            RenderScreenLineParams {
                top_pixel_y: y,
                left_pixel_x: x,
                pixel_width: cols as f32 * cell_width,
                stable_line_idx: None,
                line,
                selection: 0..0,
                cursor: &Default::default(),
                palette: &palette,
                dims: &dims,
                config: &self.config,
                cursor_border_color: LinearRgba::default(),
                foreground: palette.foreground.to_linear(),
                pane: None,
                is_active: true,
                selection_fg: LinearRgba::default(),
                selection_bg: LinearRgba::default(),
                cursor_fg: LinearRgba::default(),
                cursor_bg: LinearRgba::default(),
                cursor_is_default_color: true,
                white_space,
                filled_box,
                window_is_transparent: false,
                default_bg,
                style: None,
                font: None,
                use_pixel_positioning: self.config.experimental_pixel_positioning,
                render_metrics: self.render_metrics,
                shape_key: None,
                password_input: false,
            },
            layers,
        )
        .context("render_screen_line")?;
        Ok(())
    }

    /// The gutter text belonging to a row
    fn gutter_line(&self, row: StableRowIndex, marks: &[CommandMark], wrapped: bool) -> Line {
        let mut line = Line::with_width(0, SEQ_ZERO);
        let mut put = |text: String, attr: CellAttributes| {
            let at = line.len();
            for (i, c) in text.chars().enumerate() {
                let mut utf8 = [0; 4];
                line.set_cell_grapheme(at + i, c.encode_utf8(&mut utf8), 1, attr.clone(), SEQ_ZERO);
            }
        };
        if self.config.gutter_command_status {
            match mark_at(marks, row) {
                Some(CommandMark { ok: Some(ok), .. }) => {
                    let (mark, attr) = if *ok {
                        ("✓", coloured(22, 198, 12))
                    } else {
                        ("✗", coloured(231, 72, 86))
                    };
                    put(format!("{mark} "), attr);
                }
                Some(_) => put("· ".to_string(), coloured(193, 156, 0)),
                None => put(" ".repeat(STATUS_CELLS), CellAttributes::default()),
            }
        }
        if self.config.line_number_gutter || GUTTER_PEEK.load(Ordering::Relaxed) {
            let number = if wrapped {
                String::new()
            } else {
                (row + 1).to_string()
            };
            put(format!("{:>4} ", number), coloured(104, 104, 104));
        }
        line
    }

    /// Numbers and command results to the left of one row of the leftmost pane
    pub fn paint_gutter(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        marks: &[CommandMark],
        first_row: StableRowIndex,
        rows: usize,
        top: f32,
    ) -> anyhow::Result<()> {
        let cells = gutter_cells(&self.config);
        // not on the launcher and other screens of our own
        let own_screen = pos
            .pane
            .downcast_ref::<mux::termwiztermtab::TermWizTerminalPane>()
            .is_some();
        if cells == 0 || pos.left != 0 || pos.pane.is_alt_screen_active() || own_screen {
            return Ok(());
        }
        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        let (padding_left, _) = self.padding_left_top();
        let x = padding_left + self.get_os_border().left.get() as f32 - cells as f32 * cell_width;

        // the row above tells whether the first row continues a wrapped line
        let from = (first_row - 1).max(pos.pane.get_dimensions().scrollback_top);
        let (start, lines) = pos.pane.get_lines(from..first_row + rows as StableRowIndex);
        // not the copy mode cursor: numbers must not vanish below it
        let cursor_row = shell_pane(&pos.pane).get_cursor_position().y;

        for offset in 0..rows {
            let row = first_row + offset as StableRowIndex;
            let index = (row - start) as usize;
            if row < start || index >= lines.len() {
                continue;
            }
            // nothing below the last thing printed
            if row > cursor_row && lines[index].is_whitespace() {
                continue;
            }
            let wrapped = index > 0 && lines[index - 1].last_cell_was_wrapped();
            let line = self.gutter_line(row, marks, wrapped);
            let y = top + (pos.top + offset) as f32 * cell_height;
            self.paint_text_line(layers, &pos.pane, &line, x, y)?;

            // how long the command took, if the right end of its line is free
            let time = mark_at(marks, row).and_then(|m| m.duration);
            if let Some(time) = time.filter(|_| self.config.gutter_command_status) {
                let text = short_duration(time);
                let len = text.chars().count();
                let used = lines[index]
                    .visible_cells()
                    .filter(|c| c.str() != " ")
                    .last()
                    .map_or(0, |c| c.cell_index() + c.width());
                if used + len + 2 <= pos.width {
                    let mut label = Line::with_width(0, SEQ_ZERO);
                    for (i, c) in text.chars().enumerate() {
                        let mut utf8 = [0; 4];
                        label.set_cell_grapheme(
                            i,
                            c.encode_utf8(&mut utf8),
                            1,
                            coloured(118, 118, 118),
                            SEQ_ZERO,
                        );
                    }
                    let right = padding_left
                        + self.get_os_border().left.get() as f32
                        + (pos.width - len) as f32 * cell_width;
                    self.paint_text_line(layers, &pos.pane, &label, right, y)?;
                }
            }
        }
        Ok(())
    }

    /// Things that go over the top of a pane's text
    pub fn paint_pane_overlays(&mut self, pos: &PositionedPane) -> anyhow::Result<()> {
        let pane_id = pos.pane.pane_id();
        let pinned = self
            .extras
            .pinned
            .get(&pane_id)
            .cloned()
            .unwrap_or_default();
        let ticks = self.config.scrollbar_command_marks && pos.is_active && self.show_scroll_bar;
        let sticky = self.config.sticky_command_header && !pos.pane.is_alt_screen_active();
        if pinned.is_empty() && !ticks && !sticky {
            return Ok(());
        }
        let marks = if ticks || sticky {
            shell_pane(&pos.pane).get_command_marks()
        } else {
            vec![]
        };
        let dims = pos.pane.get_dimensions();
        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        let (padding_left, padding_top) = self.padding_left_top();
        let border = self.get_os_border();
        let tab_bar_height = if self.show_tab_bar {
            self.tab_bar_pixel_height()?
        } else {
            0.
        };
        let (top_bar, bottom_bar) = if self.config.tab_bar_at_bottom {
            (0., tab_bar_height)
        } else {
            (tab_bar_height, 0.)
        };
        let top = top_bar + padding_top + border.top.get() as f32;
        let left = padding_left + border.left.get() as f32 + pos.left as f32 * cell_width;

        // text, background and, for the command header, the row it came from
        let mut heading: Vec<(Line, LinearRgba, Option<StableRowIndex>)> = vec![];
        if sticky {
            let first = self.get_viewport(pane_id).unwrap_or(dims.physical_top);
            if let Some(mark) = marks.iter().rev().find(|m| m.row < first) {
                let (_, mut lines) = pos.pane.get_lines(mark.row..mark.row + 1);
                if let Some(line) = lines.pop() {
                    heading.push((line, rgb(31, 41, 55), Some(mark.row)));
                }
            }
        }
        heading.extend(pinned.into_iter().map(|l| (l, rgb(45, 36, 20), None)));
        let gutter = if pos.left == 0 && !pos.pane.is_alt_screen_active() {
            gutter_cells(&self.config) as f32 * cell_width
        } else {
            0.
        };

        let layer = self
            .render_state
            .as_ref()
            .unwrap()
            .layer_for_zindex(1)
            .context("layer_for_zindex(1)")?;
        let mut layers = layer.quad_allocator();

        let width = pos.width as f32 * cell_width;
        let count = heading.len().min(pos.height.saturating_sub(1));
        for (i, (line, background, row)) in heading.into_iter().take(count).enumerate() {
            let y = top + (pos.top + i) as f32 * cell_height;
            self.filled_rectangle(
                &mut layers,
                0,
                euclid::rect(left - gutter, y, width + gutter, cell_height),
                background,
            )?;
            if let Some(row) = row.filter(|_| gutter > 0.) {
                let numbers = self.gutter_line(row, &marks, false);
                self.paint_text_line(&mut layers, &pos.pane, &numbers, left - gutter, y)?;
            }
            let line = match masking(&self.config) {
                true => mask_secrets(&line).unwrap_or(line),
                false => line,
            };
            self.paint_text_line(&mut layers, &pos.pane, &line, left, y)?;
        }
        if count > 0 {
            let y = top + (pos.top + count) as f32 * cell_height;
            self.filled_rectangle(
                &mut layers,
                2,
                euclid::rect(left - gutter, y - 1., width + gutter, 1.),
                rgb(59, 130, 246),
            )?;
        }

        if ticks {
            let track_top = top_bar + border.top.get() as f32;
            let track = self.dimensions.pixel_height as f32
                - track_top
                - border.bottom.get() as f32
                - bottom_bar;
            let padding = self.effective_right_padding(&self.config) as f32;
            let x = self.dimensions.pixel_width as f32 - padding - border.right.get() as f32;
            let total = dims.scrollback_rows.max(1) as f32;
            for mark in &marks {
                let at = (mark.row - dims.scrollback_top).max(0) as f32 / total;
                let colour = match mark.ok {
                    Some(false) => rgb(231, 72, 86),
                    _ => rgb(59, 130, 246),
                };
                self.filled_rectangle(
                    &mut layers,
                    2,
                    euclid::rect(x, track_top + (at * track).min(track - 3.), padding, 3.),
                    colour,
                )?;
            }
        }
        Ok(())
    }

    /// The strokes drawn over the whole window, and a label saying so
    pub fn paint_screen_draw(&mut self) -> anyhow::Result<()> {
        if !self.extras.draw.active {
            return Ok(());
        }
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return Ok(()),
        };
        let layer = self
            .render_state
            .as_ref()
            .unwrap()
            .layer_for_zindex(100)
            .context("layer_for_zindex(100)")?;
        let mut layers = layer.quad_allocator();
        let strokes = std::mem::take(&mut self.extras.draw.strokes);
        let size = (self.dimensions.dpi as f32 / 96. * 4.).max(3.);
        let mut result = Ok(());
        'strokes: for (pen, points) in &strokes {
            let (r, g, b, _) = PEN_COLOURS[*pen];
            let mut last = points[0];
            for &(x, y) in points {
                let (dx, dy) = (x - last.0, y - last.1);
                // dots close enough together to read as a line
                let steps = (dx.hypot(dy) / (size / 3.)).ceil().max(1.) as usize;
                for i in 1..=steps {
                    let f = i as f32 / steps as f32;
                    let rect = euclid::rect(
                        last.0 + dx * f - size / 2.,
                        last.1 + dy * f - size / 2.,
                        size,
                        size,
                    );
                    if let Err(err) = self.filled_rectangle(&mut layers, 2, rect, rgb(r, g, b)) {
                        result = Err(err);
                        break 'strokes;
                    }
                }
                last = (x, y);
            }
        }
        self.extras.draw.strokes = strokes;
        result?;

        let (r, g, b, _) = PEN_COLOURS[self.extras.draw.pen];
        let label = " DRAW  1-4 colour  z undo  c clear  Esc exit ";
        let mut line = Line::with_width(0, SEQ_ZERO);
        for (i, c) in label.chars().enumerate() {
            let mut utf8 = [0; 4];
            line.set_cell_grapheme(i, c.encode_utf8(&mut utf8), 1, coloured(r, g, b), SEQ_ZERO);
        }
        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        let width = label.len() as f32 * cell_width;
        let x = self.dimensions.pixel_width as f32 - width - 16.;
        let y = self.dimensions.pixel_height as f32 - cell_height - 8.;
        self.filled_rectangle(
            &mut layers,
            0,
            euclid::rect(x, y, width, cell_height),
            rgb(32, 32, 32),
        )?;
        self.paint_text_line(&mut layers, &pane, &line, x, y)
    }

    /// Opens or closes the vim style `:` line at the bottom of the window
    pub fn toggle_command_line(&mut self) {
        self.extras.command = CommandLine {
            active: !self.extras.command.active,
            ..CommandLine::default()
        };
        self.sync_gutter_peek();
    }

    /// Shows the gutter while the command line is open. Only the drawing moves:
    /// resizing the terminal would be slow and would renumber wrapped lines.
    fn sync_gutter_peek(&mut self) {
        GUTTER_PEEK.store(self.extras.command.active, Ordering::Relaxed);
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn command_line_key(&mut self, c: char) {
        self.edit_command_line(c);
        self.sync_gutter_peek();
    }

    fn edit_command_line(&mut self, c: char) {
        match c {
            '\u{1b}' => self.extras.command = CommandLine::default(),
            '\r' | '\n' => self.run_command_line(),
            '\u{8}' | '\u{7f}' => {
                self.extras.command.error = false;
                // deleting the colon leaves the line, as in vim
                if self.extras.command.text.pop().is_none() {
                    self.extras.command.active = false;
                }
            }
            // "::" means a colon for the shell after all
            ':' if self.extras.command.text.is_empty() => {
                self.extras.command = CommandLine::default();
                if let Some(pane) = self.get_active_pane_or_overlay() {
                    if let Err(err) = pane.writer().write_all(b":") {
                        log::error!("writing to the pane: {err:#}");
                    }
                }
            }
            c if !c.is_control() => {
                self.extras.command.error = false;
                self.extras.command.text.push(c);
            }
            _ => {}
        }
    }

    fn run_command_line(&mut self) {
        let text = self.extras.command.text.trim().to_string();
        if text.is_empty() || text == "q" {
            self.extras.command = CommandLine::default();
            return;
        }
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };
        // "v" alone: copy mode where the cursor is
        if text == "v" {
            self.extras.command = CommandLine::default();
            self.copy_mode(&pane);
            return;
        }
        let command = match parse_command(&text) {
            Some(command) => command,
            None => {
                self.extras.command.error = true;
                return;
            }
        };
        self.extras.command = CommandLine::default();

        let dims = pane.get_dimensions();
        let first = dims.scrollback_top;
        let last = first + dims.scrollback_rows.max(1) as StableRowIndex - 1;
        // the gutter shows row + 1
        let row = |at: At| match at {
            At::Line(n) => (n - 1).clamp(first, last),
            At::Last => last,
        };
        let pane_id = pane.pane_id();
        let from = row(command.from);
        let to = command.to.map(row);
        let (start, end) = match to {
            Some(to) => (from.min(to), from.max(to)),
            None => (from, from),
        };

        if command.select {
            if let Some(overlay) = self.copy_mode(&pane) {
                if let Some(copy) = overlay.downcast_ref::<CopyOverlay>() {
                    copy.go_to_rows(start, to.map(|_| end));
                }
            }
            return;
        }

        if command.yank {
            let (_, lines) = pane.get_lines(start..end + 1);
            let mut yanked = String::new();
            for line in &lines {
                let text = line.as_str();
                // a wrapped line is one line of text
                if line.last_cell_was_wrapped() {
                    yanked.push_str(&text);
                } else {
                    yanked.push_str(text.trim_end());
                    yanked.push('\n');
                }
            }
            self.copy_to_clipboard(
                config::keyassignment::ClipboardCopyDestination::Clipboard,
                yanked.trim_end().to_string(),
            );
        } else if to.is_some() {
            // show the range as a selection, ready for Ctrl+C
            let mut selection = self.selection(pane_id);
            selection.seqno = pane.get_current_seqno();
            selection.origin = None;
            selection.rectangular = false;
            selection.range = Some(SelectionRange {
                start: SelectionCoordinate::x_y(0, start),
                end: SelectionCoordinate::x_y(usize::MAX, end),
            });
        }

        // leave a few lines above, clear of the sticky header
        if !command.yank {
            self.set_viewport(pane_id, Some(start - 3), dims);
        }
    }

    /// Enters copy mode on the pane and returns its overlay
    fn copy_mode(&mut self, pane: &Arc<dyn Pane>) -> Option<Arc<dyn Pane>> {
        if let Err(err) = self.perform_key_assignment(pane, &KeyAssignment::ActivateCopyMode) {
            log::error!("activating copy mode: {err:#}");
            return None;
        }
        self.get_active_pane_or_overlay()
    }

    /// The `:` line, over the bottom row
    pub fn paint_command_line(&mut self) -> anyhow::Result<()> {
        if !self.extras.command.active {
            return Ok(());
        }
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return Ok(()),
        };
        let layer = self
            .render_state
            .as_ref()
            .unwrap()
            .layer_for_zindex(100)
            .context("layer_for_zindex(100)")?;
        let mut layers = layer.quad_allocator();

        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        let typed = format!(":{}", self.extras.command.text);
        let note = if self.extras.command.error {
            "   E: use 42, $, 12,30, then y to copy or v for copy mode"
        } else {
            ""
        };
        let mut line = Line::with_width(0, SEQ_ZERO);
        let mut col = 0;
        for (text, attr) in [
            (typed.as_str(), coloured(255, 255, 255)),
            (note, coloured(231, 72, 86)),
        ] {
            for c in text.chars() {
                let mut utf8 = [0; 4];
                line.set_cell_grapheme(col, c.encode_utf8(&mut utf8), 1, attr.clone(), SEQ_ZERO);
                col += 1;
            }
        }
        let width = self.dimensions.pixel_width as f32;
        let y = self.dimensions.pixel_height as f32 - cell_height - 4.;
        let x = self.padding_left_top().0.min(8.);
        self.filled_rectangle(
            &mut layers,
            0,
            euclid::rect(0., y - 4., width, cell_height + 8.),
            rgb(32, 32, 32),
        )?;
        // the cursor
        self.filled_rectangle(
            &mut layers,
            0,
            euclid::rect(
                x + typed.chars().count() as f32 * cell_width,
                y,
                cell_width,
                cell_height,
            ),
            rgb(204, 204, 204),
        )?;
        self.paint_text_line(&mut layers, &pane, &line, x, y)
    }

    /// Keeps the selected lines at the top of the pane, or releases them
    pub fn toggle_pin(&mut self, pane: &Arc<dyn Pane>) {
        let pane_id = pane.pane_id();
        let range = self.selection(pane_id).range.clone();
        match range {
            Some(range) => {
                let rows = range.rows();
                let end = rows.end.min(rows.start + MAX_PINNED as StableRowIndex);
                let (_, lines) = pane.get_lines(rows.start..end);
                self.extras.pinned.insert(pane_id, lines);
                self.selection(pane_id).clear();
            }
            None => {
                self.extras.pinned.remove(&pane_id);
            }
        }
    }

    /// Call when the view moves, so that the next frames can glide there
    pub fn start_smooth_scroll(&mut self, pane_id: PaneId, rows: isize) {
        if self.config.smooth_scrolling && rows != 0 {
            let rows = rows.clamp(-MAX_SCROLL_ROWS, MAX_SCROLL_ROWS);
            self.extras.scroll = Some((pane_id, rows as f32, Instant::now()));
        }
    }

    /// How far, in rows, the text of this pane is still from where it belongs
    pub fn smooth_scroll_offset(&mut self, pane_id: PaneId) -> f32 {
        let (id, rows, started) = match self.extras.scroll {
            Some(s) => s,
            None => return 0.,
        };
        if id != pane_id {
            return 0.;
        }
        let elapsed = started.elapsed();
        if elapsed >= SCROLL_TIME {
            self.extras.scroll = None;
            return 0.;
        }
        let left = 1. - elapsed.as_secs_f32() / SCROLL_TIME.as_secs_f32();
        self.update_next_frame_time(Some(Instant::now() + Duration::from_millis(8)));
        rows * left * left
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn line_commands() {
        let cmd = |from, to, yank| {
            Some(LineCommand {
                from,
                to,
                yank,
                select: false,
            })
        };
        assert!(parse_command("12,30v").unwrap().select);
        assert!(!parse_command("42v").unwrap().yank);
        assert_eq!(parse_command("42"), cmd(At::Line(42), None, false));
        assert_eq!(parse_command("$"), cmd(At::Last, None, false));
        assert_eq!(
            parse_command("12,30y"),
            cmd(At::Line(12), Some(At::Line(30)), true)
        );
        assert_eq!(
            parse_command(" 12-$ "),
            cmd(At::Line(12), Some(At::Last), false)
        );
        assert_eq!(parse_command("%y"), cmd(At::Line(1), Some(At::Last), true));
        assert_eq!(parse_command("wq"), None);
        assert_eq!(parse_command("y"), None);
    }
}
