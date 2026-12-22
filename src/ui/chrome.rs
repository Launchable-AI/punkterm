//! The HUD: background, session rail, panel frame and header. Visual language:
//! chamfered geometry, hairlines, tracked mono meta-text, light that follows
//! session state. No post-processing — every pixel here is a crisp shape.

use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;

use super::{App, HostState, Layout, Rect, NO_CLIP};
use crate::anim::ease_out_cubic;
use crate::claude::Status;
use crate::gfx::{kind, Quad};
use crate::glyphs::{Font, TextLayout};
use crate::theme::{mix, with_alpha, Rgba};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Spinner frames a second: a working session redraws only this often, not
/// at the display's rate, since nothing else on screen moves for it.
const SPINNER_FPS: f32 = 12.0;
/// The same with punkterm in the background: still visibly turning.
const SPINNER_FPS_BACKGROUND: f32 = 4.0;
/// Frames a second for the overview's breathing outline on a blocked session.
const BREATHE_FPS: f32 = 30.0;
const SCRAMBLE: &[char] = &['<', '>', '/', '\\', '_', '-', '=', '+', '*', '#', '[', ']', '%', '0', '1', '?'];
const DECODE_SECS: f32 = 0.34;

/// Text that resolves left to right behind a short frontier of noise.
fn decode(text: &str, elapsed: f32) -> (String, bool) {
    let p = elapsed / DECODE_SECS;
    if p >= 1.0 {
        return (text.to_string(), false);
    }
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len() as f32;
    let resolved = (p * (n + 6.0)) as usize;
    let tick = (elapsed * 40.0) as usize;
    let out = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            if i < resolved.saturating_sub(6) || c == ' ' {
                c
            } else if i < resolved {
                SCRAMBLE[(i * 7 + tick * 13) % SCRAMBLE.len()]
            } else {
                ' '
            }
        })
        .collect();
    (out, true)
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Working => "RUN",
        Status::Blocked => "INPUT",
        Status::YourTurn => "READY",
        Status::Idle => "IDLE",
        Status::Shell => "SHELL",
    }
}

impl App {
    /// Build one frame. Returns the quads and whether an animation is still running.
    pub fn frame(&mut self) -> (Vec<Quad>, bool) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;
        self.dt = dt;
        self.rail_follow();
        self.image_atlas.begin_frame();
        self.sys.tick();
        if let Some((from, t0)) = &self.theme_from {
            let p = t0.elapsed().as_secs_f32() / 0.45;
            if p >= 1.0 {
                self.theme = self.theme_target.clone();
                self.theme_from = None;
            } else {
                self.theme = from.lerp(&self.theme_target, ease_out_cubic(p));
            }
        }
        if self.glyphs.run_cache_len() > 4096 {
            self.glyphs.clear_runs();
        }
        self.wake_at = None;
        let mut animating = false;
        let mut q = Vec::with_capacity(8192);
        let l = self.layout();

        self.background(&mut q, dt, &mut animating);
        self.rail(&mut q, &l, dt, &mut animating);
        self.panel(&mut q, &l);
        self.header(&mut q, &l);
        self.tasks_rail(&mut q, &l);
        self.timeline_rail(&mut q, &l);
        if self.ui.iter().any(|u| u.status == Status::Working) {
            let fps = if self.focused { SPINNER_FPS } else { SPINNER_FPS_BACKGROUND };
            self.wake_tick(fps);
        }

        // Terminal. Switching sessions wipes the new one in behind a hairline.
        let pad = self.px(14.0);
        let (x0, x1) = (l.term.x - pad, l.term.x + l.term.w + pad);
        if let Some(tr) = &self.transition {
            let p = (now - tr.started).as_secs_f32() / 0.26;
            if p >= 1.0 {
                self.transition = None;
            } else {
                animating = true;
                let e = ease_out_cubic(p);
                let (from, dir) = (tr.from, tr.dir);
                let wx = if dir > 0.0 { x0 + (x1 - x0) * e } else { x1 - (x1 - x0) * e };
                let (new_clip, old_clip) = if dir > 0.0 { ((x0, wx), (wx, x1)) } else { ((wx, x1), (x0, wx)) };
                if let Some(fi) = self.panes.iter().position(|p| p.id == from) {
                    self.draw_view(&mut q, fi, l.term, 1.0 - 0.6 * e, false, Some(old_clip));
                }
                self.draw_view(&mut q, self.active, l.term, 1.0, true, Some(new_clip));
                let t = self.theme.clone();
                let (ty, th) = (l.header.y + l.header.h + self.px(1.0), l.panel.y + l.panel.h - l.header.y - l.header.h - self.px(2.0));
                q.push(Quad {
                    rect: [wx - self.px(28.0), ty, self.px(56.0), th],
                    color: with_alpha(t.accent2, 0.22 * (1.0 - e)),
                    params: [kind::GLOW, 0.0, 0.0, 0.0],
                    clip: NO_CLIP,
                    ..Default::default()
                });
                self.rect(&mut q, Rect { x: wx.round(), y: ty, w: self.px(1.0).max(1.0), h: th }, with_alpha(t.accent2, 1.0 - e * 0.5), 0.0, NO_CLIP);
            }
        }
        if self.transition.is_none() && !self.panes.is_empty() {
            animating |= self.draw_view(&mut q, self.active, l.term, 1.0, true, None);
            self.scroll_badge(&mut q, &l);
        }
        animating |= self.theme_from.is_some();

        self.overview_layer(&mut q, dt, &mut animating);
        self.toast_layer(&mut q, &l, &mut animating);
        self.menu_layer(&mut q);
        self.usage_layer(&mut q, dt, &mut animating);
        self.bus_layer(&mut q, dt, &mut animating);
        self.resume_layer(&mut q);
        self.help_layer(&mut q, dt, &mut animating);
        self.prompt_layer(&mut q, dt, &mut animating);
        if let Some(t) = self.size_due() {
            self.wake_by(t);
        }
        (q, animating)
    }

    /// Wake for the next step of a motion that ticks `fps` times a second
    /// on the shared clock (so every spinner on screen turns together).
    fn wake_tick(&mut self, fps: f32) {
        let t = self.epoch.elapsed().as_secs_f32();
        let next = ((t * fps).floor() + 1.0) / fps;
        self.wake_by(self.epoch + Duration::from_secs_f32(next));
    }

    // ------------------------------------------------------------ primitives

    pub(super) fn rect(&self, q: &mut Vec<Quad>, r: Rect, c: Rgba, radius: f32, clip: [f32; 4]) {
        q.push(Quad { rect: [r.x, r.y, r.w, r.h], color: c, params: [kind::RECT, radius, 0.0, 0.0], clip, ..Default::default() });
    }

    /// A chamfered shape: `cuts` are the tl, tr, br, bl corner cuts in px.
    fn shape(&self, q: &mut Vec<Quad>, r: Rect, fill: Rgba, stroke: Option<Rgba>, cuts: [f32; 4]) {
        self.shape_w(q, r, fill, stroke, cuts, 1.0);
    }

    /// `shape` with a stroke `width` px wide.
    fn shape_w(&self, q: &mut Vec<Quad>, r: Rect, fill: Rgba, stroke: Option<Rgba>, cuts: [f32; 4], width: f32) {
        q.push(Quad {
            rect: [r.x, r.y, r.w, r.h],
            uv: cuts,
            color: fill,
            color2: stroke.unwrap_or([0.0; 4]),
            params: [kind::RECT, 0.0, if stroke.is_some() { self.px(width).max(1.0) } else { 0.0 }, 0.0],
            clip: NO_CLIP,
        });
    }

    fn text(&mut self, q: &mut Vec<Quad>, l: &TextLayout, x: f32, y: f32, c: Rgba, clip: [f32; 4]) {
        for g in &l.glyphs {
            let Some(a) = self.glyphs.atlas(g.key) else { continue };
            q.push(Quad {
                rect: [(x + g.x + a.left as f32).round(), (y + g.y - a.top as f32).round(), a.w as f32, a.h as f32],
                uv: [a.ax as f32, a.ay as f32, 0.0, 0.0],
                color: c,
                params: [if a.color { kind::COLOR_GLYPH } else { kind::GLYPH }, 0.0, 0.0, 0.0],
                clip,
                ..Default::default()
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn label(&mut self, q: &mut Vec<Quad>, s: &str, font: Font, size: f32, weight: u16, tracking: f32, x: f32, y: f32, c: Rgba) -> f32 {
        let l = self.glyphs.text(s, font, self.px(size), weight, self.px(tracking));
        self.text(q, &l, x, y, c, NO_CLIP);
        l.width
    }

    fn measure(&mut self, s: &str, font: Font, size: f32, weight: u16, tracking: f32) -> f32 {
        self.glyphs.text(s, font, self.px(size), weight, self.px(tracking)).width
    }

    /// Shorten `s` with an ellipsis until it fits `max_w` px.
    fn fit(&mut self, s: &str, font: Font, size: f32, weight: u16, max_w: f32) -> String {
        if self.measure(s, font, size, weight, 0.0) <= max_w {
            return s.to_string();
        }
        let chars: Vec<char> = s.chars().collect();
        let (mut lo, mut hi) = (0, chars.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let cand: String = chars[..mid].iter().collect::<String>().trim_end().to_string() + "…";
            if self.measure(&cand, font, size, weight, 0.0) <= max_w { lo = mid } else { hi = mid - 1 }
        }
        chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
    }

    /// Meta-text: segments joined by an accent `//`.
    fn meta(&mut self, q: &mut Vec<Quad>, parts: &[&str], x: f32, y: f32, col: Rgba) -> f32 {
        // Fades with the text it separates.
        let sep = with_alpha(self.theme.accent, 0.8 * col[3]);
        let mut cx = x;
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                cx += self.px(7.0);
                cx += self.label(q, "//", Font::Mono, 9.5, 600, 0.0, cx, y, sep);
                cx += self.px(7.0);
            }
            cx += self.label(q, p, Font::Mono, 9.5, 500, 1.2, cx, y, col);
        }
        cx - x
    }

    /// A slanted status chip, right-aligned at `rx`. Returns its width.
    fn chip(&mut self, q: &mut Vec<Quad>, word: &str, col: Rgba, rx: f32, cy: f32, solid: bool) -> f32 {
        let k = self.glyphs.text(word, Font::Ui, self.px(8.5), 800, self.px(1.4));
        let h = self.px(16.0);
        let w = k.width + self.px(16.0);
        let cut = (h * 0.45).round();
        let r = Rect { x: rx - w, y: (cy - h / 2.0).round(), w, h };
        if solid {
            self.shape(q, r, col, None, [cut, 0.0, cut, 0.0]);
        } else {
            self.shape(q, r, with_alpha(col, 0.13), Some(with_alpha(col, 0.65)), [cut, 0.0, cut, 0.0]);
        }
        let tc = if solid { with_alpha(self.theme.bg, col[3]) } else { col };
        self.text(q, &k, r.x + self.px(8.0), cy - k.height / 2.0, tc, NO_CLIP);
        w
    }

    /// Pane `i`, or, when its tmux window is split, every pane of that
    /// window in its place: the others dimmed, hairlines in the gaps tmux
    /// leaves between them.
    fn draw_view(&mut self, q: &mut Vec<Quad>, i: usize, term: Rect, alpha: f32, primary: bool, clip_x: Option<(f32, f32)>) -> bool {
        let g = self.group(i);
        if g.len() < 2 {
            return self.draw_term(q, i, term, 0.0, alpha, primary, clip_x);
        }
        let t = self.theme.clone();
        let (cw, ch) = (self.glyphs.cell_w, self.glyphs.cell_h);
        let clip = clip_x.map_or([term.x - self.px(6.0), term.y, term.x + term.w + self.px(6.0), term.y + term.h], |(x0, x1)| [x0, term.y, x1, term.y + term.h]);
        let hair = self.px(1.0).max(1.0);
        let mut moving = false;
        for &j in &g {
            let a = self.pane_area(j, term);
            let focused = j == i;
            // Keep each pane inside its own cells, so wide neighbours don't bleed.
            let own = (a.x.max(clip[0]), (a.x + a.w + cw * 0.5).min(clip[2]));
            moving |= self.draw_term(q, j, a, 0.0, if focused { alpha } else { alpha * 0.55 }, primary && focused, Some(own));
            if a.x + a.w + cw < term.x + term.w {
                self.rect(q, Rect { x: (a.x + a.w + cw / 2.0).round(), y: a.y, w: hair, h: a.h }, t.border, 0.0, clip);
            }
            if a.y + a.h + ch < term.y + term.h {
                self.rect(q, Rect { x: a.x, y: (a.y + a.h + ch / 2.0).round(), w: a.w, h: hair }, t.border, 0.0, clip);
            }
        }
        moving
    }

    /// tmux's copy-mode position, `[lines up/history]`, top-right of the
    /// terminal while it is scrolled back.
    fn scroll_badge(&mut self, q: &mut Vec<Quad>, l: &Layout) {
        let Some(p) = self.panes.get(self.active) else { return };
        let (up, total) = {
            let term = p.term.lock();
            (term.grid().display_offset(), term.grid().history_size())
        };
        if up == 0 {
            return;
        }
        let t = self.theme.clone();
        let k = self.glyphs.text(&format!("[{up}/{total}]"), Font::Mono, self.px(11.0), 700, 0.0);
        let (px, py) = (self.px(7.0), self.px(3.0));
        let a = self.pane_area(self.active, l.term);
        let r = Rect { x: a.x + a.w - k.width - 2.0 * px, y: a.y, w: k.width + 2.0 * px, h: k.height + 2.0 * py };
        self.shape(q, r, t.accent, None, [0.0, 0.0, 0.0, (r.h * 0.45).round()]);
        self.text(q, &k, r.x + px, r.y + py, t.bg, NO_CLIP);
    }

    /// Segmented meter, slanted segments; colour climbs with the value.
    fn meter(&mut self, q: &mut Vec<Quad>, x: f32, y: f32, w: f32, v: f32) {
        let t = self.theme.clone();
        let gap = self.px(2.0);
        // Up to 24 segments, fewer when narrow (each at least 4 px wide).
        let n = (((w + gap) / (self.px(4.0) + gap)) as usize).clamp(4, 24);
        let sw = ((w - gap * (n - 1) as f32) / n as f32).floor();
        let h = self.px(6.0);
        let lit = (v.clamp(0.0, 1.0) * n as f32).round() as usize;
        let col = if v > 0.9 { t.accent } else if v > 0.7 { t.warning } else { t.accent2 };
        for i in 0..n {
            let c = if i < lit { col } else { with_alpha(t.border, 0.8) };
            let r = Rect { x: x + i as f32 * (sw + gap), y, w: sw, h };
            self.shape(q, r, c, None, [0.0, (sw * 0.5).floor(), 0.0, (sw * 0.5).floor()]);
        }
    }

    // ------------------------------------------------------------ regions

    fn background(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);

        // Ambient light follows the most urgent state across all sessions.
        let has = |s: Status| self.ui.iter().any(|u| u.status == s);
        let target = if has(Status::Blocked) {
            with_alpha(t.alert, 0.20)
        } else if has(Status::Working) {
            with_alpha(t.busy, 0.13)
        } else if has(Status::YourTurn) {
            with_alpha(t.ready, 0.09)
        } else {
            with_alpha(t.ansi[5], 0.07)
        };
        let k = 1.0 - (-dt * 2.2).exp();
        let prev = self.ambient;
        self.ambient = mix(self.ambient, target, k);
        if prev.iter().zip(target.iter()).any(|(a, b)| (a - b).abs() > 0.002) {
            *animating = true;
        }

        q.push(Quad {
            rect: [-0.55 * w, 0.25 * h, 1.3 * w, 1.5 * h],
            color: self.ambient,
            params: [kind::GLOW, 0.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
        q.push(Quad {
            rect: [0.55 * w, -0.6 * h, 0.9 * w, 1.2 * h],
            color: with_alpha(t.ansi[5], 0.06),
            params: [kind::GLOW, 0.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
        q.push(Quad {
            rect: [0.0, 0.0, w, h],
            color: with_alpha(t.muted, 0.16),
            params: [kind::DOTS, self.px(24.0), self.px(1.5), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
    }

    fn panel(&mut self, q: &mut Vec<Quad>, l: &Layout) {
        let t = self.theme.clone();
        let r = l.panel;
        let c = self.px(18.0);
        let cuts = [0.0, c, 0.0, c];
        q.push(Quad {
            rect: [r.x, r.y + self.px(8.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.55],
            params: [kind::SHADOW, 0.0, 0.0, self.px(18.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, self.opacity), Some(t.border), cuts);
        if self.focused {
            q.push(Quad {
                rect: [r.x, r.y, r.w, r.h],
                uv: cuts,
                color: with_alpha(t.accent, 0.85),
                color2: with_alpha(t.accent2, 0.85),
                params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0],
                clip: NO_CLIP,
                ..Default::default()
            });
            // Registration brackets on the square corners.
            let (a, b, o) = (self.px(14.0), self.px(2.0), self.px(5.0));
            self.rect(q, Rect { x: r.x - o, y: r.y - o, w: a, h: b }, t.accent, 0.0, NO_CLIP);
            self.rect(q, Rect { x: r.x - o, y: r.y - o, w: b, h: a }, t.accent, 0.0, NO_CLIP);
            let (rx, ry) = (r.x + r.w + o, r.y + r.h + o);
            self.rect(q, Rect { x: rx - a, y: ry - b, w: a, h: b }, t.accent2, 0.0, NO_CLIP);
            self.rect(q, Rect { x: rx - b, y: ry - a, w: b, h: a }, t.accent2, 0.0, NO_CLIP);
        }
    }

    fn header(&mut self, q: &mut Vec<Quad>, l: &Layout) {
        let t = self.theme.clone();
        let h = l.header;
        self.upload_btn = None;
        self.reflow_btn = None;
        let Some(p) = self.panes.get(self.active) else { return };
        let status = self.ui[self.active].status;
        let title = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
        let dims = format!("{}×{}", p.size.cols, p.size.lines);
        let prog = p.subtitle.to_uppercase();
        let host = p.host;
        let host_name = self.hosts.get(host).map(|h| h.name.to_uppercase()).unwrap_or_default();
        let host_col = self.host_color(host);
        let idx = format!("{:02}", self.active + 1);
        // The model of Claude's latest reply, from the session's transcript.
        let model = if status == Status::Shell {
            String::new()
        } else {
            self.active_timeline().filter(|t| !t.model.is_empty()).map_or(String::new(), |t| crate::timeline::model_label(&t.model))
        };

        // Index tab, flush in the square corner, filled with the session's state.
        let tab_w = self.px(54.0);
        let tab_fill = match status {
            Status::Shell | Status::Idle => t.surface_alt,
            s => self.status_color(s),
        };
        let tab_fg = if matches!(status, Status::Shell | Status::Idle) { t.fg } else { t.bg };
        self.shape(q, Rect { x: h.x, y: h.y, w: tab_w, h: h.h }, tab_fill, None, [0.0, 0.0, self.px(14.0), 0.0]);
        let il = self.glyphs.text(&idx, Font::Mono, self.px(15.0), 800, 0.0);
        self.text(q, &il, h.x + (tab_w - self.px(8.0) - il.width) / 2.0, h.y + (h.h - il.height) / 2.0, tab_fg, NO_CLIP);

        let x = h.x + tab_w + self.px(16.0);
        let right_reserve = self.px(300.0);
        let title = self.fit(&title, Font::Ui, 14.0, 650, h.w - tab_w - right_reserve);
        let tl = self.glyphs.text(&title, Font::Ui, self.px(14.0), 650, 0.0);
        let clip = [x, h.y, h.x + h.w - right_reserve, h.y + h.h];
        self.text(q, &tl, x, h.y + self.px(7.0), t.fg, clip);
        let mut parts: Vec<&str> = vec![&host_name, &prog];
        if !model.is_empty() {
            parts.push(&model);
        }
        parts.push(&dims);
        self.meta(q, &parts, x, h.y + self.px(28.0), t.muted);

        // Right: state chip, then host chip.
        let cy = h.y + h.h / 2.0;
        let mut rx = h.x + h.w - self.px(40.0);
        rx -= self.chip(q, &host_name, host_col, rx, cy, false) + self.px(8.0);
        // UPLOAD: pick files to send into this session (drop works too).
        let w = self.chip(q, "UPLOAD", t.accent, rx, cy, false);
        let bh = self.px(16.0);
        self.upload_btn = Some(Rect { x: rx - w, y: (cy - bh / 2.0).round(), w, h: bh });
        rx -= w + self.px(8.0);
        // REFLOW: restart this Claude on its session, reprinted at this width.
        if self.can_reflow(self.active) {
            let w = self.chip(q, "REFLOW", t.accent, rx, cy, false);
            self.reflow_btn = Some(Rect { x: rx - w, y: (cy - bh / 2.0).round(), w, h: bh });
            rx -= w + self.px(8.0);
        }
        if self.leader.is_some_and(|t| t.elapsed().as_secs() < 3) {
            rx -= self.chip(q, "LEADER", t.accent, rx, cy, true) + self.px(8.0);
        }
        if status != Status::Shell {
            let col = self.status_color(status);
            let w = self.chip(q, status_word(status), col, rx, cy, true);
            if status == Status::Working {
                let time = self.epoch.elapsed().as_secs_f32();
                let f = SPINNER[((time * 12.0) as usize) % SPINNER.len()];
                let k = self.glyphs.text(f, Font::Mono, self.px(14.0), 400, 0.0);
                self.text(q, &k, rx - w - self.px(6.0) - k.width, cy - k.height / 2.0, col, NO_CLIP);
            }
        }

        // Base hairline.
        let by = h.y + h.h;
        self.rect(q, Rect { x: h.x, y: by, w: h.w - self.px(18.0), h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
    }

    fn rail(&mut self, q: &mut Vec<Quad>, l: &Layout, dt: f32, animating: &mut bool) {
        let t = self.theme.clone();
        let r = l.rail;
        let c = self.px(18.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad {
            rect: [r.x, r.y + self.px(8.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.45],
            params: [kind::SHADOW, 0.0, 0.0, self.px(16.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.78 * self.opacity), Some(t.border), cuts);
        let x = r.x + self.px(20.0);
        let right = r.x + r.w - self.px(18.0);

        // Wordmark.
        let pw = self.label(q, "PUNK", Font::Ui, 14.0, 800, 3.4, x, r.y + self.px(16.0), t.accent);
        self.label(q, "TERM", Font::Ui, 14.0, 800, 3.4, x + pw + self.px(3.4), r.y + self.px(16.0), t.fg);

        // Status tally, right-aligned.
        let mut rx = right;
        for st in [Status::Working, Status::YourTurn, Status::Blocked] {
            let k = self.ui.iter().filter(|u| u.status == st).count();
            if k == 0 {
                continue;
            }
            let s = format!("{k}");
            rx -= self.measure(&s, Font::Mono, 12.0, 700, 0.0);
            let col = self.status_color(st);
            self.label(q, &s, Font::Mono, 12.0, 700, 0.0, rx, r.y + self.px(17.0), col);
            let d = self.px(6.0);
            rx -= d + self.px(5.0);
            self.shape(q, Rect { x: rx, y: r.y + self.px(24.0) - d / 2.0, w: d, h: d }, col, None, [d / 2.0, 0.0, d / 2.0, 0.0]);
            rx -= self.px(12.0);
        }

        // System line + clock.
        let my = r.y + self.px(40.0);
        self.meta(q, &["SYS", "ONLINE"], x, my, t.muted);
        let clock = self.sys.clock();
        let cw = self.measure(&clock, Font::Mono, 10.0, 500, 0.8);
        self.label(q, &clock, Font::Mono, 10.0, 500, 0.8, right - cw, my, mix(t.fg, t.muted, 0.4));
        let hy = r.y + self.px(62.0);
        self.rect(q, Rect { x, y: hy, w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
        q.push(Quad {
            rect: [x, hy - self.px(0.5), self.px(44.0), self.px(2.0)],
            color: t.accent,
            color2: t.accent2,
            params: [kind::GRADIENT, 0.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });

        // Host sections.
        let n = self.panes.len();
        for &(h, sy) in &l.sections {
            let hcol = self.host_color(h);
            let num = format!("{:02}", h + 1);
            let name = self.hosts[h].name.to_uppercase();
            let k = self.panes.iter().filter(|p| p.host == h).count();
            let w1 = self.label(q, &num, Font::Mono, 9.5, 700, 0.0, x, sy, hcol);
            let hx = x + w1 + self.px(8.0);
            let hw = self.label(q, &name, Font::Ui, 10.0, 700, 2.4, hx, sy, t.fg);
            // "+": a new shell on this host.
            let a = l.adds[h];
            let cut = self.px(5.0);
            self.shape(q, a, with_alpha(hcol, 0.13), Some(with_alpha(hcol, 0.65)), [cut, 0.0, cut, 0.0]);
            let arm = self.px(4.0);
            let th = self.px(1.5).max(1.0);
            let (cx, cy) = ((a.x + a.w / 2.0).round(), (a.y + a.h / 2.0).round());
            self.rect(q, Rect { x: cx - arm, y: cy - th / 2.0, w: 2.0 * arm, h: th }, hcol, 0.0, NO_CLIP);
            self.rect(q, Rect { x: cx - th / 2.0, y: cy - arm, w: th, h: 2.0 * arm }, hcol, 0.0, NO_CLIP);
            // "↺": recent Claude sessions on this host, to resume one.
            let b = l.resumes[h];
            self.shape(q, b, with_alpha(hcol, 0.13), Some(with_alpha(hcol, 0.65)), [cut, 0.0, cut, 0.0]);
            let gw = self.measure("↺", Font::Ui, 11.0, 700, 0.0);
            self.label(q, "↺", Font::Ui, 11.0, 700, 0.0, (b.x + (b.w - gw) / 2.0).round(), b.y + self.px(1.0), hcol);
            let count = format!("{k:02} SES");
            let cw = self.measure(&count, Font::Mono, 9.5, 500, 1.0);
            let count_r = b.x - self.px(8.0);
            self.label(q, &count, Font::Mono, 9.5, 500, 1.0, count_r - cw, sy, t.muted);
            let lx = hx + hw + self.px(10.0);
            let lw = count_r - cw - self.px(10.0) - lx;
            if lw > 0.0 {
                self.rect(q, Rect { x: lx, y: sy + self.px(7.0), w: lw, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
            }
            // A remote host with nothing to show says why.
            if h > 0 && k == 0 {
                let (msg, col) = match self.host_state.get(h).cloned().unwrap_or(HostState::Connecting) {
                    HostState::Connecting | HostState::Up => ("CONNECTING…".to_string(), t.busy),
                    HostState::Empty => ("NO TMUX SESSIONS // ⌃⇧T STARTS ONE".to_string(), t.muted),
                    HostState::Failed(e) => (format!("✕ {}", e.to_uppercase()), t.alert),
                    HostState::Off | HostState::Removed => ("DISCONNECTED // RIGHT-CLICK TO CONNECT".to_string(), t.muted),
                };
                let msg = self.fit(&msg, Font::Mono, 9.0, 600, right - hx);
                self.label(q, &msg, Font::Mono, 9.0, 600, 0.0, hx, sy + self.px(18.0), col);
            }
        }

        // More of the session list above or below the band it scrolls in.
        let (vt, vb) = l.rail_view;
        for (on, yy, glyph) in [(l.rail_more.0, vt - self.px(14.0), "↑ MORE"), (l.rail_more.1, vb - self.px(2.0), "↓ MORE")] {
            if on {
                let w = self.measure(glyph, Font::Mono, 8.5, 700, 1.2);
                self.label(q, glyph, Font::Mono, 8.5, 700, 1.2, r.x + (r.w - w) / 2.0, yy, with_alpha(t.accent2, 0.85));
            }
        }

        // Active indicator glides between cards.
        if let Some(card) = l.cards.get(self.active).filter(|c| c.w > 0.0) {
            if self.indicator.target == 0.0 && self.indicator.value == 0.0 {
                self.indicator.snap(card.y);
            }
            self.indicator.set(card.y);
        }
        *animating |= self.indicator.step(dt);
        let time = self.epoch.elapsed().as_secs_f32();

        // Group headers: chevron, name, how many, and their sessions'
        // status (most urgent first), which matters most when rolled up.
        for &(g, h, r) in &l.heads {
            let gr = self.groups[g].clone();
            let members: Vec<usize> = (0..n).filter(|&i| self.panes[i].host == h && self.group_of(i) == Some(g)).collect();
            let hcol = self.host_color(h);
            let cut = self.px(6.0);
            self.shape(q, r, with_alpha(hcol, if gr.collapsed { 0.10 } else { 0.05 }), Some(with_alpha(hcol, 0.35)), [cut, 0.0, 0.0, 0.0]);
            let cy = r.y + self.px(5.0);
            let chev = if gr.collapsed { "▸" } else { "▾" };
            let cw = self.label(q, chev, Font::Mono, 10.0, 700, 0.0, r.x + self.px(8.0), cy, hcol);
            let nx = r.x + self.px(8.0) + cw + self.px(6.0);
            // FULL / BRIEF switch (while expanded), then the count.
            let mut end = r.x + r.w - self.px(8.0);
            if !gr.collapsed {
                let b = self.brief_switch(r);
                let word = if gr.brief { "BRIEF" } else { "FULL" };
                self.shape(q, b, with_alpha(hcol, 0.12), Some(with_alpha(hcol, 0.55)), [self.px(4.0), 0.0, 0.0, 0.0]);
                let ww = self.measure(word, Font::Mono, 8.0, 700, 1.0);
                self.label(q, word, Font::Mono, 8.0, 700, 1.0, b.x + (b.w - ww) / 2.0, b.y + self.px(3.0), hcol);
                end = b.x - self.px(8.0);
            }
            let count = format!("{:02}", members.len());
            let count_w = self.measure(&count, Font::Mono, 9.5, 500, 1.0);
            let mut rx = end - count_w;
            self.label(q, &count, Font::Mono, 9.5, 500, 1.0, rx, cy, t.muted);
            for st in [Status::Blocked, Status::YourTurn, Status::Working] {
                let k = members.iter().filter(|&&i| self.ui[i].status == st).count();
                if k == 0 {
                    continue;
                }
                let col = self.status_color(st);
                let s = format!("{k}");
                rx -= self.px(10.0) + self.measure(&s, Font::Mono, 9.5, 700, 0.0);
                self.label(q, &s, Font::Mono, 9.5, 700, 0.0, rx, cy, col);
                let d = self.px(5.0);
                rx -= d + self.px(4.0);
                self.shape(q, Rect { x: rx, y: r.y + r.h / 2.0 - d / 2.0, w: d, h: d }, col, None, [d / 2.0, 0.0, d / 2.0, 0.0]);
            }
            let name = self.fit(&gr.name.to_uppercase(), Font::Ui, 10.0, 700, rx - nx - self.px(8.0));
            self.label(q, &name, Font::Ui, 10.0, 700, 2.0, nx, cy, if gr.collapsed { t.muted } else { t.fg });
        }

        for i in 0..n {
            let card = l.cards[i];
            if card.w <= 0.0 {
                continue;
            }
            let active = i == self.active;
            let picked = self.picked.contains(&self.panes[i].id);
            let ui = &mut self.ui[i];
            if ui.appear < 1.0 {
                ui.appear = (ui.appear + dt / 0.3).min(1.0);
                *animating = true;
            }
            if ui.bell > 0.0 {
                ui.bell = (ui.bell - dt / 0.9).max(0.0);
                *animating = true;
            }
            let (appear, bell, unseen, status, since) = (ease_out_cubic(ui.appear), ui.bell, ui.unseen, ui.status, ui.since);
            let activity = ui.activity.clone();
            let bg = ui.background.as_ref().map(|b| format!(" · {b}")).unwrap_or_default();
            let c = Rect { x: card.x + (1.0 - appear) * self.px(-14.0), ..card };
            let scol = self.status_color(status);
            let cut = self.px(10.0);
            if active {
                self.shape(q, c, t.surface_alt, Some(with_alpha(t.border, 0.95)), [cut, 0.0, 0.0, 0.0]);
            } else {
                self.shape(q, c, with_alpha(t.surface_alt, 0.35 * appear), None, [cut, 0.0, 0.0, 0.0]);
            }
            // A session waiting on you shows it in its INPUT chip and red
            // subtitle only: the card's own highlight is for the selection.
            if bell > 0.0 {
                self.shape(q, c, with_alpha(t.accent, 0.22 * bell), None, [cut, 0.0, 0.0, 0.0]);
            }
            // A colour mark: the card tinted and outlined in it, and a bar at
            // its right edge (the left one is the selection's).
            if let Some(mc) = self.mark_of(i).and_then(|m| self.mark_color(m)) {
                self.shape(q, c, with_alpha(mc, 0.16 * appear), Some(with_alpha(mc, 0.6 * appear)), [cut, 0.0, 0.0, 0.0]);
                let bw = self.px(3.0);
                self.rect(q, Rect { x: c.x + c.w - bw, y: c.y + self.px(4.0), w: bw, h: c.h - self.px(8.0) }, with_alpha(mc, appear), 0.0, NO_CLIP);
            }
            if picked {
                self.shape(q, c, with_alpha(t.accent2, 0.10), Some(with_alpha(t.accent2, 0.9)), [cut, 0.0, 0.0, 0.0]);
            }
            // The open session: a soft halo and a heavy accent outline, drawn
            // over any colour mark so it still stands out among tinted cards.
            if active {
                let g = self.px(3.0);
                let halo = Rect { x: c.x - g, y: c.y - g, w: c.w + 2.0 * g, h: c.h + 2.0 * g };
                self.shape(q, halo, [0.0; 4], Some(with_alpha(t.accent, 0.5 * appear)), [cut + g * 0.6, 0.0, 0.0, 0.0]);
                self.shape_w(q, c, [0.0; 4], Some(with_alpha(t.accent, appear)), [cut, 0.0, 0.0, 0.0], 2.0);
            }

            let p = &self.panes[i];
            let title = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
            let sub = match status {
                Status::Working => activity.unwrap_or_else(|| "working".into()),
                Status::Blocked => "awaiting permission".into(),
                Status::YourTurn => format!("turn complete · {}{bg}", super::ago(since)),
                Status::Idle => format!("idle · {}{bg}", super::ago(since)),
                Status::Shell => format!("{} · {}×{}", p.subtitle, p.size.cols, p.size.lines),
            };
            let sub_col = match status {
                Status::Shell | Status::Idle => t.muted,
                s => with_alpha(self.status_color(s), 0.85),
            };
            // Re-decode the subtitle whenever it changes.
            let ui = &mut self.ui[i];
            if ui.sub_shown != sub {
                ui.sub_shown = sub.clone();
                ui.sub_since = Instant::now();
            }
            let (sub_txt, decoding) = decode(&super::truncate(&sub, 34), ui.sub_since.elapsed().as_secs_f32());
            *animating |= decoding;

            let emphasis = active || unseen || matches!(status, Status::Blocked | Status::YourTurn);
            // Marked gray: set aside, so its name is muted too (unless open).
            let grayed = !active && self.mark_of(i) == Some("gray");
            let fg = with_alpha(if grayed { mix(t.fg, t.muted, 0.7) } else if emphasis { t.fg } else { mix(t.fg, t.muted, 0.35) }, appear);
            let num = format!("{:02}", self.ordinal(i));
            let ncol = if active { t.accent } else { with_alpha(t.muted, 0.8) };
            let compact = c.h < self.px(40.0);
            let row_y = if compact { c.y + self.px(7.0) } else { c.y + self.px(11.0) };
            self.label(q, &num, Font::Mono, 10.5, 700, 0.0, c.x + self.px(14.0), row_y, with_alpha(ncol, appear));

            let tx = c.x + self.px(42.0);
            let chip_w = if status == Status::Shell { self.px(16.0) } else { self.px(66.0) };
            // Which account the session's Claude runs as, where the host has
            // several (CLAUDE_CONFIG_DIR configs): a tag before the chip.
            let acct = self.usage.get(&self.panes[i].host).filter(|u| u.accounts.len() > 1).and_then(|u| {
                self.panes[i].tmux_pane.as_deref().and_then(|tp| u.account_of(tp)).map(|a| a.short())
            });
            let mut tag_w = 0.0;
            if let Some(tag) = acct {
                let tag = self.fit(&tag, Font::Mono, 9.0, 600, self.px(70.0));
                let w = self.measure(&tag, Font::Mono, 9.0, 600, 0.4);
                let ty = if compact { c.y + c.h / 2.0 - self.px(6.0) } else { c.y + self.px(13.0) };
                self.label(q, &tag, Font::Mono, 9.0, 600, 0.4, c.x + c.w - chip_w - self.px(14.0) - w, ty, with_alpha(t.accent2, appear));
                tag_w = w + self.px(8.0);
            }
            let clip = [tx, c.y, c.x + c.w - chip_w - self.px(10.0) - tag_w, c.y + c.h];
            let weight = if emphasis { 600 } else { 500 };
            let title = self.fit(&title, Font::Ui, 13.0, weight, clip[2] - tx);
            let title_l = self.glyphs.text(&title, Font::Ui, self.px(13.0), weight, 0.0);
            self.text(q, &title_l, tx, if compact { c.y + self.px(6.0) } else { c.y + self.px(9.0) }, fg, clip);
            if !compact {
                let sub_l = self.glyphs.text(&sub_txt, Font::Mono, self.px(10.5), 400, 0.0);
                let sub_clip = [tx, c.y, c.x + c.w - self.px(12.0), c.y + c.h];
                self.text(q, &sub_l, tx, c.y + self.px(31.0), with_alpha(sub_col, appear), sub_clip);
            }

            let rx = c.x + c.w - self.px(12.0);
            let cy = if compact { c.y + c.h / 2.0 } else { c.y + self.px(19.0) };
            match status {
                Status::Shell => {
                    if unseen {
                        let d = self.px(6.0);
                        self.shape(q, Rect { x: rx - d, y: cy - d / 2.0, w: d, h: d }, t.accent2, None, [d / 2.0, 0.0, d / 2.0, 0.0]);
                    }
                }
                s => {
                    let w = self.chip(q, status_word(s), scol, rx, cy, s == Status::Blocked);
                    if s == Status::Working {
                        let f = SPINNER[((time * 12.0) as usize) % SPINNER.len()];
                        let k = self.glyphs.text(f, Font::Mono, self.px(13.0), 400, 0.0);
                        self.text(q, &k, rx - w - self.px(5.0) - k.width, cy - k.height / 2.0, scol, NO_CLIP);
                    }
                }
            }
        }

        // A bracket down the left of each split window's cards; in the
        // accent when that window is the one on screen.
        let mut i = 0;
        while i < n {
            let Some(key) = self.split_key(i) else {
                i += 1;
                continue;
            };
            let mut j = i;
            while j + 1 < n && self.split_key(j + 1) == Some(key) {
                j += 1;
            }
            if l.cards[i].w <= 0.0 {
                i = j + 1;
                continue;
            }
            let (top, bot) = (l.cards[i].y + self.px(6.0), l.cards[j].y + l.cards[j].h - self.px(6.0));
            let on = (i..=j).contains(&self.active);
            let col = if on { with_alpha(t.accent, 0.8) } else { with_alpha(t.muted, 0.6) };
            let bx = l.cards[i].x - self.px(6.0);
            let th = self.px(1.5).max(1.0);
            let tick = self.px(4.0);
            self.rect(q, Rect { x: bx, y: top, w: th, h: bot - top }, col, 0.0, NO_CLIP);
            self.rect(q, Rect { x: bx, y: top, w: tick, h: th }, col, 0.0, NO_CLIP);
            self.rect(q, Rect { x: bx, y: bot - th, w: tick, h: th }, col, 0.0, NO_CLIP);
            i = j + 1;
        }

        // A card being dragged: outline where it would land, and carry its
        // name under the pointer.
        if let Some((id, (mx, my))) = self.card_drag.as_ref().filter(|d| d.moving).map(|d| (d.id, d.at)) {
            let target = self.drop_target(mx, my);
            let span: Vec<Rect> = match target {
                Some(Some(g)) => l.heads.iter().filter(|h| h.0 == g).map(|h| h.2).chain((0..n).filter(|&j| self.group_of(j) == Some(g) && l.cards[j].w > 0.0).map(|j| l.cards[j])).collect(),
                Some(None) => (0..n).filter(|&j| self.group_of(j).is_none() && l.cards[j].w > 0.0).map(|j| l.cards[j]).collect(),
                None => Vec::new(),
            };
            if let (Some(top), Some(bot)) = (span.iter().map(|r| r.y).reduce(f32::min), span.iter().map(|r| r.y + r.h).reduce(f32::max)) {
                let a = Rect { x: span[0].x - self.px(3.0), y: top - self.px(3.0), w: span[0].w + self.px(6.0), h: bot - top + self.px(6.0) };
                self.shape(q, a, with_alpha(t.accent2, 0.06), Some(with_alpha(t.accent2, 0.9)), [self.px(8.0), 0.0, 0.0, 0.0]);
            }
            if let Some(p) = self.panes.iter().find(|p| p.id == id) {
                let title = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
                let title = self.fit(&title, Font::Ui, 12.0, 600, self.px(180.0));
                let w = self.measure(&title, Font::Ui, 12.0, 600, 0.0) + self.px(24.0);
                let g = Rect { x: mx + self.px(12.0), y: my - self.px(12.0), w, h: self.px(26.0) };
                self.shape(q, g, with_alpha(t.surface_alt, 0.95), Some(t.accent), [self.px(6.0), 0.0, 0.0, 0.0]);
                self.label(q, &title, Font::Ui, 12.0, 600, 0.0, g.x + self.px(12.0), g.y + self.px(6.0), t.fg);
            }
        }

        // A group header being dragged: a line where the group would go, and
        // its name under the pointer.
        if let Some((g, (mx, my))) = self.head_drag.as_ref().filter(|d| d.moving).map(|d| (d.group, d.at)) {
            if let Some((_, ly)) = self.head_slot(my) {
                let lx = l.rail.x + self.px(10.0);
                let lw = l.rail.w - self.px(20.0);
                let th = self.px(2.0).max(1.0);
                self.rect(q, Rect { x: lx, y: ly - th / 2.0, w: lw, h: th }, t.accent2, 0.0, NO_CLIP);
                let d = self.px(7.0);
                self.shape(q, Rect { x: lx - d / 2.0, y: ly - d / 2.0, w: d, h: d }, t.accent2, None, [d / 2.0, 0.0, d / 2.0, 0.0]);
            }
            if let Some(gr) = self.groups.get(g) {
                let name = self.fit(&gr.name.to_uppercase(), Font::Ui, 10.0, 700, self.px(200.0));
                let w = self.measure(&name, Font::Ui, 10.0, 700, 2.0) + self.px(24.0);
                let b = Rect { x: mx + self.px(12.0), y: my - self.px(12.0), w, h: self.px(24.0) };
                self.shape(q, b, with_alpha(t.surface_alt, 0.95), Some(t.accent2), [self.px(6.0), 0.0, 0.0, 0.0]);
                self.label(q, &name, Font::Ui, 10.0, 700, 2.0, b.x + self.px(12.0), b.y + self.px(6.0), t.fg);
            }
        }

        if l.cards.get(self.active).is_some_and(|c| c.w > 0.0) {
            let c = l.cards[self.active];
            let inset = if c.h < self.px(40.0) { self.px(8.0) } else { self.px(14.0) };
            let ih = c.h - inset - self.px(10.0);
            self.rect(q, Rect { x: c.x, y: self.indicator.value + inset, w: self.px(4.0), h: ih }, t.accent, 0.0, NO_CLIP);
        }

        // Footer: PLAN (every account on the session's host) and LOAD, each
        // folding to a line per account or host; then key hints.
        let (py, ly) = self.footer_tops();
        let head = |this: &mut Self, q: &mut Vec<Quad>, y: f32, name: &str, folded: bool| {
            this.rect(q, Rect { x, y, w: right - x, h: this.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
            let w = this.meta(q, &[name], x, y + this.px(10.0), t.muted);
            this.label(q, if folded { "▸" } else { "▾" }, Font::Ui, 11.0, 700, 0.0, x + w + this.px(6.0), y + this.px(7.0), t.muted);
        };
        let pct_text = |row: &crate::usage::Row| {
            let reset = row.resets_ms != 0 && row.resets_ms <= crate::usage::now_ms();
            (reset, if reset { 0.0 } else { row.pct / 100.0 })
        };
        let lines = self.plan_lines();
        let mut y = py;
        for line in &lines {
            let lh = self.plan_line_h(line);
            match line {
                crate::ui::PlanLine::Head => {
                    head(self, q, y, "PLAN", self.plan_collapsed);
                    let all = "ALL ›";
                    let aw = self.measure(all, Font::Mono, 9.5, 600, 1.2);
                    self.label(q, all, Font::Mono, 9.5, 600, 1.2, right - aw, y + self.px(10.0), t.accent2);
                }
                crate::ui::PlanLine::Account(a, active) | crate::ui::PlanLine::Compact(a, active) => {
                    let compact = matches!(line, crate::ui::PlanLine::Compact(..));
                    let ty = y + self.px(if compact { 3.0 } else { 6.0 });
                    let mark = if *active { "●" } else { "○" };
                    let mcol = if *active { t.accent } else { with_alpha(t.muted, 0.7) };
                    let mw = self.label(q, mark, Font::Mono, 8.0, 700, 0.0, x, ty + self.px(1.0), mcol);
                    let nx = x + mw + self.px(6.0);
                    let name = match (&a.account, compact) {
                        (Some(email), false) => email.clone(),
                        _ => a.short(),
                    };
                    let ncol = if *active { t.fg } else { mix(t.fg, t.muted, 0.35) };
                    // Compact: name, then each limit's percentage; full: the
                    // email and how old the reading is.
                    let tail = if a.account.is_none() {
                        "NOT SIGNED IN".to_string()
                    } else if a.is_stale {
                        "WAITING".to_string()
                    } else if compact {
                        a.rows.iter().take(3).map(|r| {
                            let (reset, v) = pct_text(r);
                            if reset { format!("{} —", r.label.to_uppercase()) } else { format!("{} {}%", r.label.to_uppercase(), (v * 100.0).round() as i32) }
                        }).collect::<Vec<_>>().join("  ")
                    } else {
                        let age = crate::usage::now_ms().saturating_sub(a.at_ms) / 60_000;
                        match age {
                            0..15 => String::new(),
                            15..120 => format!("{age}M AGO"),
                            120..2880 => format!("{}H AGO", age / 60),
                            _ => format!("{}D AGO", age / 1440),
                        }
                    };
                    let hot = compact && a.rows.iter().take(3).any(|r| { let (reset, v) = pct_text(r); !reset && (v > 0.9 || r.severity != "normal") });
                    let tw = self.measure(&tail, Font::Mono, 9.0, 500, 0.6);
                    self.label(q, &tail, Font::Mono, 9.0, 500, 0.6, right - tw, ty + self.px(1.0), if hot { t.alert } else { t.muted });
                    let name = self.fit(&name, Font::Mono, 9.5, 600, (right - tw - self.px(10.0) - nx).max(0.0));
                    self.label(q, &name, Font::Mono, 9.5, 600, 0.0, nx, ty, ncol);
                }
                crate::ui::PlanLine::Unsigned(names) => {
                    let ty = y + self.px(3.0);
                    let lw = self.label(q, "NOT SIGNED IN", Font::Mono, 9.0, 500, 0.6, x + self.px(12.0), ty + self.px(1.0), t.muted);
                    let list = self.fit(&names.join(" "), Font::Mono, 9.5, 500, (right - x - self.px(24.0) - lw).max(0.0));
                    self.label(q, &list, Font::Mono, 9.5, 500, 0.0, x + self.px(24.0) + lw, ty, mix(t.fg, t.muted, 0.5));
                }
                crate::ui::PlanLine::Bar(row) => {
                    let by = y + self.px(3.0);
                    let name = self.fit(&row.label.to_uppercase(), Font::Mono, 9.5, 600, self.px(40.0));
                    self.label(q, &name, Font::Mono, 9.5, 600, 0.0, x + self.px(14.0), by, t.muted);
                    // A window that has reset since this reading started over.
                    let (reset, v) = pct_text(row);
                    let left = crate::usage::until(row.resets_ms);
                    let tail = if reset {
                        "RESET".to_string()
                    } else if left.is_empty() {
                        format!("{:>3}%", row.pct.round() as i32)
                    } else {
                        format!("{:>3}% {left:>4}", row.pct.round() as i32)
                    };
                    let pw = self.measure(&tail, Font::Mono, 9.5, 500, 0.0);
                    let col = if !reset && (row.severity != "normal" || v > 0.9) { t.alert } else { mix(t.fg, t.muted, 0.4) };
                    self.label(q, &tail, Font::Mono, 9.5, 500, 0.0, right - pw, by, col);
                    let mx = x + self.px(56.0);
                    self.meter(q, mx, by + self.px(3.0), right - pw - self.px(10.0) - mx, v);
                }
            }
            y += lh;
        }

        // LOAD: this machine; while the session on screen is on a remote
        // host, that host's too, each under its name.
        head(self, q, ly, "LOAD", self.load_collapsed);
        let blocks = self.load_blocks();
        let labelled = blocks.len() > 1;
        let mx = x + self.px(46.0);
        let mut y = ly + self.px(24.0);
        for (label, lcol, load) in blocks {
            let mut meters = vec![("CPU", load.cpu), ("MEM", load.mem)];
            meters.extend(load.disk.map(|d| ("DISK", d)));
            if self.load_collapsed {
                let text = meters.iter().map(|(n, v)| format!("{n} {}%", (v * 100.0).round() as i32)).collect::<Vec<_>>().join("  ");
                let tw = self.measure(&text, Font::Mono, 9.0, 500, 0.6);
                let hot = meters.iter().any(|(_, v)| *v > 0.9);
                self.label(q, &text, Font::Mono, 9.0, 500, 0.6, right - tw, y + self.px(2.0), if hot { t.alert } else { mix(t.fg, t.muted, 0.4) });
                let l = self.fit(&label, Font::Mono, 9.0, 600, (right - tw - self.px(18.0) - x).max(0.0));
                self.label(q, &l, Font::Mono, 9.0, 600, 1.2, x, y + self.px(2.0), lcol);
                y += self.px(18.0);
                continue;
            }
            if labelled {
                let l = self.fit(&label, Font::Mono, 9.0, 600, right - x);
                self.label(q, &l, Font::Mono, 9.0, 600, 1.2, x, y, lcol);
                y += self.px(17.0);
            }
            for (name, v) in meters {
                self.label(q, name, Font::Mono, 9.5, 600, 1.2, x, y, t.muted);
                let pct = format!("{:>3}%", (v * 100.0).round() as i32);
                let pw = self.measure(&pct, Font::Mono, 9.5, 500, 0.0);
                self.label(q, &pct, Font::Mono, 9.5, 500, 0.0, right - pw, y, mix(t.fg, t.muted, 0.4));
                self.meter(q, mx, y + self.px(3.0), right - pw - self.px(10.0) - mx, v);
                y += self.px(19.0);
            }
        }
        let ky = r.y + r.h - self.px(36.0);
        self.rect(q, Rect { x, y: ky - self.px(12.0), w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
        let mut kx = x;
        for (k, v) in [("⌃⇧D", "GRID"), ("⌃⇧␣", "NEEDS YOU"), ("⌃?", "HELP")] {
            kx += self.label(q, k, Font::Mono, 10.5, 700, 0.0, kx, ky, t.fg) + self.px(5.0);
            kx += self.label(q, v, Font::Ui, 9.0, 600, 1.2, kx, ky + self.px(1.0), t.muted) + self.px(12.0);
        }
    }
}

// ---------------------------------------------------------------- overlays

const KEYS_SESSIONS: &[(&str, &str)] = &[
    ("⌃⇧T", "New shell · this host (tmux window)"),
    ("⌃⇧E", "Split: shell beside this pane"),
    ("⌃⇧N", "Connect to a host (ssh)"),
    ("⌃⇧R", "Reconnect hosts"),
    ("⌃⇧W ⌃⇧W", "Close session (ends it in tmux)"),
    ("⌃]  ⌃[", "Next / previous session"),
    ("⌃⇥  ⌃⇧⇥", "Next / previous session"),
    ("⌃⇧1–9  ⌃␣ 12", "Jump to session (number as shown)"),
    ("⌃⇧␣", "Next session that needs you"),
    ("⌃⇧D", "Session grid (dashboard)"),
    ("⌃⇧H", "Timeline rail: open, close, bring back"),
    ("⌃⇧K", "Tasks rail (agents, shells): same"),
    ("⌃⇧U", "Plan usage, every account"),
    ("⌃⇧J", "Agent bus: jotbus-local messages"),
];

const KEYS_VIEW: &[(&str, &str)] = &[
    ("⌃⇧P", "Cycle theme"),
    ("⌃⇧O", "Cycle opacity"),
    ("⌃⇧S", "Sound: off / alerts / all"),
    ("⌃=  ⌃-  ⌃0", "Font size"),
    ("wheel  ⇧wheel", "Scroll · punkterm history"),
    ("Drag  ⌃⇧C", "Select · copy"),
    ("⌃click", "Open link"),
    ("⇧Ins  middle", "Paste clipboard · selection"),
    ("⌃⇧F  drop", "Upload a file into the session"),
    ("⌃?", "This help"),
];

const KEYS_PANES: &[(&str, &str)] = &[
    ("⌃⇧V  ⌃⇧\"", "Split side by side · stacked"),
    ("⌃␣ v  ⌃␣ s", "Split side by side · stacked"),
    ("⌃␣ hjkl  ⌥ hjkl", "Move between split panes"),
    ("⌃␣ z", "Zoom pane · ⌃␣ c n p"),
    ("⌃click card", "Join that session beside this one"),
    ("⌃␣ m  ⌃␣ J", "Mark pane · join it here"),
    ("⌃␣ !", "Break pane out to its own window"),
];

const KEYS_GROUPS: &[(&str, &str)] = &[
    ("⇧click card", "Pick sessions"),
    ("⌃␣ g  ⌃␣ G", "Group picked · ungroup"),
    ("⌃␣ ,", "Rename the group"),
    ("click header", "Roll up: hidden from keys"),
    ("drag header", "Reorder groups"),
    ("right-click card", "Colour mark, and more"),
];

const LEGEND: &[(Status, &str)] = &[
    (Status::Working, "Claude is working"),
    (Status::Blocked, "Waiting on a permission prompt"),
    (Status::YourTurn, "Turn complete — your move"),
    (Status::Idle, "Claude open, nothing pending"),
];

impl App {
    /// The conversation in the active pane, newest at the bottom: your
    /// prompts, Claude's replies, and runs of tool calls folded into one
    /// line. Collapsed, a strip of ticks, one per event.
    /// A rail's × (hide it), its right edge at `right`, top at `y`; lit while
    /// the pointer is on it. Returns where it can be clicked.
    fn close_x(&mut self, q: &mut Vec<Quad>, right: f32, y: f32) -> Rect {
        let t = self.theme.clone();
        let s = self.px(18.0);
        let hit = Rect { x: right - s, y, w: s, h: s };
        let (px, py) = self.pointer;
        let hot = px >= hit.x && px <= hit.x + hit.w && py >= hit.y && py <= hit.y + hit.h;
        if hot {
            self.shape(q, hit, with_alpha(t.alert, 0.18), Some(with_alpha(t.alert, 0.6)), [0.0; 4]);
        }
        let xw = self.measure("×", Font::Ui, 14.0, 700, 0.0);
        self.label(q, "×", Font::Ui, 14.0, 700, 0.0, hit.x + (s - xw) / 2.0, y + self.px(1.0), if hot { t.alert } else { t.muted });
        hit
    }

    fn timeline_rail(&mut self, q: &mut Vec<Quad>, l: &Layout) {
        use crate::timeline::Kind;
        self.tl_close = Rect::default();
        if self.timeline_hidden {
            return;
        }
        let t = self.theme.clone();
        let r = l.timeline;
        let c = self.px(18.0);
        let cuts = [0.0, c, 0.0, c];
        q.push(Quad {
            rect: [r.x, r.y + self.px(8.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.45],
            params: [kind::SHADOW, 0.0, 0.0, self.px(16.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.78 * self.opacity), Some(t.border), cuts);
        let tl = self.active_timeline().cloned();
        // Consecutive tool calls fold into one item: (kind, at, text, tools).
        let mut items: Vec<(Kind, u64, String, usize)> = Vec::new();
        for e in tl.iter().flat_map(|t| &t.entries) {
            match items.last_mut() {
                Some((Kind::Tool, at, text, n)) if e.kind == Kind::Tool => {
                    *at = e.at_ms;
                    *text = e.text.clone();
                    *n += 1;
                }
                _ => items.push((e.kind, e.at_ms, e.text.clone(), 1)),
            }
        }
        let tone = |k: Kind| match k {
            Kind::Ask => t.accent,
            Kind::Say => t.accent2,
            Kind::Tool => t.muted,
        };

        if !self.timeline_open {
            let label = self.measure("‹", Font::Ui, 14.0, 700, 0.0);
            self.label(q, "‹", Font::Ui, 14.0, 700, 0.0, r.x + (r.w - label) / 2.0, r.y + self.px(14.0), t.muted);
            let (step, top) = (self.px(6.0), r.y + self.px(44.0));
            let mut y = r.y + r.h - self.px(20.0);
            for (k, ..) in items.iter().rev() {
                if y < top {
                    break;
                }
                let w = self.px(match k { Kind::Ask => 14.0, Kind::Say => 9.0, Kind::Tool => 4.0 });
                self.rect(q, Rect { x: r.x + (r.w - w) / 2.0, y, w, h: self.px(2.0).max(1.0) }, with_alpha(tone(*k), 0.85), 0.0, NO_CLIP);
                y -= step;
            }
            return;
        }

        let x = r.x + self.px(18.0);
        let right = r.x + r.w - self.px(18.0);
        let pw = self.label(q, "TIME", Font::Ui, 12.0, 800, 3.0, x, r.y + self.px(17.0), t.accent);
        self.label(q, "LINE", Font::Ui, 12.0, 800, 3.0, x + pw + self.px(3.0), r.y + self.px(17.0), t.fg);
        // × hides the rail altogether; Ctrl+Shift+H brings it back.
        self.tl_close = self.close_x(q, right, r.y + self.px(12.0));
        let right_k = self.tl_close.x - self.px(8.0);
        let keys = "⌃⇧H";
        let kw = self.measure(keys, Font::Mono, 9.5, 500, 0.0);
        self.label(q, keys, Font::Mono, 9.5, 500, 0.0, right_k - kw, r.y + self.px(19.0), t.muted);
        let asks = items.iter().filter(|i| i.0 == Kind::Ask).count();
        let title = tl.as_ref().map(|t| t.title.to_uppercase()).filter(|s| !s.is_empty()).unwrap_or_else(|| "SESSION".into());
        let count = format!("{asks} ASKED");
        let room = right - x - self.measure(&count, Font::Mono, 9.5, 500, 1.2) - self.px(30.0);
        let title = self.fit(&title, Font::Mono, 9.5, 500, room);
        self.meta(q, &[&title, &count], x, r.y + self.px(40.0), t.muted);
        let hy = r.y + self.px(62.0);
        self.rect(q, Rect { x, y: hy, w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);

        let body = Rect { x, y: hy + self.px(12.0), w: right - x, h: (r.y + r.h - self.px(18.0) - hy - self.px(12.0)).max(0.0) };
        if items.is_empty() {
            let msg = if self.active_pane().is_some_and(|p| p.tmux_pane.is_some()) { "NO CLAUDE SESSION HERE" } else { "NOT A TMUX PANE" };
            self.label(q, msg, Font::Mono, 9.5, 500, 1.2, x, body.y + self.px(4.0), t.muted);
            return;
        }
        let tx = x + self.px(16.0);
        let size = 11.0;
        let cw = self.measure("0", Font::Mono, size, 400, 0.0).max(1.0);
        let per = (((right - tx) / cw) as usize).max(8);
        let (tag_h, line_h, gap) = (self.px(15.0), self.px(16.0), self.px(12.0));
        let laid: Vec<Vec<String>> = items
            .iter()
            .map(|(k, _, text, _)| {
                let text = text.replace("**", "").replace('`', "");
                match k {
                    Kind::Ask => wrap(&text, per, 4),
                    Kind::Say => wrap(&text, per, 3),
                    Kind::Tool if text.chars().count() > per => vec![text.chars().take(per - 1).chain(['…']).collect()],
                    Kind::Tool => vec![text],
                }
            })
            .collect();
        let total: f32 = laid.iter().map(|ls| tag_h + ls.len() as f32 * line_h + gap).sum();
        self.tl_scroll = self.tl_scroll.min((total - body.h).max(0.0));
        let clip = [body.x - self.px(8.0), body.y, right + self.px(2.0), body.y + body.h];
        self.tl_hits.clear();
        self.rect(q, Rect { x: x + self.px(3.0), y: body.y, w: self.px(1.0).max(1.0), h: body.h }, with_alpha(t.border, 0.9), 0.0, clip);
        let mut bottom = body.y + body.h + self.tl_scroll;
        for (i, (k, at, _, n)) in items.iter().enumerate().rev() {
            let h = tag_h + laid[i].len() as f32 * line_h + gap;
            let top = bottom - h;
            bottom = top;
            if top > body.y + body.h {
                continue;
            }
            if top + h < body.y {
                break;
            }
            let col = tone(*k);
            let (y0, y1) = (top.max(body.y), (top + h - gap / 2.0).min(body.y + body.h));
            self.tl_hits.push((Rect { x: r.x, y: y0, w: r.w, h: y1 - y0 }, *k, items[i].2.clone()));
            if self.hover_tl.is_some_and(|(hx, hy)| hx >= r.x && hy >= y0 && hy < y1) {
                self.rect(q, Rect { x: x + self.px(10.0), y: y0 - self.px(3.0), w: right - x - self.px(6.0), h: y1 - y0 }, with_alpha(t.accent, 0.07), self.px(3.0), clip);
            }
            let d = self.px(if *k == Kind::Ask { 9.0 } else { 7.0 });
            let dy = top + tag_h / 2.0 - d / 2.0;
            q.push(Quad {
                rect: [x + self.px(3.5) - d / 2.0, dy, d, d],
                uv: [d / 2.0, 0.0, d / 2.0, 0.0],
                color: if *k == Kind::Tool { t.surface } else { col },
                color2: col,
                params: [kind::RECT, 0.0, self.px(1.0).max(1.0), 0.0],
                clip,
                ..Default::default()
            });
            let tag = match k {
                Kind::Ask => "YOU".to_string(),
                Kind::Say => "CLAUDE".to_string(),
                Kind::Tool if *n > 1 => format!("{n} TOOLS"),
                Kind::Tool => "TOOL".to_string(),
            };
            let g = self.glyphs.text(&tag, Font::Ui, self.px(8.5), 800, self.px(1.4));
            self.text(q, &g, tx, top + tag_h / 2.0 - g.height / 2.0, col, clip);
            if *at > 0 {
                let when = self.sys.stamp(*at);
                let g = self.glyphs.text(&when, Font::Mono, self.px(9.0), 500, self.px(0.6));
                self.text(q, &g, right - g.width, top + tag_h / 2.0 - g.height / 2.0, t.muted, clip);
            }
            let fg = match k {
                Kind::Ask => t.fg,
                Kind::Say => mix(t.fg, t.muted, 0.3),
                Kind::Tool => t.muted,
            };
            for (j, line) in laid[i].iter().enumerate() {
                let g = self.glyphs.text(line, Font::Mono, self.px(size), 400, 0.0);
                self.text(q, &g, tx, top + tag_h + j as f32 * line_h + (line_h - g.height) / 2.0, fg, clip);
            }
        }
    }

    /// The tasks rail: the active session's sub-agents and background
    /// shells, what each is for and doing now, running or how it ended;
    /// then the other sessions with work running, to switch to. Collapsed,
    /// a strip with the active session's running count and a tick for each.
    fn tasks_rail(&mut self, q: &mut Vec<Quad>, l: &Layout) {
        use crate::tasks::{Kind, State};
        self.tk_close = Rect::default();
        if self.tasks_hidden {
            return;
        }
        let t = self.theme.clone();
        let r = l.tasks;
        let c = self.px(18.0);
        let cuts = [0.0, c, 0.0, c];
        q.push(Quad {
            rect: [r.x, r.y + self.px(8.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.45],
            params: [kind::SHADOW, 0.0, 0.0, self.px(16.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.78 * self.opacity), Some(t.border), cuts);
        let mine = self.tasks_of(self.active).cloned().unwrap_or_default();
        let run = self.status_color(Status::Working);
        let tone = |s: State| match s {
            State::Running => run,
            State::Done => t.muted,
            State::Failed => t.alert,
            State::Stopped => mix(t.muted, t.fg, 0.2),
        };
        let running: Vec<&crate::tasks::Task> = mine.tasks.iter().filter(|k| k.state == State::Running).collect();

        if !self.tasks_open {
            let label = self.measure("‹", Font::Ui, 14.0, 700, 0.0);
            self.label(q, "‹", Font::Ui, 14.0, 700, 0.0, r.x + (r.w - label) / 2.0, r.y + self.px(14.0), t.muted);
            if !running.is_empty() {
                let n = running.len().to_string();
                let nw = self.measure(&n, Font::Mono, 11.0, 700, 0.0);
                self.label(q, &n, Font::Mono, 11.0, 700, 0.0, r.x + (r.w - nw) / 2.0, r.y + self.px(40.0), run);
            }
            // A tick per task, newest at the top: agents long, shells short.
            let mut y = r.y + self.px(62.0);
            for k in mine.tasks.iter().take(40) {
                if y > r.y + r.h - self.px(20.0) {
                    break;
                }
                let w = self.px(if k.kind == Kind::Agent { 14.0 } else { 8.0 });
                let a = if k.state == State::Running { 0.9 } else { 0.35 };
                self.rect(q, Rect { x: r.x + (r.w - w) / 2.0, y, w, h: self.px(2.0).max(1.0) }, with_alpha(tone(k.state), a), 0.0, NO_CLIP);
                y += self.px(6.0);
            }
            return;
        }

        let x = r.x + self.px(18.0);
        let right = r.x + r.w - self.px(18.0);
        self.label(q, "TASKS", Font::Ui, 12.0, 800, 3.0, x, r.y + self.px(17.0), t.accent);
        // × hides the rail altogether; Ctrl+Shift+K brings it back.
        self.tk_close = self.close_x(q, right, r.y + self.px(12.0));
        let right_k = self.tk_close.x - self.px(8.0);
        let keys = "⌃⇧K";
        let kw = self.measure(keys, Font::Mono, 9.5, 500, 0.0);
        self.label(q, keys, Font::Mono, 9.5, 500, 0.0, right_k - kw, r.y + self.px(19.0), t.muted);
        // DETAIL / BRIEF: every task's steps shown, or only those clicked.
        let word = if self.tasks_detail { "DETAIL" } else { "BRIEF" };
        let cw = self.chip(q, word, if self.tasks_detail { t.accent2 } else { t.muted }, right_k - kw - self.px(12.0), r.y + self.px(24.0), self.tasks_detail);
        self.tk_toggle = Rect { x: right_k - kw - self.px(12.0) - cw - self.px(4.0), y: r.y + self.px(12.0), w: cw + self.px(8.0), h: self.px(24.0) };
        let count = |kind: Kind, one: &str| -> Option<String> {
            let n = mine.running(kind);
            (n > 0).then(|| format!("{n} {one}{}", if n == 1 { "" } else { "S" }))
        };
        let summary: Vec<String> = [count(Kind::Agent, "AGENT"), count(Kind::Shell, "SHELL")].into_iter().flatten().collect();
        let summary = if summary.is_empty() { "NOTHING RUNNING".to_string() } else { summary.join(" · ") };
        let title = self.panes.get(self.active).map(|p| if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) }).unwrap_or_default().to_uppercase();
        let room = right - x - self.measure(&summary, Font::Mono, 9.5, 500, 1.2) - self.px(30.0);
        let title = self.fit(&title, Font::Mono, 9.5, 500, room.max(0.0));
        self.meta(q, &[&title, &summary], x, r.y + self.px(40.0), t.muted);
        let hy = r.y + self.px(62.0);
        self.rect(q, Rect { x, y: hy, w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);

        // Other sessions with work running, at the bottom: one line each.
        let others: Vec<(usize, usize, usize)> = (0..self.panes.len())
            .filter(|&j| j != self.active)
            .filter_map(|j| self.tasks_of(j).map(|s| (j, s.running(Kind::Agent), s.running(Kind::Shell))))
            .filter(|&(_, a, s)| a + s > 0)
            .collect();
        let row_o = self.px(20.0);
        let others_h = if others.is_empty() { 0.0 } else { self.px(34.0) + others.len().min(8) as f32 * row_o };
        let body = Rect { x, y: hy + self.px(14.0), w: right - x, h: (r.y + r.h - self.px(18.0) - others_h - hy - self.px(14.0)).max(0.0) };
        let clip = [body.x - self.px(8.0), body.y, right + self.px(2.0), body.y + body.h];
        self.tk_hits.clear();

        if mine.tasks.is_empty() {
            let msg = if self.tasks_of(self.active).is_some() {
                "NO AGENTS OR BACKGROUND SHELLS"
            } else if self.active_pane().is_some_and(|p| p.tmux_pane.is_some()) {
                "NO CLAUDE SESSION HERE"
            } else {
                "NOT A TMUX PANE"
            };
            self.label(q, msg, Font::Mono, 9.5, 500, 1.2, x, body.y + self.px(4.0), t.muted);
        }
        let size = 11.0;
        let cw = self.measure("0", Font::Mono, size, 400, 0.0).max(1.0);
        let tx = x + self.px(16.0);
        let per = (((right - tx) / cw) as usize).max(8);
        let small = self.measure("0", Font::Mono, 10.0, 400, 0.0).max(1.0);
        let per_log = (((right - tx - self.px(10.0)) / small) as usize).max(8);
        let (tag_h, line_h, log_h, gap) = (self.px(15.0), self.px(16.0), self.px(14.0), self.px(12.0));
        let now = crate::usage::now_ms();
        // Lay every task out first: (task, description lines, now line, steps).
        let cut = |s: &str, n: usize| -> String { if s.chars().count() > n { s.chars().take(n.saturating_sub(1)).chain(['…']).collect() } else { s.to_string() } };
        let laid: Vec<(&crate::tasks::Task, Vec<String>, Option<String>, Vec<(crate::tasks::StepKind, String)>)> = mine
            .tasks
            .iter()
            .map(|k| {
                let open = self.task_expanded(&k.id) && !k.log.is_empty();
                let desc = wrap(&k.desc, per, 2);
                // Open, the steps say what it is doing; else one line does.
                let doing = (!open && !k.doing.is_empty()).then(|| cut(&format!("› {}", k.doing), per));
                let mut steps = Vec::new();
                if open {
                    for st in &k.log {
                        let lines = match st.kind {
                            crate::tasks::StepKind::Say => wrap(&st.text, per_log, 3),
                            crate::tasks::StepKind::Tool => vec![cut(&format!("▸ {}", st.text), per_log)],
                            crate::tasks::StepKind::Out => vec![cut(&st.text, per_log)],
                        };
                        steps.extend(lines.into_iter().map(|l| (st.kind, l)));
                    }
                }
                (k, desc, doing, steps)
            })
            .collect();
        let pad6 = self.px(6.0);
        let row_h = |d: &Vec<String>, n: &Option<String>, st: &Vec<(crate::tasks::StepKind, String)>| -> f32 {
            tag_h + (d.len() + n.is_some() as usize) as f32 * line_h + if st.is_empty() { 0.0 } else { pad6 + st.len() as f32 * log_h } + gap
        };
        let total: f32 = laid.iter().map(|(_, d, n, st)| row_h(d, n, st)).sum();
        self.tk_scroll = self.tk_scroll.min((total - body.h).max(0.0));
        self.tk_rows.clear();
        let mut y = body.y - self.tk_scroll;
        for (k, desc, doing, steps) in &laid {
            let h = row_h(desc, doing, steps);
            let top = y;
            y += h;
            if top + h < body.y || top > body.y + body.h {
                continue;
            }
            let (y0, y1) = (top.max(body.y), (top + h - gap / 2.0).min(body.y + body.h));
            if !k.log.is_empty() {
                self.tk_rows.push((Rect { x: r.x, y: y0, w: r.w, h: y1 - y0 }, k.id.clone()));
            }
            let col = tone(k.state);
            let d = self.px(if k.kind == Kind::Agent { 9.0 } else { 7.0 });
            q.push(Quad {
                rect: [x + self.px(3.5) - d / 2.0, top + tag_h / 2.0 - d / 2.0, d, d],
                uv: if k.kind == Kind::Agent { [d / 2.0, 0.0, d / 2.0, 0.0] } else { [0.0; 4] },
                color: if k.state == State::Running { col } else { t.surface },
                color2: col,
                params: [kind::RECT, 0.0, self.px(1.0).max(1.0), 0.0],
                clip,
                ..Default::default()
            });
            let kind_word = if k.kind == Kind::Agent { "AGENT" } else { "SHELL" };
            let open_mark = if k.log.is_empty() { "" } else if steps.is_empty() { "  +" } else { "  −" };
            let tag = match k.state {
                State::Running => format!("{kind_word}{open_mark}"),
                State::Done => format!("{kind_word} · DONE{open_mark}"),
                State::Failed => format!("{kind_word} · FAILED{open_mark}"),
                State::Stopped => format!("{kind_word} · STOPPED{open_mark}"),
            };
            let g = self.glyphs.text(&tag, Font::Ui, self.px(8.5), 800, self.px(1.4));
            self.text(q, &g, tx, top + tag_h / 2.0 - g.height / 2.0, col, clip);
            // Running: for how long. Ended: how long ago.
            let when = match k.state {
                State::Running if k.start_ms > 0 => span(now.saturating_sub(k.start_ms)),
                State::Running => String::new(),
                _ if k.end_ms > 0 => format!("{} AGO", span(now.saturating_sub(k.end_ms))),
                _ => String::new(),
            };
            if !when.is_empty() {
                let g = self.glyphs.text(&when, Font::Mono, self.px(9.0), 500, self.px(0.6));
                self.text(q, &g, right - g.width, top + tag_h / 2.0 - g.height / 2.0, t.muted, clip);
            }
            let fg = if k.state == State::Running { t.fg } else { mix(t.fg, t.muted, 0.45) };
            let mut ly = top + tag_h;
            for line in desc {
                let g = self.glyphs.text(line, Font::Mono, self.px(size), 400, 0.0);
                self.text(q, &g, tx, ly + (line_h - g.height) / 2.0, fg, clip);
                ly += line_h;
            }
            if let Some(d) = doing {
                let dc = if k.state == State::Failed { with_alpha(t.alert, 0.8) } else { t.muted };
                let g = self.glyphs.text(d, Font::Mono, self.px(10.0), 400, 0.0);
                self.text(q, &g, tx, ly + (line_h - g.height) / 2.0, dc, clip);
                ly += line_h;
            }
            if !steps.is_empty() {
                // Its steps, oldest first, against a rule: tool calls muted,
                // what it said brighter, output as it printed.
                ly += self.px(3.0);
                let sh = steps.len() as f32 * log_h;
                self.rect(q, Rect { x: tx, y: ly, w: self.px(1.0).max(1.0), h: sh }, with_alpha(col, 0.5), 0.0, clip);
                let last = steps.len() - 1;
                for (j, (kind, line)) in steps.iter().enumerate() {
                    use crate::tasks::StepKind;
                    let c = match kind {
                        StepKind::Say => mix(t.fg, t.muted, 0.25),
                        StepKind::Tool if j == last && k.state == State::Running => run,
                        StepKind::Tool => t.muted,
                        StepKind::Out if j == last && k.state == State::Failed => t.alert,
                        StepKind::Out => mix(t.fg, t.muted, 0.4),
                    };
                    let g = self.glyphs.text(line, Font::Mono, self.px(10.0), 400, 0.0);
                    self.text(q, &g, tx + self.px(10.0), ly + (log_h - g.height) / 2.0, c, clip);
                    ly += log_h;
                }
            }
        }
        // More above or below the part in view.
        if self.tk_scroll > 0.5 {
            self.label(q, "↑ MORE", Font::Mono, 8.5, 700, 1.2, right - self.px(44.0), body.y - self.px(12.0), with_alpha(t.accent2, 0.85));
        }
        if total - self.tk_scroll > body.h + 0.5 {
            self.label(q, "↓ MORE", Font::Mono, 8.5, 700, 1.2, right - self.px(44.0), body.y + body.h - self.px(2.0), with_alpha(t.accent2, 0.85));
        }

        if !others.is_empty() {
            let oy = r.y + r.h - self.px(18.0) - others_h;
            self.rect(q, Rect { x, y: oy + self.px(6.0), w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
            self.label(q, "ELSEWHERE", Font::Ui, 9.0, 800, 2.0, x, oy + self.px(14.0), t.muted);
            let mut y = oy + self.px(34.0);
            for &(j, a, s) in others.iter().take(8) {
                let p = &self.panes[j];
                let name = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
                let what: Vec<String> = [(a, "agent"), (s, "shell")].iter().filter(|(n, _)| *n > 0).map(|(n, w)| format!("{n} {w}{}", if *n == 1 { "" } else { "s" })).collect();
                let what = what.join(" · ");
                let row = Rect { x: r.x + self.px(6.0), y: y - self.px(3.0), w: r.w - self.px(12.0), h: row_o };
                self.tk_hits.push((row, p.id));
                let num = format!("{:02}", self.ordinal(j));
                let nw = self.label(q, &num, Font::Mono, 10.0, 700, 0.0, x, y, t.muted);
                let ww = self.measure(&what, Font::Mono, 10.0, 500, 0.0);
                self.label(q, &what, Font::Mono, 10.0, 500, 0.0, right - ww, y, run);
                let name = self.fit(&name, Font::Ui, 11.5, 600, (right - ww - self.px(10.0) - x - nw - self.px(8.0)).max(0.0));
                self.label(q, &name, Font::Ui, 11.5, 600, 0.0, x + nw + self.px(8.0), y - self.px(1.0), t.fg);
                y += row_o;
            }
        }
    }

    fn fade(v: &mut f32, open: bool, dt: f32, secs: f32, animating: &mut bool) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        if (*v - target).abs() > 0.0001 {
            *v = if open { (*v + dt / secs).min(1.0) } else { (*v - dt / secs).max(0.0) };
            *animating = true;
        }
        // Land exactly: a fade left a hair short of closed still draws.
        if (*v - target).abs() <= 0.0001 {
            *v = target;
        }
        ease_out_cubic(*v)
    }

    /// The resume menu: a host's recent Claude sessions, newest first, each
    /// with its title (or first prompt), folder, branch, account, how long
    /// ago, and your last prompt; ones a Claude has open are marked.
    fn resume_layer(&mut self, q: &mut Vec<Quad>) {
        let Some(m) = self.resume.as_ref() else { return };
        let (host, sel, top) = (m.host, m.sel, m.top);
        let query = m.query.clone();
        let total = m.items.as_ref().and_then(|r| r.as_ref().ok()).map_or(0, |v| v.len());
        let items = m.items.clone().map(|r| r.map(|_| m.shown().into_iter().cloned().collect::<Vec<_>>()));
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, 0.72), 0.0, NO_CLIP);
        let rows = self.resume_rows();
        let row_h = self.px(48.0);
        let pw = self.px(760.0).min(w - self.px(48.0));
        let ph = self.px(110.0) + rows as f32 * row_h;
        let r = Rect { x: ((w - pw) / 2.0).round(), y: ((h - ph) / 2.0).round(), w: pw, h: ph };
        let c = self.px(18.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad { rect: [r.x, r.y + self.px(10.0), r.w, r.h], uv: cuts, color: [0.0, 0.0, 0.0, 0.6], params: [kind::SHADOW, 0.0, 0.0, self.px(24.0)], clip: NO_CLIP, ..Default::default() });
        self.shape(q, r, with_alpha(t.surface, 0.98), None, cuts);
        q.push(Quad { rect: [r.x, r.y, r.w, r.h], uv: cuts, color: t.accent, color2: t.accent2, params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0], clip: NO_CLIP, ..Default::default() });
        let x = r.x + self.px(28.0);
        let right = r.x + r.w - self.px(28.0);
        let y0 = r.y + self.px(24.0);
        let hw = self.label(q, "RESUME", Font::Ui, 15.0, 800, 3.4, x, y0, t.accent);
        let hname = self.hosts.get(host).map_or(String::new(), |h| h.name.to_uppercase());
        self.meta(q, &[&hname, "RECENT CLAUDE SESSIONS"], x + hw + self.px(18.0), y0 + self.px(4.0), self.host_color(host));
        let esc = if query.is_empty() { "↑↓  ↵ RESUME  ·  ESC" } else { "↑↓  ↵ RESUME  ·  ESC CLEARS" };
        let ew = self.measure(esc, Font::Mono, 9.5, 600, 1.2);
        self.label(q, esc, Font::Mono, 9.5, 600, 1.2, right - ew, y0 + self.px(4.0), t.muted);
        let ly = r.y + self.px(84.0);
        // The search line: what you've typed, or how to start.
        let sy = r.y + self.px(50.0);
        let gw = self.label(q, "⌕", Font::Mono, 12.0, 600, 0.0, x, sy - self.px(1.0), if query.is_empty() { t.muted } else { t.accent2 });
        let qx = x + gw + self.px(8.0);
        if query.is_empty() {
            self.label(q, "type to search titles, prompts, folders, branches", Font::Mono, 11.0, 400, 0.0, qx, sy, t.muted);
        } else {
            let shown = self.fit(&query, Font::Mono, 11.0, 600, right - qx - self.px(120.0));
            let qw = self.label(q, &shown, Font::Mono, 11.0, 600, 0.0, qx, sy, t.fg);
            self.rect(q, Rect { x: qx + qw + self.px(2.0), y: sy - self.px(1.0), w: self.px(7.0), h: self.px(14.0) }, t.accent2, 0.0, NO_CLIP);
        }
        if !query.is_empty() && total > 0 {
            let n = items.as_ref().and_then(|r| r.as_ref().ok()).map_or(0, |v| v.len());
            let c = format!("{n} OF {total}");
            let cw = self.measure(&c, Font::Mono, 9.5, 600, 1.0);
            self.label(q, &c, Font::Mono, 9.5, 600, 1.0, right - cw, sy + self.px(1.0), t.muted);
        }
        self.rect(q, Rect { x, y: ly - self.px(12.0), w: right - x, h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
        let list = match items {
            None => {
                self.label(q, "reading sessions…", Font::Mono, 11.0, 500, 0.0, x, ly, t.busy);
                return;
            }
            Some(Err(e)) => {
                self.label(q, &e, Font::Mono, 11.0, 500, 0.0, x, ly, t.alert);
                return;
            }
            Some(Ok(v)) if v.is_empty() && total > 0 => {
                self.label(q, "no sessions match", Font::Mono, 11.0, 500, 0.0, x, ly, t.muted);
                return;
            }
            Some(Ok(v)) if v.is_empty() => {
                self.label(q, "no Claude sessions on this host yet", Font::Mono, 11.0, 500, 0.0, x, ly, t.muted);
                return;
            }
            Some(Ok(v)) => v,
        };
        // /home/<user>/x or /root/x as ~/x: the host's own home, whoever it is.
        let home_dir = |p: &str| -> String {
            if let Some(rest) = p.strip_prefix("/home/") {
                return match rest.split_once('/') {
                    Some((_, tail)) => format!("~/{tail}"),
                    None => "~".into(),
                };
            }
            p.strip_prefix("/root").map_or(p.to_string(), |t| format!("~{t}"))
        };
        for (k, s) in list.iter().enumerate().skip(top).take(rows) {
            let ry = ly + (k - top) as f32 * row_h;
            let rr = Rect { x: x - self.px(10.0), y: ry - self.px(6.0), w: right - x + self.px(20.0), h: row_h - self.px(4.0) };
            if k == sel {
                self.shape(q, rr, t.surface_alt, Some(with_alpha(t.accent2, 0.8)), [self.px(6.0), 0.0, 0.0, 0.0]);
                self.rect(q, Rect { x: rr.x, y: rr.y + self.px(6.0), w: self.px(2.0), h: rr.h - self.px(12.0) }, t.accent2, 0.0, NO_CLIP);
            }
            // Right: how long ago, and OPEN when a Claude has it now.
            let age = crate::usage::now_ms().saturating_sub(s.mtime) / 60_000;
            let ago = match age {
                0..2 => "NOW".to_string(),
                2..120 => format!("{age}M AGO"),
                120..2880 => format!("{}H AGO", age / 60),
                _ => format!("{}D AGO", age / 1440),
            };
            let aw = self.measure(&ago, Font::Mono, 9.5, 500, 1.0);
            self.label(q, &ago, Font::Mono, 9.5, 500, 1.0, right - aw, ry + self.px(1.0), t.muted);
            let mut tail = aw + self.px(10.0);
            if s.open {
                tail += self.chip(q, "OPEN", t.busy, right - tail, ry + self.px(7.0), false) + self.px(8.0);
            }
            // Line one: its title, else its first prompt.
            let title = if !s.title.is_empty() { s.title.clone() } else { s.first.clone() };
            let title = self.fit(&title, Font::Ui, 13.0, 600, right - tail - x);
            self.label(q, &title, Font::Ui, 13.0, 600, 0.0, x, ry - self.px(2.0), if k == sel { t.fg } else { mix(t.fg, t.muted, 0.2) });
            // Line two: folder · branch · account · › your last prompt.
            let mut meta = home_dir(&s.cwd);
            if !s.branch.is_empty() && s.branch != "HEAD" {
                meta.push_str(&format!(" · {}", s.branch));
            }
            if let Some(cfg) = s.config_name() {
                meta.push_str(&format!(" · {cfg}"));
            }
            let meta = self.fit(&meta, Font::Mono, 10.0, 500, (right - x) * 0.45);
            let mw = self.label(q, &meta, Font::Mono, 10.0, 500, 0.0, x, ry + self.px(19.0), t.accent2);
            let last = if !s.last.is_empty() { &s.last } else { &s.first };
            let last = self.fit(&format!("› {last}"), Font::Mono, 10.0, 400, (right - x - mw - self.px(14.0)).max(0.0));
            self.label(q, &last, Font::Mono, 10.0, 400, 0.0, x + mw + self.px(14.0), ry + self.px(19.0), t.muted);
        }
        if list.len() > rows {
            let more = format!("{}–{} OF {}", top + 1, (top + rows).min(list.len()), list.len());
            let mw = self.measure(&more, Font::Mono, 9.0, 600, 1.0);
            self.label(q, &more, Font::Mono, 9.0, 600, 1.0, right - mw, r.y + r.h - self.px(22.0), t.muted);
        }
    }

    /// Usage overview: every Claude account on the hosts, each limit with its
    /// meter, percentage and reset, and which hosts are signed in to it.
    fn usage_layer(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let mut ut = self.usage_t;
        let e = Self::fade(&mut ut, self.usage_open, dt, 0.18, animating);
        self.usage_t = ut;
        if e <= 0.0 {
            return;
        }
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, 0.72 * e), 0.0, NO_CLIP);
        let accounts = self.usage_accounts();
        // Accounts under their email's domain (they come sorted by it); on a
        // wide enough window the domains share two columns, each going to
        // the shorter one.
        let mut groups: Vec<(String, Vec<crate::ui::AccountView>)> = Vec::new();
        for v in accounts {
            let domain = v.name.rsplit_once('@').map_or(String::from("other"), |(_, d)| d.to_lowercase());
            match groups.last_mut().filter(|(d, _)| *d == domain) {
                Some((_, list)) => list.push(v),
                None => groups.push((domain, vec![v])),
            }
        }
        let group_h = |g: &[crate::ui::AccountView]| -> f32 { self.px(30.0) + g.iter().map(|v| self.usage_account_h(v)).sum::<f32>() };
        let two = groups.len() > 1 && w >= self.px(1240.0);
        let mut cols: Vec<Vec<usize>> = vec![Vec::new(); if two { 2 } else { 1 }];
        let mut col_h = vec![0.0f32; cols.len()];
        for (k, (_, g)) in groups.iter().enumerate() {
            let c = if col_h.len() > 1 && col_h[1] < col_h[0] { 1 } else { 0 };
            cols[c].push(k);
            col_h[c] += group_h(g);
        }
        let body = col_h.iter().cloned().fold(0.0, f32::max);
        let pw = (if two { self.px(1180.0) } else { self.px(620.0) }).min(w - self.px(48.0));
        let ph = (self.px(96.0) + body.max(self.px(60.0)) + self.px(36.0)).min(h - self.px(48.0));
        let r = Rect { x: ((w - pw) / 2.0).round(), y: ((h - ph) / 2.0 + (1.0 - e) * self.px(14.0)).round(), w: pw, h: ph };
        let c = self.px(18.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad {
            rect: [r.x, r.y + self.px(10.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.6 * e],
            params: [kind::SHADOW, 0.0, 0.0, self.px(24.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.98 * e), None, cuts);
        q.push(Quad {
            rect: [r.x, r.y, r.w, r.h],
            uv: cuts,
            color: with_alpha(t.accent, e),
            color2: with_alpha(t.accent2, e),
            params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
        let x = r.x + self.px(32.0);
        let right = r.x + r.w - self.px(32.0);
        let mut y = r.y + self.px(26.0);
        let pw2 = self.label(q, "PLAN", Font::Ui, 15.0, 800, 3.4, x, y, with_alpha(t.accent, e));
        self.meta(q, &["USAGE", "ALL ACCOUNTS"], x + pw2 + self.px(18.0), y + self.px(4.0), with_alpha(t.muted, e));
        let esc = "ESC  CLOSE";
        let ew = self.measure(esc, Font::Mono, 9.5, 600, 1.2);
        self.label(q, esc, Font::Mono, 9.5, 600, 1.2, right - ew, y + self.px(4.0), with_alpha(t.muted, e));
        y += self.px(36.0);
        self.rect(q, Rect { x, y, w: right - x, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
        y += self.px(22.0);
        if groups.is_empty() {
            let msg = "No usage yet: Claude Code records it while its sessions make requests.";
            self.label(q, msg, Font::Ui, 12.0, 400, 0.0, x, y, with_alpha(t.muted, e));
        }
        let gap = self.px(40.0);
        let col_w = (right - x - gap * (cols.len() as f32 - 1.0)) / cols.len() as f32;
        let top = y;
        for (ci, col) in cols.iter().enumerate() {
            let cx = x + ci as f32 * (col_w + gap);
            let mut y = top;
            for &k in col {
                let (domain, list) = &groups[k];
                if y > r.y + r.h - self.px(40.0) {
                    break;
                }
                // The domain as the group's header.
                let dw = self.label(q, &domain.to_uppercase(), Font::Ui, 10.0, 700, 2.4, cx, y, with_alpha(t.accent2, e));
                self.rect(q, Rect { x: cx + dw + self.px(10.0), y: y + self.px(6.0), w: (col_w - dw - self.px(10.0)).max(0.0), h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
                y += self.px(30.0);
                for v in list {
                    if y > r.y + r.h - self.px(40.0) {
                        break;
                    }
                    y = self.usage_account(q, v, cx, cx + col_w, y, e);
                }
            }
        }
        let hint = "⌃⇧U  OR ALL › IN THE RAIL'S PLAN  ·  READ FROM EACH HOST'S CLAUDE CODE CACHE";
        self.label(q, hint, Font::Mono, 9.0, 600, 1.0, x, r.y + r.h - self.px(24.0), with_alpha(t.muted, e));
    }

    /// The BUS view: one host's jotbus-local bus. On the left who is on it
    /// (click one: its session) and its channels (click one: only it); on
    /// the right the messages, newest at the bottom.
    fn bus_layer(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let mut bt = self.bus.t;
        let e = Self::fade(&mut bt, self.bus.open, dt, 0.18, animating);
        self.bus.t = bt;
        self.bus.hits.clear();
        if e <= 0.0 {
            self.bus.panel = Rect::default();
            return;
        }
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, 0.72 * e), 0.0, NO_CLIP);
        let pw = self.px(1240.0).min(w - self.px(48.0));
        let ph = (h - self.px(96.0)).max(self.px(200.0)).min(h - self.px(24.0));
        let r = Rect { x: ((w - pw) / 2.0).round(), y: ((h - ph) / 2.0 + (1.0 - e) * self.px(14.0)).round(), w: pw, h: ph };
        self.bus.panel = r;
        let c = self.px(18.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad {
            rect: [r.x, r.y + self.px(10.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.6 * e],
            params: [kind::SHADOW, 0.0, 0.0, self.px(24.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.98 * e), None, cuts);
        q.push(Quad {
            rect: [r.x, r.y, r.w, r.h],
            uv: cuts,
            color: with_alpha(t.accent, e),
            color2: with_alpha(t.accent2, e),
            params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
        let x = r.x + self.px(32.0);
        let right = r.x + r.w - self.px(32.0);
        let mut y = r.y + self.px(26.0);
        let shown = self.bus_shown();
        let host_name = |a: &Self, hh: usize| a.hosts.get(hh).map_or(String::new(), |h| h.name.to_uppercase());
        let tw = self.label(q, "BUS", Font::Ui, 15.0, 800, 3.4, x, y, with_alpha(t.accent, e));
        let sub = shown.map(|hh| host_name(self, hh)).unwrap_or_default();
        self.meta(q, &["JOTBUS-LOCAL", &sub], x + tw + self.px(18.0), y + self.px(4.0), with_alpha(t.muted, e));
        let esc = "ESC  CLOSE";
        let ew = self.measure(esc, Font::Mono, 9.5, 600, 1.2);
        self.label(q, esc, Font::Mono, 9.5, 600, 1.2, right - ew, y + self.px(4.0), with_alpha(t.muted, e));
        // Host tabs, when more than one host has a bus.
        let hosts = self.bus_hosts();
        if hosts.len() > 1 {
            let mut tx = right - ew - self.px(24.0);
            for &hh in hosts.iter().rev() {
                let name = host_name(self, hh);
                let nw = self.measure(&name, Font::Mono, 9.5, 700, 1.2);
                let b = Rect { x: tx - nw - self.px(16.0), y: y - self.px(1.0), w: nw + self.px(16.0), h: self.px(18.0) };
                let on = shown == Some(hh);
                let hc = self.host_color(hh);
                self.shape(q, b, with_alpha(hc, if on { 0.18 } else { 0.05 } * e), Some(with_alpha(hc, if on { 0.8 } else { 0.35 } * e)), [self.px(4.0), 0.0, 0.0, 0.0]);
                self.label(q, &name, Font::Mono, 9.5, 700, 1.2, b.x + self.px(8.0), b.y + self.px(4.0), with_alpha(if on { hc } else { t.muted }, e));
                self.bus.hits.push((b, crate::ui::bus::BusHit::Host(hh)));
                tx = b.x - self.px(8.0);
            }
        }
        y += self.px(36.0);
        self.rect(q, Rect { x, y, w: right - x, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
        y += self.px(22.0);
        let hint = "⌃⇧J  ·  CLICK AN AGENT: ITS SESSION  ·  A CHANNEL: ONLY IT  ·  TAB: NEXT HOST  ·  WHEEL: OLDER";
        let foot_y = r.y + r.h - self.px(24.0);
        self.label(q, hint, Font::Mono, 9.0, 600, 1.0, x, foot_y, with_alpha(t.muted, e));
        let Some(hh) = shown else {
            let msg = if self.bus.data.is_empty() {
                "Reading the bus on each host…"
            } else {
                "No jotbus-local on these hosts. Set it up with `npx jotbus-local`, then start agent sessions."
            };
            self.label(q, msg, Font::Ui, 12.0, 400, 0.0, x, y, with_alpha(t.muted, e));
            return;
        };
        let bus = self.bus.data.get(&hh).cloned().unwrap_or_default();
        // Each name keeps one colour: agents in the order they joined, then
        // other authors as they first speak.
        let palette = [t.accent, t.accent2, t.busy, t.ready, t.warning, t.ansi[5], t.ansi[6], t.ok];
        let mut names: Vec<String> = bus.agents.iter().map(|a| a.name.to_lowercase()).collect();
        for m in &bus.messages {
            if !names.contains(&m.author.to_lowercase()) {
                names.push(m.author.to_lowercase());
            }
        }
        let color_of = |n: &str| names.iter().position(|x| x == &n.to_lowercase()).map_or(t.muted, |k| palette[k % palette.len()]);
        let body_top = y;
        let body_bot = foot_y - self.px(16.0);

        // Left: the agents, then the channels.
        let lw = self.px(300.0);
        let lx = x;
        let lr = x + lw;
        let mut ly = body_top;
        let head = format!("AGENTS · {}", bus.agents.len());
        self.label(q, &head, Font::Ui, 10.0, 700, 2.4, lx, ly, with_alpha(t.accent2, e));
        ly += self.px(24.0);
        if bus.agents.is_empty() {
            self.label(q, "Nobody is on the bus now.", Font::Ui, 11.5, 400, 0.0, lx, ly, with_alpha(t.muted, e));
            ly += self.px(24.0);
        }
        let now = crate::usage::now_ms();
        let ago = |ms: u64| {
            let s = now.saturating_sub(ms) / 1000;
            match s {
                0..60 => "now".to_string(),
                60..3600 => format!("{}m ago", s / 60),
                3600..172800 => format!("{}h ago", s / 3600),
                _ => format!("{}d ago", s / 86400),
            }
        };
        for a in &bus.agents {
            if ly + self.px(44.0) > body_bot - self.px(60.0) {
                break;
            }
            let row = Rect { x: lx - self.px(8.0), y: ly - self.px(6.0), w: lw + self.px(8.0), h: self.px(42.0) };
            let pane = self.bus_pane(hh, a.pane.as_deref());
            let col = color_of(&a.name);
            let fresh = now.saturating_sub(a.active_ms) < 120_000;
            self.shape(q, row, with_alpha(t.surface_alt, 0.35 * e), None, [self.px(6.0), 0.0, 0.0, 0.0]);
            self.rect(q, Rect { x: row.x, y: row.y, w: self.px(2.0), h: row.h }, with_alpha(col, e), 0.0, NO_CLIP);
            let d = self.px(6.0);
            self.shape(q, Rect { x: lx, y: ly + self.px(4.0), w: d, h: d }, with_alpha(if fresh { t.ok } else { t.muted }, e), None, [d / 2.0, 0.0, d / 2.0, 0.0]);
            let kind_w = self.measure(&a.kind, Font::Mono, 9.0, 600, 0.8);
            self.label(q, &a.kind, Font::Mono, 9.0, 600, 0.8, lr - kind_w, ly + self.px(1.0), with_alpha(t.muted, e));
            let name = self.fit(&format!("@{}", a.name), Font::Mono, 12.0, 700, lr - lx - self.px(14.0) - kind_w - self.px(8.0));
            self.label(q, &name, Font::Mono, 12.0, 700, 0.0, lx + self.px(14.0), ly - self.px(1.0), with_alpha(col, e));
            let project = a.cwd.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&a.cwd).to_string();
            let where_ = match pane {
                Some(i) => {
                    let p = &self.panes[i];
                    let title = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
                    format!("{project} · {} · → {title}", ago(a.active_ms))
                }
                None => format!("{project} · {}", ago(a.active_ms)),
            };
            let where_ = self.fit(&where_, Font::Mono, 9.5, 500, lr - lx - self.px(14.0));
            self.label(q, &where_, Font::Mono, 9.5, 500, 0.0, lx + self.px(14.0), ly + self.px(16.0), with_alpha(if pane.is_some() { t.fg } else { t.muted }, 0.8 * e));
            self.bus.hits.push((row, crate::ui::bus::BusHit::Agent(pane)));
            ly += self.px(48.0);
        }
        ly += self.px(12.0);
        self.label(q, "CHANNELS", Font::Ui, 10.0, 700, 2.4, lx, ly, with_alpha(t.accent2, e));
        ly += self.px(24.0);
        for (ch, latest) in &bus.channels {
            if ly + self.px(20.0) > body_bot {
                break;
            }
            let on = self.bus.filter.as_deref() == Some(ch.as_str());
            let row = Rect { x: lx - self.px(8.0), y: ly - self.px(4.0), w: lw + self.px(8.0), h: self.px(22.0) };
            if on {
                self.shape(q, row, with_alpha(t.accent, 0.12 * e), Some(with_alpha(t.accent, 0.6 * e)), [self.px(4.0), 0.0, 0.0, 0.0]);
            }
            let n = format!("{latest}");
            let nw = self.measure(&n, Font::Mono, 9.5, 500, 0.0);
            self.label(q, &n, Font::Mono, 9.5, 500, 0.0, lr - nw, ly + self.px(1.0), with_alpha(t.muted, e));
            let name = self.fit(&format!("#{ch}"), Font::Mono, 11.5, 600, lr - lx - nw - self.px(12.0));
            self.label(q, &name, Font::Mono, 11.5, 600, 0.0, lx, ly, with_alpha(if on { t.accent } else { t.fg }, e));
            self.bus.hits.push((row, crate::ui::bus::BusHit::Channel(ch.clone())));
            ly += self.px(26.0);
        }

        // Right: the messages, oldest to newest, the newest at the bottom.
        let fx = lr + self.px(40.0);
        self.rect(q, Rect { x: fx - self.px(20.0), y: body_top, w: self.px(1.0).max(1.0), h: body_bot - body_top }, with_alpha(t.border, e), 0.0, NO_CLIP);
        let fw = right - fx;
        let size = 11.5;
        let cw = self.measure("0000000000", Font::Mono, size, 400, 0.0) / 10.0;
        let per = ((fw - self.px(14.0)) / cw.max(1.0)).floor().max(10.0) as usize;
        let (head_h, line_h, gap) = (self.px(20.0), self.px(17.0), self.px(16.0));
        let filter = self.bus.filter.clone();
        let msgs: Vec<&crate::comms::Msg> = bus.messages.iter().filter(|m| filter.as_ref().is_none_or(|f| &m.channel == f)).collect();
        let entries: Vec<(&crate::comms::Msg, Vec<String>)> = msgs
            .into_iter()
            .map(|m| {
                let text = m.content.replace("**", "");
                let mut lines = Vec::new();
                for l in text.trim_end().lines() {
                    if l.trim().is_empty() {
                        lines.push(String::new());
                    } else {
                        let lead: String = l.chars().take_while(|c| *c == ' ').collect();
                        lines.extend(wrap_all(l, per.saturating_sub(lead.len()).max(10)).into_iter().map(|w| format!("{lead}{w}")));
                    }
                }
                (m, lines)
            })
            .collect();
        let total: f32 = entries.iter().map(|(_, l)| head_h + l.len() as f32 * line_h + gap).sum();
        let view = body_bot - body_top;
        self.bus.scroll_max = (total - view).max(0.0);
        self.bus.scroll = self.bus.scroll.min(self.bus.scroll_max);
        let clip = [fx - self.px(8.0), body_top, right, body_bot];
        if entries.is_empty() {
            let msg = if filter.is_some() { "Nothing on this channel yet." } else { "No messages yet." };
            self.label(q, msg, Font::Ui, 12.0, 400, 0.0, fx, body_top, with_alpha(t.muted, e));
        }
        let mut ey = body_bot - total.min(view) + if total > view { -(self.bus.scroll_max - self.bus.scroll) } else { 0.0 };
        for (m, lines) in &entries {
            let eh = head_h + lines.len() as f32 * line_h;
            if ey + eh < body_top || ey > body_bot {
                ey += eh + gap;
                continue;
            }
            let col = color_of(&m.author);
            let bar_top = ey.max(body_top);
            let bar_bot = (ey + eh).min(body_bot);
            if bar_bot > bar_top {
                self.rect(q, Rect { x: fx - self.px(10.0), y: bar_top, w: self.px(2.0), h: bar_bot - bar_top }, with_alpha(col, 0.8 * e), 0.0, NO_CLIP);
            }
            // Header: time, channel, who, and whom it names.
            let mut hx = fx;
            let put = |a: &mut Self, q: &mut Vec<Quad>, s: &str, font: Font, size: f32, weight: u16, c: Rgba, hx: &mut f32| {
                let l = a.glyphs.text(s, font, a.px(size), weight, 0.0);
                a.text(q, &l, *hx, ey, with_alpha(c, e), clip);
                *hx += l.width + a.px(8.0);
            };
            put(self, q, &m.hm, Font::Mono, 10.0, 500, t.muted, &mut hx);
            if filter.is_none() {
                put(self, q, &format!("#{}", m.channel), Font::Mono, 10.0, 600, t.accent2, &mut hx);
            }
            put(self, q, &format!("@{}", m.author), Font::Mono, 11.5, 700, col, &mut hx);
            let to: Vec<String> = crate::comms::mentions(&m.content).into_iter().filter(|n| *n != m.author.to_lowercase()).collect();
            if !to.is_empty() {
                put(self, q, "→", Font::Mono, 11.0, 500, t.muted, &mut hx);
                for n in &to {
                    let c = if n == "all" { t.fg } else { color_of(n) };
                    put(self, q, &format!("@{n}"), Font::Mono, 10.5, 600, c, &mut hx);
                }
            }
            let mut ly = ey + head_h;
            for l in lines {
                if ly + line_h >= body_top && ly <= body_bot && !l.is_empty() {
                    let tl = self.glyphs.text(l, Font::Mono, self.px(size), 400, 0.0);
                    self.text(q, &tl, fx, ly, with_alpha(t.fg, 0.92 * e), clip);
                }
                ly += line_h;
            }
            ey += eh + gap;
        }
        if self.bus.scroll > 0.5 {
            let more = "↓ NEWER BELOW";
            let mw = self.measure(more, Font::Mono, 9.0, 600, 1.0);
            self.label(q, more, Font::Mono, 9.0, 600, 1.0, right - mw, foot_y, with_alpha(t.accent, e));
        }
    }

    /// One account's block in the usage overview, from `y` between `x` and
    /// `right`: name, hosts, status, then each limit. Returns the next y.
    fn usage_account(&mut self, q: &mut Vec<Quad>, v: &crate::ui::AccountView, x: f32, right: f32, mut y: f32, e: f32) -> f32 {
        let t = self.theme.clone();
        let row_h = self.px(24.0);
        let head_h = self.px(46.0);
        // The account, where it is signed in (or was), and how old its
        // reading is.
        let away = v.seen.is_some();
        let ncol = if away { mix(t.fg, t.muted, 0.45) } else { t.fg };
        let nw = self.label(q, &v.name, Font::Mono, 12.0, 700, 0.0, x, y, with_alpha(ncol, e));
        let ago = |ms: u64| {
            let m = crate::usage::now_ms().saturating_sub(ms) / 60_000;
            match m {
                0..2 => "NOW".to_string(),
                2..120 => format!("{m}M AGO"),
                120..2880 => format!("{}H AGO", m / 60),
                _ => format!("{}D AGO", m / 1440),
            }
        };
        let status = match (&v.seen, v.is_waiting, &v.reading) {
            (Some((seen, _)), _, _) => format!("SIGNED OUT · SEEN {}", ago(*seen)),
            (None, true, Some((at, _))) => format!("WAITING FOR CLAUDE · LAST READ {}", ago(*at)),
            (None, true, None) => "WAITING FOR CLAUDE CODE TO READ IT".to_string(),
            (None, false, Some((at, _))) => ago(*at),
            (None, false, None) => String::new(),
        };
        let scol = if v.is_waiting { t.busy } else { t.muted };
        let sw = self.measure(&status, Font::Mono, 9.5, 500, 1.2);
        self.label(q, &status, Font::Mono, 9.5, 500, 1.2, right - sw, y + self.px(2.0), with_alpha(scol, e));
        let mut hx = x + nw + self.px(14.0);
        let names: Vec<(String, Rgba)> = match &v.seen {
            Some((_, hosts)) => hosts.iter().map(|n| (n.to_uppercase(), t.muted)).collect(),
            None => v.live.iter().map(|&h| (self.hosts[h].name.to_uppercase(), self.host_color(h))).collect(),
        };
        for (n, col) in names {
            let n = self.fit(&n, Font::Mono, 9.0, 600, (right - sw - self.px(12.0) - hx).max(0.0));
            if n.is_empty() {
                break;
            }
            hx += self.label(q, &n, Font::Mono, 9.0, 600, 1.0, hx, y + self.px(3.0), with_alpha(col, e)) + self.px(10.0);
        }
        y += head_h - self.px(18.0);
        let Some((_, rows)) = &v.reading else {
            self.label(q, "no reading yet", Font::Mono, 10.0, 500, 0.0, x, y, with_alpha(t.muted, e));
            y += row_h + self.px(18.0);
            return y;
        };
        // An old reading's percentages fade; a window that has reset since
        // says so rather than show what it was.
        let dim = if away || v.is_waiting { 0.55 } else { 1.0 };
        for row in rows {
            let reset = row.resets_ms != 0 && row.resets_ms <= crate::usage::now_ms();
            let val = if reset { 0.0 } else { row.pct / 100.0 };
            let left = crate::usage::until(row.resets_ms);
            let tail = if reset {
                "RESET".to_string()
            } else if left.is_empty() {
                format!("{:>3}%", row.pct.round() as i32)
            } else {
                format!("{:>3}%  RESETS IN {left}", row.pct.round() as i32)
            };
            let name = self.fit(&row.label.to_uppercase(), Font::Mono, 10.0, 600, self.px(70.0));
            self.label(q, &name, Font::Mono, 10.0, 600, 0.0, x, y, with_alpha(t.muted, e));
            let tw = self.measure(&tail, Font::Mono, 10.0, 500, 0.0);
            let col = if !reset && (row.severity != "normal" || val > 0.9) { t.alert } else { mix(t.fg, t.muted, 0.3) };
            self.label(q, &tail, Font::Mono, 10.0, 500, 0.0, right - tw, y, with_alpha(col, e * dim));
            let mx = x + self.px(84.0);
            self.meter(q, mx, y + self.px(4.0), right - tw - self.px(16.0) - mx, val);
            y += row_h;
        }
        y += self.px(18.0);
        y
    }

    fn usage_account_h(&self, v: &crate::ui::AccountView) -> f32 {
        self.px(46.0) + v.reading.as_ref().map_or(1, |(_, r)| r.len()) as f32 * self.px(24.0) + self.px(18.0)
    }

    fn help_layer(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let mut ht = self.help_t;
        let e = Self::fade(&mut ht, self.help, dt, 0.18, animating);
        self.help_t = ht;
        if e <= 0.0 {
            return;
        }
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, 0.72 * e), 0.0, NO_CLIP);

        let columns: [&[(&str, &[(&str, &str)])]; 2] = [&[("SESSIONS", KEYS_SESSIONS), ("GROUPS", KEYS_GROUPS)], &[("VIEW", KEYS_VIEW), ("PANES", KEYS_PANES)]];
        let rows = columns.iter().map(|c| c.iter().map(|(_, k)| k.len()).sum::<usize>()).max().unwrap_or(0);
        let pw = self.px(880.0).min(w - self.px(48.0));
        let ph = (self.px(84.0) + self.px(62.0) + rows as f32 * self.px(23.0) + self.px(160.0)).min(h - self.px(48.0));
        let r = Rect { x: ((w - pw) / 2.0).round(), y: ((h - ph) / 2.0 + (1.0 - e) * self.px(14.0)).round(), w: pw, h: ph };
        let c = self.px(18.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad {
            rect: [r.x, r.y + self.px(10.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.6 * e],
            params: [kind::SHADOW, 0.0, 0.0, self.px(24.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.98 * e), None, cuts);
        q.push(Quad {
            rect: [r.x, r.y, r.w, r.h],
            uv: cuts,
            color: with_alpha(t.accent, e),
            color2: with_alpha(t.accent2, e),
            params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });

        let x = r.x + self.px(32.0);
        let right = r.x + r.w - self.px(32.0);
        let mut y = r.y + self.px(26.0);
        let pw2 = self.label(q, "PUNK", Font::Ui, 15.0, 800, 3.4, x, y, with_alpha(t.accent, e));
        let tw = self.label(q, "TERM", Font::Ui, 15.0, 800, 3.4, x + pw2 + self.px(3.4), y, with_alpha(t.fg, e));
        self.meta(q, &["KEYMAP"], x + pw2 + tw + self.px(18.0), y + self.px(4.0), with_alpha(t.muted, e));
        let esc = "ESC  CLOSE";
        let ew = self.measure(esc, Font::Mono, 9.5, 600, 1.2);
        self.label(q, esc, Font::Mono, 9.5, 600, 1.2, right - ew, y + self.px(4.0), with_alpha(t.muted, e));
        y += self.px(36.0);
        self.rect(q, Rect { x, y, w: right - x, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
        y += self.px(22.0);

        let col_w = (right - x - self.px(32.0)) / 2.0;
        let key_w = self.px(136.0);
        for (ci, sections) in columns.into_iter().enumerate() {
            let cx = x + ci as f32 * (col_w + self.px(32.0));
            let mut cy = y;
            for (si, (title, keys)) in sections.iter().enumerate() {
                if si > 0 {
                    cy += self.px(14.0);
                }
                self.meta(q, &[title], cx, cy, with_alpha(t.accent2, e));
                cy += self.px(24.0);
                for (k, v) in keys.iter() {
                    self.label(q, k, Font::Mono, 12.0, 700, 0.0, cx, cy, with_alpha(t.fg, e));
                    let v = self.fit(v, Font::Ui, 12.0, 400, col_w - key_w);
                    self.label(q, &v, Font::Ui, 12.0, 400, 0.0, cx + key_w, cy, with_alpha(mix(t.fg, t.muted, 0.35), e));
                    cy += self.px(23.0);
                }
            }
        }

        // Status legend along the bottom.
        let ly = r.y + r.h - self.px(150.0);
        self.rect(q, Rect { x, y: ly, w: right - x, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
        self.meta(q, &["STATUS"], x, ly + self.px(16.0), with_alpha(t.accent2, e));
        for (i, (s, text)) in LEGEND.iter().enumerate() {
            let cx = x + (i % 2) as f32 * (col_w + self.px(32.0));
            let cy = ly + self.px(48.0) + (i / 2) as f32 * self.px(26.0);
            let col = with_alpha(self.status_color(*s), e);
            let cw = self.chip(q, status_word(*s), col, cx + self.px(64.0), cy, *s == Status::Blocked);
            let _ = cw;
            self.label(q, text, Font::Ui, 12.0, 400, 0.0, cx + key_w, cy - self.px(8.0), with_alpha(mix(t.fg, t.muted, 0.35), e));
        }

        // Current settings.
        let opacity = format!("{}%", (self.opacity * 100.0).round());
        let theme = self.theme_target.name.to_uppercase();
        let sound = self.sound.mode.name().to_uppercase();
        let parts = ["THEME", &theme, "OPACITY", &opacity, "SOUND", &sound];
        self.meta(q, &parts, x, r.y + r.h - self.px(28.0), with_alpha(t.muted, e));
    }

    /// The connect prompt: an input line over suggestions from shell history.
    fn prompt_layer(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let mut pt = self.prompt_t;
        let e = Self::fade(&mut pt, self.prompt.is_some(), dt, 0.16, animating);
        self.prompt_t = pt;
        let Some(p) = self.prompt.as_ref() else { return };
        let (text, sel, group) = (p.text.clone(), p.sel, p.group);
        let matches: Vec<String> = p.matches().into_iter().map(str::to_string).collect();
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, 0.72 * e), 0.0, NO_CLIP);

        let row = self.px(30.0);
        let pw = self.px(720.0).min(w - self.px(48.0));
        let ph = self.px(150.0) + matches.len().max(1) as f32 * row;
        let r = Rect { x: ((w - pw) / 2.0).round(), y: (h * 0.18 + (1.0 - e) * self.px(14.0)).round(), w: pw, h: ph };
        let c = self.px(16.0);
        let cuts = [c, 0.0, c, 0.0];
        q.push(Quad {
            rect: [r.x, r.y + self.px(10.0), r.w, r.h],
            uv: cuts,
            color: [0.0, 0.0, 0.0, 0.6 * e],
            params: [kind::SHADOW, 0.0, 0.0, self.px(24.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.98 * e), None, cuts);
        q.push(Quad {
            rect: [r.x, r.y, r.w, r.h],
            uv: cuts,
            color: with_alpha(t.accent, e),
            color2: with_alpha(t.accent2, e),
            params: [kind::GRADIENT_STROKE, 0.0, self.px(1.0).max(1.0), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });

        let x = r.x + self.px(28.0);
        let right = r.x + r.w - self.px(28.0);
        let mut y = r.y + self.px(24.0);
        let naming = group.is_some();
        if naming {
            self.meta(q, &["GROUP", "NAME IT"], x, y, with_alpha(t.accent2, e));
        } else {
            self.meta(q, &["CONNECT", "JOIN TMUX ON A HOST"], x, y, with_alpha(t.accent2, e));
        }
        let esc = "ESC  CANCEL";
        let ew = self.measure(esc, Font::Mono, 9.5, 600, 1.2);
        self.label(q, esc, Font::Mono, 9.5, 600, 1.2, right - ew, y, with_alpha(t.muted, e));
        y += self.px(24.0);

        // Input line.
        let ib = Rect { x, y, w: right - x, h: self.px(40.0) };
        self.shape(q, ib, with_alpha(t.surface_alt, e), Some(with_alpha(if sel.is_none() { t.accent } else { t.border }, e)), [self.px(8.0), 0.0, 0.0, 0.0]);
        let gx = ib.x + self.px(14.0);
        let gy = ib.y + self.px(12.0);
        let gw = self.label(q, if naming { "name" } else { "ssh" }, Font::Mono, 13.0, 700, 0.0, gx, gy, with_alpha(t.accent, e));
        let tx = gx + gw + self.px(10.0);
        let placeholder = match group.and_then(|g| self.groups.get(g)) {
            Some(g) => format!("{}  (↵ keeps it)", g.name),
            None => "ubuntu@203.0.113.7  or  -i ~/.ssh/key.pem ubuntu@host".to_string(),
        };
        let shown = if text.is_empty() { placeholder } else { text.clone() };
        let shown = self.fit(&shown, Font::Mono, 13.0, 500, ib.x + ib.w - tx - self.px(20.0));
        let tw = self.label(q, &shown, Font::Mono, 13.0, 500, 0.0, tx, gy, with_alpha(if text.is_empty() { t.muted } else { t.fg }, e));
        let cx = if text.is_empty() { tx } else { tx + tw + self.px(2.0) };
        self.rect(q, Rect { x: cx, y: ib.y + self.px(10.0), w: self.px(8.0), h: self.px(20.0) }, with_alpha(t.cursor, 0.85 * e), 0.0, NO_CLIP);
        y += ib.h + self.px(18.0);

        if naming {
            let hint = "↵ SAVE  ·  ROLL IT UP: CLICK ITS HEADER";
            self.label(q, hint, Font::Mono, 9.0, 600, 1.0, x, r.y + r.h - self.px(24.0), with_alpha(t.muted, e));
            return;
        }
        // Suggestions.
        self.meta(q, &["RECENT", "FROM SHELL HISTORY"], x, y, with_alpha(t.muted, e));
        y += self.px(18.0);
        if matches.is_empty() {
            self.label(q, "no matches // ↵ connects to what you typed", Font::Mono, 11.0, 500, 0.0, x, y + self.px(8.0), with_alpha(t.muted, e));
        }
        for (i, m) in matches.iter().enumerate() {
            let rr = Rect { x, y, w: right - x, h: row - self.px(4.0) };
            let on = sel == Some(i);
            if on {
                self.shape(q, rr, with_alpha(t.surface_alt, e), Some(with_alpha(t.accent2, 0.8 * e)), [self.px(6.0), 0.0, 0.0, 0.0]);
                self.rect(q, Rect { x: rr.x, y: rr.y + self.px(6.0), w: self.px(2.0), h: rr.h - self.px(12.0) }, with_alpha(t.accent2, e), 0.0, NO_CLIP);
            }
            let host = crate::tmuxcc::ssh_host_name(m).to_uppercase();
            let hw = self.px(190.0);
            let hs = self.fit(&host, Font::Ui, 11.0, 700, hw - self.px(12.0));
            self.label(q, &hs, Font::Ui, 11.0, 700, 1.0, rr.x + self.px(12.0), rr.y + self.px(7.0), with_alpha(if on { t.fg } else { mix(t.fg, t.muted, 0.3) }, e));
            let ms = self.fit(m, Font::Mono, 11.0, 400, rr.w - hw - self.px(16.0));
            self.label(q, &ms, Font::Mono, 11.0, 400, 0.0, rr.x + hw, rr.y + self.px(7.0), with_alpha(t.muted, e));
            y += row;
        }
        let hint = "↑↓ PICK  ·  TAB FILL  ·  ↵ CONNECT  ·  KEY-BASED SSH ONLY";
        self.label(q, hint, Font::Mono, 9.0, 600, 1.0, x, r.y + r.h - self.px(24.0), with_alpha(t.muted, e));
    }

    /// The right-click menu: a title, then its rows, the hovered one lit.
    fn menu_layer(&mut self, q: &mut Vec<Quad>) {
        let Some(m) = self.menu.as_ref() else { return };
        let (r, rows) = m.rects(self.scale, (self.size.0 as f32, self.size.1 as f32));
        let title = m.title.to_uppercase();
        let items: Vec<(String, bool)> = m.items.iter().map(|i| (i.label.clone(), i.act.is_some())).collect();
        let mark_row = m.items.iter().position(|i| i.act == Some(super::menu::Act::Mark));
        let swatch = m.swatch;
        let current = m.pane.and_then(|id| self.panes.iter().position(|p| p.id == id)).and_then(|i| self.mark_of(i)).map(str::to_string);
        let hover = m.hover;
        let t = self.theme.clone();
        let cut = self.px(8.0);
        q.push(Quad {
            rect: [r.x, r.y + self.px(6.0), r.w, r.h],
            uv: [cut, 0.0, cut, 0.0],
            color: [0.0, 0.0, 0.0, 0.5],
            params: [kind::SHADOW, 0.0, 0.0, self.px(14.0)],
            clip: NO_CLIP,
            ..Default::default()
        });
        self.shape(q, r, with_alpha(t.surface, 0.98), Some(t.border), [cut, 0.0, cut, 0.0]);
        let x = r.x + self.px(14.0);
        let title = self.fit(&title, Font::Ui, 10.0, 700, r.w - self.px(28.0));
        self.label(q, &title, Font::Ui, 10.0, 700, 2.0, x, r.y + self.px(10.0), t.accent);
        for (k, (rr, (label, act))) in rows.iter().zip(items).enumerate() {
            if !act {
                self.rect(q, Rect { x: rr.x + self.px(8.0), y: rr.y + rr.h / 2.0, w: rr.w - self.px(16.0), h: self.px(1.0).max(1.0) }, t.border, 0.0, NO_CLIP);
                continue;
            }
            let on = hover == Some(k);
            if on {
                self.shape(q, *rr, t.surface_alt, None, [self.px(5.0), 0.0, 0.0, 0.0]);
                self.rect(q, Rect { x: rr.x, y: rr.y + self.px(5.0), w: self.px(2.0), h: rr.h - self.px(10.0) }, t.accent, 0.0, NO_CLIP);
            }
            let label = self.fit(&label, Font::Ui, 12.0, 500, rr.w - self.px(20.0));
            self.label(q, &label, Font::Ui, 12.0, 500, 0.0, rr.x + self.px(10.0), rr.y + self.px(6.0), if on { t.fg } else { mix(t.fg, t.muted, 0.25) });
            // The colour row: a swatch per colour, then "none"; the one set
            // ringed, the one under the pointer (or keys) lifted.
            if mark_row == Some(k) {
                for s in 0..=super::MARKS.len() {
                    let b = super::menu::Menu::swatch_rect(*rr, s, self.scale);
                    let name = super::MARKS.get(s).copied();
                    let set = current.as_deref() == name;
                    let lit = on && swatch == s;
                    let cut = [self.px(4.0), 0.0, self.px(4.0), 0.0];
                    if lit {
                        let g = self.px(3.0);
                        let ring = Rect { x: b.x - g, y: b.y - g, w: b.w + 2.0 * g, h: b.h + 2.0 * g };
                        self.shape(q, ring, [0.0; 4], Some(t.fg), [self.px(6.0), 0.0, self.px(6.0), 0.0]);
                    }
                    match name.and_then(|n| self.mark_color(n)) {
                        Some(c) => self.shape(q, b, c, None, cut),
                        // "None": an empty swatch, struck through.
                        None => {
                            self.shape(q, b, [0.0; 4], Some(t.muted), cut);
                            let th = self.px(1.5).max(1.0);
                            self.rect(q, Rect { x: b.x + self.px(3.0), y: b.y + b.h / 2.0 - th / 2.0, w: b.w - self.px(6.0), h: th }, t.muted, 0.0, NO_CLIP);
                        }
                    }
                    // The colour set now: a bar under it.
                    if set && name.is_some() {
                        self.rect(q, Rect { x: b.x, y: b.y + b.h + self.px(3.0), w: b.w, h: self.px(2.0).max(1.0) }, t.fg, 0.0, NO_CLIP);
                    }
                }
            }
        }
    }

    fn toast_layer(&mut self, q: &mut Vec<Quad>, l: &Layout, animating: &mut bool) {
        let Some((msg, at)) = self.toast.clone() else { return };
        let age = at.elapsed().as_secs_f32();
        if age > 1.9 {
            self.toast = None;
            return;
        }
        *animating = true;
        let e = ease_out_cubic((age / 0.18).min(1.0)) * (1.0 - ((age - 1.5) / 0.4).clamp(0.0, 1.0));
        let t = self.theme.clone();
        let k = self.glyphs.text(&msg, Font::Mono, self.px(11.0), 700, self.px(1.4));
        let (w, h) = (k.width + self.px(36.0), self.px(34.0));
        let p = l.panel;
        let r = Rect { x: (p.x + (p.w - w) / 2.0).round(), y: (p.y + p.h - h - self.px(28.0) + (1.0 - e) * self.px(10.0)).round(), w, h };
        let c = (h * 0.4).round();
        self.shape(q, r, with_alpha(t.surface_alt, 0.97 * e), Some(with_alpha(t.accent2, 0.8 * e)), [c, 0.0, c, 0.0]);
        // Separators inside the message render in the accent.
        let mut x = r.x + self.px(18.0);
        let y = r.y + (h - k.height) / 2.0;
        for (i, part) in msg.split(" // ").enumerate() {
            if i > 0 {
                x += self.label(q, " // ", Font::Mono, 11.0, 700, 1.4, x, y, with_alpha(t.accent, e));
            }
            x += self.label(q, part, Font::Mono, 11.0, 700, 1.4, x, y, with_alpha(if i == 0 { t.muted } else { t.fg }, e));
        }
    }

    /// Columns of the dashboard grid at the current window size.
    pub fn overview_cols(&self) -> usize {
        let w = self.size.0 as f32 - self.px(28.0) - self.px(48.0);
        ((w + self.px(14.0)) / (self.px(360.0) + self.px(14.0))).floor().max(1.0) as usize
    }

    pub fn overview_tile_at(&self, x: f32, y: f32) -> Option<usize> {
        self.overview_rects.iter().position(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
    }

    /// Mission control: every session, grouped by host, with a live tail.
    fn overview_layer(&mut self, q: &mut Vec<Quad>, dt: f32, animating: &mut bool) {
        let mut ot = self.overview_t;
        let e = Self::fade(&mut ot, self.overview, dt, 0.2, animating);
        self.overview_t = ot;
        self.overview_rects.clear();
        if e <= 0.0 {
            return;
        }
        let t = self.theme.clone();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        self.rect(q, Rect { x: 0.0, y: 0.0, w, h }, with_alpha(t.bg, (0.6 + 0.4 * self.opacity) * e), 0.0, NO_CLIP);
        q.push(Quad {
            rect: [0.0, 0.0, w, h],
            color: with_alpha(t.muted, 0.14 * e),
            params: [kind::DOTS, self.px(24.0), self.px(1.5), 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });

        let pad = self.px(38.0);
        let x0 = pad;
        let right = w - pad;
        let mut y = self.px(28.0);

        // Top bar.
        let pw = self.label(q, "PUNK", Font::Ui, 15.0, 800, 3.4, x0, y, with_alpha(t.accent, e));
        let tw = self.label(q, "TERM", Font::Ui, 15.0, 800, 3.4, x0 + pw + self.px(3.4), y, with_alpha(t.fg, e));
        let n = self.panes.len();
        let hosts_used = (0..self.hosts.len()).filter(|h| self.panes.iter().any(|p| p.host == *h)).count();
        let ses = format!("{n} SESSIONS");
        let hs = format!("{hosts_used} HOSTS");
        self.meta(q, &["OVERVIEW", &ses, &hs], x0 + pw + tw + self.px(20.0), y + self.px(4.0), with_alpha(t.muted, e));
        let hint = "←↑↓→ SELECT   ⏎ OPEN   ESC CLOSE";
        let hw = self.measure(hint, Font::Mono, 9.5, 600, 1.0);
        self.label(q, hint, Font::Mono, 9.5, 600, 1.0, right - hw, y + self.px(4.0), with_alpha(t.muted, e));
        y += self.px(36.0);
        self.rect(q, Rect { x: x0, y, w: right - x0, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
        q.push(Quad {
            rect: [x0, y - self.px(0.5), self.px(64.0), self.px(2.0)],
            color: with_alpha(t.accent, e),
            color2: with_alpha(t.accent2, e),
            params: [kind::GRADIENT, 0.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Default::default()
        });
        y += self.px(22.0);

        // Size tiles so every host fits on screen.
        let cols = self.overview_cols();
        let gap = self.px(14.0);
        let tile_w = ((right - x0 - gap * (cols as f32 - 1.0)) / cols as f32).floor();
        let rows: usize = (0..self.hosts.len())
            .map(|h| self.panes.iter().filter(|p| p.host == h).count().div_ceil(cols))
            .sum();
        let groups = hosts_used as f32;
        let avail = h - y - self.px(24.0) - groups * self.px(30.0);
        let tile_h = ((avail - gap * rows.saturating_sub(1) as f32) / rows.max(1) as f32).clamp(self.px(92.0), self.px(240.0)).floor();
        let line_h = (self.px(10.5) * 1.35).round();
        let preview_lines = (((tile_h - self.px(70.0)) / line_h).floor().max(0.0)) as usize;

        let since_open = self.overview_opened.elapsed().as_secs_f32();
        let time = self.epoch.elapsed().as_secs_f32();
        let mut rects = vec![Rect::default(); n];
        let mut order = 0usize;
        for host in 0..self.hosts.len() {
            let members: Vec<usize> = (0..n).filter(|&i| self.panes[i].host == host).collect();
            if members.is_empty() {
                continue;
            }
            let hcol = self.host_color(host);
            let num = format!("{:02}", host + 1);
            let name = self.hosts[host].name.to_uppercase();
            let w1 = self.label(q, &num, Font::Mono, 10.0, 700, 0.0, x0, y, with_alpha(hcol, e));
            let nw = self.label(q, &name, Font::Ui, 11.0, 700, 2.6, x0 + w1 + self.px(10.0), y, with_alpha(t.fg, e));
            let cnt = format!("{:02} SES", members.len());
            let cw = self.measure(&cnt, Font::Mono, 9.5, 500, 1.0);
            self.label(q, &cnt, Font::Mono, 9.5, 500, 1.0, right - cw, y, with_alpha(t.muted, e));
            let lx = x0 + w1 + nw + self.px(22.0);
            self.rect(q, Rect { x: lx, y: y + self.px(8.0), w: right - cw - self.px(12.0) - lx, h: self.px(1.0).max(1.0) }, with_alpha(t.border, e), 0.0, NO_CLIP);
            y += self.px(26.0);

            for (k, &i) in members.iter().enumerate() {
                let (col, row) = (k % cols, k / cols);
                let base = Rect { x: x0 + col as f32 * (tile_w + gap), y: y + row as f32 * (tile_h + gap), w: tile_w, h: tile_h };
                rects[i] = base;
                // Tiles cascade in.
                let a = ease_out_cubic(((since_open - order as f32 * 0.018) / 0.26).clamp(0.0, 1.0)) * e;
                if a < 1.0 {
                    *animating = true;
                }
                order += 1;
                let r = Rect { y: base.y + (1.0 - a) * self.px(12.0), ..base };
                self.tile(q, i, r, a, preview_lines, line_h, time);
            }
            y += members.len().div_ceil(cols) as f32 * (tile_h + gap) + self.px(8.0);
        }
        self.overview_rects = rects;
    }

    #[allow(clippy::too_many_arguments)]
    fn tile(&mut self, q: &mut Vec<Quad>, i: usize, r: Rect, a: f32, lines: usize, line_h: f32, time: f32) {
        let t = self.theme.clone();
        let selected = i == self.overview_sel;
        let status = self.ui[i].status;
        let scol = self.status_color(status);
        let cut = self.px(12.0);
        let cuts = [cut, 0.0, cut, 0.0];
        if selected {
            q.push(Quad {
                rect: [r.x - self.px(30.0), r.y - self.px(30.0), r.w + self.px(60.0), r.h + self.px(60.0)],
                color: with_alpha(if status == Status::Shell { t.accent2 } else { scol }, 0.16 * a),
                params: [kind::GLOW, 0.0, 0.0, 0.0],
                clip: NO_CLIP,
                ..Default::default()
            });
        }
        let stroke = if selected {
            t.fg
        } else if status == Status::Shell {
            t.border
        } else {
            with_alpha(scol, 0.5)
        };
        self.shape(q, r, with_alpha(t.surface, 0.96 * a), Some(with_alpha(stroke, a)), cuts);
        if status == Status::Blocked {
            let breathe = 0.5 + 0.5 * (time * std::f32::consts::TAU / 1.8).sin();
            self.shape(q, r, with_alpha(t.alert, (0.04 + 0.05 * breathe) * a), Some(with_alpha(t.alert, (0.4 + 0.5 * breathe) * a)), cuts);
            self.wake_tick(BREATHE_FPS);
        }

        let p = &self.panes[i];
        let title = if p.title.is_empty() { p.subtitle.clone() } else { super::clean_title(&p.title) };
        let x = r.x + self.px(16.0);
        let right = r.x + r.w - self.px(14.0);
        let top = r.y + self.px(12.0);
        let num = format!("{:02}", i + 1);
        self.label(q, &num, Font::Mono, 11.0, 800, 0.0, x, top + self.px(1.0), with_alpha(if selected { t.accent } else { t.muted }, a));

        let cy = top + self.px(9.0);
        let mut chip_w = 0.0;
        if status != Status::Shell {
            chip_w = self.chip(q, status_word(status), with_alpha(scol, a), right, cy, status == Status::Blocked);
            if status == Status::Working {
                let f = SPINNER[((time * 12.0) as usize) % SPINNER.len()];
                let k = self.glyphs.text(f, Font::Mono, self.px(13.0), 400, 0.0);
                self.text(q, &k, right - chip_w - self.px(6.0) - k.width, cy - k.height / 2.0, with_alpha(scol, a), NO_CLIP);
                chip_w += self.px(20.0);
            }
        }
        let tx = x + self.px(30.0);
        let title = self.fit(&title, Font::Ui, 13.5, 650, right - chip_w - self.px(12.0) - tx);
        self.label(q, &title, Font::Ui, 13.5, 650, 0.0, tx, top, with_alpha(t.fg, a));

        let sub = self.ui[i].sub_shown.clone();
        let sub_col = match status {
            Status::Shell | Status::Idle => t.muted,
            s => self.status_color(s),
        };
        let sub = self.fit(&sub, Font::Mono, 10.5, 500, right - tx);
        self.label(q, &sub, Font::Mono, 10.5, 500, 0.0, tx, top + self.px(22.0), with_alpha(sub_col, 0.9 * a));

        if lines == 0 {
            return;
        }
        let dy = top + self.px(46.0);
        self.rect(q, Rect { x, y: dy, w: right - x, h: self.px(1.0).max(1.0) }, with_alpha(t.border, a), 0.0, NO_CLIP);
        let tail = self.preview(i, lines);
        let clip = [x, dy, right, r.y + r.h - self.px(6.0)];
        let mut ly = dy + self.px(8.0);
        let count = tail.len();
        for (k, line) in tail.iter().enumerate() {
            // The newest line reads brightest.
            let c = if k + 1 == count { mix(t.fg, t.muted, 0.15) } else { mix(t.fg, t.muted, 0.55) };
            let l = self.glyphs.text(line, Font::Mono, self.px(10.5), 400, 0.0);
            self.text(q, &l, x, ly, with_alpha(c, a), clip);
            ly += line_h;
        }
    }
}

/// Greedy word wrap to `per` characters, at most `max` lines (the last
/// ending in an ellipsis when cut).
/// A duration, short: 45S, 12M, 3H, 2D.
fn span(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}S"),
        60..3600 => format!("{}M", s / 60),
        3600..172_800 => format!("{}H", s / 3600),
        _ => format!("{}D", s / 86_400),
    }
}

/// Wrap `text` at `per` chars a line, all of it: a word longer than a line
/// (a path, a URL) is broken across lines rather than cut.
fn wrap_all(text: &str, per: usize) -> Vec<String> {
    let per = per.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for w in text.split_whitespace() {
        let n = cur.chars().count();
        let wn = w.chars().count();
        if n > 0 && n + 1 + wn > per {
            out.push(std::mem::take(&mut cur));
        }
        if wn > per {
            let cs: Vec<char> = w.chars().collect();
            let mut chunks: Vec<String> = cs.chunks(per).map(|c| c.iter().collect()).collect();
            cur = chunks.pop().unwrap_or_default();
            out.extend(chunks);
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn wrap(text: &str, per: usize, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut words = text.split_whitespace().peekable();
    while let Some(w) = words.next() {
        let w: String = if w.chars().count() > per { w.chars().take(per - 1).chain(['…']).collect() } else { w.to_string() };
        if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > per {
            out.push(std::mem::take(&mut cur));
            if out.len() == max {
                let last = out.last_mut().unwrap();
                if last.chars().count() >= per {
                    *last = last.chars().take(per - 1).collect();
                }
                last.push('…');
                return out;
            }
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&w);
        let _ = words.peek();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::wrap_all;

    #[test]
    fn wraps_everything() {
        assert_eq!(wrap_all("one two three", 7), ["one two", "three"]);
        // A word longer than a line is broken, not cut.
        assert_eq!(wrap_all("see /a/very/long/path ok", 8), ["see", "/a/very/", "long/pat", "h ok"]);
        assert!(wrap_all("   ", 5).is_empty());
    }
}
