//! Synced karaoke lyrics renderer ported from ytm-rs (Better Lyrics engine).
//!
//! Renders word-by-word and line-by-line lyrics over a blurred dark backdrop:
//! - Timing lead: +150 ms for syllable/word-synced, +115 ms for line-synced,
//!   scrolling 0.5 s ahead with cubic-bezier(0.86, 0, 0.2, 1) staggered motion.
//! - Dimmed unsung lines (0.30 white alpha) vs. soft linear-gradient vertex
//!   mesh sweep (-0.2..-0.1 to 1.4..1.5 over 1.6x word duration, 10% lead).
//! - Letter wave float and subtle sideways wobble on sung word groups, plus a
//!   Gaussian blurred glyph outer glow decaying after each word finishes.
//! - Line scale 0.95 -> 1.0 over 166 ms when active, and 0.5 s smooth fade back
//!   to dim when moving to the next line.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::epaint::Vertex;
use egui::epaint::text::FontsView;
use egui::layers::ShapeIdx;
use egui::{
    Align, Color32, ColorImage, FontId, Galley, Mesh, Pos2, Rect, Sense, Stroke, TextureHandle,
    TextureId, TextureOptions, Vec2, pos2, vec2,
};

use crate::lyrics::{LyricsSource, RichLine, SyllablePart, SyncKind};
use crate::theme;

// ------------------------------------------------------------------ easing

#[derive(Clone, Copy, Debug)]
struct Bezier(f32, f32, f32, f32);

impl Bezier {
    fn at(self, x: f32) -> f32 {
        if x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        let Bezier(x1, y1, x2, y2) = self;
        let curve = |t: f32, a: f32, b: f32| {
            let u = 1.0 - t;
            3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
        };
        let slope = |t: f32, a: f32, b: f32| {
            let u = 1.0 - t;
            3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
        };
        let mut t = x;
        for _ in 0..8 {
            let e = curve(t, x1, x2) - x;
            if e.abs() < 1e-6 {
                return curve(t, y1, y2);
            }
            let d = slope(t, x1, x2);
            if d.abs() < 1e-6 {
                break;
            }
            t = (t - e / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..40 {
            let v = curve(t, x1, x2);
            if (v - x).abs() < 1e-6 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) * 0.5;
        }
        curve(t, y1, y2)
    }
}

const EASE: Bezier = Bezier(0.25, 0.1, 0.25, 1.0);
const EASE_OUT: Bezier = Bezier(0.0, 0.0, 0.58, 1.0);
const EASE_IN_OUT: Bezier = Bezier(0.42, 0.0, 0.58, 1.0);
const SCROLL_EASE: Bezier = Bezier(0.86, 0.0, 0.2, 1.0);
const DECO_EASE: Bezier = Bezier(0.25, 1.0, 0.5, 1.0);

// ------------------------------------------------------------------ ytm-rs constants

const RICHSYNC_OFFSET: f64 = 0.150;
const LINE_OFFSET: f64 = 0.115;
const SCROLL_OFFSET: f64 = 0.5;
const EARLY_SCROLL: f64 = 0.5;
const ENDING_THRESHOLD: f64 = 0.5;
const TIME_JUMP: f64 = 0.5;

const SWIPE_LEAD: f64 = 0.1;
const SWIPE_DURATION: f64 = 1.6;
const SWIPE_START: (f32, f32) = (-0.2, 1.4);
const SWIPE_END: (f32, f32) = (-0.1, 1.5);

const GLOW_RATIO: f64 = 1.2;
const GLOW_MIN: f64 = 1.2;
const GLOW_REM: f32 = 0.8;
const GLOW_ALPHA: f32 = 0.55;
const LONG_GLOW_ALPHA: f32 = 0.72;
const GLOW_INVISIBLE: f32 = 0.5 / 255.0;

const DIM_ALPHA: f32 = 0.30;
const BG_ALPHA: f32 = 0.72;
const DECO_ALPHA: f32 = 0.60;
const LINE_FADE: f64 = 0.33;
const FADE_OUT: f64 = 0.50;

const REST_SCALE: f32 = 0.95;
const ACTIVE_SCALE: f32 = 1.0;
const SCALE_SECS: f64 = 0.166;
const TARGET_ANCHOR: f32 = 0.33;

const LETTER_WAVE_CREST: f32 = 0.4;
const WAVE_SECS: f64 = 0.65;
const WAVE_CREST: f32 = 0.075;
const WAVE_SETTLE: f32 = 0.0;
const WAVE_REST_SCALE: f32 = 0.98;
const WAVE_EMPHASIS: f32 = 1.04;
const LONG_WORD_SECS: f64 = 1.5;
const WOBBLE_SECS: f64 = 0.6;

const LONG_GROUP_CHARS: usize = 20;
const LINE_HEIGHT: f32 = 1.333;
const DECO_ENTRY: f64 = 0.35;
const SPARE_SLOTS: usize = 16;
const SLOT_STEP: usize = 32;

// ------------------------------------------------------------------ public frame/output

pub struct KaraokeFrame<'a> {
    pub source: &'a LyricsSource,
    pub track_uri: &'a str,
    pub playing: bool,
    pub pos_ms: i64,
    pub now: f64,
    pub rect: Rect,
    pub centered: bool,
    pub following: bool,
    pub show_translation: bool,
    pub show_romanization: bool,
}

#[derive(Clone, Debug, Default)]
pub struct KaraokeOut {
    pub seek_ms: Option<u32>,
    pub animating: bool,
    pub pause_follow: bool,
    pub active_line: Option<usize>,
    pub scroll_id: Option<egui::Id>,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct DebugPaintedLine {
    pub text: String,
    pub rect: Rect,
    pub rows: usize,
    pub lit_alpha: f32,
    pub color: Color32,
}

// ------------------------------------------------------------------ internal geometry

#[derive(Clone)]
struct Cfg {
    size: f32,
    padding: f32,
    centered: bool,
}

impl Cfg {
    fn new(width: f32, centered: bool) -> Self {
        let size = (width * 0.062).clamp(24.0, 34.0);
        Self {
            size,
            padding: size * 0.48,
            centered,
        }
    }

    fn line_h(&self) -> f32 {
        self.size * LINE_HEIGHT
    }

    fn rem(&self) -> f32 {
        self.size / 3.0
    }
}

#[derive(Clone)]
struct Word {
    text: String,
    font: FontId,
    pos: Pos2,
    w: f32,
    h: f32,
    start: f64,
    dur: f64,
    bg: bool,
    letters: bool,
    long: bool,
    line_synced: bool,
    rtl: bool,
    group: usize,
}

struct Group {
    first: usize,
    words: std::ops::Range<usize>,
    wobbles: bool,
}

#[derive(Clone)]
struct Deco {
    id: u64,
    text: String,
    font: FontId,
    rect: Rect,
    wrap: f32,
}

struct Block {
    line_idx: usize,
    start: f64,
    dur: f64,
    instrumental: bool,
    align: Align,
    top: f32,
    height: f32,
    words: Vec<Word>,
    groups: Vec<Group>,
    decos: Vec<Deco>,
    #[cfg(test)]
    raw_rows: usize,
}

struct Layout {
    key: u64,
    width: f32,
    blocks: Vec<Block>,
    pad_top: f32,
    content_h: f32,
    richsync: bool,
}

#[derive(Clone)]
struct ScrollAnim {
    start: f64,
    delta: f32,
    active: usize,
}

#[derive(Clone, Copy)]
struct Shift {
    start: f64,
    delta: f32,
}

#[derive(Clone, Copy, Default)]
struct LineState {
    selected: bool,
    exit: Option<f64>,
    exit_t: f64,
}

#[derive(Default)]
pub struct KaraokeView {
    layout: Option<Layout>,
    states: Vec<LineState>,
    scroll_top: f32,
    scroll_set: bool,
    last_scroll: Vec<usize>,
    scrolls: Vec<ScrollAnim>,
    shifts: Vec<Vec<Shift>>,
    deco_born: HashMap<u64, f64>,
    last_playing: bool,
    last_t: f64,
    last_wall: f64,
    atlas_fill: f32,
    glow: Glow,
    shown_pass: u64,
    coast: f32,
    #[cfg(test)]
    last_painted: Vec<DebugPaintedLine>,
}

impl KaraokeView {
    pub fn release_hidden(&mut self, pass: u64) {
        if self.shown_pass != 0 && self.shown_pass + 1 < pass {
            self.glow = Glow::default();
            self.shown_pass = 0;
        }
    }

    pub fn jump_to_current(&mut self) {
        self.scroll_set = false;
        self.scrolls.clear();
        self.last_scroll.clear();
    }

    #[cfg(test)]
    pub fn debug_lines(&self) -> &[DebugPaintedLine] {
        &self.last_painted
    }

    pub fn show(&mut self, ui: &mut egui::Ui, f: KaraokeFrame<'_>) -> KaraokeOut {
        let rect = f.rect;
        let ctx = ui.ctx().clone();
        self.shown_pass = ctx.cumulative_pass_nr();
        #[cfg(test)]
        self.last_painted.clear();

        let fill = ctx.fonts(|fv| fv.font_atlas_fill_ratio());
        if fill < self.atlas_fill {
            self.layout = None;
            self.glow.atlas = None;
        }
        self.atlas_fill = fill;

        let cfg = Cfg::new(rect.width(), f.centered);
        let synced = f.source.sync != SyncKind::Unsynced;
        let key = make_layout_key(
            f.source,
            f.track_uri,
            f.show_translation,
            f.show_romanization,
            rect.width(),
            rect.height(),
            cfg.size,
            f.centered,
        );
        if self.layout.as_ref().is_none_or(|l| l.key != key) {
            self.relayout(ui, &cfg, &f, key, rect);
        }

        let layout = self.layout.as_ref().expect("relayout populates layout");
        let richsync = layout.richsync;
        let lines_n = layout.blocks.len();

        let raw_t = f.pos_ms as f64 / 1000.0;
        let t = raw_t
            + if richsync {
                RICHSYNC_OFFSET
            } else {
                LINE_OFFSET
            };
        let drift = if f.playing && self.last_playing {
            t - self.last_t - (f.now - self.last_wall)
        } else {
            t - self.last_t
        };
        let jumped = drift.abs() > TIME_JUMP || self.last_wall == 0.0;
        self.last_playing = f.playing;
        self.last_t = t;
        self.last_wall = f.now;

        let mut animating = false;
        let early = if f.playing { 2.0 } else { 0.0 };
        for i in 0..lines_n {
            let b = &layout.blocks[i];
            let next = layout.blocks.get(i + 1).map_or(f64::INFINITY, |n| n.start);
            let end = next.max(b.start + b.dur + 0.05);
            let st = &mut self.states[i];
            if synced {
                let selected = t + early >= b.start && t < end;
                if selected && !st.selected {
                    st.selected = true;
                    st.exit = None;
                } else if !selected && st.selected {
                    st.selected = false;
                    let stale = end + FADE_OUT + 0.05;
                    st.exit = if (f.playing || jumped) && t <= stale {
                        Some(f.now)
                    } else {
                        None
                    };
                    st.exit_t = t;
                } else if !selected && jumped {
                    st.exit = None;
                }
                if st
                    .exit
                    .is_some_and(|e| f.now - e > FADE_OUT.max(SCALE_SECS))
                {
                    st.exit = None;
                }
                animating |= st.exit.is_some();
            } else {
                st.selected = false;
                st.exit = None;
            }
        }

        // Scroll positioning & active lines computation.
        let view_h = rect.height();
        let scroll_time = t + SCROLL_OFFSET;
        let mut active: Vec<usize> = Vec::new();
        let mut new_lyric = jumped;
        if synced {
            for (i, b) in layout.blocks.iter().enumerate() {
                let next = layout.blocks.get(i + 1).map_or(f64::INFINITY, |n| n.start);
                if scroll_time >= b.start - EARLY_SCROLL
                    && (scroll_time < next || scroll_time < b.start + b.dur)
                {
                    active.push(i);
                    if !self.last_scroll.contains(&i) && scroll_time >= b.start {
                        new_lyric = true;
                    }
                }
            }
        }

        let pos_of = |i: usize| layout.pad_top + layout.blocks[i].top;
        let max_scroll = (layout.content_h - view_h).max(0.0);
        if synced && f.following && (new_lyric || !self.scroll_set) && lines_n > 0 {
            if active.is_empty() {
                active.push(0);
            }
            let offset = view_h * TARGET_ANCHOR;
            let last = *active.last().unwrap();
            let sung: Vec<usize> = active
                .iter()
                .copied()
                .enumerate()
                .filter(|&(k, i)| {
                    scroll_time < layout.blocks[i].start + layout.blocks[i].dur - ENDING_THRESHOLD
                        || k == active.len() - 1
                })
                .map(|(_, i)| i)
                .collect();
            let anchor = sung
                .iter()
                .rev()
                .find(|&&i| {
                    layout.blocks[i].start <= scroll_time
                        && scroll_time < layout.blocks[i].start + layout.blocks[i].dur
                })
                .or_else(|| {
                    sung.iter()
                        .rev()
                        .find(|&&i| layout.blocks[i].start <= scroll_time)
                })
                .copied()
                .unwrap_or(sung[0]);
            let (first, lastl) = (sung[0], *sung.last().unwrap());
            let centre = sung
                .iter()
                .map(|&i| pos_of(i) + layout.blocks[i].height * 0.5)
                .sum::<f32>()
                / sung.len() as f32;
            let h = |i: usize| layout.blocks[i].height;
            let mut top = centre - offset;
            top = top.max(pos_of(lastl) + h(lastl) - view_h);
            top = top.min(pos_of(lastl)).min(pos_of(first));
            top = top.max(pos_of(anchor) + h(anchor) - view_h);
            top = top.min(pos_of(anchor));
            let top = top.clamp(0.0, max_scroll);
            if !self.scroll_set {
                self.scroll_top = top;
                self.scroll_set = true;
            } else if (top - self.scroll_top).abs() > 2.0 {
                self.scrolls.push(ScrollAnim {
                    start: f.now,
                    delta: top - self.scroll_top,
                    active: last,
                });
                self.scroll_top = top;
            }
            self.last_scroll = active.clone();
        }

        // ScrollArea wrapper for Resonix wheel + middle-click autoscroll integration.
        let hovered = ui.rect_contains_pointer(rect);
        let mut wheel = if hovered {
            ui.input(|i| i.smooth_scroll_delta.y)
        } else {
            0.0
        };
        if wheel != 0.0 && max_scroll > 0.0 {
            ui.input_mut(|i| i.smooth_scroll_delta.y = 0.0);
        }
        if ui.input(|i| i.has_touch_screen()) {
            let drag = ui.interact(rect, ui.id().with("karaoke-drag"), Sense::drag());
            if drag.dragged() {
                wheel += ui.input(|i| i.pointer.delta().y);
                self.coast = 0.0;
            }
            if drag.drag_stopped() {
                self.coast = ui.input(|i| i.pointer.velocity().y).clamp(-6000.0, 6000.0);
            }
        }
        if self.coast != 0.0 {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            wheel += self.coast * dt;
            self.coast *= (1.0 - 3.0 * dt).max(0.0);
            if self.coast.abs() < 20.0
                || self.scroll_top - wheel <= 0.0
                || self.scroll_top - wheel >= max_scroll
            {
                self.coast = 0.0;
            }
            animating = true;
        }

        // Register virtual ScrollArea state for middle-click autoscroll compatibility.
        let mut pause_follow = false;
        let follow_scroll = synced && f.following && wheel == 0.0;
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("karaoke-scroll", f.track_uri))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false]);
        if follow_scroll {
            area = area.vertical_scroll_offset(self.scroll_top);
        }
        let mut area_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        area_ui.spacing_mut().scroll.fade.strength = 0.0;
        let content_h = layout.content_h.max(rect.height());
        let scroll =
            crate::autoscroll::show(&mut area_ui, area, egui::Vec2b::new(false, true), |ui| {
                ui.allocate_space(vec2(rect.width().max(1.0), content_h));
            });
        crate::autoscroll::lyrics(ui, scroll.id);
        let scroll_id = scroll.id;

        if wheel != 0.0 {
            self.scroll_top = (self.scroll_top - wheel).clamp(0.0, max_scroll);
            let mut st = scroll.state;
            st.offset.y = self.scroll_top;
            st.store(ui.ctx(), scroll_id);
            self.scrolls.clear();
            if synced {
                pause_follow = true;
            }
        } else if !follow_scroll && (scroll.state.offset.y - self.scroll_top).abs() > 0.5 {
            self.scroll_top = scroll.state.offset.y.clamp(0.0, max_scroll);
            self.scrolls.clear();
        }

        // Animate active scroll transitions.
        self.scrolls.retain(|a| f.now - a.start < 2.0);
        animating |= !self.scrolls.is_empty();
        for s in &mut self.shifts {
            s.retain(|a| f.now - a.start < DECO_ENTRY);
            animating |= !s.is_empty();
        }

        // Paint lines.
        let painter = ui.painter_at(rect);
        let origin_y = rect.top() - self.scroll_top + layout.pad_top;
        let x0 = rect.left();
        let line_w = rect.width();
        let atlas = ctx.fonts(|fv| fv.font_image_size());
        let ppp = ctx.pixels_per_point();
        let mut seek_ms = None;
        let mut glow_work: Vec<GlowJob> = Vec::new();
        let last_sung_now = if synced {
            (0..lines_n)
                .rev()
                .find(|&k| self.states[k].selected && t >= layout.blocks[k].start)
        } else {
            None
        };

        for (i, b) in layout.blocks.iter().enumerate() {
            let mut dy = 0.0;
            for a in &self.scrolls {
                let rel = i as isize - a.active as isize;
                let d = scroll_duration(rel, a.delta);
                let p = ((f.now - a.start) / d.max(0.01)).clamp(0.0, 1.0) as f32;
                dy += a.delta * (1.0 - SCROLL_EASE.at(p));
            }
            if let Some(shifts) = self.shifts.get(i) {
                for s in shifts {
                    let p = ((f.now - s.start) / DECO_ENTRY).clamp(0.0, 1.0) as f32;
                    dy += s.delta * (1.0 - DECO_EASE.at(p));
                }
            }
            let top = origin_y + b.top + dy;
            if top > rect.bottom() + 40.0 || top + b.height < rect.top() - 40.0 {
                continue;
            }
            let block_rect = Rect::from_min_size(pos2(x0, top), vec2(line_w, b.height));
            let content = pos2(x0 + cfg.size * 0.25, top);
            let st = self.states[i];
            let sung_now = st.selected && t >= b.start;
            let on = sung_now;

            // Smooth line opacity (ytm-rs: unsung dimmed at 0.30 inside words, line opacity 1.0,
            // smooth fade near viewport edges, subtle hover lift).
            let edge_y = top + b.height * 0.5;
            let edge_top = ((edge_y - rect.top()) / (cfg.size * 2.2)).clamp(0.0, 1.0);
            let edge_bot = ((rect.bottom() - edge_y) / (cfg.size * 2.2)).clamp(0.0, 1.0);
            let opacity = edge_top * edge_bot;

            // Line scale: 0.95 at rest -> 1.0 over 166 ms when sung.
            let mut scale = if synced { REST_SCALE } else { 1.0 };
            if synced {
                if st.selected && t >= b.start {
                    let k = EASE.at(((t - b.start) / SCALE_SECS).clamp(0.0, 1.0) as f32);
                    scale = lerp(REST_SCALE, ACTIVE_SCALE, k);
                    if t < b.start + SCALE_SECS {
                        animating |= f.playing;
                    }
                } else if let Some(e) = st.exit {
                    let k = EASE.at(((f.now - e) / SCALE_SECS).clamp(0.0, 1.0) as f32);
                    scale = lerp(ACTIVE_SCALE, REST_SCALE, k);
                }
            }

            let origin = transform_origin(block_rect, b.align, content.x);
            let xf = Xf {
                origin,
                scale,
                content,
            };

            if b.instrumental {
                animating |= paint_instrumental_note(
                    &painter,
                    &mut self.glow,
                    &ctx,
                    &cfg,
                    b,
                    &xf,
                    t,
                    f.now,
                    st,
                    DIM_ALPHA * opacity,
                    line_w - cfg.size * 0.5,
                ) && (f.playing || st.exit.is_some());
            } else if !synced {
                // Unsynced plain lyrics: clean legible white (0.85 alpha).
                paint_plain_block(&painter, &ctx, &b.words, &xf, 0.85 * opacity, atlas);
                #[cfg(test)]
                {
                    let text_joined: String = b.words.iter().map(|w| w.text.as_str()).collect();
                    let min_pos = b.words.iter().fold(Rect::NOTHING, |acc, w| {
                        acc.union(xf.rect(Rect::from_min_size(w.pos, vec2(w.w, w.h))))
                    });
                    self.last_painted.push(DebugPaintedLine {
                        text: text_joined.trim().to_string(),
                        rect: min_pos,
                        rows: b.raw_rows,
                        lit_alpha: 0.85,
                        color: with_alpha(Color32::WHITE, 0.85),
                    });
                }
            } else {
                let lit = LitState::new(st, t, f.now, sung_now || st.selected, b.start);
                paint_words(
                    &painter,
                    &ctx,
                    &cfg,
                    &b.words,
                    &b.groups,
                    &xf,
                    &lit,
                    DIM_ALPHA,
                    opacity,
                    atlas,
                    &mut glow_work,
                    (key, i, 0),
                );
                for d in &b.decos {
                    let born = *self.deco_born.entry(d.id).or_insert(f.now);
                    let enter = ((f.now - born) / DECO_ENTRY).clamp(0.0, 1.0) as f32;
                    let e = DECO_EASE.at(enter);
                    if enter < 1.0 {
                        animating = true;
                    }
                    let dxf = Xf {
                        content: xf.content + vec2(0.0, -0.4 * d.font.size * (1.0 - e)),
                        ..xf
                    };
                    let a = e * opacity * if on { 1.0 } else { 0.85 };
                    let g = ctx.fonts_mut(|fv| {
                        deco_galley(fv, d.text.clone(), d.font.clone(), d.wrap, b.align)
                    });
                    paint_galley(
                        &painter,
                        &g,
                        d.rect.min,
                        &dxf,
                        with_alpha(Color32::WHITE, DECO_ALPHA * a),
                        atlas,
                    );
                }
                animating |= lit.animating(b, t) && (f.playing || lit.exit.is_some());
                #[cfg(test)]
                {
                    let word_lit = b
                        .words
                        .first()
                        .map(|w| word_look(w, &lit, &cfg).opacity)
                        .unwrap_or(0.0);
                    let text_joined: String = b.words.iter().map(|w| w.text.as_str()).collect();
                    let min_pos = b.words.iter().fold(Rect::NOTHING, |acc, w| {
                        acc.union(xf.rect(Rect::from_min_size(w.pos, vec2(w.w, w.h))))
                    });
                    let shown_color = if word_lit > 0.5 {
                        Color32::WHITE
                    } else {
                        with_alpha(Color32::WHITE, DIM_ALPHA)
                    };
                    self.last_painted.push(DebugPaintedLine {
                        text: text_joined.trim().to_string(),
                        rect: min_pos,
                        rows: b.raw_rows,
                        lit_alpha: word_lit,
                        color: shown_color,
                    });
                }
            }

            // Click line to seek & resume autoscroll.
            let hit = block_rect.intersect(rect);
            if hit.is_positive() {
                let resp = ui.interact(hit, ui.id().with(("karaoke-line", key, i)), Sense::click());
                if synced
                    && resp.clicked()
                    && let Some(at_ms) = f.source.lines[b.line_idx].at_ms
                {
                    seek_ms = Some(at_ms);
                }
                if resp.hovered() && synced {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
        }

        // Draw glow drop-shadows behind lit words.
        self.glow.finish(&ctx, &painter, glow_work, atlas, ppp);

        let active_line = last_sung_now.map(|i| layout.blocks[i].line_idx);
        KaraokeOut {
            seek_ms,
            animating,
            pause_follow,
            active_line,
            scroll_id: Some(scroll_id),
        }
    }

    fn relayout(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &Cfg,
        f: &KaraokeFrame<'_>,
        key: u64,
        rect: Rect,
    ) {
        let width = rect.width();
        let richsync = matches!(f.source.sync, SyncKind::Syllable | SyncKind::Word);
        let mut blocks: Vec<Block> = ui.ctx().fonts_mut(|fonts| {
            f.source
                .lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    build_block(
                        fonts,
                        cfg,
                        l,
                        i,
                        width,
                        f.show_romanization,
                        f.show_translation,
                    )
                })
                .collect()
        });
        let mut y = 0.0;
        for b in &mut blocks {
            b.top = y;
            y += b.height;
        }
        let view_h = rect.height();
        let synced = f.source.sync != SyncKind::Unsynced;
        let first_h = blocks.first().map_or(0.0, |b| b.height);
        let pad_top = if synced {
            (view_h * TARGET_ANCHOR - first_h * 0.5).max(16.0)
        } else {
            12.0
        };
        let last_centre = blocks.last().map(|b| b.top + b.height * 0.5).unwrap_or(0.0);
        let content = y;
        let pad_bottom = (last_centre + view_h * (1.0 - TARGET_ANCHOR) - content)
            .max(view_h - content)
            .max(80.0);

        let same_song = self.layout.as_ref().is_some_and(|l| {
            l.blocks.len() == blocks.len()
                && self.states.len() == blocks.len()
                && l.richsync == richsync
                && same_lines(l, &blocks)
        });
        if same_song {
            self.last_scroll.clear();
            let old = self.layout.as_ref().unwrap();
            let now = ui.input(|i| i.time);
            self.shifts.resize_with(blocks.len(), Vec::new);
            for (i, b) in blocks.iter().enumerate() {
                let delta = (old.pad_top + old.blocks[i].top) - (pad_top + b.top);
                if delta.abs() > 0.5 && (old.width - width).abs() < 1.0 {
                    self.shifts[i].push(Shift { start: now, delta });
                }
            }
        } else {
            let glow = std::mem::take(&mut self.glow);
            *self = Self {
                glow,
                ..Default::default()
            };
            self.states = vec![LineState::default(); blocks.len()];
            self.shifts = vec![Vec::new(); blocks.len()];
        }
        self.layout = Some(Layout {
            key,
            width,
            blocks,
            pad_top,
            content_h: pad_top + content + pad_bottom,
            richsync,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn make_layout_key(
    src: &LyricsSource,
    uri: &str,
    show_trans: bool,
    show_roman: bool,
    width: f32,
    height: f32,
    size: f32,
    centered: bool,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut h);
    (src.provider as u8).hash(&mut h);
    (src.sync as u8).hash(&mut h);
    src.lines.len().hash(&mut h);
    show_trans.hash(&mut h);
    show_roman.hash(&mut h);
    width.round().to_bits().hash(&mut h);
    height.round().to_bits().hash(&mut h);
    size.to_bits().hash(&mut h);
    centered.hash(&mut h);
    for l in &src.lines {
        l.text.hash(&mut h);
        l.at_ms.hash(&mut h);
        if show_trans {
            l.translation.hash(&mut h);
        }
        if show_roman {
            l.romanization.hash(&mut h);
        }
    }
    h.finish()
}

fn hash_val<T: Hash>(v: T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn with_alpha(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a.clamp(0.0, 1.0))
}

fn scroll_duration(rel: isize, delta: f32) -> f64 {
    let step = if delta >= 0.0 {
        if rel < 0 { 0.05 } else { 0.045 * rel as f64 }
    } else if rel > 0 {
        0.05
    } else {
        0.045 * (-rel) as f64
    };
    (0.75 + step).min(1.5)
}

fn transform_origin(block: Rect, align: Align, content_left: f32) -> Pos2 {
    let x = match align {
        Align::Min => content_left,
        Align::Max => block.right(),
        Align::Center => block.center().x,
    };
    pos2(x, block.center().y)
}

#[derive(Clone, Copy)]
struct Xf {
    origin: Pos2,
    scale: f32,
    content: Pos2,
}

impl Xf {
    fn point(&self, p: Pos2) -> Pos2 {
        self.origin + (self.content + p.to_vec2() - self.origin) * self.scale
    }

    fn rect(&self, r: Rect) -> Rect {
        Rect::from_min_max(self.point(r.min), self.point(r.max))
    }
}

fn same_lines(l: &Layout, blocks: &[Block]) -> bool {
    l.blocks.iter().zip(blocks).all(|(a, b)| {
        a.line_idx == b.line_idx
            && (a.start - b.start).abs() < 1e-4
            && a.words.len() == b.words.len()
    })
}

// ------------------------------------------------------------------ tokenization & wrapping

struct Tok {
    text: String,
    start: f64,
    dur: f64,
    bg: bool,
    line_synced: bool,
    word_end: bool,
}

fn split_part(p: &SyllablePart, line_synced: bool) -> Vec<Tok> {
    let chars: Vec<char> = p.text.chars().collect();
    if chars.is_empty() {
        return vec![];
    }
    let start = f64::from(p.start_ms) / 1000.0;
    let dur = f64::from(p.dur_ms) / 1000.0;
    if line_synced {
        return vec![Tok {
            text: p.text.clone(),
            start,
            dur,
            bg: p.bg,
            line_synced: true,
            word_end: false,
        }];
    }
    let n = chars.len() as f64;
    let mut out = Vec::new();
    let mut i = 0;
    let mut cursor = start;
    while i < chars.len() {
        let ws = chars[i].is_whitespace();
        let j = (i + 1..chars.len())
            .find(|&k| chars[k].is_whitespace() != ws)
            .unwrap_or(chars.len());
        let piece: String = chars[i..j].iter().collect();
        if ws {
            if let Some(prev) = out.last_mut() {
                let prev: &mut Tok = prev;
                prev.text.push_str(&piece);
                prev.word_end = true;
            } else {
                out.push(Tok {
                    text: piece,
                    start: cursor,
                    dur: 0.0,
                    bg: p.bg,
                    line_synced: false,
                    word_end: true,
                });
            }
        } else {
            let d = dur * (j - i) as f64 / n;
            let word_end = j < chars.len() && chars[j].is_whitespace();
            out.push(Tok {
                text: piece,
                start: cursor,
                dur: d,
                bg: p.bg,
                line_synced: false,
                word_end,
            });
            cursor += d;
        }
        i = j;
    }
    out
}

fn line_synced_toks(l: &RichLine) -> Vec<Tok> {
    let start = f64::from(l.at_ms.unwrap_or(0)) / 1000.0;
    let dur = (f64::from(l.dur_ms) / 1000.0).max(0.5);
    l.text
        .split_inclusive(char::is_whitespace)
        .filter(|s| !s.is_empty())
        .map(|s| Tok {
            text: s.to_string(),
            start,
            dur,
            bg: false,
            line_synced: true,
            word_end: true,
        })
        .collect()
}

fn text_size(fonts: &mut FontsView<'_>, s: &str, font: &FontId) -> Vec2 {
    if s.is_empty() {
        return Vec2::ZERO;
    }
    fonts
        .layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
        .size()
}

fn joining_script(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        )
    })
}

fn build_block(
    fonts: &mut FontsView<'_>,
    cfg: &Cfg,
    l: &RichLine,
    line_idx: usize,
    width: f32,
    show_roman: bool,
    show_trans: bool,
) -> Block {
    let align = if cfg.centered {
        Align::Center
    } else if crate::bidi::is_rtl(&l.text) {
        Align::Max
    } else {
        Align::Min
    };
    let start = f64::from(l.at_ms.unwrap_or(0)) / 1000.0;
    let dur = (f64::from(l.dur_ms) / 1000.0).max(0.5);

    if l.instrumental {
        return Block {
            line_idx,
            start,
            dur,
            instrumental: true,
            align,
            top: 0.0,
            height: cfg.line_h() + cfg.padding * 2.0,
            words: Vec::new(),
            groups: Vec::new(),
            decos: Vec::new(),
            #[cfg(test)]
            raw_rows: 1,
        };
    }

    let font = theme::bold(cfg.size);
    let bg_font = theme::semibold(cfg.size * 0.72);
    let wrap_w = (width - cfg.size * 0.5).max(80.0);

    let toks: Vec<Tok> = if l.parts.is_empty() {
        line_synced_toks(l)
    } else {
        l.parts.iter().flat_map(|p| split_part(p, false)).collect()
    };

    // Group tokens separated only cleanly by syllable boundaries, breaking lines at spaces.
    let mut rows: Vec<Vec<(Tok, Vec2, usize)>> = vec![Vec::new()];
    let mut groups_ranges: Vec<(usize, usize)> = Vec::new();
    let mut cur_group_tokens: Vec<Tok> = Vec::new();
    let mut group_id = 0usize;

    let flush_group = |rows: &mut Vec<Vec<(Tok, Vec2, usize)>>,
                       groups_ranges: &mut Vec<(usize, usize)>,
                       group_tokens: &mut Vec<Tok>,
                       gid: usize,
                       fonts: &mut FontsView<'_>| {
        if group_tokens.is_empty() {
            return;
        }
        let g_font = |bg: bool| if bg { bg_font.clone() } else { font.clone() };
        let measured: Vec<(Tok, Vec2)> = group_tokens
            .drain(..)
            .map(|tok| {
                let sz = text_size(fonts, &tok.text, &g_font(tok.bg));
                (tok, sz)
            })
            .collect();
        let group_w: f32 = measured.iter().map(|(_, s)| s.x).sum();
        let cur_row_w: f32 = rows
            .last()
            .map_or(0.0, |r| r.iter().map(|(_, s, _)| s.x).sum());
        let char_count: usize = measured
            .iter()
            .map(|(t, _)| t.text.trim().chars().count())
            .sum();
        if cur_row_w > 0.0 && cur_row_w + group_w > wrap_w && char_count <= LONG_GROUP_CHARS {
            rows.push(Vec::new());
        }
        let start_w = rows.iter().map(|r| r.len()).sum::<usize>();
        for (tok, sz) in measured {
            let cw = rows
                .last()
                .map_or(0.0, |r| r.iter().map(|(_, s, _)| s.x).sum());
            if cw > 0.0 && cw + sz.x > wrap_w && !tok.text.trim().is_empty() {
                rows.push(Vec::new());
            }
            rows.last_mut().unwrap().push((tok, sz, gid));
        }
        let end_w = rows.iter().map(|r| r.len()).sum::<usize>();
        groups_ranges.push((start_w, end_w));
    };

    for tok in toks {
        let ended = tok.word_end;
        cur_group_tokens.push(tok);
        if ended {
            flush_group(
                &mut rows,
                &mut groups_ranges,
                &mut cur_group_tokens,
                group_id,
                fonts,
            );
            group_id += 1;
        }
    }
    flush_group(
        &mut rows,
        &mut groups_ranges,
        &mut cur_group_tokens,
        group_id,
        fonts,
    );

    #[cfg(test)]
    let raw_rows = rows.len().max(1);
    let mut words = Vec::new();
    let row_gap = cfg.line_h();
    let mut y = cfg.padding;

    for row in rows {
        let row_w: f32 = row.iter().map(|(_, sz, _)| sz.x).sum();
        let rtl_row = row.iter().any(|(t, _, _)| crate::bidi::is_rtl(&t.text));
        let mut x = match align {
            Align::Center => ((wrap_w - row_w) * 0.5).max(0.0),
            Align::Max => (wrap_w - row_w).max(0.0),
            Align::Min => 0.0,
        };
        if rtl_row && align != Align::Center {
            // RTL visual direction lays words right-to-left.
            let mut rx = match align {
                Align::Max => wrap_w,
                _ => row_w.min(wrap_w),
            };
            for (tok, sz, gid) in row {
                rx -= sz.x;
                let trimmed_len = tok.text.trim().chars().count();
                let letters = !tok.line_synced && trimmed_len > 1 && !joining_script(&tok.text);
                words.push(Word {
                    font: if tok.bg {
                        bg_font.clone()
                    } else {
                        font.clone()
                    },
                    text: tok.text,
                    pos: pos2(rx, y),
                    w: sz.x,
                    h: sz.y.max(row_gap),
                    start: tok.start,
                    dur: tok.dur,
                    bg: tok.bg,
                    letters,
                    long: tok.dur >= LONG_WORD_SECS,
                    line_synced: tok.line_synced,
                    rtl: true,
                    group: gid,
                });
            }
        } else {
            for (tok, sz, gid) in row {
                let trimmed_len = tok.text.trim().chars().count();
                let letters = !tok.line_synced && trimmed_len > 1 && !joining_script(&tok.text);
                words.push(Word {
                    font: if tok.bg {
                        bg_font.clone()
                    } else {
                        font.clone()
                    },
                    text: tok.text,
                    pos: pos2(x, y),
                    w: sz.x,
                    h: sz.y.max(row_gap),
                    start: tok.start,
                    dur: tok.dur,
                    bg: tok.bg,
                    letters,
                    long: tok.dur >= LONG_WORD_SECS,
                    line_synced: tok.line_synced,
                    rtl: false,
                    group: gid,
                });
                x += sz.x;
            }
        }
        y += row_gap;
    }

    let groups: Vec<Group> = groups_ranges
        .into_iter()
        .filter(|(s, e)| e > s)
        .map(|(s, e)| {
            let wobbles =
                e - s == 1 && !words[s].line_synced && words[s].text.trim().chars().count() <= 10;
            Group {
                first: s,
                words: s..e,
                wobbles,
            }
        })
        .collect();

    let mut decos = Vec::new();
    if show_roman
        && let Some(roman) = &l.romanization
        && !roman.trim().is_empty()
    {
        y += 4.0;
        let r_font = theme::regular((cfg.size * 0.46).clamp(13.0, 17.0));
        let g = deco_galley(fonts, roman.clone(), r_font.clone(), wrap_w, align);
        let h = g.size().y;
        decos.push(Deco {
            id: hash_val(("roman", line_idx, roman)),
            text: roman.clone(),
            font: r_font,
            rect: Rect::from_min_size(pos2(0.0, y), vec2(wrap_w, h)),
            wrap: wrap_w,
        });
        y += h;
    }
    if show_trans
        && let Some(trans) = &l.translation
        && !trans.trim().is_empty()
    {
        y += 4.0;
        let t_font = theme::regular((cfg.size * 0.54).clamp(14.5, 19.5));
        let g = deco_galley(fonts, trans.clone(), t_font.clone(), wrap_w, align);
        let h = g.size().y;
        decos.push(Deco {
            id: hash_val(("trans", line_idx, trans)),
            text: trans.clone(),
            font: t_font,
            rect: Rect::from_min_size(pos2(0.0, y), vec2(wrap_w, h)),
            wrap: wrap_w,
        });
        y += h;
    }

    Block {
        line_idx,
        start,
        dur,
        instrumental: false,
        align,
        top: 0.0,
        height: y + cfg.padding,
        words,
        groups,
        decos,
        #[cfg(test)]
        raw_rows,
    }
}

fn deco_galley(
    fonts: &mut FontsView<'_>,
    text: String,
    font: FontId,
    wrap: f32,
    align: Align,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(text, font, Color32::WHITE, wrap);
    job.halign = align;
    fonts.layout_job(job)
}

fn paint_galley(
    painter: &egui::Painter,
    g: &Galley,
    at: Pos2,
    xf: &Xf,
    color: Color32,
    atlas: [usize; 2],
) {
    let mut mesh = Mesh::with_texture(TextureId::default());
    for row in &g.rows {
        for gl in &row.row.glyphs {
            let uv = gl.uv_rect;
            if uv.is_nothing() {
                continue;
            }
            let r = Rect::from_min_size(
                at + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset,
                uv.size,
            );
            let uvr = Rect::from_min_max(
                pos2(
                    uv.min[0] as f32 / atlas[0] as f32,
                    uv.min[1] as f32 / atlas[1] as f32,
                ),
                pos2(
                    uv.max[0] as f32 / atlas[0] as f32,
                    uv.max[1] as f32 / atlas[1] as f32,
                ),
            );
            mesh.add_rect_with_uv(xf.rect(r), uvr, color);
        }
    }
    if !mesh.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

fn paint_plain_block(
    painter: &egui::Painter,
    ctx: &egui::Context,
    words: &[Word],
    xf: &Xf,
    alpha: f32,
    atlas: [usize; 2],
) {
    let color = with_alpha(Color32::WHITE, alpha);
    let mut mesh = Mesh::with_texture(TextureId::default());
    for w in words {
        let g =
            ctx.fonts_mut(|fv| fv.layout_no_wrap(w.text.clone(), w.font.clone(), Color32::WHITE));
        for row in &g.rows {
            for gl in &row.row.glyphs {
                let uv = gl.uv_rect;
                if uv.is_nothing() {
                    continue;
                }
                let r = Rect::from_min_size(
                    w.pos + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset,
                    uv.size,
                );
                let uvr = Rect::from_min_max(
                    pos2(
                        uv.min[0] as f32 / atlas[0] as f32,
                        uv.min[1] as f32 / atlas[1] as f32,
                    ),
                    pos2(
                        uv.max[0] as f32 / atlas[0] as f32,
                        uv.max[1] as f32 / atlas[1] as f32,
                    ),
                );
                mesh.add_rect_with_uv(xf.rect(r), uvr, color);
            }
        }
    }
    if !mesh.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

// ------------------------------------------------------------------ karaoke lighting & mesh sweep

struct LitState {
    live: bool,
    exit: Option<(f32, f64)>,
    t: f64,
    line_start: f64,
}

impl LitState {
    fn new(st: LineState, t: f64, now: f64, live: bool, line_start: f64) -> Self {
        Self {
            live: live && st.exit.is_none(),
            exit: st.exit.map(|e| ((now - e) as f32, st.exit_t)),
            t,
            line_start,
        }
    }

    fn animating(&self, b: &Block, t: f64) -> bool {
        if self.exit.is_some() {
            return true;
        }
        self.live
            && b.words.iter().any(|w| {
                t >= w.start - 0.5
                    && t < w.start
                        + w.dur.max(0.0) * SWIPE_DURATION
                        + GLOW_MIN.max(w.dur * GLOW_RATIO)
                        + 1.0
            })
    }
}

struct WordLook {
    opacity: f32,
    start: f32,
    end: f32,
    glow: f32,
    glow_alpha: f32,
}

fn word_look(w: &Word, lit: &LitState, cfg: &Cfg) -> WordLook {
    let glow_alpha = if w.long { LONG_GLOW_ALPHA } else { GLOW_ALPHA };
    let none = WordLook {
        opacity: 0.0,
        start: SWIPE_START.0,
        end: SWIPE_END.0,
        glow: 0.0,
        glow_alpha,
    };
    let full = |opacity: f32| WordLook {
        opacity,
        start: SWIPE_START.1,
        end: SWIPE_END.1,
        glow: 0.0,
        glow_alpha,
    };
    if let Some((since, exit_t)) = lit.exit {
        if exit_t < w.start {
            return none;
        }
        let p = (since as f64 / FADE_OUT).clamp(0.0, 1.0) as f32;
        return full(lerp(1.0, 0.0, EASE.at(p)).min(1.0));
    }
    if !lit.live {
        return none;
    }
    let e = lit.t
        - if w.line_synced {
            lit.line_start
        } else {
            w.start
        };
    if e < 0.0 {
        return none;
    }
    let glow_base = GLOW_REM * cfg.rem();
    if w.line_synced {
        let p = EASE.at((e / LINE_FADE).clamp(0.0, 1.0) as f32);
        return WordLook {
            glow: glow_radius(e, GLOW_MIN, glow_base),
            ..full(p)
        };
    }
    let d = w.dur.max(0.0);
    let sd = d * SWIPE_DURATION;
    let p = if sd <= 0.0 {
        1.0
    } else {
        ((e + d * SWIPE_LEAD) / sd).clamp(0.0, 1.0) as f32
    };
    WordLook {
        opacity: 1.0,
        start: lerp(SWIPE_START.0, SWIPE_END.0, p),
        end: lerp(SWIPE_START.1, SWIPE_END.1, p),
        glow: glow_radius(e, (d * GLOW_RATIO).max(GLOW_MIN), glow_base),
        glow_alpha,
    }
}

fn glow_radius(e: f64, dur: f64, from: f32) -> f32 {
    if e < 0.0 || e >= dur {
        return 0.0;
    }
    from * (1.0 - EASE.at((e / dur) as f32))
}

fn letter_waves(n: usize, d: f64, float: f64) -> Vec<(f64, f64)> {
    let sd = d * SWIPE_DURATION;
    let lead = d * SWIPE_LEAD;
    let rise = float * LETTER_WAVE_CREST as f64;
    (0..n)
        .map(|i| {
            if sd <= 0.0 {
                return (0.0, float);
            }
            let (sf, st) = (SWIPE_START.0 as f64, SWIPE_START.1 as f64);
            let (ef, et) = (SWIPE_END.0 as f64, SWIPE_END.1 as f64);
            let begin = (sd * (i as f64 / n as f64 - ef) / (et - ef)).clamp(0.0, sd);
            let finish = (sd * ((i + 1) as f64 / n as f64 - sf) / (st - sf)).clamp(0.0, sd);
            let dur = (finish - begin).max(0.001);
            let touched = begin - lead;
            let lit = touched + dur;
            if lit - rise > touched {
                (touched, (lit - touched) / LETTER_WAVE_CREST as f64)
            } else {
                (lit - rise, float)
            }
        })
        .collect()
}

fn letter_float(e: f64, wave: (f64, f64), long: bool) -> (f32, f32) {
    let p = (e - wave.0) / wave.1;
    if p < 0.0 {
        return (0.0, WAVE_REST_SCALE);
    }
    let p = p.min(1.0) as f32;
    let peak = if long { WAVE_EMPHASIS } else { 1.0 };
    if p < LETTER_WAVE_CREST {
        let k = EASE_IN_OUT.at(p / LETTER_WAVE_CREST);
        (WAVE_CREST * k, lerp(WAVE_REST_SCALE, peak, k))
    } else {
        let k = EASE_OUT.at((p - LETTER_WAVE_CREST) / (1.0 - LETTER_WAVE_CREST));
        (lerp(WAVE_CREST, WAVE_SETTLE, k), lerp(peak, 1.0, k))
    }
}

fn wobble(e: f64) -> (f32, f32) {
    if !(0.0..WOBBLE_SECS).contains(&e) {
        return (0.0, 1.0);
    }
    let p = EASE.at((e / WOBBLE_SECS) as f32);
    let peak = (0.04, 1.02);
    if p < 0.125 {
        let k = p / 0.125;
        (peak.0 * k, lerp(1.0, peak.1, k))
    } else if p < 0.75 {
        let k = EASE_IN_OUT.at((p - 0.125) / 0.625);
        (lerp(peak.0, 0.0, k), lerp(peak.1, 1.0, k))
    } else {
        (0.0, 1.0)
    }
}

struct GlyphQuad {
    rect: Rect,
    uv: Rect,
    letter: usize,
    letters: usize,
}

fn word_glyphs(
    ctx: &egui::Context,
    w: &Word,
    lit: &LitState,
    wob: Option<(f32, f32, f32)>,
    atlas: [usize; 2],
) -> Vec<GlyphQuad> {
    let g = ctx.fonts_mut(|fv| fv.layout_no_wrap(w.text.clone(), w.font.clone(), Color32::WHITE));
    let n: usize = g.rows.iter().map(|r| r.row.glyphs.len()).sum();
    let waves = if w.letters && lit.live && lit.exit.is_none() && lit.t >= lit.line_start {
        Some(letter_waves(n, w.dur.max(0.0), WAVE_SECS))
    } else {
        None
    };
    let e = lit.t - w.start;
    let em = w.font.size;
    let mut out = Vec::with_capacity(n);
    let mut k = 0;
    for row in &g.rows {
        for gl in &row.row.glyphs {
            let idx = k;
            k += 1;
            let uv = gl.uv_rect;
            if uv.is_nothing() {
                continue;
            }
            let mut r = Rect::from_min_size(
                w.pos + row.pos.to_vec2() + gl.pos.to_vec2() + uv.offset,
                uv.size,
            );
            if let Some(waves) = &waves {
                let (lift, s) = letter_float(e, waves[idx], w.long);
                let c = pos2(
                    w.pos.x + row.pos.x + gl.pos.x + gl.advance_width * 0.5,
                    r.center().y,
                );
                r = Rect::from_min_max(c + (r.min - c) * s, c + (r.max - c) * s)
                    .translate(vec2(0.0, -lift * em));
            }
            if let Some((cx, tx, sx)) = wob {
                let f = |x: f32| cx + (x - cx) * sx + tx;
                r = Rect::from_x_y_ranges(f(r.left())..=f(r.right()), r.y_range());
            }
            let uvr = Rect::from_min_max(
                pos2(
                    uv.min[0] as f32 / atlas[0] as f32,
                    uv.min[1] as f32 / atlas[1] as f32,
                ),
                pos2(
                    uv.max[0] as f32 / atlas[0] as f32,
                    uv.max[1] as f32 / atlas[1] as f32,
                ),
            );
            out.push(GlyphQuad {
                rect: r,
                uv: uvr,
                letter: idx,
                letters: n,
            });
        }
    }
    out
}

fn push_quad(
    mesh: &mut Mesh,
    r: Rect,
    uv: Rect,
    color: Color32,
    alpha: &dyn Fn(f32) -> f32,
    cuts: &[f32],
) {
    let mut xs = vec![r.left()];
    xs.extend(
        cuts.iter()
            .copied()
            .filter(|&c| c > r.left() && c < r.right()),
    );
    xs.push(r.right());
    for s in xs.windows(2) {
        let (x0, x1) = (s[0], s[1]);
        if x1 - x0 <= 0.0 {
            continue;
        }
        let (a0, a1) = (alpha(x0), alpha(x1));
        if a0 <= 0.0 && a1 <= 0.0 {
            continue;
        }
        let u = |x: f32| uv.left() + (x - r.left()) / r.width().max(1e-6) * uv.width();
        let base = mesh.vertices.len() as u32;
        mesh.vertices.push(Vertex {
            pos: pos2(x0, r.top()),
            uv: pos2(u(x0), uv.top()),
            color: with_alpha(color, a0),
        });
        mesh.vertices.push(Vertex {
            pos: pos2(x1, r.top()),
            uv: pos2(u(x1), uv.top()),
            color: with_alpha(color, a1),
        });
        mesh.vertices.push(Vertex {
            pos: pos2(x1, r.bottom()),
            uv: pos2(u(x1), uv.bottom()),
            color: with_alpha(color, a1),
        });
        mesh.vertices.push(Vertex {
            pos: pos2(x0, r.bottom()),
            uv: pos2(u(x0), uv.bottom()),
            color: with_alpha(color, a0),
        });
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

fn lit_gradient(
    q: &Rect,
    letter: usize,
    letters: usize,
    word: Rect,
    look: &WordLook,
    by_letter: bool,
    rtl: bool,
) -> (Box<dyn Fn(f32) -> f32>, Vec<f32>) {
    let (s, e) = (look.start, look.end);
    if rtl && !by_letter {
        let xs = word.right() - word.width() * s;
        let xe = word.right() - word.width() * e - 1.0;
        let f = move |x: f32| {
            if x >= xs {
                1.0
            } else if x <= xe {
                0.0
            } else {
                1.0 - (xs - x) / (xs - xe)
            }
        };
        return (Box::new(f), vec![xe, xs]);
    }
    if by_letter {
        let n = letters.max(1) as f32;
        let (l, w) = (q.left(), q.width().max(1e-6));
        let i = letter as f32;
        let x_at = |v: f32| l + (v * n - i) * w;
        let (xs, xe) = (x_at(s), x_at(e) + 1.0);
        let f = move |x: f32| {
            if x <= xs {
                1.0
            } else if x >= xe {
                0.0
            } else {
                1.0 - (x - xs) / (xe - xs)
            }
        };
        (Box::new(f), vec![xs, xe])
    } else {
        let xs = word.left() + word.width() * s;
        let xe = word.left() + word.width() * e + 1.0;
        let f = move |x: f32| {
            if x <= xs {
                1.0
            } else if x >= xe {
                0.0
            } else {
                1.0 - (x - xs) / (xe - xs)
            }
        };
        (Box::new(f), vec![xs, xe])
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_words(
    painter: &egui::Painter,
    ctx: &egui::Context,
    cfg: &Cfg,
    words: &[Word],
    groups: &[Group],
    xf: &Xf,
    lit: &LitState,
    dim: f32,
    opacity: f32,
    atlas: [usize; 2],
    glow: &mut Vec<GlowJob>,
    key: (u64, usize, u32),
) {
    let no_cut: [f32; 0] = [];
    let mut base = Mesh::with_texture(TextureId::default());
    let mut per_word = Vec::with_capacity(words.len());
    for w in words {
        let gr = &groups[w.group];
        let wob = if gr.wobbles && lit.live && lit.exit.is_none() {
            let first = &words[gr.first];
            let (tx, sx) = wobble(lit.t - first.start);
            let ws = &words[gr.words.clone()];
            let l = ws.iter().map(|w| w.pos.x).fold(f32::INFINITY, f32::min);
            let r = ws
                .iter()
                .map(|w| w.pos.x + w.w)
                .fold(f32::NEG_INFINITY, f32::max);
            ((sx - 1.0).abs() > 1e-4 || tx.abs() > 1e-4).then_some((
                (l + r) * 0.5,
                tx * first.font.size,
                sx,
            ))
        } else {
            None
        };
        let quads = word_glyphs(ctx, w, lit, wob, atlas);
        let dim_c = if w.bg { dim * BG_ALPHA } else { dim } * opacity;
        for q in &quads {
            push_quad(
                &mut base,
                xf.rect(q.rect),
                q.uv,
                with_alpha(Color32::WHITE, dim_c),
                &|_| 1.0,
                &no_cut,
            );
        }
        per_word.push((quads, wob));
    }
    painter.add(egui::Shape::mesh(base));

    for (wi, (w, (quads, wob))) in words.iter().zip(per_word).enumerate() {
        let look = word_look(w, lit, cfg);
        if look.opacity <= 0.0 || look.end <= 0.0 {
            continue;
        }
        let word_box = {
            let (cx, tx, sx) = wob.unwrap_or((0.0, 0.0, 1.0));
            let f = |x: f32| cx + (x - cx) * sx + tx;
            xf.rect(Rect::from_min_size(
                pos2(f(w.pos.x), w.pos.y),
                vec2(w.w * sx, w.h),
            ))
        };
        let mut m = Mesh::with_texture(TextureId::default());
        let color = with_alpha(Color32::WHITE, look.opacity * opacity);
        let mut screen_quads = Vec::with_capacity(quads.len());
        for q in &quads {
            let r = xf.rect(q.rect);
            let (alpha, cuts) =
                lit_gradient(&r, q.letter, q.letters, word_box, &look, w.letters, w.rtl);
            push_quad(&mut m, r, q.uv, color, alpha.as_ref(), &cuts);
            screen_quads.push((r, q.uv, q.letter, q.letters, 1.0));
        }
        if look.glow > 0.05 && look.glow_alpha >= GLOW_INVISIBLE {
            glow.push(GlowJob {
                key: (key.0, key.1, key.2, wi as u32),
                quads: screen_quads,
                word: word_box,
                by_letter: w.letters,
                rtl: w.rtl,
                radius: ((look.glow * xf.scale * 4.0).round() / 4.0).max(0.25),
                color: with_alpha(Color32::WHITE, look.glow_alpha * look.opacity * opacity),
                look,
                layer: painter.add(egui::Shape::Noop),
            });
        }
        if !m.is_empty() {
            painter.add(egui::Shape::mesh(m));
        }
    }
}

// ------------------------------------------------------------------ instrumental dots

#[allow(clippy::too_many_arguments)]
fn paint_instrumental_note(
    painter: &egui::Painter,
    glow: &mut Glow,
    ctx: &egui::Context,
    cfg: &Cfg,
    b: &Block,
    xf: &Xf,
    t: f64,
    now: f64,
    st: LineState,
    dim: f32,
    content_w: f32,
) -> bool {
    let em = cfg.size * 1.1;
    let ix = match b.align {
        Align::Min => em * 0.5,
        Align::Max => content_w - em,
        Align::Center => content_w * 0.5,
    };
    let at = pos2(ix, cfg.padding + cfg.line_h() * 0.5);
    let e = t - b.start;
    let d = b.dur.max(0.001);
    let p = (e / d).clamp(0.0, 1.0) as f32;
    let mut fill_a = if st.selected && e >= 0.0 {
        EASE.at((e / 0.15).clamp(0.0, 1.0) as f32)
    } else {
        0.0
    };
    if let Some(x) = st.exit {
        fill_a = 1.0 - EASE.at(((now - x) / FADE_OUT).clamp(0.0, 1.0) as f32);
    }

    let c = xf.point(at);
    let breathe = if st.selected && e >= 0.0 {
        1.0 + 0.06 * (now as f32 * std::f32::consts::TAU / 1.8).sin()
    } else {
        1.0
    };
    let side = em * 1.65 * breathe;
    let r = Rect::from_center_size(c, Vec2::splat(side));
    painter.circle_filled(c, side * 0.5, with_alpha(Color32::WHITE, 0.06));
    painter.circle_stroke(
        c,
        side * 0.5,
        Stroke::new(1.0, with_alpha(Color32::WHITE, 0.14)),
    );

    let g = ctx.fonts_mut(|fv| {
        fv.layout_no_wrap(
            "\u{266b}".into(),
            theme::bold(em * 0.9 * breathe),
            with_alpha(Color32::WHITE, dim),
        )
    });
    let g_pos = r.center() - g.size() * 0.5;
    painter.galley(g_pos, g.clone(), with_alpha(Color32::WHITE, dim));

    if fill_a > 0.01 {
        let fill_top = r.bottom() - r.height() * p;
        let clip = Rect::from_min_max(pos2(r.left(), fill_top), r.max);
        let _ = glow;
        painter
            .with_clip_rect(clip.intersect(painter.clip_rect()))
            .galley_with_override_text_color(g_pos, g, with_alpha(Color32::WHITE, fill_a));
    }
    (st.selected && e >= 0.0 && e <= d) || st.exit.is_some()
}

// ------------------------------------------------------------------ Gaussian word glow

struct GlowJob {
    key: (u64, usize, u32, u32),
    quads: Vec<(Rect, Rect, usize, usize, f32)>,
    word: Rect,
    by_letter: bool,
    rtl: bool,
    radius: f32,
    color: Color32,
    look: WordLook,
    layer: ShapeIdx,
}

struct Slot {
    tex: TextureHandle,
    size: [usize; 2],
    used: [usize; 2],
    hash: u64,
    source: u64,
}

impl Slot {
    fn uv(&self) -> Rect {
        Rect::from_min_max(
            pos2(0.0, 0.0),
            pos2(
                self.used[0] as f32 / self.size[0] as f32,
                self.used[1] as f32 / self.size[1] as f32,
            ),
        )
    }
}

struct Coverage {
    size: [usize; 2],
    alpha: Vec<u8>,
}

#[derive(Default)]
struct Glow {
    atlas: Option<Arc<Coverage>>,
    textures: HashMap<(u64, usize, u32, u32), (Slot, f64)>,
    spare: Vec<Slot>,
    scratch: Vec<f32>,
}

impl Glow {
    fn atlas(&mut self, ctx: &egui::Context, size: [usize; 2], need: &[Rect]) -> Arc<Coverage> {
        let stale = match &self.atlas {
            None => true,
            Some(a) => a.size != size || need.iter().any(|uv| glyph_blank(a, *uv)),
        };
        if stale {
            let img = ctx.fonts(|f| f.image());
            self.atlas = Some(Arc::new(Coverage {
                size: img.size,
                alpha: img.pixels.iter().map(|p| p.a()).collect(),
            }));
        }
        self.atlas.clone().unwrap()
    }

    fn upload(
        &mut self,
        ctx: &egui::Context,
        old: Option<Slot>,
        img: ColorImage,
        name: &str,
    ) -> Slot {
        let used = img.size;
        let image_hash = hash_val((used, &img.pixels));
        if let Some(s) = &old
            && s.used == used
            && s.hash == image_hash
        {
            return old.unwrap();
        }
        let (w, h) = (used[0] + 1, used[1] + 1);
        let bucket = [w.next_multiple_of(SLOT_STEP), h.next_multiple_of(SLOT_STEP)];
        let fits = |s: &Slot| {
            s.size[0] >= w && s.size[1] >= h && s.size[0] * s.size[1] <= 2 * bucket[0] * bucket[1]
        };
        let slot = match old {
            Some(s) if fits(&s) => Some(s),
            Some(s) => {
                self.recycle(s);
                None
            }
            None => None,
        };
        let slot = slot.or_else(|| {
            self.spare
                .iter()
                .position(fits)
                .map(|k| self.spare.swap_remove(k))
        });
        let size = slot.as_ref().map_or(bucket, |s| s.size);
        let (pw, ph) = if slot.is_some() {
            (w, h)
        } else {
            (size[0], size[1])
        };
        let mut pixels = vec![Color32::TRANSPARENT; pw * ph];
        for (y, row) in img.pixels.chunks_exact(used[0]).enumerate() {
            pixels[y * pw..y * pw + used[0]].copy_from_slice(row);
        }
        let img = ColorImage {
            size: [pw, ph],
            source_size: vec2(pw as f32, ph as f32),
            pixels,
        };
        match slot {
            Some(mut s) => {
                s.tex.set_partial([0, 0], img, TextureOptions::LINEAR);
                s.used = used;
                s.hash = image_hash;
                s
            }
            None => Slot {
                tex: ctx.load_texture(name, img, TextureOptions::LINEAR),
                size,
                used,
                hash: image_hash,
                source: 0,
            },
        }
    }

    fn recycle(&mut self, s: Slot) {
        if self.spare.len() >= SPARE_SLOTS {
            self.spare.remove(0);
        }
        self.spare.push(s);
    }

    fn finish(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        jobs: Vec<GlowJob>,
        atlas_size: [usize; 2],
        ppp: f32,
    ) {
        let now = ctx.input(|i| i.time);
        if !jobs.is_empty() {
            let uvs: Vec<Rect> = jobs
                .iter()
                .flat_map(|j| j.quads.iter().map(|q| q.1))
                .collect();
            let atlas = self.atlas(ctx, atlas_size, &uvs);
            for j in jobs {
                let bounds = j.quads.iter().fold(Rect::NOTHING, |a, q| a.union(q.0));
                let source = glow_source(&j, bounds, ppp);
                let (slot, rect) = match self.textures.remove(&j.key) {
                    Some((s, _)) if s.source == source => {
                        let pad = ((j.radius * 0.5 * ppp).max(0.3) * 3.0).ceil() + 2.0;
                        let rect = Rect::from_min_size(
                            bounds.min - Vec2::splat(pad / ppp),
                            vec2(s.used[0] as f32, s.used[1] as f32) / ppp,
                        );
                        (s, rect)
                    }
                    old => {
                        let Some((img, rect)) = rasterize_glow(&atlas, &j, ppp, &mut self.scratch)
                        else {
                            if let Some(o) = old {
                                self.textures.insert(j.key, o);
                            }
                            continue;
                        };
                        let mut s = self.upload(ctx, old.map(|(s, _)| s), img, "lyric-glow");
                        s.source = source;
                        (s, rect)
                    }
                };
                let mut mesh = Mesh::with_texture(slot.tex.id());
                mesh.add_rect_with_uv(rect, slot.uv(), j.color);
                self.textures.insert(j.key, (slot, now));
                painter.set(j.layer, egui::Shape::mesh(mesh));
            }
        }
        let gone: Vec<Slot> = self
            .textures
            .extract_if(|_, (_, used)| now - *used >= 1.0)
            .map(|(_, (s, _))| s)
            .collect();
        for s in gone {
            self.recycle(s);
        }
    }
}

fn glyph_blank(a: &Coverage, uv: Rect) -> bool {
    let (w, h) = (a.size[0] as f32, a.size[1] as f32);
    let (x0, y0, x1, y1) = (
        (uv.left() * w) as usize,
        (uv.top() * h) as usize,
        (uv.right() * w) as usize,
        (uv.bottom() * h) as usize,
    );
    if x1 <= x0 || y1 <= y0 || x1 > a.size[0] || y1 > a.size[1] {
        return true;
    }
    for y in y0..y1 {
        for x in x0..x1 {
            if a.alpha[y * a.size[0] + x] > 0 {
                return false;
            }
        }
    }
    true
}

fn glow_source(j: &GlowJob, bounds: Rect, ppp: f32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let step = |v: f32| (v * 4.0).round() as i32;
    for r in j.quads.iter().map(|q| q.0).chain(std::iter::once(j.word)) {
        for v in [
            r.left() - bounds.left(),
            r.top() - bounds.top(),
            r.width(),
            r.height(),
        ] {
            step(v).hash(&mut h);
        }
    }
    step(j.look.start * 16.0).hash(&mut h);
    step(j.look.end * 16.0).hash(&mut h);
    step(j.radius * 4.0).hash(&mut h);
    ppp.to_bits().hash(&mut h);
    j.by_letter.hash(&mut h);
    j.rtl.hash(&mut h);
    h.finish()
}

fn rasterize_glow(
    atlas: &Coverage,
    j: &GlowJob,
    ppp: f32,
    scratch: &mut Vec<f32>,
) -> Option<(ColorImage, Rect)> {
    let sigma = (j.radius * 0.5 * ppp).max(0.3);
    let pad = (sigma * 3.0).ceil() + 2.0;
    let bounds = j.quads.iter().fold(Rect::NOTHING, |a, q| a.union(q.0));
    if !bounds.is_positive() {
        return None;
    }
    let origin = bounds.min - Vec2::splat(pad / ppp);
    let w = (bounds.width() * ppp + pad * 2.0).ceil() as usize;
    let h = (bounds.height() * ppp + pad * 2.0).ceil() as usize;
    if w == 0 || h == 0 || w * h > 4_000_000 {
        return None;
    }
    scratch.clear();
    scratch.resize(w * h, 0.0);
    let (aw, ah) = (atlas.size[0] as f32, atlas.size[1] as f32);
    for &(r, uv, letter, letters, weight) in &j.quads {
        let (alpha, _) = lit_gradient(&r, letter, letters, j.word, &j.look, j.by_letter, j.rtl);
        let tx0 = (uv.left() * aw).round() as isize;
        let ty0 = (uv.top() * ah).round() as isize;
        let tw = ((uv.right() - uv.left()) * aw).round() as isize;
        let th = ((uv.bottom() - uv.top()) * ah).round() as isize;
        if tw <= 0 || th <= 0 {
            continue;
        }
        let dx0 = (r.left() - origin.x) * ppp;
        let dy0 = (r.top() - origin.y) * ppp;
        let dw = r.width() * ppp;
        let dh = r.height() * ppp;
        let (ix0, iy0) = (dx0.floor().max(0.0) as usize, dy0.floor().max(0.0) as usize);
        let (ix1, iy1) = (
            ((dx0 + dw).ceil() as usize).min(w),
            ((dy0 + dh).ceil() as usize).min(h),
        );
        let texel = |x: isize, y: isize| -> f32 {
            if x < 0 || y < 0 || x >= tw || y >= th {
                return 0.0;
            }
            atlas
                .alpha
                .get((ty0 + y) as usize * atlas.size[0] + (tx0 + x) as usize)
                .map_or(0.0, |&p| p as f32 / 255.0)
        };
        for y in iy0..iy1 {
            let fy = (y as f32 + 0.5 - dy0) / dh * th as f32 - 0.5;
            let (sy, ky) = (fy.floor() as isize, fy - fy.floor());
            for x in ix0..ix1 {
                let fx = (x as f32 + 0.5 - dx0) / dw * tw as f32 - 0.5;
                let (sx, kx) = (fx.floor() as isize, fx - fx.floor());
                let top = texel(sx, sy) * (1.0 - kx) + texel(sx + 1, sy) * kx;
                let bottom = texel(sx, sy + 1) * (1.0 - kx) + texel(sx + 1, sy + 1) * kx;
                let cov = top * (1.0 - ky) + bottom * ky;
                if cov <= 0.0 {
                    continue;
                }
                let screen_x = origin.x + (x as f32 + 0.5) / ppp;
                let a = cov * alpha(screen_x) * weight;
                let d = &mut scratch[y * w + x];
                *d = (*d + a - *d * a).min(1.0);
            }
        }
    }
    gaussian(scratch, w, h, sigma);
    let pixels = scratch
        .iter()
        .map(|v| {
            let a = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            Color32::from_rgba_premultiplied(a, a, a, a)
        })
        .collect();
    let img = ColorImage {
        size: [w, h],
        source_size: vec2(w as f32, h as f32),
        pixels,
    };
    Some((
        img,
        Rect::from_min_size(origin, vec2(w as f32, h as f32) / ppp),
    ))
}

fn gaussian(buf: &mut [f32], w: usize, h: usize, sigma: f32) {
    let r = (sigma * 3.0).ceil().min(48.0) as isize;
    if r == 0 || sigma < 0.1 {
        return;
    }
    let mut k = Vec::with_capacity((r * 2 + 1) as usize);
    let mut sum = 0.0f32;
    for i in -r..=r {
        let v = (-((i * i) as f32) / (2.0 * sigma * sigma)).exp();
        k.push(v);
        sum += v;
    }
    for v in &mut k {
        *v /= sum;
    }
    let mut tmp = vec![0.0f32; w * h];
    convolve(buf, &mut tmp, w, h, &k, true);
    convolve(&tmp, buf, w, h, &k, false);
}

fn convolve(src: &[f32], dst: &mut [f32], w: usize, h: usize, k: &[f32], horizontal: bool) {
    let r = (k.len() / 2) as isize;
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (ki, &kv) in k.iter().enumerate() {
                let d = ki as isize - r;
                let (sx, sy) = if horizontal {
                    (x as isize + d, y as isize)
                } else {
                    (x as isize, y as isize + d)
                };
                if sx >= 0 && sx < w as isize && sy >= 0 && sy < h as isize {
                    acc += src[sy as usize * w + sx as usize] * kv;
                }
            }
            dst[y * w + x] = acc;
        }
    }
}
