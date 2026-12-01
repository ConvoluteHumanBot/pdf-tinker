//! Text extraction strategy.
//!
//! **Status: stable.** Text extraction and text location/search are
//! feature-complete for now. Their API is guarded by `tests/api.rs` and
//! `cargo semver-checks`, and their output by the golden corpus. Accepted
//! gaps are listed in the README ("Known limits of the stable components").
//!
//! Only what text extraction needs is touched: the page tree, the content
//! streams, the fonts they use (encodings, `ToUnicode` maps and widths) and
//! the form XObjects drawn by the content. Images and everything else are
//! never parsed.
//!
//! **Scope: page content only.** Form fields (AcroForm widgets, including
//! their values and appearance streams) and all other annotations are
//! deliberately *never* inspected. This is a design decision, not a missing
//! feature, and it applies to text location and search as well.
//!
//! Glyphs reported by the content interpreter are grouped into
//! [`TextSpan`]s (runs of glyphs on one baseline without visual gaps), then
//! arranged into lines according to [`ReadingOrder`].
//!
//! For location, [`TextExtractor::page_glyphs`] lists glyphs with their
//! boxes, and [`TextExtractor::search`] finds text with one rectangle per
//! line of each match:
//!
//! ```no_run
//! # let bytes = std::fs::read("document.pdf")?;
//! let doc = pdfrs::Document::parse(&bytes)?;
//! for m in doc.search("total amount")? {
//!     println!("page {}: {:?} at {:?}", m.page, m.text, m.bbox);
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod layout;
mod search;

pub use search::{SearchOptions, TextGlyph, TextMatch};

use crate::content::{ContentSink, FontCache, GlyphInfo, Interpreter};
use crate::document::Document;
use crate::error::Result;
use crate::geom::Rect;

/// Separator inserted between pages by [`TextExtractor::document_text`]
/// (form feed, as used by `pdftotext`).
pub const PAGE_SEPARATOR: char = '\x0C';

/// How spans are ordered in the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum ReadingOrder {
    /// Sort lines top to bottom and spans left to right, regardless of the
    /// order in which they were drawn. Best for most documents.
    #[default]
    Positional,
    /// Keep the order of the content stream. Useful when the producer wrote
    /// text in logical order (e.g. multi-column tagged documents).
    ContentStream,
}

/// Options for text extraction.
///
/// `#[non_exhaustive]`: build it with [`TextOptions::default`] and the
/// `with_*` methods so new options can be added without breaking callers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TextOptions {
    /// Ordering of the output.
    pub reading_order: ReadingOrder,
    /// Include invisible text (rendering mode 3, e.g. OCR layers). Default: `true`.
    pub include_invisible: bool,
    /// A horizontal gap larger than this fraction of the font size is read
    /// as a word break. Default: `0.2`.
    pub word_gap: f64,
}

impl Default for TextOptions {
    fn default() -> Self {
        TextOptions {
            reading_order: ReadingOrder::default(),
            include_invisible: true,
            word_gap: 0.2,
        }
    }
}

impl TextOptions {
    /// Sets [`TextOptions::reading_order`].
    pub fn with_reading_order(mut self, order: ReadingOrder) -> Self {
        self.reading_order = order;
        self
    }

    /// Sets [`TextOptions::include_invisible`].
    pub fn with_invisible_text(mut self, include: bool) -> Self {
        self.include_invisible = include;
        self
    }

    /// Sets [`TextOptions::word_gap`].
    pub fn with_word_gap(mut self, fraction_of_font_size: f64) -> Self {
        self.word_gap = fraction_of_font_size;
        self
    }
}

/// A run of text on a single baseline, with its location on the page.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TextSpan {
    /// The text.
    pub text: String,
    /// Approximate bounding box in default user space (y axis up).
    pub bbox: Rect,
    /// Effective font size.
    pub font_size: f64,
    /// Name of the font of the first glyph.
    pub font_name: String,
    /// Baseline direction in degrees, counter-clockwise (0 = left to right).
    pub angle: f64,
}

/// Extracts text from the pages of a document.
///
/// Reuse one extractor for several pages of the same document: fonts are
/// loaded once and cached.
pub struct TextExtractor<'d, 'a> {
    doc: &'d Document<'a>,
    options: TextOptions,
    fonts: FontCache,
}

impl<'d, 'a> TextExtractor<'d, 'a> {
    /// Creates an extractor with default options.
    pub fn new(doc: &'d Document<'a>) -> Self {
        Self::with_options(doc, TextOptions::default())
    }

    /// Creates an extractor with custom options.
    pub fn with_options(doc: &'d Document<'a>, options: TextOptions) -> Self {
        TextExtractor {
            doc,
            options,
            fonts: FontCache::default(),
        }
    }

    /// The options in use.
    pub fn options(&self) -> &TextOptions {
        &self.options
    }

    /// Text spans of a page, in the order they were drawn.
    pub fn page_spans(&mut self, index: usize) -> Result<Vec<TextSpan>> {
        Ok(self
            .collect(index, false)?
            .spans
            .into_iter()
            .map(layout::RawSpan::into_span)
            .collect())
    }

    /// Plain text of a page.
    pub fn page_text(&mut self, index: usize) -> Result<String> {
        let collected = self.collect(index, false)?;
        Ok(layout::arrange(collected.spans, &self.options))
    }

    /// Glyphs of a page with their locations, in the order they were drawn.
    ///
    /// Only glyphs that carry text are reported: glyphs without a Unicode
    /// mapping, and whitespace-only runs, are left out. The same
    /// [`TextOptions`] filters apply as for text extraction (e.g. invisible
    /// text).
    pub fn page_glyphs(&mut self, index: usize) -> Result<Vec<TextGlyph>> {
        let collected = self.collect(index, true)?;
        let mut out = Vec::new();
        for span in &collected.spans {
            let mut current: Option<(u32, String)> = None;
            for (c, &gid) in span.text.chars().zip(&span.char_glyphs) {
                match &mut current {
                    Some((id, text)) if *id == gid => text.push(c),
                    _ => {
                        if let Some((id, text)) = current.take() {
                            out.extend(collected.glyphs.get(id as usize).map(|g| TextGlyph::new(text, g)));
                        }
                        current = Some((gid, c.to_string()));
                    }
                }
            }
            if let Some((id, text)) = current {
                out.extend(collected.glyphs.get(id as usize).map(|g| TextGlyph::new(text, g)));
            }
        }
        Ok(out)
    }

    /// Finds `query` on one page. Matches are returned in reading order,
    /// each with one rectangle per line it spans.
    ///
    /// Search runs on the same text [`TextExtractor::page_text`] returns, so
    /// it follows the extractor's [`TextOptions`] (reading order, invisible
    /// text). See [`SearchOptions`] for matching rules.
    pub fn search_page(&mut self, index: usize, query: &str, options: &SearchOptions) -> Result<Vec<TextMatch>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let collected = self.collect(index, true)?;
        let laid = layout::arrange_tracked(collected.spans, &self.options, true);
        Ok(search::search_laid(index, &laid, &collected.glyphs, query, options))
    }

    /// Finds `query` on every page, in page order.
    pub fn search(&mut self, query: &str, options: &SearchOptions) -> Result<Vec<TextMatch>> {
        let mut all = Vec::new();
        for i in 0..self.doc.page_count()? {
            all.extend(self.search_page(i, query, options)?);
        }
        Ok(all)
    }

    /// Plain text of the whole document, pages separated by [`PAGE_SEPARATOR`].
    pub fn document_text(&mut self) -> Result<String> {
        let count = self.doc.page_count()?;
        let mut out = String::new();
        for i in 0..count {
            if i > 0 {
                out.push(PAGE_SEPARATOR);
            }
            out.push_str(&self.page_text(i)?);
        }
        Ok(out)
    }

    /// Runs the page content through the span collector. `locate` also
    /// records glyph geometry (needed by search and glyph listing only).
    fn collect(&mut self, index: usize, locate: bool) -> Result<layout::Collected> {
        let page = self.doc.page(index)?;
        let content = self.doc.page_content(&page)?;
        let mut collector = layout::SpanCollector::new(&self.options, locate);
        Interpreter::new(self.doc, &mut self.fonts, &mut collector).run(&content, page.resources());
        Ok(collector.finish())
    }
}

impl ContentSink for layout::SpanCollector<'_> {
    fn glyph(&mut self, glyph: &GlyphInfo<'_>) {
        self.add(glyph);
    }
}

impl Document<'_> {
    /// Extracts the text of the whole document with default options.
    ///
    /// Pages are separated by [`PAGE_SEPARATOR`]. Use [`TextExtractor`] for
    /// options, per-page access or span positions.
    pub fn extract_text(&self) -> Result<String> {
        TextExtractor::new(self).document_text()
    }

    /// Extracts the text of one page with default options.
    pub fn extract_page_text(&self, index: usize) -> Result<String> {
        TextExtractor::new(self).page_text(index)
    }

    /// Finds `query` in the whole document (case-insensitive), returning
    /// every match with its page and location. Use [`TextExtractor::search`]
    /// for options.
    pub fn search(&self, query: &str) -> Result<Vec<TextMatch>> {
        TextExtractor::new(self).search(query, &SearchOptions::default())
    }
}
