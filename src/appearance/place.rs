//! Drawing an annotation's appearance stream into page content: where it
//! goes (ISO 32000-1 12.5.5, and 12.5.3 for NoRotate), and the small helpers
//! the drawing operators need. Shared by form flattening (`form::flatten`)
//! and by appending pages with flattened annotations (`append`).

use crate::document::Document;
use crate::geom::Rect;
use crate::object::{Dict, Object};

/// Numbers of an array entry of `dict`, if it has exactly `N` finite ones.
pub(crate) fn numbers<'a, const N: usize>(doc: &Document<'a>, dict: &Dict<'a>, k: &str) -> Option<[f64; N]> {
    let Ok(Object::Array(items)) = doc.deref(dict.get(k)?) else {
        return None;
    };
    let values: Vec<f64> = items.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
    let values: [f64; N] = values.try_into().ok()?;
    values.iter().all(|v| v.is_finite()).then_some(values)
}

/// The matrix that draws an appearance (its `/BBox` transformed by its
/// `/Matrix`) fitted to the annotation's rectangle (ISO 32000-1 12.5.5), in
/// page space. `None` for an empty box or rectangle.
pub(crate) fn placement<'a>(doc: &Document<'a>, appearance: &Dict<'a>, rect: Rect) -> Option<[f64; 6]> {
    let [x0, y0, x1, y1] = numbers::<4>(doc, appearance, "BBox")?;
    let [a, b, c, d, e, f] = numbers::<6>(doc, appearance, "Matrix").unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let corners = [(x0, y0), (x0, y1), (x1, y0), (x1, y1)].map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
    let bounds = Rect::new(
        corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
        corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
        corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
    );
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !(ok(bounds.width()) && ok(bounds.height()) && ok(rect.width()) && ok(rect.height())) {
        return None;
    }
    let sx = rect.width() / bounds.width();
    let sy = rect.height() / bounds.height();
    let m = [sx, 0.0, 0.0, sy, rect.x0 - sx * bounds.x0, rect.y0 - sy * bounds.y0];
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// The placement `m` of a NoRotate annotation on a page displayed turned by
/// `rotation` degrees clockwise: turned back (counterclockwise) by as much
/// about the upper-left corner of its rectangle, which stays where it is
/// (ISO 32000-1 12.5.3), so the appearance is upright on screen.
pub(crate) fn no_rotate(m: [f64; 6], rect: Rect, rotation: i32) -> [f64; 6] {
    let (cos, sin) = match rotation {
        90 => (0.0, 1.0),
        180 => (-1.0, 0.0),
        270 => (0.0, -1.0),
        _ => return m,
    };
    let [a, b, c, d, e, f] = m;
    let (px, py) = (rect.x0, rect.y1);
    let (ex, fy) = (e - px, f - py);
    [
        a * cos - b * sin,
        a * sin + b * cos,
        c * cos - d * sin,
        c * sin + d * cos,
        ex * cos - fy * sin + px,
        ex * sin + fy * cos + py,
    ]
}

/// A number for a content stream: at most six decimals, no trailing zeros.
pub(crate) fn num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

/// A resource name not used in `dict`: `prefix` and a number.
pub(crate) fn fresh_name(dict: &Dict<'_>, prefix: &str, next: &mut usize) -> String {
    loop {
        *next += 1;
        let candidate = format!("{prefix}{next}");
        if !dict.contains_key(&candidate) {
            return candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_for_content() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(-0.0000001), "0");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(1.0 / 3.0), "0.333333");
    }

    #[test]
    fn no_rotate_keeps_the_upper_left_corner() {
        let rect = Rect::new(10.0, 20.0, 30.0, 60.0);
        let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        assert_eq!(no_rotate(identity, rect, 0), identity);
        for rotation in [90, 180, 270] {
            let m = no_rotate(identity, rect, rotation);
            // The corner (10, 60) maps to itself.
            let (x, y) = (m[0] * 10.0 + m[2] * 60.0 + m[4], m[1] * 10.0 + m[3] * 60.0 + m[5]);
            assert!((x - 10.0).abs() < 1e-9 && (y - 60.0).abs() < 1e-9);
        }
    }
}
