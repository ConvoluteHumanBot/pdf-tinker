//! Content stream interpreter: graphics state, text state, fonts and form
//! XObjects. Reports events to a [`ContentSink`].

use std::collections::HashMap;
use std::sync::Arc;

use super::{ContentParser, ContentSink, GlyphInfo};
use crate::document::Document;
use crate::font::Font;
use crate::geom::Matrix;
use crate::object::{Dict, ObjId, Object};

/// Maximum nesting of form XObjects.
const MAX_FORM_DEPTH: usize = 32;
/// Maximum depth of the `q`/`Q` stack.
const MAX_GSTATE_DEPTH: usize = 1024;

/// Fonts loaded so far, shared across pages of a document.
#[derive(Default)]
pub(crate) struct FontCache {
    fonts: HashMap<ObjId, Arc<Font>>,
    fallback: Option<Arc<Font>>,
}

impl FontCache {
    fn fallback(&mut self) -> Arc<Font> {
        Arc::clone(self.fallback.get_or_insert_with(|| Arc::new(Font::fallback())))
    }
}

#[derive(Clone)]
struct TextState {
    char_spacing: f64,
    word_spacing: f64,
    horizontal_scale: f64,
    leading: f64,
    font: Option<Arc<Font>>,
    font_size: f64,
    render_mode: u8,
    rise: f64,
}

impl Default for TextState {
    fn default() -> Self {
        TextState {
            char_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            font: None,
            font_size: 0.0,
            render_mode: 0,
            rise: 0.0,
        }
    }
}

#[derive(Clone, Default)]
struct GraphicsState {
    ctm: Matrix,
    text: TextState,
}

/// Resource sub-dictionaries resolved once per content stream.
struct Resources<'a> {
    fonts: Option<Dict<'a>>,
    xobjects: Option<Dict<'a>>,
}

impl<'a> Resources<'a> {
    fn new(doc: &Document<'a>, resources: Option<&Dict<'a>>) -> Self {
        let sub = |key: &str| {
            resources
                .and_then(|r| r.get(key))
                .and_then(|o| doc.resolve_dict(o).ok())
        };
        Resources {
            fonts: sub("Font"),
            xobjects: sub("XObject"),
        }
    }
}

pub(crate) struct Interpreter<'d, 'a, S: ContentSink> {
    doc: &'d Document<'a>,
    fonts: &'d mut FontCache,
    sink: &'d mut S,
    gs: GraphicsState,
    stack: Vec<GraphicsState>,
    text_matrix: Matrix,
    line_matrix: Matrix,
    forms: Vec<ObjId>,
    text_buf: String,
}

impl<'d, 'a, S: ContentSink> Interpreter<'d, 'a, S> {
    pub(crate) fn new(doc: &'d Document<'a>, fonts: &'d mut FontCache, sink: &'d mut S) -> Self {
        Interpreter {
            doc,
            fonts,
            sink,
            gs: GraphicsState::default(),
            stack: Vec::new(),
            text_matrix: Matrix::IDENTITY,
            line_matrix: Matrix::IDENTITY,
            forms: Vec::new(),
            text_buf: String::new(),
        }
    }

    /// Executes a content stream with the given resources.
    pub(crate) fn run(&mut self, content: &[u8], resources: Option<&Dict<'a>>) {
        let res = Resources::new(self.doc, resources);
        let mut parser = ContentParser::new(content);
        let mut operands = Vec::new();
        while let Some(op) = parser.next_operation(&mut operands) {
            self.execute(op, &operands, &res);
        }
    }

    fn execute(&mut self, op: &[u8], args: &[Object<'_>], res: &Resources<'a>) {
        let num = |i: usize| args.get(i).and_then(Object::as_f64);
        let nums = |n: usize| -> Option<Vec<f64>> {
            (args.len() >= n).then(|| args[args.len() - n..].iter().map(Object::as_f64).collect())?
        };
        match op {
            b"q" => {
                if self.stack.len() < MAX_GSTATE_DEPTH {
                    self.stack.push(self.gs.clone());
                }
            }
            b"Q" => {
                if let Some(gs) = self.stack.pop() {
                    self.gs = gs;
                }
            }
            b"cm" => {
                if let Some(m) = nums(6) {
                    let m = Matrix::new(m[0], m[1], m[2], m[3], m[4], m[5]);
                    self.gs.ctm = m.then(&self.gs.ctm);
                }
            }
            b"BT" => {
                self.text_matrix = Matrix::IDENTITY;
                self.line_matrix = Matrix::IDENTITY;
                self.sink.begin_text();
            }
            b"ET" => self.sink.end_text(),
            b"Tc" => {
                if let Some(v) = num(0) {
                    self.gs.text.char_spacing = v;
                }
            }
            b"Tw" => {
                if let Some(v) = num(0) {
                    self.gs.text.word_spacing = v;
                }
            }
            b"Tz" => {
                if let Some(v) = num(0) {
                    self.gs.text.horizontal_scale = v / 100.0;
                }
            }
            b"TL" => {
                if let Some(v) = num(0) {
                    self.gs.text.leading = v;
                }
            }
            b"Ts" => {
                if let Some(v) = num(0) {
                    self.gs.text.rise = v;
                }
            }
            b"Tr" => {
                if let Some(v) = args.first().and_then(Object::as_i64) {
                    self.gs.text.render_mode = v.clamp(0, 7) as u8;
                }
            }
            b"Tf" => {
                if let (Some(name), Some(size)) = (args.first().and_then(Object::as_name), num(1)) {
                    self.gs.text.font = Some(self.load_font(res, name));
                    self.gs.text.font_size = size;
                }
            }
            b"Td" => {
                if let (Some(tx), Some(ty)) = (num(0), num(1)) {
                    self.move_line(tx, ty);
                }
            }
            b"TD" => {
                if let (Some(tx), Some(ty)) = (num(0), num(1)) {
                    self.gs.text.leading = -ty;
                    self.move_line(tx, ty);
                }
            }
            b"Tm" => {
                if let Some(m) = nums(6) {
                    self.line_matrix = Matrix::new(m[0], m[1], m[2], m[3], m[4], m[5]);
                    self.text_matrix = self.line_matrix;
                }
            }
            b"T*" => self.next_line(),
            b"Tj" => {
                if let Some(s) = args.first().and_then(Object::as_string) {
                    self.show(s);
                }
            }
            b"'" => {
                self.next_line();
                if let Some(s) = args.first().and_then(Object::as_string) {
                    self.show(s);
                }
            }
            b"\"" => {
                if let (Some(aw), Some(ac), Some(s)) = (num(0), num(1), args.get(2).and_then(Object::as_string)) {
                    self.gs.text.word_spacing = aw;
                    self.gs.text.char_spacing = ac;
                    self.next_line();
                    self.show(s);
                }
            }
            b"TJ" => {
                if let Some(items) = args.first().and_then(Object::as_array) {
                    for item in items {
                        match item {
                            Object::String(s) => self.show(s.as_bytes()),
                            other => {
                                if let Some(adj) = other.as_f64() {
                                    let t = &self.gs.text;
                                    let tx = -adj / 1000.0 * t.font_size * t.horizontal_scale;
                                    self.text_matrix = Matrix::translate(tx, 0.0).then(&self.text_matrix);
                                }
                            }
                        }
                    }
                }
            }
            b"Do" => {
                if let Some(name) = args.first().and_then(Object::as_name) {
                    self.do_xobject(res, name);
                }
            }
            _ => {}
        }
    }

    fn move_line(&mut self, tx: f64, ty: f64) {
        self.line_matrix = Matrix::translate(tx, ty).then(&self.line_matrix);
        self.text_matrix = self.line_matrix;
    }

    fn next_line(&mut self) {
        let leading = self.gs.text.leading;
        self.move_line(0.0, -leading);
    }

    fn load_font(&mut self, res: &Resources<'a>, name: &[u8]) -> Arc<Font> {
        let entry = res.fonts.as_ref().and_then(|f| f.get_bytes(name));
        match entry {
            Some(Object::Reference(id)) => {
                if let Some(font) = self.fonts.fonts.get(id) {
                    return Arc::clone(font);
                }
                let font = self
                    .doc
                    .resolve_dict(&Object::Reference(*id))
                    .and_then(|d| Font::load(self.doc, &d))
                    .map(Arc::new)
                    .unwrap_or_else(|_| self.fonts.fallback());
                self.fonts.fonts.insert(*id, Arc::clone(&font));
                font
            }
            Some(Object::Dictionary(d)) => Font::load(self.doc, d)
                .map(Arc::new)
                .unwrap_or_else(|_| self.fonts.fallback()),
            _ => self.fonts.fallback(),
        }
    }

    /// Shows a string: decodes it with the current font, reports each glyph
    /// and advances the text matrix.
    fn show(&mut self, bytes: &[u8]) {
        let font = match &self.gs.text.font {
            Some(f) => Arc::clone(f),
            None => self.fonts.fallback(), // Text shown without Tf: be lenient.
        };
        let t = self.gs.text.clone();
        let mut pos = 0;
        while pos < bytes.len() {
            let (code, len) = font.next_code(bytes, pos);
            pos += len;
            let width = font.width(code);

            self.text_buf.clear();
            font.unicode(code, &mut self.text_buf);
            let is_space = (len == 1 && code == 32) || self.text_buf == " ";

            let trm = Matrix::new(t.font_size * t.horizontal_scale, 0.0, 0.0, t.font_size, 0.0, t.rise)
                .then(&self.text_matrix)
                .then(&self.gs.ctm);
            let origin = trm.transform(0.0, 0.0);
            let end = trm.transform(width, 0.0);
            let font_size = trm.c.hypot(trm.d);
            self.sink.glyph(&GlyphInfo {
                text: &self.text_buf,
                code,
                origin,
                end,
                font_size,
                is_space,
                render_mode: t.render_mode,
                font_name: font.name(),
            });

            let word = if len == 1 && code == 32 { t.word_spacing } else { 0.0 };
            let tx = (width * t.font_size + t.char_spacing + word) * t.horizontal_scale;
            self.text_matrix = Matrix::translate(tx, 0.0).then(&self.text_matrix);
        }
    }

    fn do_xobject(&mut self, res: &Resources<'a>, name: &[u8]) {
        let Some(entry) = res.xobjects.as_ref().and_then(|x| x.get_bytes(name)) else {
            return;
        };
        let id = entry.as_reference();
        if self.forms.len() >= MAX_FORM_DEPTH || id.is_some_and(|id| self.forms.contains(&id)) {
            return; // Too deep or recursive form.
        }
        let Ok(Object::Stream(stream)) = self.doc.deref(entry) else {
            return;
        };
        if stream.dict.get_name("Subtype") != Some(&b"Form"[..]) {
            return; // Images carry no text.
        }
        let Ok(content) = self.doc.decode_stream(&stream) else {
            return;
        };
        let matrix = match stream.dict.get("Matrix").and_then(|m| self.doc.deref(m).ok()) {
            Some(Object::Array(m)) if m.len() == 6 => {
                let v: Vec<f64> = m.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect();
                Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5])
            }
            _ => Matrix::IDENTITY,
        };
        let form_resources = stream.dict.get("Resources").and_then(|r| self.doc.resolve_dict(r).ok());

        let saved = self.gs.clone();
        let saved_depth = self.stack.len();
        self.gs.ctm = matrix.then(&self.gs.ctm);
        if let Some(id) = id {
            self.forms.push(id);
        }
        match form_resources {
            Some(r) => self.run(&content, Some(&r)),
            None => {
                // Forms without resources inherit the parent's.
                let mut parser = ContentParser::new(&content);
                let mut operands = Vec::new();
                while let Some(op) = parser.next_operation(&mut operands) {
                    self.execute(op, &operands, res);
                }
            }
        }
        if id.is_some() {
            self.forms.pop();
        }
        self.stack.truncate(saved_depth);
        self.gs = saved;
    }
}
