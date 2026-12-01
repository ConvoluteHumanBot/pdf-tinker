//! Text extraction strategy.
//!
//! Only what text extraction needs is touched: the page tree, the content
//! streams, the fonts they use (encodings, `ToUnicode` maps and widths) and
//! the form XObjects drawn by the content. Images and everything else are
//! never parsed.
//!
//! **Scope: page content only.** Form fields (AcroForm widgets, including
//! their values and appearance streams) and all other annotations are
//! deliberately *never* inspected. This is a design decision, not a missing
//! feature, and it applies to future text location/search as well.
//!
//! Glyphs reported by the content interpreter are grouped into
//! [`TextSpan`]s (runs of glyphs on one baseline without visual gaps), then
//! arranged into lines according to [`ReadingOrder`].

mod layout;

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
            .collect(index)?
            .into_iter()
            .map(layout::RawSpan::into_span)
            .collect())
    }

    /// Plain text of a page.
    pub fn page_text(&mut self, index: usize) -> Result<String> {
        let spans = self.collect(index)?;
        Ok(layout::arrange(spans, &self.options))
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

    fn collect(&mut self, index: usize) -> Result<Vec<layout::RawSpan>> {
        let page = self.doc.page(index)?;
        let content = self.doc.page_content(&page)?;
        let mut collector = layout::SpanCollector::new(&self.options);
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
}
