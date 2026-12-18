//! Drawing over the window: shapes, a tool dock, an options bar, panning and
//! zooming. Shapes live in canvas coordinates; `pan` and `zoom` map them to
//! the window.
use super::extras::{coloured, rgb};
use crate::termwindow::TermWindow;
use ::window::{Modifiers, MouseEvent, MouseEventKind as WMEK, MousePress, WindowOps};
use anyhow::Context;
use crate::quad::{QuadTrait, TripleLayerQuadAllocator, TripleLayerQuadAllocatorTrait};
use mux::pane::Pane;
use std::sync::Arc;
use termwiz::surface::SEQ_ZERO;
use wezterm_term::Line;
use window::color::LinearRgba;
use ::window::bitmaps::{BitmapImage, Image};
use tiny_skia as sk;

type P = (f32, f32);

const COLOURS: [(u8, u8, u8); 5] = [
    (255, 107, 107),
    (255, 212, 59),
    (81, 207, 102),
    (242, 240, 234),
    (106, 168, 255),
];
/// Background fills, after "none"
const BACKGROUNDS: [(u8, u8, u8); 4] = [(255, 107, 107), (255, 212, 59), (81, 207, 102), (106, 168, 255)];
const THEME_BG: (u8, u8, u8) = (35, 35, 41);
const THEME_BORDER: (u8, u8, u8) = (58, 58, 68);
const THEME_INK: (u8, u8, u8) = (216, 214, 232);
const THEME_SUB: (u8, u8, u8) = (154, 152, 172);
const THEME_HOVER: (u8, u8, u8) = (49, 49, 59);
const SEL_BG: (u8, u8, u8) = (64, 62, 106);
const SEL_INK: (u8, u8, u8) = (201, 198, 255);
/// Line widths in logical pixels
const WIDTHS: [f32; 5] = [1.5, 3., 6., 10., 16.];
const ACCENT: (u8, u8, u8) = (105, 101, 219);
const MAX_UNDO: usize = 64;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Tool {
    #[default]
    Select,
    Hand,
    Pen,
    Box,
    Diamond,
    Ellipse,
    Line,
    Arrow,
    Text,
    Eraser,
}

const TOOLS: [(Tool, char); 10] = [
    (Tool::Hand, 'h'),
    (Tool::Select, 'v'),
    (Tool::Box, 'r'),
    (Tool::Diamond, 'd'),
    (Tool::Ellipse, 'o'),
    (Tool::Arrow, 'a'),
    (Tool::Line, 'l'),
    (Tool::Pen, 'p'),
    (Tool::Text, 't'),
    (Tool::Eraser, 'e'),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    colour: usize,
    width: usize,
    /// 0 solid, 1 dashed, 2 dotted
    dash: u8,
    /// 0 none, then one of BACKGROUNDS
    bg: usize,
    /// rounded corners on boxes
    round: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            colour: 0,
            width: 1,
            dash: 0,
            bg: 0,
            round: true,
        }
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Stroke(Vec<P>),
    Rect(P, P),
    Diamond(P, P),
    Ellipse(P, P),
    Line(P, P),
    Arrow(P, P),
    Text(P, String),
}

#[derive(Clone, Debug)]
struct Shape {
    kind: Kind,
    style: Style,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Tool(Tool),
    Colour(usize),
    Bg(usize),
    Width(usize),
    Dash(u8),
    Edges(bool),
    Undo,
    Redo,
    Save,
    CopyImage,
    Canvas,
    Clear,
    Close,
    Panel,
    Help,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Fit,
}

/// What a copy or paste key asks of the system clipboard
pub enum ClipAction {
    None,
    Copy(String),
    Paste,
}

#[derive(Default)]
enum Drag {
    #[default]
    None,
    Creating,
    Panning(P),
    Moving { last: P, moved: bool },
    /// rubber band: where it started on screen, and what was selected before
    Marquee { start: P, base: Vec<usize> },
    Erasing,
    Minimap,
}

#[derive(Clone, Copy)]
pub struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn has(&self, p: P) -> bool {
        p.0 >= self.x && p.0 <= self.x + self.w && p.1 >= self.y && p.1 <= self.y + self.h
    }
    fn inset(&self, d: f32) -> Self {
        Self::new(self.x + d, self.y + d, self.w - 2. * d, self.h - 2. * d)
    }
    fn centre(&self) -> P {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }
}

pub struct Panel {
    r: R,
    radius: f32,
}

/// Where the buttons and panels are, for painting and for clicks
pub struct Ui {
    scale: f32,
    area: R,
    cell: P,
    btns: Vec<(R, Action)>,
    panels: Vec<Panel>,
    /// small labels: position, text, is a title
    texts: Vec<(P, String, bool)>,
    minimap: Option<R>,
    zoom_label: R,
    help: Option<R>,
}

impl Ui {
    fn hit(&self, p: P) -> Option<Action> {
        self.btns.iter().find(|(r, _)| r.has(p)).map(|(_, a)| *a)
    }
    fn covers(&self, p: P) -> bool {
        self.panels.iter().any(|q| q.r.has(p)) || self.minimap.map_or(false, |r| r.has(p))
    }
}

/// Edge of the squares the overlay is uploaded in
const TILE: u32 = 128;

/// What the drawing is painted into: one picture for the canvas and one for
/// the interface, both the size of the pane
struct Gfx {
    pms: [Option<sk::Pixmap>; 2],
    mask: Option<sk::Mask>,
    mask_dims: (u32, u32),
    /// which picture the next shape goes into
    target: usize,
    /// top left of the pane in window pixels, whole numbers
    origin: P,
}

impl Default for Gfx {
    fn default() -> Self {
        Self { pms: [None, None], mask: None, mask_dims: (0, 0), target: 0, origin: (0., 0.) }
    }
}

pub struct ScreenDraw {
    pub active: bool,
    canvas: bool,
    tool: Tool,
    style: Style,
    shapes: Vec<Shape>,
    undo: Vec<Vec<Shape>>,
    redo: Vec<Vec<Shape>>,
    /// the properties card is open
    panel: bool,
    help: bool,
    /// indices into `shapes`, ascending
    selected: Vec<usize>,
    /// the rubber band being dragged, on screen
    marquee: Option<(P, P)>,
    /// copied shapes, and the text that went to the system clipboard with them
    clip_shapes: Vec<Shape>,
    clip_text: String,
    paste_n: u32,
    editing: bool,
    pan: P,
    zoom: f32,
    drag: Drag,
    cursor: Option<P>,
    hover: Option<Action>,
    /// the active pane: nothing is drawn or clicked outside of it
    area: R,
    clip: Option<R>,
    cell: P,
    /// 1: paint without the interface for a frame, 2: capture what is on screen
    pub pending_save: u8,
    /// the picture taken for saving goes to the clipboard instead
    copy_image: bool,
    gfx: std::cell::RefCell<Gfx>,
    saved: Option<String>,
    /// written by the save dialog's thread
    save_result: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl Default for ScreenDraw {
    fn default() -> Self {
        Self {
            active: false,
            canvas: false,
            tool: Tool::Select,
            style: Style::default(),
            shapes: vec![],
            undo: vec![],
            redo: vec![],
            panel: true,
            help: true,
            selected: vec![],
            marquee: None,
            clip_shapes: vec![],
            clip_text: String::new(),
            paste_n: 0,
            editing: false,
            pan: (0., 0.),
            zoom: 1.,
            drag: Drag::None,
            cursor: None,
            hover: None,
            area: R::new(0., 0., 1280., 720.),
            clip: None,
            cell: (8., 16.),
            pending_save: 0,
            copy_image: false,
            gfx: Default::default(),
            saved: None,
            save_result: Default::default(),
        }
    }
}

fn dist_to_segment(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0. {
        0.
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0., 1.)
    };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

fn ordered(a: P, b: P) -> (P, P) {
    ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)))
}

fn square_from(a: P, b: P) -> P {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let m = dx.abs().max(dy.abs());
    (a.0 + m * dx.signum(), a.1 + m * dy.signum())
}

fn snap_45(a: P, b: P) -> P {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    let len = dx.hypot(dy);
    (a.0 + len * angle.cos(), a.1 + len * angle.sin())
}

fn translate(kind: &mut Kind, d: P) {
    let mv = |p: &mut P| {
        p.0 += d.0;
        p.1 += d.1;
    };
    match kind {
        Kind::Stroke(points) => points.iter_mut().for_each(mv),
        Kind::Rect(a, b)
        | Kind::Diamond(a, b)
        | Kind::Ellipse(a, b)
        | Kind::Line(a, b)
        | Kind::Arrow(a, b) => {
            mv(a);
            mv(b);
        }
        Kind::Text(p, _) => mv(p),
    }
}

impl ScreenDraw {
    pub fn toggle(&mut self) {
        if self.editing {
            self.finish_text();
        }
        self.active = !self.active;
        self.drag = Drag::None;
        self.selected.clear();
        self.marquee = None;
        self.pending_save = 0;
        self.saved = None;
    }

    fn to_world(&self, p: P) -> P {
        ((p.0 - self.pan.0) / self.zoom, (p.1 - self.pan.1) / self.zoom)
    }

    fn to_screen(&self, p: P) -> P {
        (p.0 * self.zoom + self.pan.0, p.1 * self.zoom + self.pan.1)
    }

    fn push_undo(&mut self) {
        self.redo.clear();
        self.undo.push(self.shapes.clone());
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }

    fn undo(&mut self) {
        if self.editing {
            self.finish_text();
        }
        if let Some(shapes) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.shapes, shapes));
            self.selected.clear();
        }
    }

    fn redo(&mut self) {
        if let Some(shapes) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.shapes, shapes));
            self.selected.clear();
        }
    }

    fn zoom_by(&mut self, factor: f32, about: P) {
        let before = self.to_world(about);
        self.zoom = (self.zoom * factor).clamp(0.1, 8.);
        self.pan = (
            about.0 - before.0 * self.zoom,
            about.1 - before.1 * self.zoom,
        );
    }

    fn fit(&mut self) {
        let Some((min, max)) = self.bounds() else {
            self.zoom = 1.;
            self.pan = (0., 0.);
            return;
        };
        let margin = 120.;
        let (bw, bh) = ((max.0 - min.0).max(1.), (max.1 - min.1).max(1.));
        let a = self.area;
        self.zoom = ((a.w - margin) / bw).min((a.h - margin) / bh).clamp(0.1, 2.);
        self.pan = (
            a.centre().0 - (min.0 + bw / 2.) * self.zoom,
            a.centre().1 - (min.1 + bh / 2.) * self.zoom,
        );
    }

    fn shape_box(&self, shape: &Shape) -> (P, P) {
        match &shape.kind {
            Kind::Stroke(points) => {
                let mut min = points[0];
                let mut max = points[0];
                for p in points {
                    min = (min.0.min(p.0), min.1.min(p.1));
                    max = (max.0.max(p.0), max.1.max(p.1));
                }
                (min, max)
            }
            Kind::Rect(a, b)
            | Kind::Diamond(a, b)
            | Kind::Ellipse(a, b)
            | Kind::Line(a, b)
            | Kind::Arrow(a, b) => ordered(*a, *b),
            Kind::Text(p, text) => (
                *p,
                (
                    p.0 + text.chars().count().max(1) as f32 * self.cell.0 / self.zoom,
                    p.1 + self.cell.1 / self.zoom,
                ),
            ),
        }
    }

    /// The box around everything drawn, in canvas coordinates
    fn bounds(&self) -> Option<(P, P)> {
        let mut result: Option<(P, P)> = None;
        for shape in &self.shapes {
            let (a, b) = self.shape_box(shape);
            result = Some(match result {
                None => (a, b),
                Some((min, max)) => (
                    (min.0.min(a.0), min.1.min(a.1)),
                    (max.0.max(b.0), max.1.max(b.1)),
                ),
            });
        }
        result
    }

    fn hit(&self, shape: &Shape, w: P, tol: f32) -> bool {
        let tol = tol + WIDTHS[shape.style.width] / self.zoom / 2.;
        match &shape.kind {
            Kind::Stroke(points) => points.iter().enumerate().any(|(i, &p)| {
                dist_to_segment(w, if i == 0 { p } else { points[i - 1] }, p) <= tol
            }),
            Kind::Line(a, b) | Kind::Arrow(a, b) => dist_to_segment(w, *a, *b) <= tol,
            Kind::Rect(a, b) => {
                let (min, max) = ordered(*a, *b);
                if shape.style.bg > 0 && w.0 >= min.0 && w.0 <= max.0 && w.1 >= min.1 && w.1 <= max.1
                {
                    return true;
                }
                let c = [min, (max.0, min.1), max, (min.0, max.1), min];
                c.windows(2).any(|s| dist_to_segment(w, s[0], s[1]) <= tol)
            }
            Kind::Diamond(a, b) => {
                let (min, max) = ordered(*a, *b);
                let (cx, cy) = ((min.0 + max.0) / 2., (min.1 + max.1) / 2.);
                let (hw, hh) = (((max.0 - min.0) / 2.).max(0.5), ((max.1 - min.1) / 2.).max(0.5));
                if shape.style.bg > 0 && (w.0 - cx).abs() / hw + (w.1 - cy).abs() / hh <= 1. {
                    return true;
                }
                let c = [(cx, min.1), (max.0, cy), (cx, max.1), (min.0, cy), (cx, min.1)];
                c.windows(2).any(|s| dist_to_segment(w, s[0], s[1]) <= tol)
            }
            Kind::Ellipse(a, b) => {
                let (min, max) = ordered(*a, *b);
                let (cx, cy) = ((min.0 + max.0) / 2., (min.1 + max.1) / 2.);
                let (rx, ry) = (((max.0 - min.0) / 2.).max(0.5), ((max.1 - min.1) / 2.).max(0.5));
                let r = (((w.0 - cx) / rx).powi(2) + ((w.1 - cy) / ry).powi(2)).sqrt();
                (shape.style.bg > 0 && r <= 1.) || (r - 1.).abs() * rx.min(ry) <= tol
            }
            Kind::Text(..) => {
                let (min, max) = self.shape_box(shape);
                w.0 >= min.0 - tol && w.0 <= max.0 + tol && w.1 >= min.1 - tol && w.1 <= max.1 + tol
            }
        }
    }

    fn pick(&self, w: P, tol: f32) -> Option<usize> {
        (0..self.shapes.len())
            .rev()
            .find(|&i| self.hit(&self.shapes[i], w, tol))
    }

    fn finish_text(&mut self) {
        self.editing = false;
        if matches!(self.shapes.last(), Some(Shape { kind: Kind::Text(_, t), .. }) if t.is_empty()) {
            self.shapes.pop();
            self.undo.pop();
        }
    }

    fn select_style(&mut self, apply: impl FnOnce(&mut Style)) {
        apply(&mut self.style);
        { let n = self.shapes.len(); self.selected.retain(|&i| i < n); }
        if !self.selected.is_empty() {
            self.push_undo();
            for &i in &self.selected {
                self.shapes[i].style = self.style;
            }
        }
    }

    fn act(&mut self, action: Action) {
        self.saved = None;
        if self.editing && !matches!(action, Action::Colour(_)) {
            self.finish_text();
        }
        match action {
            Action::Tool(tool) => {
                self.tool = tool;
                if tool != Tool::Select {
                    self.selected.clear();
                }
            }
            Action::Colour(i) => self.select_style(|s| s.colour = i),
            Action::Width(i) => self.select_style(|s| s.width = i),
            Action::Dash(i) => self.select_style(|s| s.dash = i),
            Action::Bg(i) => self.select_style(|s| s.bg = i),
            Action::Edges(r) => self.select_style(|s| s.round = r),
            Action::Undo => self.undo(),
            Action::Redo => self.redo(),
            Action::Panel => self.panel = !self.panel,
            Action::Help => self.help = !self.help,
            Action::Save => {
                self.copy_image = false;
                self.pending_save = 1;
            }
            Action::CopyImage => {
                self.copy_image = true;
                self.pending_save = 1;
            }
            Action::Canvas => self.canvas = !self.canvas,
            Action::Clear => self.clear_all(),
            Action::Close => {
                self.toggle();
            }
            Action::ZoomIn => self.zoom_by(1.25, self.area.centre()),
            Action::ZoomOut => self.zoom_by(0.8, self.area.centre()),
            Action::ZoomReset => {
                let c = self.area.centre();
                self.zoom_by(1. / self.zoom, c);
            }
            Action::Fit => self.fit(),
        }
    }

    /// Typed keys. Returns false for keys that mean nothing here; they are
    /// still swallowed.
    pub fn key(&mut self, c: char) -> bool {
        if self.editing {
            match c {
                '\u{1b}' | '\r' | '\n' => self.finish_text(),
                '\u{8}' | '\u{7f}' => {
                    if let Some(Shape { kind: Kind::Text(_, t), .. }) = self.shapes.last_mut() {
                        t.pop();
                    }
                }
                c if !c.is_control() => {
                    if let Some(Shape { kind: Kind::Text(_, t), .. }) = self.shapes.last_mut() {
                        t.push(c);
                    }
                }
                _ => return false,
            }
            return true;
        }
        self.saved = None;
        let lower = c.to_ascii_lowercase();
        if let Some((tool, _)) = TOOLS.iter().find(|(_, k)| *k == lower) {
            self.act(Action::Tool(*tool));
            return true;
        }
        match c {
            '1'..='5' => self.act(Action::Colour(c as usize - '1' as usize)),
            '\t' => self.act(Action::Panel),
            '?' | '/' => self.act(Action::Help),
            'y' | 'Y' => self.redo(),
            's' | 'S' => self.act(Action::Save),
            'z' | 'Z' => self.undo(),
            'c' | 'C' => self.clear_all(),
            '[' => self.step_width(-1),
            ']' => self.step_width(1),
            'g' | 'G' => self.act(Action::Canvas),
            '0' => self.act(Action::ZoomReset),
            'f' | 'F' => self.act(Action::Fit),
            '+' | '=' => self.act(Action::ZoomIn),
            '-' | '_' => self.act(Action::ZoomOut),
            '\u{8}' | '\u{7f}' => self.delete_selected(),
            '\u{1b}' | 'q' | 'Q' => self.toggle(),
            _ => return false,
        }
        true
    }

    fn clear_all(&mut self) {
        if self.editing {
            self.finish_text();
        }
        if !self.shapes.is_empty() {
            self.push_undo();
            self.shapes.clear();
            self.selected.clear();
        }
    }

    fn step_width(&mut self, d: i32) {
        let i = (self.style.width as i32 + d).clamp(0, WIDTHS.len() as i32 - 1) as usize;
        self.act(Action::Width(i));
    }

    fn delete_selected(&mut self) {
        { let n = self.shapes.len(); self.selected.retain(|&i| i < n); }
        if self.selected.is_empty() {
            return;
        }
        self.push_undo();
        for &i in self.selected.iter().rev() {
            self.shapes.remove(i);
        }
        self.selected.clear();
    }

    /// A point inside the box around the selection, away from any outline,
    /// still grabs the selection: the first selected shape stands for it
    fn selection_at(&self, w: P, tol: f32) -> Option<usize> {
        let mut it = self.selected.iter().filter_map(|&i| self.shapes.get(i).map(|s| (i, self.shape_box(s))));
        let (first, (a, b)) = it.next()?;
        let (mut min, mut max) = (a, b);
        for (_, (a, b)) in it {
            min = (min.0.min(a.0), min.1.min(a.1));
            max = (max.0.max(b.0), max.1.max(b.1));
        }
        let inside = w.0 >= min.0 - tol && w.0 <= max.0 + tol && w.1 >= min.1 - tol && w.1 <= max.1 + tol;
        inside.then_some(first)
    }

    fn select_all(&mut self) {
        self.selected = (0..self.shapes.len()).collect();
    }

    /// The text of the selected text shapes, one per line
    fn selected_text(&self) -> String {
        self.selected
            .iter()
            .filter_map(|&i| match self.shapes.get(i) {
                Some(Shape { kind: Kind::Text(_, t), .. }) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Where pasted things go: under the mouse, or the middle of the pane
    fn paste_origin(&self) -> P {
        let at = self.cursor.filter(|&c| self.area.has(c)).unwrap_or_else(|| self.area.centre());
        self.to_world(at)
    }

    /// Ctrl+C, X, V, D and L. Returns what the window has to do with the
    /// system clipboard.
    pub fn ctrl_key(&mut self, k: char) -> ClipAction {
        self.saved = None;
        { let n = self.shapes.len(); self.selected.retain(|&i| i < n); }
        match k {
            'c' | 'x' => {
                if self.editing {
                    if let Some(Shape { kind: Kind::Text(_, t), .. }) = self.shapes.last() {
                        return ClipAction::Copy(t.clone());
                    }
                    return ClipAction::None;
                }
                if self.selected.is_empty() {
                    // nothing selected: copy the whole picture
                    if k == 'c' {
                        self.act(Action::CopyImage);
                    }
                    return ClipAction::None;
                }
                self.clip_shapes = self.selected.iter().map(|&i| self.shapes[i].clone()).collect();
                self.paste_n = 0;
                let text = self.selected_text();
                self.clip_text = if text.is_empty() {
                    format!("{} drawn shapes", self.clip_shapes.len())
                } else {
                    text
                };
                if k == 'x' {
                    self.delete_selected();
                }
                ClipAction::Copy(self.clip_text.clone())
            }
            'v' => ClipAction::Paste,
            'i' => {
                self.act(Action::CopyImage);
                ClipAction::None
            }
            'd' => {
                if self.editing {
                    return ClipAction::None;
                }
                let copies: Vec<Shape> = self.selected.iter().map(|&i| self.shapes[i].clone()).collect();
                self.add_copies(copies, None);
                ClipAction::None
            }
            'l' => {
                if self.editing {
                    self.finish_text();
                }
                self.select_all();
                ClipAction::None
            }
            _ => ClipAction::None,
        }
    }

    /// Adds shapes, selected, nudged away from where they came from
    fn add_copies(&mut self, mut copies: Vec<Shape>, to: Option<P>) {
        if copies.is_empty() {
            return;
        }
        self.paste_n += 1;
        let nudge = 16. * self.paste_n as f32 / self.zoom;
        let mut d = (nudge, nudge);
        if let Some(at) = to {
            let (min, _) = copies
                .iter()
                .map(|s| self.shape_box(s))
                .reduce(|(a, b), (c, e)| ((a.0.min(c.0), a.1.min(c.1)), (b.0.max(e.0), b.1.max(e.1))))
                .unwrap();
            d = (at.0 - min.0 + nudge - 16. / self.zoom, at.1 - min.1 + nudge - 16. / self.zoom);
        }
        for c in &mut copies {
            translate(&mut c.kind, d);
        }
        self.push_undo();
        let first = self.shapes.len();
        self.shapes.extend(copies);
        self.selected = (first..self.shapes.len()).collect();
        self.tool = Tool::Select;
    }

    /// What arrived from the system clipboard after Ctrl+V
    pub fn paste(&mut self, text: String) {
        self.saved = None;
        if self.editing {
            // one line: new lines become spaces
            let flat: String = text.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect();
            if let Some(Shape { kind: Kind::Text(_, t), .. }) = self.shapes.last_mut() {
                t.push_str(&flat);
            }
            return;
        }
        if !self.clip_shapes.is_empty() && text == self.clip_text {
            let at = self.paste_origin();
            let copies = self.clip_shapes.clone();
            self.add_copies(copies, Some(at));
            return;
        }
        // something else was copied since: its text becomes text shapes
        let lines: Vec<String> = text
            .lines()
            .map(|l| l.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect::<String>())
            .take(60)
            .collect();
        if lines.iter().all(|l| l.trim().is_empty()) {
            return;
        }
        let (x, y) = self.paste_origin();
        let step = self.cell.1 / self.zoom;
        let style = self.style;
        self.push_undo();
        let first = self.shapes.len();
        for (i, l) in lines.into_iter().enumerate() {
            if l.is_empty() {
                continue;
            }
            self.shapes.push(Shape { kind: Kind::Text((x, y + i as f32 * step), l), style });
        }
        self.selected = (first..self.shapes.len()).collect();
        self.tool = Tool::Select;
    }

    fn erase_at(&mut self, p: P, radius: f32) {
        let w = self.to_world(p);
        let tol = radius / self.zoom;
        let keep: Vec<bool> = self.shapes.iter().map(|s| !self.hit(s, w, tol)).collect();
        let mut keep = keep.into_iter();
        self.shapes.retain(|_| keep.next().unwrap_or(true));
        self.selected.clear();
    }

    /// Mouse events. Returns (repaint, let the terminal have it too)
    pub fn mouse(&mut self, ev: &MouseEvent, ui: &Ui) -> (bool, bool) {
        let p = (ev.coords.x as f32, ev.coords.y as f32);
        self.cursor = Some(p);
        self.area = ui.area;
        self.cell = ui.cell;
        let inside = ui.area.has(p);
        let shift = ev.modifiers.contains(Modifiers::SHIFT);
        let reach = 10. * ui.scale;
        // outside the pane (tab bar, other panes) the window works as usual,
        // unless a drag that began inside is still going
        if !inside && matches!(self.drag, Drag::None) {
            return (false, true);
        }
        match ev.kind {
            WMEK::Press(MousePress::Left) => {
                self.saved = None;
                if let Some(action) = ui.hit(p) {
                    self.act(action);
                    return (true, false);
                }
                if let Some(map) = ui.minimap.filter(|r| r.has(p)) {
                    self.drag = Drag::Minimap;
                    self.jump_from_minimap(p, map);
                    return (true, false);
                }
                if ui.covers(p) {
                    return (false, false);
                }
                if self.editing {
                    self.finish_text();
                }
                let w = self.to_world(p);
                let style = self.style;
                match self.tool {
                    Tool::Hand => self.drag = Drag::Panning(p),
                    Tool::Select => match self.pick(w, reach / self.zoom).or_else(|| self.selection_at(w, reach / self.zoom)) {
                        Some(i) => {
                            if shift {
                                // Shift adds to the selection, or takes the shape out of it
                                if let Some(at) = self.selected.iter().position(|&s| s == i) {
                                    self.selected.remove(at);
                                } else {
                                    self.selected.push(i);
                                    self.selected.sort_unstable();
                                }
                            } else if !self.selected.contains(&i) {
                                self.selected = vec![i];
                            }
                            if self.selected.contains(&i) {
                                if self.selected.len() == 1 {
                                    self.style = self.shapes[i].style;
                                }
                                self.push_undo();
                                self.drag = Drag::Moving { last: w, moved: false };
                            }
                        }
                        None => {
                            if !shift {
                                self.selected.clear();
                            }
                            self.drag = Drag::Marquee { start: p, base: self.selected.clone() };
                            self.marquee = Some((p, p));
                        }
                    },
                    Tool::Eraser => {
                        self.push_undo();
                        self.erase_at(p, reach);
                        self.drag = Drag::Erasing;
                    }
                    Tool::Text => {
                        self.push_undo();
                        self.shapes.push(Shape { kind: Kind::Text(w, String::new()), style });
                        self.editing = true;
                    }
                    tool => {
                        self.push_undo();
                        let kind = match tool {
                            Tool::Pen => Kind::Stroke(vec![w]),
                            Tool::Box => Kind::Rect(w, w),
                            Tool::Diamond => Kind::Diamond(w, w),
                            Tool::Ellipse => Kind::Ellipse(w, w),
                            Tool::Line => Kind::Line(w, w),
                            _ => Kind::Arrow(w, w),
                        };
                        self.shapes.push(Shape { kind, style });
                        self.drag = Drag::Creating;
                    }
                }
                (true, false)
            }
            WMEK::Press(MousePress::Middle) => {
                self.drag = Drag::Panning(p);
                (false, false)
            }
            WMEK::Move => {
                let w = self.to_world(p);
                match std::mem::take(&mut self.drag) {
                    Drag::Panning(last) => {
                        self.pan = (self.pan.0 + p.0 - last.0, self.pan.1 + p.1 - last.1);
                        self.drag = Drag::Panning(p);
                    }
                    Drag::Creating => {
                        let zoom = self.zoom;
                        if let Some(shape) = self.shapes.last_mut() {
                            match &mut shape.kind {
                                Kind::Stroke(points) => {
                                    let far = points.last().map_or(true, |l| {
                                        (w.0 - l.0).hypot(w.1 - l.1) * zoom >= 1.5
                                    });
                                    if far {
                                        points.push(w);
                                    }
                                }
                                Kind::Rect(a, b) | Kind::Diamond(a, b) | Kind::Ellipse(a, b) => {
                                    *b = if shift { square_from(*a, w) } else { w }
                                }
                                Kind::Line(a, b) | Kind::Arrow(a, b) => {
                                    *b = if shift { snap_45(*a, w) } else { w }
                                }
                                Kind::Text(..) => {}
                            }
                        }
                        self.drag = Drag::Creating;
                    }
                    Drag::Moving { last, .. } => {
                        let d = (w.0 - last.0, w.1 - last.1);
                        for &i in &self.selected {
                            if let Some(shape) = self.shapes.get_mut(i) {
                                translate(&mut shape.kind, d);
                            }
                        }
                        self.drag = Drag::Moving { last: w, moved: true };
                    }
                    Drag::Marquee { start, base } => {
                        self.marquee = Some((start, p));
                        let (a, b) = ordered(self.to_world(start), w);
                        let mut now = base.clone();
                        for (i, shape) in self.shapes.iter().enumerate() {
                            let (min, max) = self.shape_box(shape);
                            if min.0 >= a.0 && min.1 >= a.1 && max.0 <= b.0 && max.1 <= b.1 && !now.contains(&i) {
                                now.push(i);
                            }
                        }
                        now.sort_unstable();
                        self.selected = now;
                        self.drag = Drag::Marquee { start, base };
                    }
                    Drag::Erasing => {
                        self.erase_at(p, reach);
                        self.drag = Drag::Erasing;
                    }
                    Drag::Minimap => {
                        if let Some(map) = ui.minimap {
                            self.jump_from_minimap(p, map);
                        }
                        self.drag = Drag::Minimap;
                    }
                    Drag::None => {
                        // only repaint when something on screen follows the mouse
                        let hovered = ui.hit(p);
                        let changed = hovered != self.hover;
                        self.hover = hovered;
                        return (changed || self.tool == Tool::Eraser, false);
                    }
                }
                (true, false)
            }
            WMEK::Release(MousePress::Left) | WMEK::Release(MousePress::Middle) => {
                match std::mem::take(&mut self.drag) {
                    Drag::Creating => {
                        // a click without a drag makes no box, line or arrow
                        let tiny = match self.shapes.last().map(|s| (&s.kind, self.shape_box(s))) {
                            Some((Kind::Stroke(_), _)) | None => false,
                            Some((_, (a, b))) => {
                                (b.0 - a.0).hypot(b.1 - a.1) * self.zoom < 3.
                            }
                        };
                        if tiny {
                            self.shapes.pop();
                            self.undo.pop();
                        }
                    }
                    Drag::Moving { moved: false, .. } => {
                        self.undo.pop();
                    }
                    Drag::Marquee { .. } => {
                        self.marquee = None;
                        if self.selected.len() == 1 {
                            self.style = self.shapes[self.selected[0]].style;
                        }
                    }
                    Drag::Erasing => {
                        if self.undo.last().map_or(false, |u| u.len() == self.shapes.len()) {
                            self.undo.pop();
                        }
                    }
                    _ => {}
                }
                (true, false)
            }
            WMEK::VertScrollLines(n) => {
                if self.canvas || ev.modifiers.contains(Modifiers::CTRL) {
                    self.zoom_by(1.1f32.powf(n.clamp(-9, 9) as f32 / 3.), p);
                    (true, false)
                } else {
                    (false, true)
                }
            }
            WMEK::HorzScrollCols(_) => (false, true),
            _ => (false, false),
        }
    }

    /// The minimap shows everything drawn and the part of it on screen
    fn minimap_map(&self, r: R) -> (f32, P, P) {
        let a = self.area;
        let (vmin, vmax) = (self.to_world((a.x, a.y)), self.to_world((a.x + a.w, a.y + a.h)));
        let (min, max) = match self.bounds() {
            Some((a, b)) => ((a.0.min(vmin.0), a.1.min(vmin.1)), (b.0.max(vmax.0), b.1.max(vmax.1))),
            None => (vmin, vmax),
        };
        let (bw, bh) = ((max.0 - min.0).max(1.), (max.1 - min.1).max(1.));
        let inner = r.inset(4.);
        let scale = (inner.w / bw).min(inner.h / bh);
        let origin = (
            inner.x + (inner.w - bw * scale) / 2.,
            inner.y + (inner.h - bh * scale) / 2.,
        );
        (scale, min, origin)
    }

    fn jump_from_minimap(&mut self, p: P, r: R) {
        let (scale, min, origin) = self.minimap_map(r);
        let world = (min.0 + (p.0 - origin.0) / scale, min.1 + (p.1 - origin.1) / scale);
        let c = self.area.centre();
        self.pan = (c.0 - world.0 * self.zoom, c.1 - world.1 * self.zoom);
    }
}

fn text_line(text: &str, (r, g, b): (u8, u8, u8)) -> Line {
    let mut line = Line::with_width(0, SEQ_ZERO);
    for (i, c) in text.chars().enumerate() {
        let mut utf8 = [0; 4];
        line.set_cell_grapheme(i, c.encode_utf8(&mut utf8), 1, coloured(r, g, b), SEQ_ZERO);
    }
    line
}

fn rgba((r, g, b): (u8, u8, u8), a: u8) -> LinearRgba {
    LinearRgba::with_srgba(r, g, b, a)
}

#[allow(dead_code)]
fn hint(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => "click or drag a box: select  drag: move  Del: delete",
        Tool::Hand => "drag: pan the view",
        Tool::Pen => "drag: draw freehand",
        Tool::Box => "drag: box  Shift: square",
        Tool::Diamond => "drag: diamond  Shift: square",
        Tool::Ellipse => "drag: ellipse  Shift: circle",
        Tool::Line => "drag: line  Shift: 45 degrees",
        Tool::Arrow => "drag: arrow  Shift: 45 degrees",
        Tool::Text => "click: place text  Enter: done",
        Tool::Eraser => "drag over shapes to delete them",
    }
}

impl TermWindow {
    pub fn draw_ui(&self) -> Ui {
        let s = self.dimensions.dpi as f32 / 96.;
        let area = self.draw_area();
        let (ox, oy, w, h) = (area.x, area.y, area.w, area.h);
        let d = &self.extras.draw;
        let cell = (
            self.render_metrics.cell_size.width as f32,
            self.render_metrics.cell_size.height as f32,
        );
        let ch = cell.1;
        let mut btns = vec![];
        let mut panels = vec![];
        let mut texts = vec![];
        let (bw, pad) = (34. * s, 4. * s);

        // tools, top centre
        let n = TOOLS.len() as f32;
        let pw = n * bw + 2. * pad;
        let px = (ox + (w - pw) / 2.).max(ox + 4. * s);
        let py = oy + 10. * s;
        panels.push(Panel { r: R::new(px, py, pw, bw + 2. * pad), radius: 14. * s });
        for (i, (tool, _)) in TOOLS.iter().enumerate() {
            btns.push((R::new(px + pad + i as f32 * bw, py + pad, bw, bw), Action::Tool(*tool)));
        }

        // canvas, save, close: top right
        let acts = [Action::Canvas, Action::Save, Action::CopyImage, Action::Clear, Action::Close];
        let rw = acts.len() as f32 * bw + 2. * pad;
        let rx = ox + w - 10. * s - rw;
        panels.push(Panel { r: R::new(rx, py, rw, bw + 2. * pad), radius: 14. * s });
        for (i, a) in acts.iter().enumerate() {
            btns.push((R::new(rx + pad + i as f32 * bw, py + pad, bw, bw), *a));
        }

        // undo, redo and zoom: bottom left
        let bh = 32. * s;
        let by = oy + h - 10. * s - (bh + 2. * pad);
        let parts: [(f32, Option<Action>); 7] = [
            (bw, Some(Action::Undo)),
            (bw, Some(Action::Redo)),
            (8. * s, None),
            (bw, Some(Action::ZoomOut)),
            (58. * s, Some(Action::ZoomReset)),
            (bw, Some(Action::ZoomIn)),
            (bw, Some(Action::Fit)),
        ];
        let total: f32 = parts.iter().map(|p| p.0).sum::<f32>() + 2. * pad;
        let bx = ox + 10. * s;
        panels.push(Panel { r: R::new(bx, by, total, bh + 2. * pad), radius: 14. * s });
        let mut x = bx + pad;
        let mut zoom_label = R::new(0., 0., 0., 0.);
        for (wd, action) in parts {
            let r = R::new(x, by + pad, wd, bh);
            if let Some(a) = action {
                if a == Action::ZoomReset {
                    zoom_label = r;
                }
                btns.push((r, a));
            }
            x += wd;
        }

        // shortcuts card, bottom right, or the button that opens it
        let lines = [
            "H hand    V select  R box     D diamond",
            "O ellipse A arrow   L line    P pen",
            "T text    E eraser",
            "1-5 stroke colour   Tab properties",
            "Z undo    Y redo    C clear   S save",
            "[ ] brush width    Del delete selection",
            "Drag on empty: select several (Shift adds)",
            "Ctrl+C X V copy cut paste  Ctrl+D copy here",
            "Ctrl+L select all  Ctrl+Shift+C picture",
            "G canvas  0 100%    F fit     + - zoom",
            "Shift: square, circle, 45 degrees",
            "Middle-drag pans, wheel zooms (canvas)",
        ];
        let help_r = if d.help {
            let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32;
            let hw = cols * cell.0 + 28. * s;
            let hh = (lines.len() as f32 + 1.) * ch + 28. * s;
            let r = R::new(ox + w - 10. * s - hw, oy + h - 10. * s - hh, hw, hh);
            panels.push(Panel { r, radius: 14. * s });
            texts.push(((r.x + 14. * s, r.y + 12. * s), "Shortcuts".into(), true));
            for (i, line) in lines.iter().enumerate() {
                texts.push((
                    (r.x + 14. * s, r.y + 20. * s + (i as f32 + 1.) * ch),
                    line.to_string(),
                    false,
                ));
            }
            btns.push((R::new(r.x + hw - 34. * s, r.y + 6. * s, 28. * s, 28. * s), Action::Help));
            r
        } else {
            let r = R::new(ox + w - 10. * s - 36. * s, oy + h - 10. * s - 36. * s, 36. * s, 36. * s);
            panels.push(Panel { r, radius: 18. * s });
            btns.push((r, Action::Help));
            r
        };
        let minimap = d.canvas.then(|| {
            R::new(ox + w - 10. * s - 120. * s, help_r.y - 8. * s - 78. * s, 120. * s, 78. * s)
        });

        // properties card on the left, or a button that opens it
        let card_w = 188. * s;
        let (cx, cy) = (ox + 10. * s, py + bw + 2. * pad + 8. * s);
        let header = 34. * s;
        let row = 32. * s;
        let section = ch + 6. * s + row + 10. * s;
        let card_h = header + 5. * section + 4. * s;
        let fits = cy + card_h <= by - 8. * s;
        if d.panel && fits {
            panels.push(Panel { r: R::new(cx, cy, card_w, card_h), radius: 14. * s });
            texts.push(((cx + 14. * s, cy + (header - ch) / 2.), "Properties".into(), true));
            btns.push((R::new(cx + card_w - 36. * s, cy + 3. * s, 30. * s, 30. * s), Action::Panel));
            let x0 = cx + 14. * s;
            let mut y = cy + header;
            let mut title = |texts: &mut Vec<(P, String, bool)>, y: &mut f32, t: &str| {
                texts.push(((x0, *y), t.to_string(), false));
                *y += ch + 6. * s;
            };
            title(&mut texts, &mut y, "Stroke");
            for i in 0..COLOURS.len() {
                btns.push((R::new(x0 + i as f32 * 32. * s, y + 3. * s, 26. * s, 26. * s), Action::Colour(i)));
            }
            y += row + 10. * s;
            title(&mut texts, &mut y, "Background");
            for i in 0..=BACKGROUNDS.len() {
                btns.push((R::new(x0 + i as f32 * 32. * s, y + 3. * s, 26. * s, 26. * s), Action::Bg(i)));
            }
            y += row + 10. * s;
            title(&mut texts, &mut y, "Stroke width");
            for i in 0..WIDTHS.len() {
                btns.push((R::new(x0 + i as f32 * 33. * s, y, 30. * s, row), Action::Width(i)));
            }
            y += row + 10. * s;
            title(&mut texts, &mut y, "Stroke style");
            for i in 0..3u8 {
                btns.push((R::new(x0 + i as f32 * 38. * s, y, row, row), Action::Dash(i)));
            }
            y += row + 10. * s;
            title(&mut texts, &mut y, "Edges");
            for (i, round) in [false, true].iter().copied().enumerate() {
                btns.push((R::new(x0 + i as f32 * 38. * s, y, row, row), Action::Edges(round)));
            }
        } else {
            let r = R::new(cx, cy, 36. * s, 36. * s);
            panels.push(Panel { r, radius: 12. * s });
            btns.push((r, Action::Panel));
        }

        Ui { scale: s, area, cell, btns, panels, texts, minimap, zoom_label, help: Some(help_r) }
    }

    /// The pane the drawing is confined to, in window pixels
    fn draw_area(&self) -> R {
        let full = R::new(0., 0., self.dimensions.pixel_width as f32, self.dimensions.pixel_height as f32);
        let Some(pos) = self.get_panes_to_render().into_iter().find(|p| p.is_active) else {
            return full;
        };
        let (padding_left, padding_top) = self.padding_left_top();
        let tab_bar = if self.show_tab_bar { self.tab_bar_pixel_height().unwrap_or(0.) } else { 0. };
        let top_bar = if self.config.tab_bar_at_bottom { 0. } else { tab_bar };
        let border = self.get_os_border();
        let (cw, ch) = (
            self.render_metrics.cell_size.width as f32,
            self.render_metrics.cell_size.height as f32,
        );
        let x = padding_left + border.left.get() as f32 + pos.left as f32 * cw;
        let y = top_bar + padding_top + border.top.get() as f32 + pos.top as f32 * ch;
        let right = if pos.left + pos.width >= self.terminal_size.cols as usize {
            full.w
        } else {
            x + pos.width as f32 * cw
        };
        let bottom = if pos.top + pos.height >= self.terminal_size.rows as usize {
            full.h - if self.config.tab_bar_at_bottom { tab_bar } else { 0. }
        } else {
            y + pos.height as f32 * ch
        };
        let x0 = if pos.left == 0 { 0. } else { x };
        R::new(x0, y, right - x0, bottom - y)
    }

    /// Gets the pictures ready for a frame
    fn raster_begin(&self, area: R) {
        let mut g = self.extras.draw.gfx.borrow_mut();
        g.origin = (area.x.round(), area.y.round());
        let (w, h) = (area.w.ceil().max(1.) as u32, area.h.ceil().max(1.) as u32);
        let (aw, ah) = ((w + TILE - 1) / TILE * TILE, (h + TILE - 1) / TILE * TILE);
        for i in 0..2 {
            let same = g.pms[i].as_ref().map_or(false, |p| p.width() == aw && p.height() == ah);
            if same {
                if let Some(p) = g.pms[i].as_mut() {
                    p.fill(sk::Color::TRANSPARENT);
                }
            } else {
                g.pms[i] = sk::Pixmap::new(aw, ah);
            }
        }
        if g.mask.is_none() || g.mask_dims != (w, h) {
            // anything outside the pane is cut off
            g.mask = sk::Mask::new(aw, ah).map(|mut m| {
                if let Some(r) = sk::Rect::from_xywh(0., 0., w as f32, h as f32) {
                    m.fill_path(
                        &sk::PathBuilder::from_rect(r),
                        sk::FillRule::Winding,
                        false,
                        sk::Transform::identity(),
                    );
                }
                m
            });
            g.mask_dims = (w, h);
        }
    }

    fn raster_target(&self, target: usize) {
        self.extras.draw.gfx.borrow_mut().target = target;
    }

    /// Hands the picture to the screen: every square that has something in it
    /// is copied to its own place in the texture atlas and drawn as one quad
    fn raster_flush(&self, target: usize, layers: &mut TripleLayerQuadAllocator) -> anyhow::Result<()> {
        let g = self.extras.draw.gfx.borrow();
        let Some(pm) = g.pms[target].as_ref() else {
            return Ok(());
        };
        let gl_state = self.render_state.as_ref().unwrap();
        let (left_offset, top_offset) = (
            self.dimensions.pixel_width as f32 / 2.,
            self.dimensions.pixel_height as f32 / 2.,
        );
        let stride = pm.width() as usize * 4;
        let data = pm.data();
        for ty in 0..pm.height() / TILE {
            for tx in 0..pm.width() / TILE {
                let row_at = |row: u32| {
                    let off = (ty * TILE + row) as usize * stride + (tx * TILE) as usize * 4;
                    off..off + TILE as usize * 4
                };
                if !(0..TILE).any(|row| data[row_at(row)].iter().any(|&b| b != 0)) {
                    continue;
                }
                let mut image = Image::new(TILE as usize, TILE as usize);
                {
                    let out = image.pixel_data_slice_mut();
                    for row in 0..TILE {
                        let src = &data[row_at(row)];
                        let dst = &mut out[row as usize * TILE as usize * 4..][..TILE as usize * 4];
                        for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                            // the atlas wants blue, green, red, alpha
                            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                        }
                    }
                }
                let sprite = gl_state
                    .glyph_cache
                    .borrow_mut()
                    .draw_tile((target as u8, tx as i32, ty as i32), TILE as usize)?;
                sprite.texture.write(sprite.coords, &image);
                let (x, y) = (g.origin.0 + (tx * TILE) as f32, g.origin.1 + (ty * TILE) as f32);
                let mut quad = layers.allocate(0)?;
                quad.set_position(
                    x - left_offset,
                    y - top_offset,
                    x + TILE as f32 - left_offset,
                    y + TILE as f32 - top_offset,
                );
                quad.set_texture(sprite.texture_coords());
                quad.set_has_color(true);
                quad.set_fg_color(LinearRgba::with_components(1., 1., 1., 1.));
                quad.set_hsv(None);
            }
        }
        Ok(())
    }

    fn paint_of(col: LinearRgba) -> sk::Paint<'static> {
        let c = col.to_srgb();
        let mut paint = sk::Paint::default();
        paint.set_color(
            sk::Color::from_rgba(c.0.clamp(0., 1.), c.1.clamp(0., 1.), c.2.clamp(0., 1.), c.3.clamp(0., 1.))
                .unwrap_or(sk::Color::BLACK),
        );
        paint.anti_alias = true;
        paint
    }

    fn with_pm(&self, f: impl FnOnce(&mut sk::Pixmap, &sk::Mask, sk::Transform)) {
        let mut g = self.extras.draw.gfx.borrow_mut();
        let g = &mut *g;
        let t = sk::Transform::from_translate(-g.origin.0, -g.origin.1);
        if let (Some(pm), Some(mask)) = (g.pms[g.target].as_mut(), g.mask.as_ref()) {
            f(pm, mask, t);
        }
    }

    fn fill_path(&self, path: Option<sk::Path>, col: LinearRgba) {
        if let Some(path) = path {
            let paint = Self::paint_of(col);
            self.with_pm(|pm, mask, t| pm.fill_path(&path, &paint, sk::FillRule::Winding, t, Some(mask)));
        }
    }

    /// A filled rectangle
    fn fill(
        &self,
        _l: &mut TripleLayerQuadAllocator,
        _layer: usize,
        rect: euclid::Rect<f32, ::window::PixelUnit>,
        col: LinearRgba,
    ) -> anyhow::Result<()> {
        if let Some(r) = sk::Rect::from_xywh(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height) {
            self.fill_path(Some(sk::PathBuilder::from_rect(r)), col);
        }
        Ok(())
    }

    /// A filled circle
    fn disc(&self, c: P, r: f32, col: LinearRgba) {
        self.fill_path(sk::PathBuilder::from_circle(c.0, c.1, r), col);
    }

    /// A filled polygon
    fn fill_poly(&self, pts: &[P], col: LinearRgba) {
        let mut pb = sk::PathBuilder::new();
        for (i, p) in pts.iter().enumerate() {
            if i == 0 {
                pb.move_to(p.0, p.1);
            } else {
                pb.line_to(p.0, p.1);
            }
        }
        pb.close();
        self.fill_path(pb.finish(), col);
    }

    fn stroke_path(&self, path: Option<sk::Path>, th: f32, col: LinearRgba, dash: u8) {
        let Some(path) = path else { return };
        let paint = Self::paint_of(col);
        let mut stroke = sk::Stroke {
            width: th,
            line_cap: sk::LineCap::Round,
            line_join: sk::LineJoin::Round,
            ..Default::default()
        };
        // round caps add half the width at each end of a dash
        stroke.dash = match dash {
            1 => sk::StrokeDash::new(vec![(th * 3. + 10. - th).max(0.1), th * 2. + 8. + th], 0.),
            2 => sk::StrokeDash::new(vec![0.01, th * 2. + 4. + th], 0.),
            _ => None,
        };
        self.with_pm(|pm, mask, t| pm.stroke_path(&path, &paint, &stroke, t, Some(mask)));
    }

    /// Lines through points, with round ends and joints
    fn polyline(
        &self,
        _l: &mut TripleLayerQuadAllocator,
        _layer: usize,
        pts: &[P],
        th: f32,
        col: LinearRgba,
        dash: u8,
    ) -> anyhow::Result<()> {
        let Some(&first) = pts.first() else { return Ok(()) };
        let length: f32 = pts.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
        if length < 0.01 {
            self.disc(first, th / 2., col);
            return Ok(());
        }
        let mut pb = sk::PathBuilder::new();
        pb.move_to(first.0, first.1);
        for p in &pts[1..] {
            pb.line_to(p.0, p.1);
        }
        let last = pts[pts.len() - 1];
        if pts.len() > 3 && (last.0 - first.0).abs() < 0.01 && (last.1 - first.1).abs() < 0.01 {
            pb.close();
        }
        self.stroke_path(pb.finish(), th, col, dash);
        Ok(())
    }

    /// A freehand line, rounded off between the points the mouse gave
    fn smooth_line(&self, pts: &[P], th: f32, col: LinearRgba) {
        let Some(&first) = pts.first() else { return };
        if pts.len() < 3 {
            let mut v = pts.to_vec();
            if v.len() == 1 {
                v.push(first);
            }
            let _ = self.polyline_raw(&v, th, col);
            return;
        }
        let mut pb = sk::PathBuilder::new();
        pb.move_to(first.0, first.1);
        for i in 1..pts.len() - 1 {
            let mid = ((pts[i].0 + pts[i + 1].0) / 2., (pts[i].1 + pts[i + 1].1) / 2.);
            pb.quad_to(pts[i].0, pts[i].1, mid.0, mid.1);
        }
        let last = pts[pts.len() - 1];
        pb.line_to(last.0, last.1);
        self.stroke_path(pb.finish(), th, col, 0);
    }

    fn polyline_raw(&self, pts: &[P], th: f32, col: LinearRgba) -> anyhow::Result<()> {
        let mut pb = sk::PathBuilder::new();
        let first = pts[0];
        if pts.iter().all(|p| (p.0 - first.0).abs() < 0.01 && (p.1 - first.1).abs() < 0.01) {
            self.disc(first, th / 2., col);
            return Ok(());
        }
        pb.move_to(first.0, first.1);
        for p in &pts[1..] {
            pb.line_to(p.0, p.1);
        }
        self.stroke_path(pb.finish(), th, col, 0);
        Ok(())
    }

    fn paint_shape(
        &mut self,
        l: &mut TripleLayerQuadAllocator,
        pane: &Arc<dyn Pane>,
        shape: &Shape,
        caret: bool,
    ) -> anyhow::Result<()> {
        let scale = self.dimensions.dpi as f32 / 96.;
        let zoom = self.extras.draw.zoom;
        let th = (WIDTHS[shape.style.width] * scale * zoom).max(1.5);
        let rgb3 = COLOURS[shape.style.colour];
        let col = rgba(rgb3, 255);
        let dash = shape.style.dash;
        let sc = |p: &P| self.extras.draw.to_screen(*p);
        let fill = match shape.style.bg {
            0 => None,
            i => Some(rgba(BACKGROUNDS[i - 1], 85)),
        };
        match &shape.kind {
            Kind::Stroke(points) => {
                let pts: Vec<P> = points.iter().map(sc).collect();
                self.smooth_line(&pts, th, col);
            }
            Kind::Rect(a, b) => {
                let (min, max) = ordered(sc(a), sc(b));
                let (bw, bh) = (max.0 - min.0, max.1 - min.1);
                let rad = if shape.style.round {
                    (bw.min(bh) * 0.22).min(22. * scale * zoom)
                } else {
                    0.
                };
                if let Some(fill) = fill {
                    self.rounded(l, 0, R::new(min.0, min.1, bw, bh), rad, fill)?;
                }
                let pts: Vec<P> = if rad < 2. {
                    vec![min, (max.0, min.1), max, (min.0, max.1), min]
                } else {
                    // quarter circles at the corners, starting at the top left
                    let mut pts = vec![];
                    let corners = [
                        ((min.0 + rad, min.1 + rad), std::f32::consts::PI),
                        ((max.0 - rad, min.1 + rad), std::f32::consts::PI * 1.5),
                        ((max.0 - rad, max.1 - rad), 0.),
                        ((min.0 + rad, max.1 - rad), std::f32::consts::FRAC_PI_2),
                    ];
                    for ((cx, cy), start) in corners {
                        for i in 0..=6 {
                            let t = start + i as f32 / 6. * std::f32::consts::FRAC_PI_2;
                            pts.push((cx + rad * t.cos(), cy + rad * t.sin()));
                        }
                    }
                    pts.push(pts[0]);
                    pts
                };
                self.polyline(l, 2, &pts, th, col, dash)?;
            }
            Kind::Diamond(a, b) => {
                let (min, max) = ordered(sc(a), sc(b));
                let (cx, cy) = ((min.0 + max.0) / 2., (min.1 + max.1) / 2.);
                let _ = (max.0 - min.0, max.1 - min.1);
                if let Some(fill) = fill {
                    self.fill_poly(&[(cx, min.1), (max.0, cy), (cx, max.1), (min.0, cy)], fill);
                }
                let pts = [(cx, min.1), (max.0, cy), (cx, max.1), (min.0, cy), (cx, min.1)];
                self.polyline(l, 2, &pts, th, col, dash)?;
            }
            Kind::Ellipse(a, b) => {
                let (min, max) = ordered(sc(a), sc(b));
                let (cx, cy) = ((min.0 + max.0) / 2., (min.1 + max.1) / 2.);
                let (rx, ry) = ((max.0 - min.0) / 2., (max.1 - min.1) / 2.);
                if let Some(fill) = fill {
                    if let Some(r) = sk::Rect::from_ltrb(min.0, min.1, max.0, max.1) {
                        self.fill_path(sk::PathBuilder::from_oval(r), fill);
                    }
                }
                let n = (((rx + ry) / 4.).clamp(24., 160.)) as usize;
                let pts: Vec<P> = (0..=n)
                    .map(|i| {
                        let t = i as f32 / n as f32 * std::f32::consts::TAU;
                        (cx + rx * t.cos(), cy + ry * t.sin())
                    })
                    .collect();
                self.polyline(l, 2, &pts, th, col, dash)?;
            }
            Kind::Line(a, b) => self.polyline(l, 2, &[sc(a), sc(b)], th, col, dash)?,
            Kind::Arrow(a, b) => {
                let (a, b) = (sc(a), sc(b));
                self.polyline(l, 2, &[a, b], th, col, dash)?;
                let len = (b.0 - a.0).hypot(b.1 - a.1);
                if len > 1. {
                    let dir = ((b.0 - a.0) / len, (b.1 - a.1) / len);
                    let head = (10. * scale + 3. * th).min(len);
                    for angle in [0.5f32, -0.5] {
                        let (sn, cs) = angle.sin_cos();
                        let back = (-(dir.0 * cs - dir.1 * sn), -(dir.0 * sn + dir.1 * cs));
                        let tip = (b.0 + back.0 * head, b.1 + back.1 * head);
                        self.polyline(l, 2, &[b, tip], th, col, 0)?;
                    }
                }
            }
            Kind::Text(p, text) => {
                let at = sc(p);
                let mut shown = text.clone();
                if caret {
                    shown.push('_');
                }
                let (tw, th2) = (
                    shown.chars().count() as f32 * self.extras.draw.cell.0,
                    self.extras.draw.cell.1,
                );
                // text cannot be cut, so it only shows when it fits in the pane
                let fits = self.extras.draw.clip.map_or(true, |c| {
                    at.0 >= c.x && at.1 >= c.y && at.0 + tw <= c.x + c.w && at.1 + th2 <= c.y + c.h
                });
                if !shown.is_empty() && fits {
                    let line = text_line(&shown, rgb3);
                    self.paint_text_line(l, pane, &line, at.0, at.1)?;
                }
            }
        }
        Ok(())
    }

    fn paint_icon(
        &self,
        l: &mut TripleLayerQuadAllocator,
        r: R,
        action: Action,
        col: LinearRgba,
    ) -> anyhow::Result<()> {
        let s = self.dimensions.dpi as f32 / 96.;
        let th = 1.7 * s;
        let (cx, cy) = r.centre();
        let u = r.w / 32.; // icons are drawn on a 32 unit square
        let pt = |x: f32, y: f32| (cx + (x - 16.) * u, cy + (y - 16.) * u);
        let line = |this: &Self, l: &mut TripleLayerQuadAllocator, pts: &[P]| this.polyline(l, 2, pts, th, col, 0);
        match action {
            Action::Tool(Tool::Select) => {
                line(self, l, &[pt(10., 7.), pt(10., 24.), pt(14., 20.), pt(17., 26.), pt(20., 25.), pt(17., 19.), pt(23., 19.), pt(10., 7.)])?
            }
            Action::Tool(Tool::Hand) => {
                line(self, l, &[pt(7., 16.), pt(25., 16.)])?;
                line(self, l, &[pt(16., 7.), pt(16., 25.)])?;
                line(self, l, &[pt(13., 10.), pt(16., 7.), pt(19., 10.)])?;
                line(self, l, &[pt(13., 22.), pt(16., 25.), pt(19., 22.)])?;
                line(self, l, &[pt(10., 13.), pt(7., 16.), pt(10., 19.)])?;
                line(self, l, &[pt(22., 13.), pt(25., 16.), pt(22., 19.)])?;
            }
            Action::Tool(Tool::Pen) => {
                line(self, l, &[pt(7., 23.), pt(11., 13.), pt(15., 21.), pt(19., 11.), pt(23., 19.), pt(25., 15.)])?
            }
            Action::Tool(Tool::Box) => {
                line(self, l, &[pt(7., 10.), pt(25., 10.), pt(25., 22.), pt(7., 22.), pt(7., 10.)])?
            }
            Action::Tool(Tool::Ellipse) => {
                let pts: Vec<P> = (0..=28)
                    .map(|i| {
                        let t = i as f32 / 28. * std::f32::consts::TAU;
                        pt(16. + 10. * t.cos(), 16. + 7. * t.sin())
                    })
                    .collect();
                line(self, l, &pts)?
            }
            Action::Tool(Tool::Line) => line(self, l, &[pt(8., 24.), pt(24., 8.)])?,
            Action::Tool(Tool::Arrow) => {
                line(self, l, &[pt(8., 24.), pt(24., 8.)])?;
                line(self, l, &[pt(15., 8.), pt(24., 8.), pt(24., 17.)])?;
            }
            Action::Tool(Tool::Text) => {
                line(self, l, &[pt(9., 9.), pt(23., 9.)])?;
                line(self, l, &[pt(16., 9.), pt(16., 24.)])?;
                line(self, l, &[pt(13., 24.), pt(19., 24.)])?;
            }
            Action::Tool(Tool::Eraser) => {
                line(self, l, &[pt(7., 18.), pt(15., 8.), pt(25., 17.), pt(19., 24.), pt(11., 24.), pt(7., 18.)])?;
                line(self, l, &[pt(11., 14.), pt(21., 21.)])?;
            }
            Action::Undo => {
                line(self, l, &[pt(13., 9.), pt(8., 13.), pt(13., 17.)])?;
                line(self, l, &[pt(8., 13.), pt(18., 13.), pt(24., 16.), pt(24., 22.), pt(19., 25.), pt(12., 25.)])?;
            }
            Action::Save => {
                line(self, l, &[pt(8., 8.), pt(21., 8.), pt(25., 12.), pt(25., 25.), pt(8., 25.), pt(8., 8.)])?;
                line(self, l, &[pt(12., 8.), pt(12., 14.), pt(20., 14.), pt(20., 8.)])?;
                line(self, l, &[pt(12., 25.), pt(12., 19.), pt(21., 19.), pt(21., 25.)])?;
            }
            Action::Canvas => {
                line(self, l, &[pt(8., 8.), pt(24., 8.), pt(24., 24.), pt(8., 24.), pt(8., 8.)])?;
                line(self, l, &[pt(8., 16.), pt(24., 16.)])?;
                line(self, l, &[pt(16., 8.), pt(16., 24.)])?;
            }
            Action::CopyImage => {
                line(self, l, &[pt(8., 12.), pt(20., 12.), pt(20., 25.), pt(8., 25.), pt(8., 12.)])?;
                line(self, l, &[pt(12., 12.), pt(12., 7.), pt(24., 7.), pt(24., 20.), pt(20., 20.)])?;
            }
            Action::Clear => {
                line(self, l, &[pt(8., 10.), pt(24., 10.)])?;
                line(self, l, &[pt(13., 10.), pt(13., 7.), pt(19., 7.), pt(19., 10.)])?;
                line(self, l, &[pt(10., 10.), pt(11., 25.), pt(21., 25.), pt(22., 10.)])?;
                line(self, l, &[pt(14., 14.), pt(14., 21.)])?;
                line(self, l, &[pt(18., 14.), pt(18., 21.)])?;
            }
            Action::Close => {
                line(self, l, &[pt(9., 9.), pt(23., 23.)])?;
                line(self, l, &[pt(23., 9.), pt(9., 23.)])?;
            }
            Action::ZoomIn => {
                line(self, l, &[pt(9., 16.), pt(23., 16.)])?;
                line(self, l, &[pt(16., 9.), pt(16., 23.)])?;
            }
            Action::ZoomOut => line(self, l, &[pt(9., 16.), pt(23., 16.)])?,
            Action::Fit => {
                for (sx, sy) in [(1., 1.), (-1., 1.), (1., -1.), (-1., -1.)] {
                    line(self, l, &[pt(16. + sx * 6., 16. + sy * 11.), pt(16. + sx * 11., 16. + sy * 11.), pt(16. + sx * 11., 16. + sy * 6.)])?;
                }
            }
            Action::Width(i) => {
                let t = (WIDTHS[i] * s).max(1.5);
                self.fill(l, 2, euclid::rect(cx - 9. * u, cy - t / 2., 18. * u, t), col)?;
            }
            Action::Dash(i) => {
                self.polyline(
                    l,
                    2,
                    &[(cx - 9. * u, cy), (cx + 9. * u, cy)],
                    2.4 * s,
                    col,
                    i,
                )?;
            }
            Action::Edges(false) => {
                line(self, l, &[pt(8., 24.), pt(8., 9.), pt(24., 9.)])?
            }
            Action::Edges(true) => line(
                self,
                l,
                &[pt(8., 24.), pt(8., 17.), pt(9., 13.), pt(11., 10.5), pt(14., 9.5), pt(18., 9.), pt(24., 9.)],
            )?,
            Action::Redo => {
                line(self, l, &[pt(19., 9.), pt(24., 13.), pt(19., 17.)])?;
                line(self, l, &[pt(24., 13.), pt(14., 13.), pt(8., 16.), pt(8., 22.), pt(13., 25.), pt(20., 25.)])?;
            }
            Action::Panel => {
                if self.extras.draw.panel {
                    line(self, l, &[pt(19., 9.), pt(12., 16.), pt(19., 23.)])?;
                } else {
                    for (y, k) in [(10., 12.), (16., 20.), (22., 14.)] {
                        line(self, l, &[pt(8., y), pt(24., y)])?;
                        self.fill(l, 2, euclid::rect(cx + (k - 16.) * u - 2.5 * u, cy + (y - 16.) * u - 2.5 * u, 5. * u, 5. * u), col)?;
                    }
                }
            }
            Action::Tool(Tool::Diamond) => {
                line(self, l, &[pt(16., 7.), pt(25., 16.), pt(16., 25.), pt(7., 16.), pt(16., 7.)])?
            }
            Action::Help | Action::Bg(_) => {}
            Action::ZoomReset | Action::Colour(_) => {}
        }
        Ok(())
    }

    /// A filled rectangle with rounded corners
    fn rounded(
        &self,
        _l: &mut TripleLayerQuadAllocator,
        _layer: usize,
        r: R,
        radius: f32,
        col: LinearRgba,
    ) -> anyhow::Result<()> {
        let rad = radius.min(r.w / 2.).min(r.h / 2.).max(0.);
        let k = rad * 0.5523;
        let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
        let mut pb = sk::PathBuilder::new();
        pb.move_to(x0 + rad, y0);
        pb.line_to(x1 - rad, y0);
        pb.cubic_to(x1 - rad + k, y0, x1, y0 + rad - k, x1, y0 + rad);
        pb.line_to(x1, y1 - rad);
        pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
        pb.line_to(x0 + rad, y1);
        pb.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
        pb.line_to(x0, y0 + rad);
        pb.cubic_to(x0, y0 + rad - k, x0 + rad - k, y0, x0 + rad, y0);
        pb.close();
        self.fill_path(pb.finish(), col);
        Ok(())
    }

    fn paint_draw_ui(
        &mut self,
        l: &mut TripleLayerQuadAllocator,
        pane: &Arc<dyn Pane>,
        ui: &Ui,
    ) -> anyhow::Result<()> {
        let s = ui.scale;
        let d = &self.extras.draw;
        let (tool, cursor, canvas, panel_open) = (d.tool, d.cursor, d.canvas, d.panel);
        let style = match d.selected.as_slice() {
            [i] => d.shapes.get(*i).map_or(d.style, |s| s.style),
            _ => d.style,
        };
        let (bg, border) = (rgba(THEME_BG, 250), rgba(THEME_BORDER, 255));
        let mix = |c: (u8, u8, u8), t: f32| {
            let m = |a: u8, b: u8| (a as f32 * t + b as f32 * (1. - t)) as u8;
            (m(c.0, THEME_BG.0), m(c.1, THEME_BG.1), m(c.2, THEME_BG.2))
        };

        for p in &ui.panels {
            let o = p.r.inset(-1.);
            self.rounded(l, 0, o, p.radius + 1., border)?;
            self.rounded(l, 0, p.r, p.radius, bg)?;
        }
        for (r, action) in &ui.btns {
            let hover = cursor.map_or(false, |p| r.has(p));
            let active = match action {
                Action::Tool(t) => *t == tool,
                Action::Colour(i) => *i == style.colour,
                Action::Bg(i) => *i == style.bg,
                Action::Width(i) => *i == style.width,
                Action::Dash(i) => *i == style.dash,
                Action::Edges(round) => *round == style.round,
                Action::Canvas => canvas,
                _ => false,
            };
            match action {
                Action::Colour(i) => {
                    if active {
                        self.rounded(l, 0, r.inset(-3. * s), 10. * s, rgba(SEL_INK, 255))?;
                        self.rounded(l, 0, r.inset(-1.5 * s), 9. * s, bg)?;
                    }
                    self.rounded(l, 1, *r, 8. * s, rgba(COLOURS[*i], 255))?;
                }
                Action::Bg(i) => {
                    if active {
                        self.rounded(l, 0, r.inset(-3. * s), 10. * s, rgba(SEL_INK, 255))?;
                        self.rounded(l, 0, r.inset(-1.5 * s), 9. * s, bg)?;
                    }
                    if *i == 0 {
                        self.rounded(l, 1, *r, 8. * s, rgba((88, 88, 100), 255))?;
                        let half = r.w / 2.;
                        for (qx, qy) in [(0., 0.), (1., 1.)] {
                            self.fill(
                                l,
                                1,
                                euclid::rect(r.x + 3. * s + qx * (half - 3. * s), r.y + 3. * s + qy * (half - 3. * s), half - 3. * s, half - 3. * s),
                                rgba((128, 128, 140), 255),
                            )?;
                        }
                    } else {
                        self.rounded(l, 1, *r, 8. * s, rgba(mix(BACKGROUNDS[*i - 1], 0.75), 255))?;
                    }
                }
                _ => {
                    let square = matches!(action, Action::Width(_) | Action::Dash(_) | Action::Edges(_));
                    let tinted = active && !matches!(action, Action::Canvas) || (active && square);
                    if tinted || (active && matches!(action, Action::Canvas)) {
                        self.rounded(l, 0, *r, 10. * s, rgba(SEL_BG, 255))?;
                    } else if hover || square {
                        self.rounded(l, 0, *r, 10. * s, rgba(THEME_HOVER, 255))?;
                    }
                    let ink = if active { SEL_INK } else { THEME_INK };
                    match action {
                        Action::ZoomReset => {}
                        Action::Help if self.extras.draw.help => {
                            self.paint_icon(l, *r, Action::Close, rgba(ink, 255))?
                        }
                        Action::Help => {
                            let line = text_line("?", ink);
                            self.paint_text_line(
                                l,
                                pane,
                                &line,
                                r.x + (r.w - ui.cell.0) / 2.,
                                r.y + (r.h - ui.cell.1) / 2.,
                            )?;
                        }
                        _ => self.paint_icon(l, *r, *action, rgba(ink, 255))?,
                    }
                }
            }
        }

        for (at, text, title) in &ui.texts {
            let line = text_line(text, if *title { THEME_INK } else { THEME_SUB });
            self.paint_text_line(l, pane, &line, at.0, at.1)?;
        }

        // zoom percentage
        let pct = format!("{}%", (self.extras.draw.zoom * 100.).round());
        let line = text_line(&pct, THEME_INK);
        let tw = pct.chars().count() as f32 * ui.cell.0;
        let z = ui.zoom_label;
        self.paint_text_line(l, pane, &line, z.x + (z.w - tw) / 2., z.y + (z.h - ui.cell.1) / 2.)?;
        let _ = panel_open;

        // minimap
        if let Some(r) = ui.minimap {
            self.rounded(l, 0, r.inset(-1.), 13., border)?;
            self.rounded(l, 0, r, 12. * s, rgba((22, 22, 27), 250))?;
            let d = &self.extras.draw;
            let (scale, min, origin) = d.minimap_map(r);
            let map = |p: P| (origin.0 + (p.0 - min.0) * scale, origin.1 + (p.1 - min.1) * scale);
            let boxes: Vec<(P, P, usize)> = d
                .shapes
                .iter()
                .map(|sh| {
                    let (a, b) = d.shape_box(sh);
                    (map(a), map(b), sh.style.colour)
                })
                .collect();
            let a = d.area;
            let (v0, v1) = (map(d.to_world((a.x, a.y))), map(d.to_world((a.x + a.w, a.y + a.h))));
            for (a, b, c) in boxes {
                self.fill(
                    l,
                    1,
                    euclid::rect(a.0, a.1, (b.0 - a.0).max(2.), (b.1 - a.1).max(2.)),
                    rgba(COLOURS[c], 150),
                )?;
            }
            let v = [v0, (v1.0, v0.1), v1, (v0.0, v1.1), v0];
            self.polyline(l, 2, &v, 1.5 * s, rgba(ACCENT, 255), 0)?;
        }

        // result of saving
        if let Some(message) = self.extras.draw.saved.clone() {
            let line = text_line(&message, THEME_INK);
            let tw = message.chars().count() as f32 * ui.cell.0;
            let r = R::new(
                ui.area.x + (ui.area.w - tw) / 2. - 16. * s,
                ui.area.y + ui.area.h - 10. * s - 36. * s - 50. * s,
                tw + 32. * s,
                ui.cell.1 + 18. * s,
            );
            self.rounded(l, 0, r.inset(-1.), 13. * s, border)?;
            self.rounded(l, 0, r, 12. * s, bg)?;
            self.paint_text_line(l, pane, &line, r.x + 16. * s, r.y + 9. * s)?;
        }
        Ok(())
    }

    /// Everything drawn over the window, and the interface around it
    pub fn paint_screen_draw(&mut self) -> anyhow::Result<()> {
        if !self.extras.draw.active {
            return Ok(());
        }
        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return Ok(()),
        };
        let render_state = self.render_state.as_ref().unwrap();
        let canvas_layer = render_state.layer_for_zindex(100).context("layer_for_zindex(100)")?;
        let ui_layer = render_state.layer_for_zindex(101).context("layer_for_zindex(101)")?;
        // the allocators only live for this frame
        let mut layers = canvas_layer.quad_allocator();
        let mut ui_layers = ui_layer.quad_allocator();

        let ui = self.draw_ui();
        {
            let d = &mut self.extras.draw;
            if let Some(message) = d.save_result.lock().ok().and_then(|mut m| m.take()) {
                d.saved = Some(message);
            }
            d.area = ui.area;
            d.cell = ui.cell;
            d.clip = Some(ui.area);
        }
        let (a, s) = (ui.area, ui.scale);
        let (w, h) = (a.x + a.w, a.y + a.h);
        self.raster_begin(a);
        self.raster_target(0);

        if self.extras.draw.canvas {
            self.fill(&mut layers, 0, euclid::rect(a.x, a.y, a.w, a.h), rgba((17, 17, 21), 255))?;
            // dots, two canvas units apart wherever they stay readable
            let zoom = self.extras.draw.zoom;
            let mut gap = 24. * zoom;
            while gap < 20. * s {
                gap *= 2.;
            }
            let pan = self.extras.draw.pan;
            let (mut x, y0) = (a.x + (pan.0 - a.x).rem_euclid(gap), a.y + (pan.1 - a.y).rem_euclid(gap));
            while x < w {
                let mut y = y0;
                while y < h {
                    self.disc((x, y), 1.2 * s, rgba((52, 52, 60), 255));
                    y += gap;
                }
                x += gap;
            }
        }

        let shapes = std::mem::take(&mut self.extras.draw.shapes);
        let editing = self.extras.draw.editing;
        let mut result = Ok(());
        for (i, shape) in shapes.iter().enumerate() {
            let caret = editing && i + 1 == shapes.len();
            if let Err(err) = self.paint_shape(&mut layers, &pane, shape, caret) {
                result = Err(err);
                break;
            }
        }
        self.extras.draw.shapes = shapes;
        result?;

        // selection boxes; one with corner handles, several get a box each and one around all
        let d = &self.extras.draw;
        let boxes: Vec<(P, P)> = d
            .selected
            .iter()
            .filter_map(|&i| d.shapes.get(i))
            .map(|shape| {
                let (a, b) = d.shape_box(shape);
                (d.to_screen(a), d.to_screen(b))
            })
            .collect();
        let pad = 6. * s;
        let rect_pts = |x0: f32, y0: f32, x1: f32, y1: f32| [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)];
        if boxes.len() > 1 {
            for &(a, b) in &boxes {
                let c = rect_pts(a.0 - 3. * s, a.1 - 3. * s, b.0 + 3. * s, b.1 + 3. * s);
                self.polyline(&mut layers, 2, &c, 1.2 * s, rgba(ACCENT, 200), 2)?;
            }
        }
        if let Some(first) = boxes.first() {
            let mut min = first.0;
            let mut max = first.1;
            for &(a, b) in &boxes {
                min = (min.0.min(a.0), min.1.min(a.1));
                max = (max.0.max(b.0), max.1.max(b.1));
            }
            let (x0, y0, x1, y1) = (min.0 - pad, min.1 - pad, max.0 + pad, max.1 + pad);
            let c = rect_pts(x0, y0, x1, y1);
            self.polyline(&mut layers, 2, &c, 1.4 * s, rgba(ACCENT, 255), 1)?;
            for (hx, hy) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                self.fill(&mut layers, 2, euclid::rect(hx - 4. * s, hy - 4. * s, 8. * s, 8. * s), rgba(ACCENT, 255))?;
                self.fill(&mut layers, 2, euclid::rect(hx - 2.5 * s, hy - 2.5 * s, 5. * s, 5. * s), rgba((255, 255, 255), 255))?;
            }
        }
        if let Some((a, b)) = self.extras.draw.marquee {
            let (min, max) = ordered(a, b);
            self.fill(&mut layers, 2, euclid::rect(min.0, min.1, max.0 - min.0, max.1 - min.1), rgba(ACCENT, 40))?;
            let c = rect_pts(min.0, min.1, max.0, max.1);
            self.polyline(&mut layers, 2, &c, 1.2 * s, rgba(ACCENT, 255), 0)?;
        }

        // saving: one frame without the interface, then copy what is on screen
        match self.extras.draw.pending_save {
            1 => {
                self.raster_flush(0, &mut layers)?;
                self.extras.draw.pending_save = 2;
                if let Some(window) = self.window.as_ref() {
                    window.invalidate();
                }
                return Ok(());
            }
            2 => {
                self.extras.draw.pending_save = 0;
                let to_clipboard = std::mem::take(&mut self.extras.draw.copy_image);
                self.extras.draw.saved = Some(if to_clipboard {
                    match self.copy_picture() {
                        Ok(()) => "copied the drawing to the clipboard".to_string(),
                        Err(err) => format!("copy failed: {err:#}"),
                    }
                } else {
                    match self.start_save() {
                        Ok(()) => "choose where to save the picture".to_string(),
                        Err(err) => format!("save failed: {err:#}"),
                    }
                });
            }
            _ => {}
        }

        // eraser reach
        let d = &self.extras.draw;
        if let (Tool::Eraser, Some((cx, cy))) = (d.tool, d.cursor) {
            let r = 10. * s;
            let c = [(cx - r, cy - r), (cx + r, cy - r), (cx + r, cy + r), (cx - r, cy + r), (cx - r, cy - r)];
            self.polyline(&mut layers, 2, &c, 1.5 * s, rgba((235, 235, 235), 255), 0)?;
        }

        self.raster_flush(0, &mut layers)?;
        self.extras.draw.clip = None;
        self.raster_target(1);
        self.paint_draw_ui(&mut ui_layers, &pane, &ui)?;
        self.raster_flush(1, &mut ui_layers)
    }

    /// Puts the pane, as it is on screen now, on the clipboard as a picture
    fn copy_picture(&self) -> anyhow::Result<()> {
        let hwnd = own_window().context("could not find the window")?;
        let image = capture_window(hwnd, self.extras.draw.area)?;
        set_clipboard_image(hwnd, &image)
    }

    /// Copies the pane now, then asks where to save it while drawing goes on
    fn start_save(&self) -> anyhow::Result<()> {
        // asking the window for its handle panics while it is being painted
        let hwnd = own_window().context("could not find the window")?;
        let image = capture_window(hwnd, self.extras.draw.area)?;
        let dir = dirs_next::picture_dir()
            .or_else(dirs_next::home_dir)
            .context("no pictures folder")?;
        let name = format!("draw-{}.png", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        let slot = self.extras.draw.save_result.clone();
        let window = self.window.clone();
        std::thread::spawn(move || {
            let message = match ask_save_path(&dir, &name) {
                Some(path) => match image.save(&path) {
                    Ok(()) => format!("saved {}", path.display()),
                    Err(err) => format!("save failed: {err}"),
                },
                None => "save cancelled".to_string(),
            };
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(message);
            }
            if let Some(window) = window {
                window.invalidate();
            }
        });
        Ok(())
    }
}

/// The Windows "Save as" box. Blocks, so it runs on its own thread.
#[cfg(windows)]
fn ask_save_path(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use winapi::um::commdlg::*;
    let mut file: Vec<u16> = name.encode_utf16().collect();
    file.resize(1024, 0);
    let dir: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let filter: Vec<u16> = "PNG image\0*.png\0All files\0*.*\0\0".encode_utf16().collect();
    let ext: Vec<u16> = "png\0".encode_utf16().collect();
    let title: Vec<u16> = "Save drawing\0".encode_utf16().collect();
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrInitialDir = dir.as_ptr();
        ofn.lpstrDefExt = ext.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
        if GetSaveFileNameW(&mut ofn) == 0 {
            return None;
        }
        let len = file.iter().position(|&c| c == 0)?;
        Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(&file[..len])))
    }
}

#[cfg(not(windows))]
fn ask_save_path(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    Some(dir.join(name))
}

/// Puts a picture on the clipboard as a bitmap, and as PNG for the programs
/// that prefer it
#[cfg(windows)]
fn set_clipboard_image(hwnd: isize, image: &image::RgbaImage) -> anyhow::Result<()> {
    use winapi::shared::windef::HWND;
    use winapi::um::winbase::{GlobalAlloc, GlobalFree, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use winapi::um::wingdi::{BITMAPINFOHEADER, BI_RGB};
    use winapi::um::winuser::*;
    let (w, h) = (image.width() as usize, image.height() as usize);
    // bottom-up rows of blue, green, red, alpha
    let header = std::mem::size_of::<BITMAPINFOHEADER>();
    let mut dib = vec![0u8; header + w * h * 4];
    {
        let info = BITMAPINFOHEADER {
            biSize: header as u32,
            biWidth: w as i32,
            biHeight: h as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: (w * h * 4) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        unsafe { std::ptr::copy_nonoverlapping(&info as *const _ as *const u8, dib.as_mut_ptr(), header) };
        for (y, row) in image.rows().enumerate() {
            let at = header + (h - 1 - y) * w * 4;
            for (x, px) in row.enumerate() {
                let o = at + x * 4;
                dib[o..o + 4].copy_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image.clone()).write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();

    unsafe fn global(bytes: &[u8]) -> anyhow::Result<*mut winapi::ctypes::c_void> {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        anyhow::ensure!(!mem.is_null(), "out of memory");
        let dst = GlobalLock(mem);
        if dst.is_null() {
            GlobalFree(mem);
            anyhow::bail!("could not lock memory");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
        GlobalUnlock(mem);
        Ok(mem)
    }

    unsafe {
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(hwnd as HWND) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        anyhow::ensure!(opened, "the clipboard is in use by another program");
        EmptyClipboard();
        let mut result = Ok(());
        let name: Vec<u16> = "PNG\0".encode_utf16().collect();
        let png_format = RegisterClipboardFormatW(name.as_ptr());
        for (format, bytes) in [(CF_DIB, &dib[..]), (png_format, &png[..])] {
            if format == 0 {
                continue;
            }
            match global(bytes) {
                Ok(mem) => {
                    if SetClipboardData(format, mem).is_null() {
                        GlobalFree(mem);
                        result = Err(anyhow::anyhow!("could not set the clipboard"));
                    }
                }
                Err(err) => result = Err(err),
            }
        }
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn set_clipboard_image(_hwnd: isize, _image: &image::RgbaImage) -> anyhow::Result<()> {
    anyhow::bail!("copying a picture is only supported on Windows")
}

/// The top level window of this process, preferring the one with focus
#[cfg(windows)]
fn own_window() -> Option<isize> {
    use winapi::shared::minwindef::{BOOL, LPARAM};
    use winapi::shared::windef::HWND;
    use winapi::um::winuser::*;
    struct Search {
        pid: u32,
        found: isize,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        let search = &mut *(param as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == search.pid && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() {
            search.found = hwnd as isize;
            return 0;
        }
        1
    }
    let pid = std::process::id();
    unsafe {
        let focused = GetForegroundWindow();
        if !focused.is_null() {
            let mut focused_pid = 0u32;
            GetWindowThreadProcessId(focused, &mut focused_pid);
            if focused_pid == pid {
                return Some(focused as isize);
            }
        }
        let mut search = Search { pid, found: 0 };
        EnumWindows(Some(visit), &mut search as *mut Search as LPARAM);
        (search.found != 0).then_some(search.found)
    }
}

#[cfg(not(windows))]
fn own_window() -> Option<isize> {
    None
}

/// Copies the part of the window that is on screen inside `crop`
#[cfg(windows)]
fn capture_window(hwnd: isize, crop: R) -> anyhow::Result<image::RgbaImage> {
    use winapi::shared::windef::{HWND, POINT, RECT};
    use winapi::um::wingdi::*;
    use winapi::um::winuser::*;
    unsafe {
        let hwnd = hwnd as HWND;
        let mut rect: RECT = std::mem::zeroed();
        anyhow::ensure!(GetClientRect(hwnd, &mut rect) != 0, "GetClientRect");
        let mut origin = POINT { x: 0, y: 0 };
        anyhow::ensure!(ClientToScreen(hwnd, &mut origin) != 0, "ClientToScreen");
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        anyhow::ensure!(w > 0 && h > 0, "empty window");
        let screen = GetDC(std::ptr::null_mut());
        let mem = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bitmap as _);
        let copied = BitBlt(mem, 0, 0, w, h, screen, origin.x, origin.y, SRCCOPY | CAPTUREBLT);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h; // top down
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            mem,
            bitmap,
            0,
            h as u32,
            pixels.as_mut_ptr() as _,
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        DeleteObject(bitmap as _);
        DeleteDC(mem);
        ReleaseDC(std::ptr::null_mut(), screen);
        anyhow::ensure!(copied != 0 && lines != 0, "could not copy the window");
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA to RGBA
            px[3] = 255;
        }
        let full = image::RgbaImage::from_raw(w as u32, h as u32, pixels).context("pixels")?;
        let (cx, cy) = (crop.x.max(0.) as u32, crop.y.max(0.) as u32);
        let (cw, ch) = ((crop.w as u32).min(w as u32 - cx.min(w as u32)), (crop.h as u32).min(h as u32 - cy.min(h as u32)));
        Ok(image::imageops::crop_imm(&full, cx, cy, cw, ch).to_image())
    }
}

#[cfg(not(windows))]
fn capture_window(_hwnd: isize, _crop: R) -> anyhow::Result<image::RgbaImage> {
    anyhow::bail!("saving is only supported on Windows")
}
