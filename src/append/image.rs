//! Images appended as pages: a JPEG or PNG image on a page of its own, the
//! size of the image (from its resolution, 72 dpi when it gives none),
//! bounded to A4 turned like the image, and turned upright as its EXIF
//! orientation says. An image finer than the maximum resolution is
//! resampled down to it; the others go in as they are when the format
//! allows it (JPEG always; PNG without transparency, interlacing or 16-bit
//! samples).

use super::tree::PageTree;
use super::{AppendOptions, key};
use crate::appearance::place::num;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::image::jpeg::{self, Header};
use crate::image::png::{self, Png};
use crate::image::{Pixels, encode, resample};
use crate::object::{Dict, ObjId, Object, Stream};
use crate::tagged::Structure;
use crate::write::{IncrementalUpdate, name};

/// A4's sides in points (210 × 297 mm).
const A4_SHORT: f64 = 210.0 / 25.4 * 72.0;
const A4_LONG: f64 = 297.0 / 25.4 * 72.0;
/// The resolution of an image that gives none.
const DEFAULT_DPI: f64 = 72.0;
/// The smallest page side, in points (ISO 32000-1 Annex C).
const MIN_SIDE: f64 = super::MIN_PAGE_SIDE;

/// An image source, read (headers only) before anything is written.
pub(super) enum Image<'d> {
    Jpeg { data: &'d [u8], header: Header },
    Png(Png<'d>),
}

impl<'d> Image<'d> {
    /// Recognises the format and reads the header; refuses what cannot be
    /// embedded.
    pub(super) fn read(data: &'d [u8]) -> Result<Image<'d>> {
        if png::is_png(data) {
            return Ok(Image::Png(Png::parse(data)?));
        }
        if !data.starts_with(&[0xFF, 0xD8]) {
            return Err(Error::InvalidInput("only JPEG and PNG images can be appended"));
        }
        let header = Header::read(data)?;
        if !matches!(header.frame, 0xC0..=0xC2) || header.precision != 8 {
            // PDF's DCTDecode takes 8-bit Huffman-coded images (baseline or
            // progressive), not lossless, arithmetic-coded or 12-bit ones.
            return Err(Error::InvalidInput(
                "this kind of JPEG cannot go into a PDF (only 8-bit baseline or progressive JPEG)",
            ));
        }
        Ok(Image::Jpeg { data, header })
    }

    /// Width and height in pixels, as stored.
    fn size(&self) -> (usize, usize) {
        match self {
            Image::Jpeg { header, .. } => (header.width as usize, header.height as usize),
            Image::Png(png) => (png.width as usize, png.height as usize),
        }
    }

    /// Pixels per inch, horizontal and vertical, as stored.
    fn density(&self) -> (f64, f64) {
        let density = match self {
            Image::Jpeg { header, .. } => header.density,
            Image::Png(png) => png.density,
        };
        density
            .filter(|(x, y)| x.is_finite() && y.is_finite() && *x > 0.0 && *y > 0.0)
            .unwrap_or((DEFAULT_DPI, DEFAULT_DPI))
    }

    /// The EXIF orientation (1 to 8).
    fn orientation(&self) -> u8 {
        match self {
            Image::Jpeg { header, .. } => header.orientation,
            Image::Png(_) => 1,
        }
    }
}

/// Where an image goes on its page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Layout {
    /// The page's width and height, in points.
    pub(super) page: (f64, f64),
    /// The image's box on the page, as displayed: x, y, width, height.
    pub(super) image: (f64, f64, f64, f64),
}

/// The page for an image of `width` × `height` pixels as displayed (after
/// its orientation), at `density` pixels per inch: the image's size bounded
/// to A4 (portrait, or landscape for a wider image), proportions kept. An
/// image smaller than the smallest page side is scaled up to it when it
/// fits; one that still does not is centered on the smallest page.
pub(super) fn layout(width: usize, height: usize, density: (f64, f64)) -> Layout {
    let natural = (width as f64 * 72.0 / density.0, height as f64 * 72.0 / density.1);
    let bound = if natural.0 >= natural.1 {
        (A4_LONG, A4_SHORT)
    } else {
        (A4_SHORT, A4_LONG)
    };
    let mut scale = (bound.0 / natural.0).min(bound.1 / natural.1).min(1.0);
    let smaller = natural.0.min(natural.1) * scale;
    if smaller < MIN_SIDE {
        let up = MIN_SIDE / smaller;
        let larger = natural.0.max(natural.1) * scale * up;
        if larger <= bound.0.max(bound.1) {
            scale *= up;
        }
    }
    let round = |v: f64| (v * 1000.0).round() / 1000.0;
    let (w, h) = (round(natural.0 * scale), round(natural.1 * scale));
    let page = (w.max(MIN_SIDE), h.max(MIN_SIDE));
    let image = (round((page.0 - w) / 2.0), round((page.1 - h) / 2.0), w, h);
    Layout { page, image }
}

/// The matrix mapping the image's unit square (first row at the top) to the
/// unit square as displayed, for each EXIF orientation (EXIF 2.32, 4.6.4,
/// Orientation): `[a b c d e f]` as in `cm`.
fn orientation_matrix(orientation: u8) -> [f64; 6] {
    match orientation {
        2 => [-1.0, 0.0, 0.0, 1.0, 1.0, 0.0],  // Mirrored left to right.
        3 => [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0], // Turned 180°.
        4 => [1.0, 0.0, 0.0, -1.0, 0.0, 1.0],  // Mirrored top to bottom.
        5 => [0.0, -1.0, -1.0, 0.0, 1.0, 1.0], // Mirrored along the main diagonal.
        6 => [0.0, -1.0, 1.0, 0.0, 0.0, 1.0],  // To be turned 90° clockwise.
        7 => [0.0, 1.0, 1.0, 0.0, 0.0, 0.0],   // Mirrored along the other diagonal.
        8 => [0.0, 1.0, -1.0, 0.0, 1.0, 0.0],  // To be turned 90° counterclockwise.
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    }
}

/// How appended images are marked in a tagged document.
pub(super) enum Tagging<'a> {
    /// Untagged document: plain content.
    None,
    /// Tagged document (or one declaring PDF/UA): artifacts, or figures
    /// with alternative text when the caller gives it and the document has
    /// a structure tree.
    Tagged(Option<Box<Structure<'a>>>),
}

impl<'a> Tagging<'a> {
    /// Whether `doc` is tagged: a structure tree, `/MarkInfo /Marked true`,
    /// or a PDF/UA declaration.
    pub(super) fn of(doc: &Document<'a>) -> Self {
        let structure = Structure::load(doc);
        let marked = doc
            .catalog()
            .ok()
            .and_then(|c| doc.resolve_dict(c.get("MarkInfo")?).ok())
            .and_then(|m| doc.deref(m.get("Marked")?).ok()?.as_bool())
            .unwrap_or(false);
        let pdfua = crate::appearance::pdfa::pdfua_part(doc).is_some();
        match structure {
            Some(s) => Tagging::Tagged(Some(Box::new(s))),
            None if marked || pdfua => Tagging::Tagged(None),
            None => Tagging::None,
        }
    }

    /// Writes the structure tree changes, if any.
    pub(super) fn write(self, update: &mut IncrementalUpdate<'_, 'a>) {
        if let Tagging::Tagged(Some(structure)) = self {
            (*structure).write(update);
        }
    }
}

/// Adds the page showing `image`; returns it.
#[allow(clippy::too_many_arguments)]
pub(super) fn add<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    tree: &PageTree<'a>,
    image: &Image<'_>,
    alt: Option<&str>,
    options: &AppendOptions,
    tagging: &mut Tagging<'a>,
    version: &mut Option<(u32, u32)>,
) -> Result<ObjId> {
    let limit = doc.options().max_decoded_stream_size;
    let (w, h) = image.size();
    let (dx, dy) = image.density();
    let orientation = image.orientation();
    let turned = orientation >= 5;
    let (shown_w, shown_h, shown_density) = if turned { (h, w, (dy, dx)) } else { (w, h, (dx, dy)) };
    let layout = layout(shown_w, shown_h, shown_density);
    let (x, y, iw, ih) = layout.image;

    // The resolution on the page, reduced to the maximum when finer. (The
    // tolerance keeps rounding noise from adding a pixel.)
    let target = options.max_image_dpi.and_then(|dpi| {
        let dpi = f64::from(dpi);
        let pixels = |points: f64| (points / 72.0 * dpi - 1e-6).ceil().max(1.0);
        let factor = (pixels(iw) / shown_w as f64).min(pixels(ih) / shown_h as f64);
        (factor < 1.0).then(|| {
            let scaled = |v: usize| ((v as f64 * factor).round() as usize).max(1);
            (scaled(w), scaled(h))
        })
    });

    let xobject = match (image, target) {
        (Image::Jpeg { data, header }, None) => jpeg::xobject(data, header),
        (Image::Jpeg { data, header }, Some((tw, th))) => {
            let pixels = resample::downscale(&jpeg::decode(data, header, limit)?, tw, th);
            jpeg_xobject(&pixels, options.jpeg_quality)?
        }
        (Image::Png(png), None) if png.passes_through() => png.passthrough_xobject(limit)?,
        (Image::Png(png), target) => {
            let mut pixels = png.decode(limit)?;
            if let Some((tw, th)) = target {
                pixels = resample::downscale(&pixels, tw, th);
            }
            flate_xobject(update, &pixels, version)
        }
    };
    let image_id = update.add(xobject);

    let [a, b, c, d, e, f] = orientation_matrix(orientation);
    let m = [a * iw, b * ih, c * iw, d * ih, e * iw + x, f * ih + y];
    let m: Vec<String> = m.iter().map(|&v| num(v)).collect();
    let draw = format!("q {} cm /Im0 Do Q\n", m.join(" "));

    let page_id = update.allocate();
    let mut page = tree.new_page(&[0.0, 0.0, layout.page.0, layout.page.1]);
    let content = match tagging {
        Tagging::None => draw,
        Tagging::Tagged(structure) => {
            let figure = match (alt, structure.as_mut()) {
                (Some(alt), Some(s)) => s.added_figure(doc, update, page_id, alt),
                _ => None,
            };
            match figure {
                Some(key_) => {
                    page.insert(key("StructParents"), Object::Integer(key_));
                    format!("/Figure <</MCID 0>> BDC\n{draw}EMC\n")
                }
                None => format!("/Artifact BMC\n{draw}EMC\n"),
            }
        }
    };
    let contents = update.add(Object::Stream(Stream::new(Dict::new(), content.into_bytes())));
    let mut xobjects = Dict::new();
    xobjects.insert(key("Im0"), Object::Reference(image_id));
    let mut resources = Dict::new();
    resources.insert(key("XObject"), Object::Dictionary(xobjects));
    page.insert(key("Resources"), Object::Dictionary(resources));
    page.insert(key("Contents"), Object::Reference(contents));
    update.set(page_id, Object::Dictionary(page));
    Ok(page_id)
}

/// A JPEG XObject for downsampled pixels (gray or RGB).
fn jpeg_xobject(pixels: &Pixels, quality: u8) -> Result<Object<'static>> {
    let data = encode::jpeg(pixels, quality).ok_or(Error::InvalidInput("the image could not be encoded"))?;
    let header = Header {
        width: pixels.width as u32,
        height: pixels.height as u32,
        components: pixels.channels as u8,
        precision: 8,
        frame: 0xC0,
        adobe: false,
        density: None,
        orientation: 1,
    };
    Ok(jpeg::xobject(&data, &header))
}

/// A `FlateDecode` XObject (PNG predictor) for decoded pixels, with a soft
/// mask for their transparency (which needs PDF 1.4).
fn flate_xobject(
    update: &mut IncrementalUpdate<'_, '_>,
    pixels: &Pixels,
    version: &mut Option<(u32, u32)>,
) -> Object<'static> {
    let plane = |data: &[u8], channels: usize, space: &str| {
        let mut d = png::image_dict(pixels.width as u32, pixels.height as u32, 8);
        d.insert(key("ColorSpace"), name(space));
        d.insert(key("Filter"), name("FlateDecode"));
        let mut parms = Dict::new();
        parms.insert(key("Predictor"), Object::Integer(15));
        parms.insert(key("Colors"), Object::Integer(channels as i64));
        parms.insert(key("BitsPerComponent"), Object::Integer(8));
        parms.insert(key("Columns"), Object::Integer(pixels.width as i64));
        d.insert(key("DecodeParms"), Object::Dictionary(parms));
        let compressed = encode::flate_png(data, pixels.width * channels, channels);
        (d, compressed)
    };
    let space = if pixels.channels == 1 {
        "DeviceGray"
    } else {
        "DeviceRGB"
    };
    let (mut dict, data) = plane(&pixels.data, pixels.channels, space);
    if let Some(alpha) = &pixels.alpha {
        let (mask, mask_data) = plane(alpha, 1, "DeviceGray");
        let mask_id = update.add(Object::Stream(Stream::new(mask, mask_data)));
        dict.insert(key("SMask"), Object::Reference(mask_id));
        *version = (*version).max(Some((1, 4)));
    }
    Object::Stream(Stream::new(dict, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_follow_the_image_bounded_to_a4() {
        // 600 x 400 px at 72 dpi: its own size.
        assert_eq!(
            layout(600, 400, (72.0, 72.0)),
            Layout {
                page: (600.0, 400.0),
                image: (0.0, 0.0, 600.0, 400.0)
            }
        );
        // An A4 scan at 300 dpi: an A4 page.
        let a4 = layout(2480, 3508, (300.0, 300.0));
        assert!((a4.page.0 - 595.2).abs() < 0.1 && (a4.page.1 - 841.92).abs() < 0.1);
        // A large landscape photo without resolution: bounded to A4
        // landscape, proportions kept (4:3 is wider than A4, so the height
        // is the limit).
        let photo = layout(4000, 3000, (72.0, 72.0));
        assert!((photo.page.1 - A4_SHORT).abs() < 0.001, "{photo:?}");
        assert!((photo.page.0 / photo.page.1 - 4.0 / 3.0).abs() < 0.001);
        assert!(photo.page.0 <= A4_LONG);
        // Portrait: A4 portrait.
        let tall = layout(1000, 5000, (72.0, 72.0));
        assert!(tall.page.1 <= A4_LONG + 0.001 && (tall.page.1 - A4_LONG).abs() < 0.001);
        // Tiny: scaled up to the smallest page side.
        assert_eq!(layout(1, 1, (72.0, 72.0)).page, (3.0, 3.0));
        // A thin line that cannot be scaled up without passing A4: centered
        // on a page of the smallest height.
        let line = layout(2000, 1, (72.0, 72.0));
        assert_eq!(line.page.1, 3.0);
        assert!(line.image.3 < 3.0 && line.image.1 > 0.0);
    }

    #[test]
    fn orientations_map_the_unit_square() {
        // Where the stored image's top-left corner (0, 1) is displayed.
        let top_left = |o: u8| {
            let [_, _, c, d, e, f] = orientation_matrix(o);
            (c + e, d + f)
        };
        assert_eq!(top_left(1), (0.0, 1.0));
        assert_eq!(top_left(2), (1.0, 1.0));
        assert_eq!(top_left(3), (1.0, 0.0));
        assert_eq!(top_left(4), (0.0, 0.0));
        assert_eq!(top_left(5), (0.0, 1.0));
        assert_eq!(top_left(6), (1.0, 1.0));
        assert_eq!(top_left(7), (1.0, 0.0));
        assert_eq!(top_left(8), (0.0, 0.0));
    }
}
