# Third-party notices

pdfrs is licensed under the MIT License (see `LICENSE`). It has no runtime dependencies. Some built-in data tables are derived from third-party sources, credited below.

## Adobe Glyph List (subset)

`src/font/glyph_list.rs` contains a subset of the glyph-name-to-Unicode mappings of the Adobe Glyph List (AGL), <https://github.com/adobe-type-tools/agl-aglfn>. The subset was re-keyed into Rust tables, and names outside Latin, Greek and common symbols were omitted.

```
Copyright 2002-2019 Adobe (http://www.adobe.com/).

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice,
   this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of Adobe nor the names of its contributors may be used to
   endorse or promote products derived from this software without specific
   prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## Adobe Core 14 font metrics (subset)

`src/font/standard.rs` contains the advance widths of the printable ASCII glyphs of Helvetica and Times-Roman, and `src/appearance/text.rs` the Helvetica advance widths of the WinAnsiEncoding glyphs plus its ascender and descender, taken from Adobe's Core 14 AFM font metric files.

> Copyright (c) 1985, 1987, 1989, 1990, 1991, 1992, 1993, 1997 Adobe Systems Incorporated. All Rights Reserved.

Adobe distributes the Core 14 AFM files under terms that allow use, copying and distribution for any purpose, with or without modification, provided that copyright notices are retained and modifications are noted.

**Modifications:** only the advance widths for U+0020–U+007E of the two regular faces (`font/standard.rs`), and the advance widths of the WinAnsiEncoding codes 0x20–0xFF plus the ascender and descender of Helvetica (`appearance/text.rs`, indexed by WinAnsi code; the Euro, absent from the 1997 file, is given the width of the digits) were extracted. All other metrics, kerning data and the remaining faces are not included.

## ISO 32000 encoding tables

The StandardEncoding, WinAnsiEncoding and MacRomanEncoding tables in `src/font/encoding.rs` follow Annex D of ISO 32000-1 (PDF 1.7). They are factual character mappings and are listed here for reference only.

## Development-only dependencies

`miniz_oxide` (MIT / Zlib / Apache-2.0) is used only by the test suite. It is not part of the library and is not distributed with it.
