//! Test helpers: a small PDF writer producing valid files with exact
//! offsets, in both classic (xref table) and compressed (object streams +
//! xref stream) layouts.

#![allow(dead_code)]

use miniz_oxide::deflate::compress_to_vec_zlib;

mod test_font;
#[allow(unused_imports)]
pub use test_font::{TEST_FONT_ADVANCES, test_font};

pub fn zlib(data: &[u8]) -> Vec<u8> {
    compress_to_vec_zlib(data, 6)
}

#[derive(Clone)]
enum Body {
    Plain(String),
    Stream { dict: String, data: Vec<u8> },
}

#[derive(Clone, Default)]
pub struct PdfBuilder {
    objects: Vec<(u32, Body)>,
    next: u32,
    root: u32,
    trailer_extra: String,
}

impl PdfBuilder {
    pub fn new() -> Self {
        PdfBuilder {
            next: 1,
            ..Default::default()
        }
    }

    /// Reserves an object number to be filled later with `set*`.
    pub fn reserve(&mut self) -> u32 {
        let n = self.next;
        self.next += 1;
        n
    }

    /// Sets (or replaces) a plain object.
    pub fn set(&mut self, num: u32, body: &str) {
        self.objects.retain(|(n, _)| *n != num);
        self.objects.push((num, Body::Plain(body.to_owned())));
    }

    pub fn add(&mut self, body: &str) -> u32 {
        let n = self.reserve();
        self.set(n, body);
        n
    }

    /// Adds a stream; `dict` holds extra entries (without `/Length`).
    pub fn set_stream(&mut self, num: u32, dict: &str, data: &[u8]) {
        self.objects.retain(|(n, _)| *n != num);
        self.objects.push((
            num,
            Body::Stream {
                dict: dict.to_owned(),
                data: data.to_vec(),
            },
        ));
    }

    pub fn add_stream(&mut self, dict: &str, data: &[u8]) -> u32 {
        let n = self.reserve();
        self.set_stream(n, dict, data);
        n
    }

    pub fn add_flate_stream(&mut self, dict: &str, data: &[u8]) -> u32 {
        self.add_stream(&format!("{dict} /Filter /FlateDecode"), &zlib(data))
    }

    pub fn root(&mut self, num: u32) {
        self.root = num;
    }

    pub fn trailer_extra(&mut self, extra: &str) {
        self.trailer_extra = extra.to_owned();
    }

    fn size(&self) -> u32 {
        self.objects.iter().map(|(n, _)| *n).max().unwrap_or(0) + 1
    }

    fn sorted(&self) -> Vec<(u32, Body)> {
        let mut objs = self.objects.clone();
        objs.sort_by_key(|(n, _)| *n);
        objs
    }

    /// Classic layout: uncompressed objects and an `xref` table.
    pub fn build(&self) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = vec![None; self.size() as usize];
        for (num, body) in self.sorted() {
            offsets[num as usize] = Some(out.len());
            write_object(&mut out, num, &body);
        }
        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
        for (i, off) in offsets.iter().enumerate() {
            match off {
                Some(o) if i > 0 => out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes()),
                _ => out.extend_from_slice(b"0000000000 65535 f\r\n"),
            }
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {} 0 R {} >>\nstartxref\n{}\n%%EOF\n",
                offsets.len(),
                self.root,
                self.trailer_extra,
                xref_offset
            )
            .as_bytes(),
        );
        out
    }

    /// Compressed layout: plain objects go into one object stream, and the
    /// cross-reference data is a Flate-compressed xref stream with a PNG
    /// predictor.
    pub fn build_compressed(&self) -> Vec<u8> {
        let objs = self.sorted();
        let objstm_num = self.size();
        let xref_num = objstm_num + 1;
        let size = xref_num + 1;

        // Object stream contents.
        let mut header = String::new();
        let mut body = Vec::new();
        let mut compressed = Vec::new(); // (num, index)
        for (num, b) in &objs {
            if let Body::Plain(text) = b {
                header.push_str(&format!("{} {} ", num, body.len()));
                compressed.push((*num, compressed.len() as u32));
                body.extend_from_slice(text.as_bytes());
                body.push(b'\n');
            }
        }
        let mut objstm_data = header.clone().into_bytes();
        objstm_data.extend_from_slice(&body);

        let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets: Vec<Option<usize>> = vec![None; size as usize];
        for (num, b) in &objs {
            if let Body::Stream { .. } = b {
                offsets[*num as usize] = Some(out.len());
                write_object(&mut out, *num, b);
            }
        }
        offsets[objstm_num as usize] = Some(out.len());
        write_object(
            &mut out,
            objstm_num,
            &Body::Stream {
                dict: format!(
                    "/Type /ObjStm /N {} /First {} /Filter /FlateDecode",
                    compressed.len(),
                    header.len()
                ),
                data: zlib(&objstm_data),
            },
        );
        let xref_offset = out.len();
        offsets[xref_num as usize] = Some(xref_offset);

        // Rows: type (1 byte), field 2 (4 bytes), field 3 (2 bytes).
        let mut rows: Vec<[u8; 7]> = Vec::new();
        for num in 0..size {
            let mut row = [0u8; 7];
            if let Some(off) = offsets[num as usize] {
                row[0] = 1;
                row[1..5].copy_from_slice(&(off as u32).to_be_bytes());
            } else if let Some(&(_, idx)) = compressed.iter().find(|(n, _)| *n == num) {
                row[0] = 2;
                row[1..5].copy_from_slice(&objstm_num.to_be_bytes());
                row[5..7].copy_from_slice(&(idx as u16).to_be_bytes());
            } else {
                row[5..7].copy_from_slice(&0xFFFFu16.to_be_bytes());
            }
            rows.push(row);
        }
        // PNG "Up" predictor on every row.
        let mut predicted = Vec::new();
        let mut prev = [0u8; 7];
        for row in &rows {
            predicted.push(2u8);
            for i in 0..7 {
                predicted.push(row[i].wrapping_sub(prev[i]));
            }
            prev = *row;
        }
        write_object(
            &mut out,
            xref_num,
            &Body::Stream {
                dict: format!(
                    "/Type /XRef /Size {size} /W [1 4 2] /Root {} 0 R {} /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 7 >>",
                    self.root, self.trailer_extra
                ),
                data: zlib(&predicted),
            },
        );
        out.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
        out
    }
}

fn write_object(out: &mut Vec<u8>, num: u32, body: &Body) {
    out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
    match body {
        Body::Plain(text) => out.extend_from_slice(text.as_bytes()),
        Body::Stream { dict, data } => {
            out.extend_from_slice(format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes());
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream");
        }
    }
    out.extend_from_slice(b"\nendobj\n");
}

/// Byte offset of the first occurrence of `needle`.
pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Byte offset of the last occurrence of `needle`.
pub fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Appends an incremental update replacing/adding `objects`.
pub fn append_update(base: &[u8], objects: &[(u32, Vec<u8>)], root: u32) -> Vec<u8> {
    let idx = rfind_bytes(base, b"startxref").expect("base has startxref");
    let tail = String::from_utf8_lossy(&base[idx + 9..]).into_owned();
    let prev: usize = tail.split_whitespace().next().unwrap().parse().unwrap();
    let size = objects.iter().map(|(n, _)| *n).max().unwrap() + 1;

    let mut out = base.to_vec();
    let mut offsets = Vec::new();
    for (num, body) in objects {
        offsets.push((*num, out.len()));
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n");
    for (num, off) in &offsets {
        out.extend_from_slice(format!("{num} 1\n{off:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root {root} 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

/// A minimal TrueType font (sfnt) whose only table is a Windows Unicode
/// cmap (format 4) mapping each `(char, glyph id)` pair.
pub fn truetype_with_cmap(pairs: &[(char, u16)]) -> Vec<u8> {
    let pairs: Vec<(u16, u16)> = pairs.iter().map(|&(c, g)| (c as u16, g)).collect();
    sfnt(&[(b"cmap", cmap_table(3, 1, &pairs))])
}

/// A `post` table (version 2.0) naming glyphs 0.. by custom names.
pub fn post_table(names: &[Option<&str>]) -> Vec<u8> {
    let mut t = 0x0002_0000u32.to_be_bytes().to_vec();
    t.extend_from_slice(&[0; 28]);
    t.extend_from_slice(&(names.len() as u16).to_be_bytes());
    let mut custom = Vec::new();
    for n in names {
        let idx = match n {
            None => 0u16,
            Some(name) => {
                custom.push(*name);
                257 + custom.len() as u16
            }
        };
        t.extend_from_slice(&idx.to_be_bytes());
    }
    for name in custom {
        t.push(name.len() as u8);
        t.extend_from_slice(name.as_bytes());
    }
    t
}

/// A cmap table with one format-4 subtable for (platform, encoding).
pub fn cmap_table(platform: u16, encoding: u16, pairs: &[(u16, u16)]) -> Vec<u8> {
    let be16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_be_bytes());
    let mut segs: Vec<(u16, u16)> = pairs.to_vec();
    segs.sort();
    segs.push((0xFFFF, 0));
    let mut sub = Vec::new();
    be16(&mut sub, 4);
    be16(&mut sub, 0);
    be16(&mut sub, 0);
    be16(&mut sub, segs.len() as u16 * 2);
    sub.extend_from_slice(&[0; 6]);
    for &(c, _) in &segs {
        be16(&mut sub, c);
    }
    be16(&mut sub, 0);
    for &(c, _) in &segs {
        be16(&mut sub, c);
    }
    for &(c, g) in &segs {
        be16(&mut sub, if c == 0xFFFF { 1 } else { g.wrapping_sub(c) });
    }
    for _ in &segs {
        be16(&mut sub, 0);
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, platform, encoding] {
        be16(&mut cmap, v);
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    cmap
}

/// Assembles an sfnt file from `(tag, table)` pairs.
pub fn sfnt(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = 0x0001_0000u32.to_be_bytes().to_vec();
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let mut body = Vec::new();
    for (tag, data) in tables {
        out.extend_from_slice(*tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&((12 + 16 * tables.len() + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
    }
    out.extend_from_slice(&body);
    out
}

pub const HELVETICA: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

/// Builder pre-populated with a catalog, a page tree and one page per
/// content string, all using Helvetica as `/F1`.
pub fn text_document(pages: &[&str]) -> PdfBuilder {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let font = b.add(HELVETICA);
    let mut kids = Vec::new();
    for content in pages {
        let content = b.add_stream("", content.as_bytes());
        let page = b.add(&format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
        ));
        kids.push(format!("{page} 0 R"));
    }
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(
        tree,
        &format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len()),
    );
    b.root(catalog);
    b
}

/// One-page document with empty (unsigned) signature fields, as an author
/// prepares them for signers. Each field is `(name, rect, extra entries)`:
/// a merged field and widget with a placeholder appearance, listed in the
/// page's `/Annots` and the AcroForm. `compressed` selects the layout.
pub fn document_with_empty_signature_fields(fields: &[(&str, [f64; 4], &str)], compressed: bool) -> Vec<u8> {
    document_with_empty_signature_fields_and(fields, &[], compressed)
}

/// [`document_with_empty_signature_fields`] plus extra objects, numbered
/// from `7 + fields.len()` in order (for indirect `/SV` or `/Lock`
/// dictionaries).
pub fn document_with_empty_signature_fields_and(
    fields: &[(&str, [f64; 4], &str)],
    objects: &[&str],
    compressed: bool,
) -> Vec<u8> {
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]);
    let page = 5; // catalog, tree, font, content, page
    let placeholder = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1]", b"");
    let mut refs = Vec::new();
    for (name, [x0, y0, x1, y1], extra) in fields {
        let field = b.add(&format!(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T ({name}) /Rect [{x0} {y0} {x1} {y1}] /F 4 \
             /P {page} 0 R /AP << /N {placeholder} 0 R >> {extra} >>"
        ));
        refs.push(format!("{field} 0 R"));
    }
    for object in objects {
        b.add(object);
    }
    let refs = refs.join(" ");
    b.set(
        page,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
             /Contents 4 0 R /Annots [{refs}] >>"
        ),
    );
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{refs}] >> >>"),
    );
    if compressed { b.build_compressed() } else { b.build() }
}

/// Two-page document with an AcroForm holding one field of every type,
/// inherited attributes, widgets with and without `/P`, a text value in a
/// stream, fields of unknown or missing type, and a field listing itself as
/// a kid. `tests/forms.rs` documents the expected reading.
pub fn sample_form(compressed: bool) -> Vec<u8> {
    sample_form_with(compressed, true)
}

/// [`sample_form`], optionally without its pathological fields (`bogus`,
/// `untyped` and the self-referencing `loop`), which some external tools
/// (pyHanko) refuse to read.
pub fn sample_form_with(compressed: bool, pathological: bool) -> Vec<u8> {
    let mut b = text_document(&[
        "BT /F1 12 Tf 72 740 Td (Application form) Tj ET",
        "BT /F1 12 Tf 72 740 Td (Page two) Tj ET",
    ]);
    let (page1, page2) = (5, 7); // catalog, tree, font, content, page, content, page
    let ap = b.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", b"");
    let name = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (Name) /TU (Full name) /V (Ada Lovelace) \
         /DV () /MaxLen 20 /Rect [100 700 300 720] /P {page1} 0 R >>"
    ));
    let address = b.reserve();
    let street = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /T (street) /Parent {address} 0 R /Rect [100 650 300 670] \
         /P {page1} 0 R >>"
    ));
    let city = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /T (city) /Parent {address} 0 R /Ff 0 /V (Torino) \
         /Rect [100 620 300 640] /P {page1} 0 R >>"
    ));
    b.set(
        address,
        &format!("<< /FT /Tx /T (address) /Ff 4096 /V (Via Roma 1) /Kids [{street} 0 R {city} 0 R] >>"),
    );
    // No /P: found through page 2's /Annots.
    let agree = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /V /Yes /AS /Yes /Rect [100 700 112 712] \
         /AP << /N << /Yes {ap} 0 R /Off {ap} 0 R >> >> >>"
    ));
    let color = b.reserve();
    let red = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /Parent {color} 0 R /AS /Off /Rect [100 580 112 592] \
         /P {page1} 0 R /AP << /N << /Off {ap} 0 R /Red {ap} 0 R >> >> >>"
    ));
    let blue = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /Parent {color} 0 R /AS /Blue /Rect [120 580 132 592] \
         /P {page1} 0 R /AP << /N << /Blue {ap} 0 R /Off {ap} 0 R >> /D << /Blue {ap} 0 R >> >> >>"
    ));
    b.set(
        color,
        &format!("<< /FT /Btn /T (color) /Ff 49152 /V /Blue /Kids [{red} 0 R {blue} 0 R] >>"),
    );
    let country = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Ch /T (country) /Ff 393216 \
         /Opt [[(IT) (Italia)] (FR)] /V (IT) /DV (FR) /Rect [100 540 300 560] /P {page1} 0 R >>"
    ));
    let langs = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Ch /T (langs) /Ff 2097152 /Opt [(en) (it) (de)] \
         /V [(en) (de)] /Rect [100 480 300 530] /P {page1} 0 R >>"
    ));
    let submit = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (submit) /Ff 65536 /V /Ignored \
         /Rect [100 440 160 460] /P {page1} 0 R >>"
    ));
    let sig = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /Rect [0 0 0 0] /P {page1} 0 R >>"
    ));
    let notes_value = b.add_flate_stream("", b"Line 1\nLine 2");
    let notes = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (notes) /V {notes_value} 0 R \
         /Rect [100 300 300 400] /P {page2} 0 R >>"
    ));
    let bogus = b.add("<< /FT /Xx /T (bogus) >>");
    let untyped = b.add("<< /T (untyped) /V (x) >>");
    let looped = b.reserve();
    b.set(looped, &format!("<< /FT /Tx /T (loop) /Kids [{looped} 0 R] >>"));

    let on_page1 = [name, street, city, red, blue, country, langs, submit, sig].map(|n| format!("{n} 0 R"));
    let mut fields = vec![address, name, agree, color, country, langs, submit, sig, notes];
    if pathological {
        fields.extend([bogus, untyped, looped]);
    }
    let fields: Vec<String> = fields.iter().map(|n| format!("{n} 0 R")).collect();
    let page = |content: u32, annots: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
             /Contents {content} 0 R /Annots [{annots}] >>"
        )
    };
    b.set(page1, &page(4, &on_page1.join(" ")));
    b.set(page2, &page(6, &format!("{agree} 0 R {notes} 0 R")));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{}] /DA (/Helv 0 Tf 0 g) >> >>",
            fields.join(" ")
        ),
    );
    if compressed { b.build_compressed() } else { b.build() }
}

/// A tagged one-page form: a `/Document` element holding a paragraph (MCID
/// 0 of the page) and two `/Form` elements whose kids are the object
/// references of a text field (`name`, object 10) and a check box (`check`,
/// object 12, element without `/Pg`); a third widget (`plain`) has no
/// structure element. With `classic` the page has `/StructParents 0` and
/// the parent tree is one `/Nums` node; otherwise the page has no key yet
/// and the tree has a `/Kids` leaf.
pub fn tagged_form(classic: bool) -> Vec<u8> {
    tagged_form_with(classic, "")
}

/// [`tagged_form`] with `name_extra` in the `name` widget.
pub fn tagged_form_with(classic: bool, name_extra: &str) -> Vec<u8> {
    let content = match classic {
        true => "/P <</MCID 0>> BDC BT /F1 12 Tf 72 740 Td (Body) Tj ET EMC",
        false => "BT /F1 12 Tf 72 740 Td (Body) Tj ET",
    };
    let mut b = text_document(&[content]);
    let ap = b.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 200 20]",
        b"0 g 0 0 200 20 re f",
    );
    assert_eq!(ap, 6);
    let (root, document) = (b.reserve(), b.reserve());
    let paragraph = b.add("<< /Type /StructElem /S /P /P 8 0 R /Pg 5 0 R /K 0 >>");
    let name = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [100 700 300 720] /AP << /N 6 0 R >> \
         /StructParent 1 {name_extra} >>"
    ));
    let name_element = b.add(&format!(
        "<< /Type /StructElem /S /Form /P 8 0 R /Pg 5 0 R /K << /Type /OBJR /Obj {name} 0 R /Pg 5 0 R >> >>"
    ));
    let check = b.add(
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (check) /V /Yes /AS /Yes /Rect [100 600 120 620] \
         /AP << /N << /Yes 6 0 R /Off 6 0 R >> >> /StructParent 2 >>",
    );
    let check_element = b.add(&format!(
        "<< /Type /StructElem /S /Form /P 8 0 R /K [<< /Type /OBJR /Obj {check} 0 R >>] >>"
    ));
    let plain =
        b.add("<< /Type /Annot /Subtype /Widget /FT /Tx /T (plain) /Rect [100 500 300 520] /AP << /N 6 0 R >> >>");
    assert_eq!(
        (root, document, paragraph, name, name_element, check, check_element),
        (7, 8, 9, 10, 11, 12, 13)
    );
    let tree = match classic {
        true => "<< /Nums [0 [9 0 R] 1 11 0 R 2 13 0 R] >>".to_owned(),
        false => format!(
            "<< /Kids [{} 0 R] >>",
            b.add("<< /Limits [1 2] /Nums [1 11 0 R 2 13 0 R] >>")
        ),
    };
    let kids = match classic {
        true => "[9 0 R 11 0 R 13 0 R]",
        false => "[11 0 R 13 0 R]",
    };
    b.set(
        document,
        &format!("<< /Type /StructElem /S /Document /P 7 0 R /K {kids} >>"),
    );
    b.set(
        root,
        &format!("<< /Type /StructTreeRoot /K 8 0 R /ParentTree {tree} /ParentTreeNextKey 3 >>"),
    );
    let struct_parents = if classic { "/StructParents 0" } else { "" };
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> \
             /Contents 4 0 R /Annots [10 0 R 12 0 R {plain} 0 R] {struct_parents} >>"
        ),
    );
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R /MarkInfo << /Marked true >> \
             /AcroForm << /Fields [10 0 R 12 0 R {plain} 0 R] >> >>"
        ),
    );
    b.build()
}

/// Adds XMP metadata declaring PDF/A-2b and returns its object number, for
/// the catalog's `/Metadata`. Only the declaration (the document is not
/// otherwise conforming): enough for pdfrs to apply PDF/A's rules.
pub fn pdfa_metadata(b: &mut PdfBuilder) -> u32 {
    let xmp = "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
               <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
               <rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\
               <pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance>\
               </rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";
    b.add_stream("/Type /Metadata /Subtype /XML", xmp.as_bytes())
}

/// Adds XMP metadata declaring PDF/UA-1 and returns its object number, like
/// [`pdfa_metadata`]: enough for pdfrs to apply PDF/UA's rules.
pub fn pdfua_metadata(b: &mut PdfBuilder) -> u32 {
    b.add_stream("/Type /Metadata /Subtype /XML", PDFUA_XMP.as_bytes())
}

/// An XMP packet declaring PDF/UA-1 (`pdfuaid:part` 1) and a title.
pub const PDFUA_XMP: &str = "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
     <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
     <rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\"><pdfuaid:part>1</pdfuaid:part>\
     </rdf:Description><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
     <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Form</rdf:li></rdf:Alt></dc:title></rdf:Description>\
     </rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";

/// [`tagged_form`] declaring PDF/UA-1 in its XMP metadata, with a `/Lang`
/// (an appended revision: metadata object 50 and a new catalog).
pub fn pdfua_tagged_form() -> Vec<u8> {
    let xmp = PDFUA_XMP.as_bytes();
    let mut metadata = format!("<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n", xmp.len()).into_bytes();
    metadata.extend_from_slice(xmp);
    metadata.extend_from_slice(b"\nendstream");
    let catalog = b"<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R /MarkInfo << /Marked true >> \
        /AcroForm << /Fields [10 0 R 12 0 R 14 0 R] >> /Metadata 50 0 R /Lang (en-US) \
        /ViewerPreferences << /DisplayDocTitle true >> >>";
    append_update(&tagged_form(true), &[(1, catalog.to_vec()), (50, metadata)], 1)
}

/// [`tagged_form`] (classic) with its parent tree split over two indirect
/// leaves under an indirect node (60: leaf 61 with keys 0 and 1, leaf 62
/// with key 2) and an ID tree (63, one leaf 64) naming the two `/Form`
/// elements `e1` (`name`, 11) and `e2` (`check`, 13). An appended revision.
pub fn tagged_form_with_trees() -> Vec<u8> {
    let objects = [
        (
            7,
            "<< /Type /StructTreeRoot /K 8 0 R /ParentTree 60 0 R /ParentTreeNextKey 3 /IDTree 63 0 R >>",
        ),
        (
            11,
            "<< /Type /StructElem /S /Form /P 8 0 R /Pg 5 0 R /ID (e1) /K << /Type /OBJR /Obj 10 0 R /Pg 5 0 R >> >>",
        ),
        (
            13,
            "<< /Type /StructElem /S /Form /P 8 0 R /ID (e2) /K [<< /Type /OBJR /Obj 12 0 R >>] >>",
        ),
        (60, "<< /Kids [61 0 R 62 0 R] >>"),
        (61, "<< /Limits [0 1] /Nums [0 [9 0 R] 1 11 0 R] >>"),
        (62, "<< /Limits [2 2] /Nums [2 13 0 R] >>"),
        (63, "<< /Kids [64 0 R] >>"),
        (64, "<< /Limits [(e1) (e2)] /Names [(e1) 11 0 R (e2) 13 0 R] >>"),
    ];
    let objects: Vec<(u32, Vec<u8>)> = objects.iter().map(|(n, s)| (*n, s.as_bytes().to_vec())).collect();
    append_update(&tagged_form(true), &objects, 1)
}

/// [`tagged_form`] (classic) whose `/StructTreeRoot` is a direct dictionary
/// inside the catalog (an appended revision; object 7 is left unused). With
/// `document_element` the root's only kid is the `/Document` element (8);
/// otherwise its kids are the paragraph and the two `/Form` elements. The
/// root's kids have no `/P` (a direct root cannot be referred to).
pub fn tagged_form_direct_root(document_element: bool) -> Vec<u8> {
    let kids = if document_element {
        "8 0 R"
    } else {
        "[9 0 R 11 0 R 13 0 R]"
    };
    let catalog = format!(
        "<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> \
         /StructTreeRoot << /Type /StructTreeRoot /K {kids} /ParentTree << /Nums [0 [9 0 R] 1 11 0 R 2 13 0 R] >> \
         /ParentTreeNextKey 3 >> /AcroForm << /Fields [10 0 R 12 0 R 14 0 R] >> >>"
    );
    let mut objects = vec![(1, catalog)];
    match document_element {
        true => objects.push((
            8,
            "<< /Type /StructElem /S /Document /K [9 0 R 11 0 R 13 0 R] >>".to_owned(),
        )),
        false => objects.extend([
            (9, "<< /Type /StructElem /S /P /Pg 5 0 R /K 0 >>".to_owned()),
            (
                11,
                "<< /Type /StructElem /S /Form /Pg 5 0 R /K << /Type /OBJR /Obj 10 0 R /Pg 5 0 R >> >>".to_owned(),
            ),
            (
                13,
                "<< /Type /StructElem /S /Form /K [<< /Type /OBJR /Obj 12 0 R >>] >>".to_owned(),
            ),
        ]),
    }
    let objects: Vec<(u32, Vec<u8>)> = objects.into_iter().map(|(n, s)| (n, s.into_bytes())).collect();
    append_update(&tagged_form(true), &objects, 1)
}

/// Whether the revision `appended` (as `*_appended` functions return it)
/// writes object `n`.
pub fn rewrites(appended: &[u8], n: u32) -> bool {
    let head = format!("{n} 0 obj");
    appended.starts_with(head.as_bytes()) || find_bytes(appended, format!("\n{head}").as_bytes()).is_some()
}

/// Every entry of a number tree (`/Nums` leaves under `/Kids`) or, with
/// `leaf` = `Names`, a name tree, in tree order. Checks that each node but
/// the root has `/Limits` matching its keys and no node is empty.
pub fn tree_entries<'a>(
    doc: &pdfrs::Document<'a>,
    node: &pdfrs::Object<'a>,
    leaf: &str,
) -> Vec<(pdfrs::Object<'a>, pdfrs::Object<'a>)> {
    fn walk<'a>(
        doc: &pdfrs::Document<'a>,
        node: &pdfrs::Object<'a>,
        leaf: &str,
        is_root: bool,
        out: &mut Vec<(pdfrs::Object<'a>, pdfrs::Object<'a>)>,
    ) {
        use pdfrs::Object;
        let dict = doc.resolve_dict(node).expect("tree node is a dictionary");
        let start = out.len();
        if let Some(entries) = dict.get(leaf) {
            let Ok(Object::Array(items)) = doc.deref(entries) else {
                panic!("leaf entries are an array")
            };
            assert_eq!(items.len() % 2, 0, "key/value pairs");
            for pair in items.chunks(2) {
                out.push((doc.deref(&pair[0]).unwrap(), pair[1].clone()));
            }
        }
        if let Some(kids) = dict.get("Kids") {
            let Ok(Object::Array(kids)) = doc.deref(kids) else {
                panic!("/Kids is an array")
            };
            for kid in &kids {
                walk(doc, kid, leaf, false, out);
            }
        }
        if !is_root {
            assert!(out.len() > start, "a node without entries");
            let Some(Ok(Object::Array(limits))) = dict.get("Limits").map(|l| doc.deref(l)) else {
                panic!("a node without /Limits")
            };
            let keys = &out[start..];
            let (lo, hi) = (&keys[0].0, &keys[keys.len() - 1].0);
            assert_eq!((&limits[0], &limits[1]), (lo, hi), "/Limits match the node's keys");
        }
    }
    let mut out = Vec::new();
    walk(doc, node, leaf, true, &mut out);
    out
}

/// Single-page document with Helvetica as `/F1`.
pub fn single_page(content: &str) -> Vec<u8> {
    text_document(&[content]).build()
}

/// Text of every page, using default options.
pub fn extract(pdf: &[u8]) -> String {
    pdfrs::Document::parse(pdf)
        .expect("document parses")
        .extract_text()
        .expect("text extraction succeeds")
}
