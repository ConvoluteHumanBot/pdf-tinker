//! TrueType fonts for appearance streams (visible signatures, filled form
//! fields): the tables needed to lay out text and embed the font, and
//! subsetting.
//!
//! Written from the OpenType specification (tables `head`, `hhea`, `maxp`,
//! `hmtx`, `loca`, `glyf`, `cmap`, `OS/2`, `post`, `name`). Only TrueType
//! outlines are supported. Every read is bounds-checked: a damaged font is
//! an error, never a panic.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::error::{Error, Result};

/// A TrueType font (`.ttf`) for the text of a visible signature
/// (`sign::Appearance::with_font`) or of filled form fields
/// (`form::FillOptions::with_font`).
///
/// The font is embedded in the document, so the text looks the same in
/// every viewer and the appearance can conform to PDF/A. Only the glyphs
/// the text uses are embedded (a subset), unless the font's license forbids
/// subsetting; then the whole font is embedded.
///
/// Refused: fonts with CFF outlines (`.otf` files starting with `OTTO`),
/// font collections (`.ttc`), fonts without a Unicode `cmap`, and fonts
/// whose license forbids embedding them (`OS/2` `fsType`: restricted
/// license, or bitmap embedding only).
///
/// Text is drawn glyph by glyph from the font's Unicode `cmap`, with its
/// advance widths: there is no kerning, no ligatures and no shaping, so
/// scripts that need shaping (Arabic, Indic...) are not supported.
#[derive(Clone, PartialEq)]
pub struct TrueTypeFont {
    data: Arc<[u8]>,
    tables: Vec<Table>,
    units_per_em: u16,
    num_glyphs: u16,
    h_metrics: u16,
    long_loca: bool,
    cmap: Cmap,
    fs_type: u16,
    name: String,
    metrics: FontMetrics,
}

#[derive(Clone, Copy, PartialEq)]
struct Table {
    tag: [u8; 4],
    offset: usize,
    len: usize,
}

/// The chosen Unicode `cmap` subtable: absolute offset, length, format.
#[derive(Clone, Copy, PartialEq)]
struct Cmap {
    offset: usize,
    len: usize,
    format: u16,
}

/// Font-wide metrics, in font units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FontMetrics {
    pub(crate) ascent: i16,
    pub(crate) descent: i16,
    pub(crate) cap_height: i16,
    pub(crate) bbox: [i16; 4],
    pub(crate) italic_angle: f64,
    pub(crate) fixed_pitch: bool,
    pub(crate) weight: u16,
}

impl fmt::Debug for TrueTypeFont {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrueTypeFont")
            .field("name", &self.name)
            .field("glyphs", &self.num_glyphs)
            .field("bytes", &self.data.len())
            .finish()
    }
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn i16_at(d: &[u8], at: usize) -> Option<i16> {
    u16_at(d, at).map(|v| v as i16)
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

const DAMAGED: Error = Error::InvalidInput("damaged TrueType font");

impl TrueTypeFont {
    /// Reads a TrueType font from its bytes (a `Vec<u8>`, `&[u8]`, ...).
    pub fn from_bytes(data: impl Into<Vec<u8>>) -> Result<Self> {
        Self::parse(Arc::from(data.into()), true)
    }

    /// Reads a TrueType font file. [`Error::Io`] if the file cannot be read.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        Self::from_bytes(data)
    }

    /// The font's PostScript name (`name` table), or `Font` if it has none.
    pub fn postscript_name(&self) -> &str {
        &self.name
    }

    /// Whether the font has a glyph for `c` (otherwise using `c` in an
    /// appearance is an [`Error::MissingGlyph`]).
    pub fn has_glyph(&self, c: char) -> bool {
        self.glyph(c).is_some()
    }

    /// Reads a font program embedded by [`TrueTypeFont::subset`], which
    /// has no `cmap` (for tests and checks of the output).
    #[cfg(test)]
    pub(crate) fn from_program(data: &[u8]) -> Result<Self> {
        Self::parse(Arc::from(data), false)
    }

    fn parse(data: Arc<[u8]>, require_cmap: bool) -> Result<Self> {
        let d = &data[..];
        match d.get(..4) {
            Some([0, 1, 0, 0] | b"true") => {}
            Some(b"OTTO") => {
                return Err(Error::Unsupported(
                    "OpenType fonts with CFF outlines (only TrueType outlines are supported)",
                ));
            }
            Some(b"ttcf") => return Err(Error::Unsupported("TrueType font collections")),
            _ => return Err(Error::InvalidInput("not a TrueType font")),
        }
        let count = u16_at(d, 4).ok_or(DAMAGED)?;
        let mut tables = Vec::new();
        for i in 0..usize::from(count) {
            let record = 12 + 16 * i;
            let tag: [u8; 4] = d
                .get(record..record + 4)
                .and_then(|t| t.try_into().ok())
                .ok_or(DAMAGED)?;
            let offset = u32_at(d, record + 8).ok_or(DAMAGED)? as usize;
            let len = u32_at(d, record + 12).ok_or(DAMAGED)? as usize;
            if offset.checked_add(len).is_none_or(|end| end > d.len()) {
                return Err(DAMAGED);
            }
            tables.push(Table { tag, offset, len });
        }
        let find = |tag: &[u8; 4]| {
            tables
                .iter()
                .find(|t| &t.tag == tag)
                .map(|t| &d[t.offset..t.offset + t.len])
        };
        let required = |tag: &[u8; 4]| {
            find(tag).ok_or(Error::InvalidInput(
                "not a usable TrueType font: a required table is missing",
            ))
        };

        let head = required(b"head")?;
        let units_per_em = u16_at(head, 18).ok_or(DAMAGED)?;
        if !(16..=16384).contains(&units_per_em) {
            return Err(DAMAGED);
        }
        let bbox = [36, 38, 40, 42].map(|at| i16_at(head, at).unwrap_or(0));
        let long_loca = match i16_at(head, 50) {
            Some(0) => false,
            Some(1) => true,
            _ => return Err(DAMAGED),
        };
        if head.len() < 54 {
            return Err(DAMAGED);
        }
        let num_glyphs = u16_at(required(b"maxp")?, 4).ok_or(DAMAGED)?;
        if num_glyphs == 0 {
            return Err(DAMAGED);
        }
        let hhea = required(b"hhea")?;
        let h_metrics = u16_at(hhea, 34).ok_or(DAMAGED)?.min(num_glyphs);
        if h_metrics == 0 || required(b"hmtx")?.len() < 4 * usize::from(h_metrics) {
            return Err(DAMAGED);
        }
        let loca_entry = if long_loca { 4 } else { 2 };
        if required(b"loca")?.len() < (usize::from(num_glyphs) + 1) * loca_entry {
            return Err(DAMAGED);
        }
        required(b"glyf")?;
        let cmap_start = tables.iter().find(|t| &t.tag == b"cmap").map_or(0, |t| t.offset);
        let cmap = find(b"cmap").and_then(find_cmap).map(|(offset, len, format)| Cmap {
            offset: cmap_start + offset,
            len,
            format,
        });
        let cmap = match (cmap, require_cmap) {
            (Some(cmap), _) => cmap,
            // An embedded program (no character lookups): no glyph found.
            (None, false) => Cmap {
                offset: 0,
                len: 0,
                format: 4,
            },
            (None, true) => return Err(Error::InvalidInput("the font has no Unicode cmap")),
        };

        let os2 = find(b"OS/2").unwrap_or_default();
        let fs_type = u16_at(os2, 8).unwrap_or(0);
        // Bits 1-3 are exclusive usage permissions; when several are set
        // the least restrictive applies, so only bit 1 alone forbids.
        if fs_type & 0x000E == 0x0002 {
            return Err(Error::NotPermitted(
                "the font's license does not allow embedding it (OS/2 fsType: restricted license)",
            ));
        }
        if fs_type & 0x0200 != 0 {
            return Err(Error::NotPermitted(
                "the font's license allows only bitmap embedding (OS/2 fsType)",
            ));
        }
        let ascent = i16_at(hhea, 4).unwrap_or(0);
        let descent = i16_at(hhea, 6).unwrap_or(0);
        let cap_height = match (u16_at(os2, 0), i16_at(os2, 88)) {
            (Some(version), Some(h)) if version >= 2 && h > 0 => h,
            _ => ascent,
        };
        let post = find(b"post").unwrap_or_default();
        let metrics = FontMetrics {
            ascent,
            descent,
            cap_height,
            bbox,
            italic_angle: u32_at(post, 4).map_or(0.0, |v| f64::from(v as i32) / 65536.0),
            fixed_pitch: u32_at(post, 12).is_some_and(|v| v != 0),
            weight: u16_at(os2, 4).unwrap_or(400),
        };
        let name = find(b"name")
            .and_then(postscript_name)
            .unwrap_or_else(|| "Font".to_owned());
        Ok(TrueTypeFont {
            data,
            tables,
            units_per_em,
            num_glyphs,
            h_metrics,
            long_loca,
            cmap,
            fs_type,
            name,
            metrics,
        })
    }

    fn table(&self, tag: &[u8; 4]) -> &[u8] {
        self.tables
            .iter()
            .find(|t| &t.tag == tag)
            .and_then(|t| self.data.get(t.offset..t.offset + t.len))
            .unwrap_or_default()
    }

    pub(crate) fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    pub(crate) fn metrics(&self) -> FontMetrics {
        self.metrics
    }

    /// Whether the license allows embedding a subset (`OS/2` `fsType` bit 8
    /// clear).
    pub(crate) fn allows_subsetting(&self) -> bool {
        self.fs_type & 0x0100 == 0
    }

    /// The whole font program.
    pub(crate) fn data(&self) -> &[u8] {
        &self.data
    }

    /// The glyph for `c` from the Unicode `cmap`; `None` if there is none
    /// (glyph 0, `.notdef`, counts as none).
    pub(crate) fn glyph(&self, c: char) -> Option<u16> {
        let t = self.data.get(self.cmap.offset..self.cmap.offset + self.cmap.len)?;
        let cp = u32::from(c);
        let gid = match self.cmap.format {
            4 => {
                let cp = u16::try_from(cp).ok()?;
                let seg_x2 = usize::from(u16_at(t, 6)?);
                let (ends, starts) = (14, 16 + seg_x2);
                let (deltas, ranges) = (starts + seg_x2, starts + 2 * seg_x2);
                let mut found = None;
                for i in 0..seg_x2 / 2 {
                    if u16_at(t, ends + 2 * i)? < cp {
                        continue;
                    }
                    let start = u16_at(t, starts + 2 * i)?;
                    if start > cp {
                        return None;
                    }
                    let delta = u16_at(t, deltas + 2 * i)?;
                    let range_at = ranges + 2 * i;
                    let range = u16_at(t, range_at)?;
                    found = Some(if range == 0 {
                        cp.wrapping_add(delta)
                    } else {
                        let at = range_at + usize::from(range) + 2 * usize::from(cp - start);
                        match u16_at(t, at)? {
                            0 => return None,
                            g => g.wrapping_add(delta),
                        }
                    });
                    break;
                }
                found?
            }
            _ => {
                let groups = u32_at(t, 12)? as usize;
                let mut found = None;
                for i in 0..groups {
                    let at = 16 + 12 * i;
                    let (start, end) = (u32_at(t, at)?, u32_at(t, at + 4)?);
                    if (start..=end).contains(&cp) {
                        found = u16::try_from(u32_at(t, at + 8)?.checked_add(cp - start)?).ok();
                        break;
                    }
                }
                found?
            }
        };
        (gid != 0 && gid < self.num_glyphs).then_some(gid)
    }

    /// The advance width of `gid`, in font units.
    pub(crate) fn advance(&self, gid: u16) -> u16 {
        let i = usize::from(gid.min(self.h_metrics - 1));
        u16_at(self.table(b"hmtx"), 4 * i).unwrap_or(0)
    }

    fn left_side_bearing(&self, gid: u16) -> i16 {
        let hmtx = self.table(b"hmtx");
        let at = if gid < self.h_metrics {
            4 * usize::from(gid) + 2
        } else {
            4 * usize::from(self.h_metrics) + 2 * usize::from(gid - self.h_metrics)
        };
        i16_at(hmtx, at).unwrap_or(0)
    }

    /// The outline data of `gid` in `glyf`.
    fn glyph_data(&self, gid: u16) -> Result<&[u8]> {
        let (loca, glyf) = (self.table(b"loca"), self.table(b"glyf"));
        let g = usize::from(gid);
        let (start, end) = if self.long_loca {
            (u32_at(loca, 4 * g), u32_at(loca, 4 * g + 4))
        } else {
            (
                u16_at(loca, 2 * g).map(|v| u32::from(v) * 2),
                u16_at(loca, 2 * g + 2).map(|v| u32::from(v) * 2),
            )
        };
        let (start, end) = (start.ok_or(DAMAGED)? as usize, end.ok_or(DAMAGED)? as usize);
        glyf.get(start..end).ok_or(DAMAGED)
    }

    /// A subset of the font with the glyphs `used`, glyph 0 and the
    /// components of composite glyphs, renumbered in their original order.
    /// Returns the font program and, for each new glyph id, the original
    /// one (ascending).
    pub(crate) fn subset(&self, used: &BTreeSet<u16>) -> Result<(Vec<u8>, Vec<u16>)> {
        let mut keep: BTreeSet<u16> = used.iter().copied().filter(|&g| g < self.num_glyphs).collect();
        keep.insert(0);
        let mut queue: Vec<u16> = keep.iter().copied().collect();
        while let Some(gid) = queue.pop() {
            for (_, component) in components(self.glyph_data(gid)?)? {
                if component >= self.num_glyphs {
                    return Err(DAMAGED);
                }
                if keep.insert(component) {
                    queue.push(component);
                }
            }
        }
        let old: Vec<u16> = keep.into_iter().collect();
        let mut new_of = vec![0u16; usize::from(self.num_glyphs)];
        for (new, &gid) in old.iter().enumerate() {
            new_of[usize::from(gid)] = new as u16;
        }
        let count = old.len() as u16;

        let mut glyf = Vec::new();
        let mut loca = Vec::with_capacity(4 * (old.len() + 1));
        let mut hmtx = Vec::with_capacity(4 * old.len());
        for &gid in &old {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            let data = self.glyph_data(gid)?;
            let start = glyf.len();
            glyf.extend_from_slice(data);
            for (at, component) in components(data)? {
                let new = new_of[usize::from(component)].to_be_bytes();
                glyf[start + at..start + at + 2].copy_from_slice(&new);
            }
            while glyf.len() % 4 != 0 {
                glyf.push(0);
            }
            hmtx.extend_from_slice(&self.advance(gid).to_be_bytes());
            hmtx.extend_from_slice(&self.left_side_bearing(gid).to_be_bytes());
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

        let patched = |tag: &[u8; 4], min_len: usize, edits: &[(usize, [u8; 2])]| -> Result<Vec<u8>> {
            let mut table = self.table(tag).to_vec();
            if table.len() < min_len {
                return Err(DAMAGED);
            }
            for (at, bytes) in edits {
                table[*at..*at + 2].copy_from_slice(bytes);
            }
            Ok(table)
        };
        let mut head = patched(b"head", 54, &[(50, 1u16.to_be_bytes())])?;
        head[8..12].fill(0); // checkSumAdjustment, set once the file is assembled
        let mut tables = vec![
            (*b"head", head),
            (*b"hhea", patched(b"hhea", 36, &[(34, count.to_be_bytes())])?),
            (*b"maxp", patched(b"maxp", 6, &[(4, count.to_be_bytes())])?),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"glyf", glyf),
        ];
        // Hinting programs and font-wide data, as they are; `post` without
        // glyph names (version 3).
        for tag in [b"cvt ", b"fpgm", b"prep", b"OS/2"] {
            let table = self.table(tag);
            if !table.is_empty() {
                tables.push((*tag, table.to_vec()));
            }
        }
        if let Some(post) = self.table(b"post").get(..32) {
            let mut post = post.to_vec();
            post[..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
            tables.push((*b"post", post));
        }
        Ok((assemble(tables), old))
    }
}

/// The best Unicode subtable of a `cmap` table: (offset in the table,
/// length, format). Format 12 (full Unicode) before format 4 (BMP).
fn find_cmap(cmap: &[u8]) -> Option<(usize, usize, u16)> {
    let count = usize::from(u16_at(cmap, 2)?);
    let mut best: Option<(u8, (usize, usize, u16))> = None;
    for i in 0..count {
        let record = 4 + 8 * i;
        let (platform, encoding) = (u16_at(cmap, record)?, u16_at(cmap, record + 2)?);
        let offset = u32_at(cmap, record + 4)? as usize;
        let format = u16_at(cmap, offset)?;
        let rank = match (platform, encoding, format) {
            (3, 10, 12) => 0,
            (0, _, 12) => 1,
            (3, 1, 4) => 2,
            (0, 0..=3, 4) => 3,
            _ => continue,
        };
        let len = match format {
            4 => usize::from(u16_at(cmap, offset + 2)?),
            _ => u32_at(cmap, offset + 4)? as usize,
        };
        if offset.checked_add(len).is_none_or(|end| end > cmap.len()) {
            continue;
        }
        if best.is_none_or(|(r, _)| rank < r) {
            best = Some((rank, (offset, len, format)));
        }
    }
    best.map(|(_, subtable)| subtable)
}

/// The components of a composite glyph: (offset of the glyph index in the
/// data, glyph index). Empty for simple and empty glyphs.
fn components(data: &[u8]) -> Result<Vec<(usize, u16)>> {
    if data.len() < 10 || i16_at(data, 0).is_none_or(|contours| contours >= 0) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut at = 10;
    loop {
        let flags = u16_at(data, at).ok_or(DAMAGED)?;
        let gid = u16_at(data, at + 2).ok_or(DAMAGED)?;
        out.push((at + 2, gid));
        // ARG_1_AND_2_ARE_WORDS; WE_HAVE_A_SCALE / X_AND_Y_SCALE / TWO_BY_TWO.
        at += 4 + if flags & 0x0001 != 0 { 4 } else { 2 };
        at += if flags & 0x0008 != 0 {
            2
        } else if flags & 0x0040 != 0 {
            4
        } else if flags & 0x0080 != 0 {
            8
        } else {
            0
        };
        if flags & 0x0020 == 0 {
            return Ok(out);
        }
    }
}

/// The PostScript name (name ID 6), reduced to characters valid in a PDF
/// name without escapes.
fn postscript_name(table: &[u8]) -> Option<String> {
    let count = usize::from(u16_at(table, 2)?);
    let strings = usize::from(u16_at(table, 4)?);
    for i in 0..count {
        let record = 6 + 12 * i;
        if u16_at(table, record + 6)? != 6 {
            continue;
        }
        let platform = u16_at(table, record)?;
        let len = usize::from(u16_at(table, record + 8)?);
        let start = strings + usize::from(u16_at(table, record + 10)?);
        let Some(bytes) = table.get(start..start + len) else {
            continue;
        };
        let text: String = match platform {
            0 | 3 => char::decode_utf16(bytes.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])))
                .filter_map(|c| c.ok())
                .collect(),
            1 => bytes.iter().map(|&b| char::from(b)).collect(),
            _ => continue,
        };
        let clean: String = text
            .chars()
            .filter(|c| c.is_ascii_graphic() && !"()<>[]{}/%#".contains(*c))
            .take(63)
            .collect();
        if !clean.is_empty() {
            return Some(clean);
        }
    }
    None
}

/// An sfnt file from `tables`: sorted directory, table checksums and the
/// `head` checksum adjustment.
fn assemble(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|t| t.0);
    let count = tables.len() as u16;
    let mut power = 1u16;
    let mut selector = 0u16;
    while power * 2 <= count {
        power *= 2;
        selector += 1;
    }
    let mut out = Vec::new();
    for v in [0x0001u16, 0, count, power * 16, selector, count * 16 - power * 16] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut offset = 12 + 16 * tables.len();
    let mut head_at = None;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_at = Some(offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    if let Some(at) = head_at {
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[at + 8..at + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

/// The sfnt checksum: the sum of the big-endian words, zero-padded.
fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

#[cfg(test)]
#[path = "../../tests/common/test_font.rs"]
mod test_font;

#[cfg(test)]
mod tests {
    use super::test_font::{TEST_FONT_ADVANCES, test_font};
    use super::*;

    #[test]
    fn reads_the_tables() {
        let font = TrueTypeFont::from_bytes(test_font(0)).unwrap();
        assert_eq!(font.postscript_name(), "PdfrsTest");
        assert_eq!((font.units_per_em(), font.num_glyphs, font.h_metrics), (2048, 8, 7));
        let glyphs = [' ', 'A', 'B', '\u{A8}', '\u{C4}', '\u{3A9}'].map(|c| font.glyph(c));
        assert_eq!(glyphs, [1, 2, 3, 4, 5, 6].map(Some));
        assert!(!font.has_glyph('C') && !font.has_glyph('\u{1F600}') && font.has_glyph('A'));
        let advances: Vec<u16> = (0..8).map(|g| font.advance(g)).collect();
        assert_eq!(advances, TEST_FONT_ADVANCES);
        let m = font.metrics();
        assert_eq!((m.ascent, m.descent, m.cap_height, m.weight), (1854, -434, 1409, 400));
        assert_eq!(m.bbox, [0, -434, 1500, 1854]);
        assert!(font.allows_subsetting());
        assert!(format!("{font:?}").contains("PdfrsTest"));
    }

    #[test]
    fn refusals() {
        let err = |data: Vec<u8>| TrueTypeFont::from_bytes(data).unwrap_err();
        assert!(matches!(err(test_font(0x0002)), Error::NotPermitted(_)));
        assert!(matches!(err(test_font(0x0200)), Error::NotPermitted(_)));
        // Restricted plus a less restrictive bit: the less restrictive applies.
        assert!(TrueTypeFont::from_bytes(test_font(0x0006)).is_ok());
        assert!(!TrueTypeFont::from_bytes(test_font(0x0108)).unwrap().allows_subsetting());
        let mut otf = test_font(0);
        otf[..4].copy_from_slice(b"OTTO");
        assert!(matches!(err(otf), Error::Unsupported(_)));
        assert!(matches!(err(b"ttcf\0\x01\0\0".to_vec()), Error::Unsupported(_)));
        assert!(matches!(err(b"%PDF-1.7".to_vec()), Error::InvalidInput(_)));
        assert!(matches!(
            TrueTypeFont::from_file("/nonexistent/font.ttf").unwrap_err(),
            Error::Io(_)
        ));
    }

    #[test]
    fn subsets_keep_composite_components_and_renumber() {
        let font = TrueTypeFont::from_bytes(test_font(0)).unwrap();
        // 'Ä' (5) needs 'A' (2) and the dieresis (4); 'Ω' (6) is standalone.
        let (program, old) = font.subset(&BTreeSet::from([5, 6])).unwrap();
        assert_eq!(old, [0, 2, 4, 5, 6]);
        let sub = TrueTypeFont::from_program(&program).unwrap();
        assert!(!sub.has_glyph('A'), "no cmap in the subset");
        assert_eq!(sub.num_glyphs, 5);
        assert!(sub.long_loca);
        let advances: Vec<u16> = (0..5).map(|g| sub.advance(g)).collect();
        assert_eq!(advances, old.iter().map(|&g| font.advance(g)).collect::<Vec<_>>());
        // The composite now points at the new ids of its components.
        let composite = components(sub.glyph_data(3).unwrap()).unwrap();
        assert_eq!(composite.iter().map(|c| c.1).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(sub.glyph_data(4).unwrap(), font.glyph_data(6).unwrap());
        // Valid checksums: the whole file sums to the magic number.
        assert_eq!(checksum(&program), 0xB1B0_AFBA);
        // Glyph 0 only.
        let (_, old) = font.subset(&BTreeSet::new()).unwrap();
        assert_eq!(old, [0]);
    }

    #[test]
    fn damaged_fonts_never_panic() {
        let good = test_font(0);
        let used = BTreeSet::from([1, 2, 5, 6]);
        for at in 0..good.len() {
            for value in [0x00, 0xFF, 0x7F] {
                let mut bad = good.clone();
                bad[at] = value;
                if let Ok(font) = TrueTypeFont::from_bytes(bad) {
                    for c in [' ', 'A', '\u{C4}', '\u{3A9}', 'z'] {
                        if let Some(g) = font.glyph(c) {
                            font.advance(g);
                        }
                    }
                    let _ = font.subset(&used);
                }
            }
        }
        for len in 0..good.len() {
            let _ = TrueTypeFont::from_bytes(&good[..len]);
        }
    }
}
