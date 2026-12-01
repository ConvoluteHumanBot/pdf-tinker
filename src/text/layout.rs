//! Grouping glyphs into spans and arranging spans into lines.
//!
//! Coordinates are handled in a *baseline frame*: user space rotated so
//! that the text direction becomes the positive `u` axis and "up" the
//! positive `v` axis. This makes rotated text behave like horizontal text.

use std::collections::BTreeMap;

use super::{ReadingOrder, TextOptions, TextSpan};
use crate::content::GlyphInfo;
use crate::geom::{Point, Rect};

/// Ascent and descent as fractions of the font size, used for bounding boxes.
const ASCENT: f64 = 0.8;
const DESCENT: f64 = 0.2;

#[derive(Debug, Clone)]
pub(crate) struct RawSpan {
    text: String,
    /// Baseline direction in whole degrees, `0..360`.
    angle: i32,
    /// Start and end along the baseline.
    u0: f64,
    u1: f64,
    /// Baseline position perpendicular to the text direction.
    v: f64,
    size: f64,
    font_name: String,
}

fn to_frame(p: Point, angle: i32) -> (f64, f64) {
    let (sin, cos) = f64::from(angle).to_radians().sin_cos();
    (p.x * cos + p.y * sin, -p.x * sin + p.y * cos)
}

fn from_frame(u: f64, v: f64, angle: i32) -> Point {
    let (sin, cos) = f64::from(angle).to_radians().sin_cos();
    Point::new(u * cos - v * sin, u * sin + v * cos)
}

impl RawSpan {
    pub(crate) fn into_span(self) -> TextSpan {
        let (bottom, top) = (self.v - DESCENT * self.size, self.v + ASCENT * self.size);
        let corners = [
            from_frame(self.u0, bottom, self.angle),
            from_frame(self.u1, bottom, self.angle),
            from_frame(self.u1, top, self.angle),
            from_frame(self.u0, top, self.angle),
        ];
        TextSpan {
            text: self.text,
            bbox: Rect::bounding(&corners),
            font_size: self.size,
            font_name: self.font_name,
            angle: f64::from(self.angle),
        }
    }

    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// Collects glyphs into spans.
pub(crate) struct SpanCollector<'o> {
    options: &'o TextOptions,
    spans: Vec<RawSpan>,
    current: Option<RawSpan>,
    last_angle: i32,
}

impl<'o> SpanCollector<'o> {
    pub(crate) fn new(options: &'o TextOptions) -> Self {
        SpanCollector {
            options,
            spans: Vec::new(),
            current: None,
            last_angle: 0,
        }
    }

    pub(crate) fn add(&mut self, g: &GlyphInfo<'_>) {
        if g.render_mode == 3 && !self.options.include_invisible {
            return;
        }
        let size = g.font_size;
        if !(size.is_finite() && size > 0.0) {
            return;
        }
        let (dx, dy) = (g.end.x - g.origin.x, g.end.y - g.origin.y);
        let angle = if dx.hypot(dy) > 1e-9 {
            (dy.atan2(dx).to_degrees().round() as i32).rem_euclid(360)
        } else {
            self.last_angle
        };
        self.last_angle = angle;
        let (u0, v) = to_frame(g.origin, angle);
        let (u1, _) = to_frame(g.end, angle);
        if !(u0.is_finite() && u1.is_finite() && v.is_finite()) {
            return;
        }

        if let Some(cur) = &mut self.current {
            let same_line = cur.angle == angle && (v - cur.v).abs() <= 0.3 * size.max(cur.size);
            let gap = u0 - cur.u1;
            let threshold = self.options.word_gap * size.max(cur.size);
            if same_line && gap > -0.5 * size && gap <= threshold {
                cur.text.push_str(g.text);
                cur.u1 = cur.u1.max(u1);
                return;
            }
        }
        self.flush();
        self.current = Some(RawSpan {
            text: g.text.to_owned(),
            angle,
            u0,
            u1: u1.max(u0),
            v,
            size,
            font_name: g.font_name.to_owned(),
        });
    }

    fn flush(&mut self) {
        if let Some(span) = self.current.take() {
            if !span.is_blank() {
                self.spans.push(span);
            }
        }
    }

    pub(crate) fn finish(mut self) -> Vec<RawSpan> {
        self.flush();
        self.spans
    }
}

fn same_line(a: &RawSpan, b: &RawSpan, tolerance: f64) -> bool {
    a.angle == b.angle && (a.v - b.v).abs() <= tolerance * a.size.max(b.size)
}

/// Whether a space must be inserted between consecutive spans `a` and `b`.
fn needs_space(a: &RawSpan, b: &RawSpan, word_gap: f64) -> bool {
    let size = a.size.max(b.size);
    let gap = b.u0 - a.u1;
    let separated = gap > word_gap * size || gap < -size;
    separated && !a.text.ends_with(char::is_whitespace) && !b.text.starts_with(char::is_whitespace)
}

/// Arranges spans into plain text.
pub(crate) fn arrange(spans: Vec<RawSpan>, options: &TextOptions) -> String {
    let lines = match options.reading_order {
        ReadingOrder::ContentStream => stream_lines(spans),
        ReadingOrder::Positional => positional_lines(spans),
    };
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let start = out.len();
        let mut prev: Option<&RawSpan> = None;
        for span in line {
            if let Some(p) = prev {
                if needs_space(p, span, options.word_gap) {
                    out.push(' ');
                }
            }
            out.push_str(&span.text);
            prev = Some(span);
        }
        let trimmed = out[start..].trim_end().len();
        out.truncate(start + trimmed);
    }
    out
}

/// Lines in content-stream order: a new line starts whenever the baseline changes.
fn stream_lines(spans: Vec<RawSpan>) -> Vec<Vec<RawSpan>> {
    let mut lines: Vec<Vec<RawSpan>> = Vec::new();
    for span in spans {
        match lines.last_mut() {
            Some(line) if line.last().is_some_and(|p| same_line(p, &span, 0.3)) => line.push(span),
            _ => lines.push(vec![span]),
        }
    }
    lines
}

/// Lines sorted top to bottom, spans left to right. Each text direction is
/// laid out separately, horizontal text first.
fn positional_lines(spans: Vec<RawSpan>) -> Vec<Vec<RawSpan>> {
    let mut by_angle: BTreeMap<i32, Vec<RawSpan>> = BTreeMap::new();
    for span in spans {
        by_angle.entry(span.angle).or_default().push(span);
    }
    let mut lines = Vec::new();
    for (_, mut group) in by_angle {
        // Top first (larger v), then left to right; stable for ties.
        group.sort_by(|a, b| b.v.total_cmp(&a.v).then(a.u0.total_cmp(&b.u0)));
        let mut group_lines: Vec<(f64, f64, Vec<RawSpan>)> = Vec::new();
        for span in group {
            match group_lines.last_mut() {
                Some((top_v, size, line)) if *top_v - span.v <= 0.5 * size.max(span.size) => {
                    line.push(span);
                }
                _ => group_lines.push((span.v, span.size, vec![span])),
            }
        }
        for (_, _, mut line) in group_lines {
            line.sort_by(|a, b| a.u0.total_cmp(&b.u0));
            // Drop duplicates drawn at (almost) the same place: "fake bold"
            // made by painting the same text twice with a tiny offset.
            line.dedup_by(|b, a| {
                b.text == a.text && (b.u0 - a.u0).abs() < 0.2 * a.size && (b.v - a.v).abs() < 0.2 * a.size
            });
            lines.push(line);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, u0: f64, u1: f64, v: f64) -> RawSpan {
        RawSpan {
            text: text.to_owned(),
            angle: 0,
            u0,
            u1,
            v,
            size: 10.0,
            font_name: String::new(),
        }
    }

    #[test]
    fn positional_sorts_lines_and_spans() {
        let spans = vec![
            span("world", 50.0, 80.0, 700.0),
            span("second", 10.0, 40.0, 688.0),
            span("hello", 10.0, 40.0, 701.0),
        ];
        assert_eq!(arrange(spans, &TextOptions::default()), "hello world\nsecond");
    }

    #[test]
    fn content_stream_order_is_preserved() {
        let spans = vec![span("b", 10.0, 20.0, 600.0), span("a", 10.0, 20.0, 700.0)];
        let opts = TextOptions::default().with_reading_order(ReadingOrder::ContentStream);
        assert_eq!(arrange(spans, &opts), "b\na");
    }

    #[test]
    fn adjacent_spans_are_joined_without_space() {
        let spans = vec![span("foo", 10.0, 20.0, 700.0), span("bar", 20.5, 30.0, 700.0)];
        assert_eq!(arrange(spans, &TextOptions::default()), "foobar");
    }

    #[test]
    fn rotated_frame_round_trip() {
        let p = Point::new(3.0, 4.0);
        let (u, v) = to_frame(p, 90);
        let back = from_frame(u, v, 90);
        assert!((back.x - p.x).abs() < 1e-9 && (back.y - p.y).abs() < 1e-9);
    }
}
