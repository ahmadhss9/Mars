//! Clipboard history page: tracks recent copied text (skipping excluded
//! password-manager entries), persisted in `clipboard.txt`.

use std::time::{Duration, Instant};

use crate::gfx::{Align, DrawCtx, Point, Rect, TextStyle, Weight};
use crate::pages::{Host, Mouse, Page};
use crate::store;
use crate::theme;
use crate::worker::Waker;

const FILE: &str = "clipboard.txt";
const MAX_ITEMS: usize = 30;
const MAX_CHARS: usize = 10_000;
const ROW_H: f32 = 22.0;
const PAD_X: f32 = 8.0;
const DEL_W: f32 = 22.0;
const COPIED_W: f32 = 44.0;
const COPIED_DURATION: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Row(usize),
    Delete(usize),
}

impl Hit {
    fn row(self) -> usize {
        match self {
            Hit::Row(i) | Hit::Delete(i) => i,
        }
    }
}

fn escape_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn single_line_preview(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(256));
    let mut prev_space = false;
    for ch in s.chars() {
        let mapped = if matches!(ch, '\n' | '\r' | '\t') { ' ' } else { ch };
        if mapped == ' ' {
            if !out.is_empty() && !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out
}

pub struct ClipboardPage {
    items: Vec<String>,
    last_seq: u32,
    scroll: f32,
    view_h: f32,
    hover: Option<Hit>,
    copied: Option<(usize, Instant)>,
}

impl ClipboardPage {
    pub fn new(_waker: Waker) -> Self {
        let mut items: Vec<String> = store::read_lines(FILE)
            .into_iter()
            .map(|line| unescape_line(&line))
            .filter(|text| !text.trim().is_empty() && text.chars().count() <= MAX_CHARS)
            .collect();
        items.truncate(MAX_ITEMS);
        Self {
            items,
            last_seq: crate::clipboard::sequence(),
            scroll: 0.0,
            view_h: theme::BODY_H,
            hover: None,
            copied: None,
        }
    }

    fn save(&self) {
        let lines: Vec<String> = self.items.iter().map(|s| escape_line(s)).collect();
        let _ = store::write_lines(FILE, &lines);
    }

    fn max_scroll(&self) -> f32 {
        (self.items.len() as f32 * ROW_H - self.view_h).max(0.0)
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    fn row_rect(area: Rect, i: usize, scroll: f32) -> Rect {
        Rect::new(area.x, area.y + i as f32 * ROW_H - scroll, area.w, ROW_H)
    }

    fn hit(&self, p: Point, area: Rect) -> Option<Hit> {
        if !area.contains(p) {
            return None;
        }
        let i = ((p.y - area.y + self.scroll) / ROW_H).floor();
        if i < 0.0 || i as usize >= self.items.len() {
            return None;
        }
        let i = i as usize;
        let row = Self::row_rect(area, i, self.scroll);
        Some(if p.x >= row.right() - DEL_W {
            Hit::Delete(i)
        } else {
            Hit::Row(i)
        })
    }

    fn push_item(&mut self, text: String) -> bool {
        if self.items.first().is_some_and(|first| first == &text) {
            return false;
        }
        self.items.retain(|item| item != &text);
        self.items.insert(0, text);
        self.items.truncate(MAX_ITEMS);
        self.copied = None;
        self.clamp_scroll();
        self.save();
        true
    }

    fn remove(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        self.items.remove(i);
        match self.copied {
            Some((c, _)) if c == i => self.copied = None,
            Some((c, until)) if c > i => self.copied = Some((c - 1, until)),
            _ => {}
        }
        self.clamp_scroll();
        self.save();
    }

    fn press(&mut self, p: Point, area: Rect) -> bool {
        match self.hit(p, area) {
            Some(Hit::Delete(i)) => {
                self.remove(i);
                self.hover = self.hit(p, area);
                true
            }
            Some(Hit::Row(i)) => {
                let Some(text) = self.items.get(i).cloned() else {
                    return false;
                };
                if crate::clipboard::set_text(&text) {
                    // Skip the sequence bump caused by writing to the clipboard ourselves.
                    self.last_seq = crate::clipboard::sequence();
                    self.copied = Some((i, Instant::now() + COPIED_DURATION));
                }
                true
            }
            None => false,
        }
    }
}

impl Page for ClipboardPage {
    fn title(&self) -> String {
        "Clipboard".to_string()
    }

    fn tick(&mut self) -> bool {
        let mut redraw = false;
        let now = Instant::now();
        if self.copied.is_some_and(|(_, until)| now >= until) {
            self.copied = None;
            redraw = true;
        }
        let seq = crate::clipboard::sequence();
        if seq != self.last_seq {
            self.last_seq = seq;
            if !crate::clipboard::excluded_from_history() {
                if let Some(text) = crate::clipboard::get_text() {
                    if !text.trim().is_empty() && text.chars().count() <= MAX_CHARS && self.push_item(text) {
                        redraw = true;
                    }
                }
            }
        }
        redraw
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        self.view_h = area.h;
        self.clamp_scroll();

        if self.items.is_empty() {
            ctx.text(
                "Copy something - it shows up here",
                area,
                TextStyle::new(12.0, Weight::Regular, theme::TEXT_DIM).align(Align::Center),
            );
            return;
        }

        let now = Instant::now();
        let copied_row = self.copied.and_then(|(i, until)| (now < until).then_some(i));
        let hovered_row = self.hover.map(Hit::row);

        ctx.push_clip(area);
        let first = (self.scroll / ROW_H).floor().max(0.0) as usize;
        for i in first..self.items.len() {
            let row = Self::row_rect(area, i, self.scroll);
            if row.y >= area.bottom() {
                break;
            }
            let hovered = hovered_row == Some(i);
            if hovered {
                ctx.fill_rect(row.inset(0.0, 1.0), 6.0, theme::CARD_HOVER);
            }

            let show_copied = copied_row == Some(i);
            let right_reserve = match (hovered, show_copied) {
                (true, true) => DEL_W + COPIED_W,
                (false, true) => COPIED_W + PAD_X,
                (true, false) => DEL_W,
                (false, false) => PAD_X,
            };

            let text_rect = Rect::new(
                row.x + PAD_X,
                row.y,
                (row.w - PAD_X - right_reserve).max(0.0),
                ROW_H,
            );
            let preview = single_line_preview(&self.items[i]);
            ctx.text(&preview, text_rect, TextStyle::new(12.0, Weight::Regular, theme::TEXT));

            if show_copied {
                let copied_rect = Rect::new(row.right() - right_reserve, row.y, COPIED_W, ROW_H);
                ctx.text(
                    "Copied",
                    copied_rect,
                    TextStyle::new(11.0, Weight::Medium, theme::ACCENT).align(Align::Right),
                );
            }

            if hovered {
                let del = Rect::new(row.right() - DEL_W, row.y, DEL_W, ROW_H);
                let color = if self.hover == Some(Hit::Delete(i)) {
                    theme::DANGER
                } else {
                    theme::TEXT_DIM
                };
                ctx.text("\u{E711}", del, TextStyle::icon(9.0, color));
            }
        }
        ctx.pop_clip();
    }

    fn on_mouse(&mut self, ev: Mouse, area: Rect, _host: &mut Host) -> bool {
        self.view_h = area.h;
        match ev {
            Mouse::Move(p) => {
                let hit = self.hit(p, area);
                let changed = hit != self.hover;
                self.hover = hit;
                changed
            }
            Mouse::Leave => self.hover.take().is_some(),
            Mouse::Down(p) | Mouse::DoubleClick(p) => self.press(p, area),
            Mouse::Wheel(p, delta) => {
                if !area.contains(p) {
                    return false;
                }
                let before = self.scroll;
                self.scroll -= delta * ROW_H;
                self.clamp_scroll();
                self.hover = self.hit(p, area);
                self.scroll != before
            }
            Mouse::Up(_) => false,
        }
    }
}
