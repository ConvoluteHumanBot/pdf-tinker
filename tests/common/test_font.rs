//! A small synthetic TrueType font for tests, shared by the integration
//! tests (`tests/common`) and the unit tests of `src/sign/truetype.rs`.
//!
//! 2048 units per em, short `loca`, eight glyphs:
//!
//! | gid | glyph      | char   | advance (units / per mille) |
//! |-----|------------|--------|-----------------------------|
//! | 0   | .notdef    |        | 1024 / 500                  |
//! | 1   | space      | U+0020 | 569 / 278                   |
//! | 2   | A          | U+0041 | 1366 / 667                  |
//! | 3   | B          | U+0042 | 1366 / 667                  |
//! | 4   | dieresis   | U+00A8 | 682 / 333                   |
//! | 5   | Adieresis  | U+00C4 | 1366 / 667 (composite: 2 + 4) |
//! | 6   | Omega      | U+03A9 | 1593 / 778                  |
//! | 7   | unused     |        | 1593 / 778 (past `numberOfHMetrics`) |
//!
//! `fs_type` goes into the `OS/2` table.

#![allow(dead_code)]

/// Advances in font units, by glyph id (gid 7 repeats the last one).
pub const TEST_FONT_ADVANCES: [u16; 8] = [1024, 569, 1366, 1366, 682, 1366, 1593, 1593];

/// The test font (see the module documentation).
pub fn test_font(fs_type: u16) -> Vec<u8> {
    let be16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_be_bytes());
    let be32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_be_bytes());

    // glyf: boxes, an empty space, and a composite.
    let simple = |x0: i16, y0: i16, x1: i16, y1: i16| {
        let mut g = Vec::new();
        for v in [1, x0, y0, x1, y1, 3, 0] {
            g.extend_from_slice(&v.to_be_bytes()); // contours, bbox, endPts[0], instruction length
        }
        g.extend_from_slice(&[1, 1, 1, 1]); // on-curve, 16-bit deltas
        for dx in [x0, x1 - x0, 0, x0 - x1] {
            g.extend_from_slice(&dx.to_be_bytes());
        }
        for dy in [y0, 0, y1 - y0, 0] {
            g.extend_from_slice(&dy.to_be_bytes());
        }
        g
    };
    let mut composite = Vec::new();
    for v in [-1i16, 0, 0, 1300, 1700] {
        composite.extend_from_slice(&v.to_be_bytes());
    }
    // ARG_1_AND_2_ARE_WORDS | ARGS_ARE_XY_VALUES (| MORE_COMPONENTS), glyph, dx, dy.
    for (flags, glyph, dx) in [(0x0023u16, 2u16, 0i16), (0x0003, 4, 400)] {
        composite.extend_from_slice(&flags.to_be_bytes());
        composite.extend_from_slice(&glyph.to_be_bytes());
        composite.extend_from_slice(&dx.to_be_bytes());
        composite.extend_from_slice(&0i16.to_be_bytes());
    }
    let glyphs = [
        simple(100, 0, 900, 1400),
        Vec::new(),
        simple(0, 0, 1300, 1400),
        simple(100, 0, 1200, 1400),
        simple(100, 1500, 500, 1700),
        composite,
        simple(50, 0, 1500, 1450),
        simple(0, 0, 1000, 1000),
    ];
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in &glyphs {
        be16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    be16(&mut loca, (glyf.len() / 2) as u16);

    let mut head = Vec::new();
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0); // checkSumAdjustment
    be32(&mut head, 0x5F0F_3CF5);
    be16(&mut head, 0); // flags
    be16(&mut head, 2048); // unitsPerEm
    head.extend_from_slice(&[0; 16]); // created, modified
    for v in [0i16, -434, 1500, 1854] {
        head.extend_from_slice(&v.to_be_bytes()); // bbox
    }
    for v in [0u16, 8, 2, 0, 0] {
        be16(&mut head, v); // macStyle, lowestRecPPEM, direction, indexToLocFormat (short), glyphDataFormat
    }

    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for v in [1854i16, -434, 67, 1593, 0, 0, 1500, 1, 0, 0, 0, 0, 0, 0, 0] {
        hhea.extend_from_slice(&v.to_be_bytes());
    }
    be16(&mut hhea, 7); // numberOfHMetrics

    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0000_5000);
    be16(&mut maxp, glyphs.len() as u16);

    let mut hmtx = Vec::new();
    for (gid, adv) in TEST_FONT_ADVANCES.iter().enumerate().take(7) {
        be16(&mut hmtx, *adv);
        be16(&mut hmtx, if gid == 1 { 0 } else { 100 });
    }
    be16(&mut hmtx, 0); // lsb of glyph 7

    let pairs: [(u16, u16); 6] = [(0x20, 1), (0x41, 2), (0x42, 3), (0xA8, 4), (0xC4, 5), (0x3A9, 6)];
    let mut sub = Vec::new();
    let segs: Vec<(u16, u16)> = pairs.iter().copied().chain([(0xFFFF, 0)]).collect();
    for v in [4u16, 0, 0, segs.len() as u16 * 2, 0, 0, 0] {
        be16(&mut sub, v);
    }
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
    let len = sub.len() as u16;
    sub[2..4].copy_from_slice(&len.to_be_bytes());
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 1] {
        be16(&mut cmap, v);
    }
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);

    let mut os2 = vec![0u8; 96];
    os2[0..2].copy_from_slice(&2u16.to_be_bytes()); // version
    os2[4..6].copy_from_slice(&400u16.to_be_bytes()); // usWeightClass
    os2[8..10].copy_from_slice(&fs_type.to_be_bytes());
    os2[88..90].copy_from_slice(&1409i16.to_be_bytes()); // sCapHeight

    let mut post = Vec::new();
    be32(&mut post, 0x0003_0000);
    post.extend_from_slice(&[0; 28]);

    let ps: Vec<u8> = "PdfrsTest".encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut name = Vec::new();
    for v in [0u16, 1, 18, 3, 1, 0x409, 6, ps.len() as u16, 0] {
        be16(&mut name, v);
    }
    name.extend_from_slice(&ps);

    font_file(&[
        (b"OS/2", os2),
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"name", name),
        (b"post", post),
    ])
}

/// Assembles an sfnt file from `(tag, table)` pairs (checksums left zero).
fn font_file(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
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
