//! Comments → ASS, for mpv to draw with libass as a secondary subtitle (the
//! video's own subtitles stay as they are). Scrolling comments get lanes so
//! they never overlap: a comment waits for a lane whose last comment has
//! fully entered the screen and will not be caught up; with no free lane it
//! is left out (counted). Top and bottom comments stay for a few seconds in
//! their own lanes. Time offset is not baked in: mpv's
//! `secondary-sub-delay` applies it, so it can change while playing.

use super::{Comment, Mode};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub const PLAY_RES_X: f64 = 1920.0;
pub const PLAY_RES_Y: f64 = 1080.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    pub font: String,
    /// in a 1080-line frame
    pub font_size: u32,
    /// 0.1 – 1.0
    pub opacity: f64,
    /// seconds a scrolling comment takes to cross the screen
    pub scroll_secs: f64,
    /// seconds a top/bottom comment stays
    pub fixed_secs: f64,
    /// share of the screen height scrolling comments may use (from the top)
    pub area: f64,
    pub outline: f64,
}

impl Default for Style {
    fn default() -> Self {
        Style { font: "Microsoft YaHei".into(), font_size: 48, opacity: 0.8, scroll_secs: 8.0, fixed_secs: 4.0, area: 0.75, outline: 1.5 }
    }
}

impl Style {
    /// Keep what the owner typed within sane bounds.
    pub fn clamped(mut self) -> Style {
        self.font_size = self.font_size.clamp(16, 120);
        self.opacity = if self.opacity.is_finite() { self.opacity.clamp(0.1, 1.0) } else { 0.8 };
        self.scroll_secs = if self.scroll_secs.is_finite() { self.scroll_secs.clamp(3.0, 20.0) } else { 8.0 };
        self.fixed_secs = if self.fixed_secs.is_finite() { self.fixed_secs.clamp(1.0, 10.0) } else { 4.0 };
        self.area = if self.area.is_finite() { self.area.clamp(0.1, 1.0) } else { 0.75 };
        self.outline = if self.outline.is_finite() { self.outline.clamp(0.0, 4.0) } else { 1.5 };
        if self.font.trim().is_empty() || self.font.contains([',', '\n', '\r']) {
            self.font = Style::default().font;
        }
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rendered {
    pub ass: String,
    pub shown: usize,
    /// left out: no free lane at their time (too dense)
    pub dropped: usize,
}

fn ts(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

/// Rough width of a line in the 1920-wide frame: full-width characters
/// count one font size, others a little over half.
pub fn text_width(text: &str, size: f64) -> f64 {
    text.chars().map(|c| if (c as u32) < 0x2E80 { size * 0.55 } else { size }).sum()
}

/// Make comment text safe inside an ASS Dialogue line.
pub fn escape(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| match c {
            '{' => '｛',
            '}' => '｝',
            '\\' => '＼',
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(100)
        .collect();
    t.trim().to_string()
}

fn bgr(rgb: u32) -> String {
    let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
    format!("&H{b:02X}{g:02X}{r:02X}&")
}

struct Lane {
    /// when the last comment's tail is fully on screen
    entered_at: f64,
    /// when the last comment leaves on the left
    leaves_at: f64,
}

pub fn render(comments: &[Comment], style: &Style) -> Rendered {
    let st = style.clone().clamped();
    let size = st.font_size as f64;
    let line_h = size + 6.0;
    let alpha = ((1.0 - st.opacity) * 255.0).round() as u8;
    let mut ass = String::new();
    let _ = write!(
        ass,
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {PLAY_RES_X}\nPlayResY: {PLAY_RES_Y}\nWrapStyle: 2\nScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Danmaku,{},{},&H{alpha:02X}FFFFFF,&H{alpha:02X}FFFFFF,&H{alpha:02X}000000,&H{alpha:02X}000000,0,0,0,0,100,100,0,0,1,{},0,7,0,0,0,1\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        st.font, st.font_size, st.outline
    );
    let scroll_lanes = ((PLAY_RES_Y * st.area) / line_h).floor().max(1.0) as usize;
    let fixed_lanes = ((PLAY_RES_Y * 0.5) / line_h).floor().max(1.0) as usize;
    let mut lanes: Vec<Option<Lane>> = (0..scroll_lanes).map(|_| None).collect();
    let mut top: Vec<f64> = vec![f64::MIN; fixed_lanes];
    let mut bottom: Vec<f64> = vec![f64::MIN; fixed_lanes];
    let mut out = Rendered::default();
    let mut sorted: Vec<&Comment> = comments.iter().collect();
    sorted.sort_by(|a, b| a.time.total_cmp(&b.time));
    for c in sorted {
        let text = escape(&c.text);
        if text.is_empty() {
            continue;
        }
        let w = text_width(&text, size);
        let colour = if c.color == 0xffffff { String::new() } else { format!("\\c{}", bgr(c.color)) };
        let t = c.time;
        match c.mode {
            Mode::Scroll => {
                let speed = (PLAY_RES_X + w) / st.scroll_secs;
                let reach_left = PLAY_RES_X / speed; // seconds until its head reaches x = 0
                let free = lanes.iter().position(|l| match l {
                    None => true,
                    Some(l) => t >= l.entered_at && l.leaves_at - t <= reach_left,
                });
                let Some(i) = free else {
                    out.dropped += 1;
                    continue;
                };
                lanes[i] = Some(Lane { entered_at: t + w / speed, leaves_at: t + st.scroll_secs });
                let y = (i as f64 * line_h).round();
                let _ = writeln!(
                    ass,
                    "Dialogue: 0,{},{},Danmaku,,0,0,0,,{{\\move({},{y},{},{y}){colour}}}{text}",
                    ts(t),
                    ts(t + st.scroll_secs),
                    PLAY_RES_X as i64,
                    -(w.ceil() as i64)
                );
            }
            Mode::Top | Mode::Bottom => {
                let slots = if c.mode == Mode::Top { &mut top } else { &mut bottom };
                let Some(i) = slots.iter().position(|end| *end <= t) else {
                    out.dropped += 1;
                    continue;
                };
                slots[i] = t + st.fixed_secs;
                let (an, y) = if c.mode == Mode::Top { (8, (i as f64 * line_h).round()) } else { (2, (PLAY_RES_Y - i as f64 * line_h).round()) };
                let _ = writeln!(
                    ass,
                    "Dialogue: 1,{},{},Danmaku,,0,0,0,,{{\\an{an}\\pos({},{y}){colour}}}{text}",
                    ts(t),
                    ts(t + st.fixed_secs),
                    (PLAY_RES_X / 2.0) as i64
                );
            }
        }
        out.shown += 1;
    }
    out.ass = ass;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(time: f64, mode: Mode, text: &str) -> Comment {
        Comment { time, mode, color: 0xffffff, text: text.into() }
    }

    #[test]
    fn times_and_colours() {
        assert_eq!(ts(0.0), "0:00:00.00");
        assert_eq!(ts(3723.456), "1:02:03.46");
        assert_eq!(bgr(0xff0000), "&H0000FF&");
        assert_eq!(bgr(0x123456), "&H563412&");
    }

    #[test]
    fn text_cannot_break_out_of_its_line() {
        assert_eq!(escape("a{\\pos(0,0)}b\nc"), "a｛＼pos(0,0)｝b c");
        let r = render(&[c(1.0, Mode::Scroll, "}{\\an5\\fs200}boom")], &Style::default());
        let line = r.ass.lines().find(|l| l.starts_with("Dialogue")).unwrap();
        assert_eq!(line.matches('{').count(), 1, "only our own override block: {line}");
        assert!(!line.contains("\\fs200"));
    }

    #[test]
    fn scrolling_comments_never_share_a_lane_too_early() {
        // 40 comments in one second: they spread over lanes, none overlaps
        let cs: Vec<Comment> = (0..40).map(|i| c(10.0 + i as f64 * 0.025, Mode::Scroll, "弹幕测试弹幕测试")).collect();
        let st = Style::default();
        let r = render(&cs, &st);
        assert_eq!(r.shown + r.dropped, 40);
        let ys: Vec<i64> = r
            .ass
            .lines()
            .filter(|l| l.contains("\\move("))
            .map(|l| l.split("\\move(").nth(1).unwrap().split(',').nth(1).unwrap().parse().unwrap())
            .collect();
        let mut uniq = ys.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), ys.len(), "within one second every comment needs its own lane: {ys:?}");
        // all inside the scrolling area
        assert!(ys.iter().all(|y| (*y as f64) < PLAY_RES_Y * st.area));
        // a lane frees up again once its comment is far enough
        let later = render(&[c(0.0, Mode::Scroll, "a"), c(5.0, Mode::Scroll, "b")], &st);
        let lines: Vec<&str> = later.ass.lines().filter(|l| l.contains("\\move(")).collect();
        assert!(lines[0].contains(",0)}") || lines[0].contains(",0,"), "{lines:?}");
        assert!(lines.iter().all(|l| l.contains("\\move(1920,0,")), "both in the first lane: {lines:?}");
    }

    #[test]
    fn too_dense_is_dropped_not_overlapped() {
        let cs: Vec<Comment> = (0..500).map(|i| c(1.0 + i as f64 * 0.001, Mode::Scroll, "满屏")).collect();
        let r = render(&cs, &Style::default());
        assert!(r.dropped > 0);
        assert_eq!(r.shown, r.ass.lines().filter(|l| l.starts_with("Dialogue")).count());
    }

    #[test]
    fn top_and_bottom_comments_stay_centred() {
        let r = render(&[c(2.0, Mode::Top, "上"), c(2.0, Mode::Top, "上2"), c(3.0, Mode::Bottom, "下")], &Style::default());
        let d: Vec<&str> = r.ass.lines().filter(|l| l.starts_with("Dialogue")).collect();
        assert!(d[0].contains("\\an8\\pos(960,0)") && d[0].contains("0:00:02.00,0:00:06.00"), "{d:?}");
        assert!(d[1].contains("\\an8\\pos(960,54)"), "second top lane: {d:?}");
        assert!(d[2].contains("\\an2\\pos(960,1080)"));
    }

    #[test]
    fn style_is_kept_sane() {
        let s = Style { font: "Evil,Font".into(), font_size: 5, opacity: f64::NAN, scroll_secs: 999.0, ..Style::default() }.clamped();
        assert_eq!(s.font, "Microsoft YaHei");
        assert_eq!(s.font_size, 16);
        assert_eq!(s.opacity, 0.8);
        assert_eq!(s.scroll_secs, 20.0);
        let r = render(&[c(0.0, Mode::Scroll, "x")], &Style { opacity: 0.5, ..Style::default() });
        assert!(r.ass.contains("&H80FFFFFF"), "alpha from opacity");
    }
}
