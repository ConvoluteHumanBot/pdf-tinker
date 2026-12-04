# pdfrs

A fast, memory-efficient PDF library in Rust built around **operation-specific parsing strategies**: each operation reads only the parts of the file it needs.

> **Project status: v0.1, unreleased.** **Text extraction and text location/search are stable**: feature-complete for now, with their remaining gaps tracked under [Known limits](#known-limits-of-the-stable-components). Other operations are planned. Until 1.0, the rest of the API may still change.

## Why another PDF library?

Most PDF libraries load the whole document into an object tree before doing anything. pdfrs instead treats each operation as a **strategy** that touches only the objects it needs:

| Operation | What it reads | What it never builds |
|---|---|---|
| Text extraction *(stable)* | page tree, content streams, fonts, form XObjects | images, form fields, annotations, a full object tree |
| Text location / search *(stable)* | same as text extraction, plus glyph geometry | anything else |
| Signing in append mode, PAdES B-B to B-LTA *(available)* | trailer, catalog, AcroForm, target page | page contents, a full object tree |
| Form reading and filling *(available, feature `form`)* | trailer, catalog, AcroForm field tree, field and widget dictionaries (pages only to place widgets) | page contents, a full object tree |
| Appending pages *(in progress, feature `append`)* | target: page tree root, catalog, AcroForm; sources: the imported pages and the objects they reference | the target's page contents, a full object tree |
| Editing *(planned)* | everything: a full, owned object model | n/a |

Design principles:

- **Lazy and zero-copy.** Opening a document reads only the cross-reference data. Objects are parsed when first requested and borrow names, strings and stream data straight from the input buffer.
- **The core is written from scratch.** Lexer, parser, xref/object streams and every stream decoder live in this crate. External crates are allowed only for specialised domains such as cryptography (encryption, digital signatures).
- **Robust against damaged and hostile files.** Broken xref tables, wrong offsets and wrong stream lengths are repaired. Nesting depth, decompressed size and page count are limited.
- **100% safe Rust.** `unsafe_code` is forbidden for the whole package (library, tests, examples) via the `[lints]` table in `Cargo.toml`, and `tests/policy.rs` checks that the guard stays in place.
- **Embeddable.** No runtime and no garbage collector, and `Document` is `Send + Sync`, so pages can be processed in parallel.

## Quick start

```rust
let bytes = std::fs::read("document.pdf")?;
let doc = pdfrs::Document::parse(&bytes)?;

// Whole document; pages are separated by '\x0C' (form feed).
println!("{}", doc.extract_text()?);

// Per page, with options and positions.
use pdfrs::text::{ReadingOrder, TextExtractor, TextOptions};
let mut extractor = TextExtractor::with_options(
    &doc,
    TextOptions::default().with_reading_order(ReadingOrder::Positional),
);
for span in extractor.page_spans(0)? {
    println!("{:?} {}", span.bbox, span.text);
}

// Search: every match with its page and location (one rect per line).
use pdfrs::text::SearchOptions;
for m in extractor.search("total amount", &SearchOptions::default().with_whole_word(true))? {
    println!("page {}: {:?} at {:?}", m.page, m.text, m.rects);
}
```

Signing and verifying (feature `pades`):

```rust
use pdfrs::sign::{SignOptions, pades};

let key = pades::PrivateKey::from_pkcs8_pem(&std::fs::read_to_string("key.pem")?)?;
let chain = pades::Certificate::from_pem(&std::fs::read_to_string("chain.pem")?)?;
let signer = pades::CmsSigner::new(key, chain)?;          // PAdES B-B; .with_timestamp(tsa) for B-T
let signed = pades::sign(&doc, &SignOptions::default().with_reason("Approval"), &signer)?;

for (info, report) in pdfrs::Document::parse(&signed)?.verify_signatures()? {
    println!("{}: intact = {}, covers {:?}", info.field_name, report.is_intact(), report.coverage);
}

// Certificate trust: chains to your roots, revocation from the DSS or your data.
let roots = pades::Certificate::from_pem(&std::fs::read_to_string("roots.pem")?)?;
let context = pades::ValidationContext::new().with_trust_roots(roots);
for (info, report) in pdfrs::Document::parse(&signed)?.validate_signatures(&context)? {
    println!("{}: trusted = {}", info.field_name, report.is_trusted());
}
```

Without `pades`, any backend can plug in through the `sign::Signer` trait (or `prepare` + `embed` for remote signing).

Reading and filling form fields (feature `form`):

```rust
use pdfrs::form::{self, FieldValue, FillOptions};

for field in doc.form_fields()? {
    println!("{} ({:?}) = {:?}", field.name, field.field_type, field.value);
}
let values = [
    ("applicant.name", FieldValue::Text("Ada Lovelace".into())),
    ("agree", FieldValue::State("Yes".into())),
];
let filled = form::fill(&doc, &values, &FillOptions::default())?;   // original bytes + one new revision
```

From the command line:

```sh
cargo run --release --example extract -- file.pdf              # plain text
cargo run --release --example extract -- file.pdf --spans      # text with positions
cargo run --release --example extract -- file.pdf --stream-order
cargo run --release --example prepare_signature -- in.pdf out.pdf   # empty signature field, for inspection
cargo run --release --features pades --example verify -- file.pdf   # verify signatures
cargo run --release --features pades --example verify -- file.pdf --trust roots.pem   # and certificate trust
```

### Cargo features

| Feature | Default | Adds | Dependencies |
|---|---|---|---|
| `text` | ✅ | text extraction, location and search | none |
| `sign` | ✅ | incremental signing structure, signature reading, appearances, certification | none |
| `form` | | form fields: reading, filling as an incremental update, generated appearances | none |
| `append` | | appending blank pages, pages of other PDFs and JPEG/PNG images as an incremental update | `zune-jpeg` (JPEG decoding when an image is downsampled) and `miniz_oxide` (deflate compression), both pure Rust without `unsafe` |
| `pades` | | CMS/PAdES signing, verification, RFC 3161 timestamps, LTV | pure-Rust RustCrypto crates |
| `pkcs11` | | signing keys on HSMs and smart cards | `cryptoki` (loads the vendor module at runtime) |

## What works today

### File structure

| Feature | Status |
|---|---|
| Classic xref tables, xref streams, hybrid files | ✅ |
| Object streams (compressed objects) | ✅ |
| Incremental updates (`/Prev` chains, newest revision wins) | ✅ |
| Repair: wrong `startxref`, shifted offsets, missing xref/trailer | ✅ by scanning the file for objects |
| Wrong or indirect stream `/Length` | ✅ |
| Page tree with inherited attributes (Resources, MediaBox, CropBox, Rotate), cycle protection | ✅ |
| Encryption (RC4/AES) | ❌ `Error::Encrypted` |

### Stream filters

| Filter | Status |
|---|---|
| FlateDecode (with PNG/TIFF predictors) | ✅ written in this crate, tolerates truncated streams |
| LZWDecode, ASCIIHexDecode, ASCII85Decode, RunLengthDecode | ✅ |
| DCTDecode, JPXDecode, JBIG2Decode, CCITTFaxDecode | ❌ image filters, not needed for text (`Error::UnsupportedFilter`) |

### Text extraction

| Feature | Status |
|---|---|
| Text operators (`Tj`, `TJ`, `'`, `"`), text state, `cm`/`q`/`Q` | ✅ |
| Word spacing from glyph positions (`TJ` kerning, separately placed words) | ✅ |
| Reading order: positional (top to bottom, left to right) or content-stream order | ✅ |
| Rotated text, superscripts/subscripts, "fake bold" de-duplication | ✅ |
| Simple fonts: Standard/WinAnsi/MacRoman encodings, `/Differences`, glyph names | ✅ |
| Type0/CID fonts: Identity-H/V, embedded CMaps, `/W` widths, UCS2/UTF16 CMaps | ✅ |
| `ToUnicode` CMaps (bfchar, bfrange, arrays, ligatures, surrogate pairs) | ✅ |
| Type3 fonts (FontMatrix-scaled widths) | ✅ |
| Form XObjects (nested, recursion-safe), inline images skipped correctly | ✅ |
| Invisible text (OCR layers): included or excluded by option | ✅ |
| Positioned spans with bounding boxes | ✅ |
| Text location: glyphs with bounding boxes | ✅ |
| Search with match locations (one rectangle per line; case-insensitive or exact, whole words, phrases across line breaks, ligatures match their letters) | ✅ |
| Form fields (AcroForm) and annotations | 🚫 out of scope by design: extraction reads only the page content |
| CID fonts with **no** `ToUnicode`: text recovered from the embedded font program (TrueType/OpenType `cmap` and `post` tables, CFF charset), honouring `CIDToGIDMap` | ✅ |
| Simple fonts with **no** `ToUnicode`: built-in encodings of embedded Type 1 / CFF programs, symbolic TrueType via the symbol `cmap` + glyph names, unknown `/Differences` names resolved through the font | ✅ |
| Fonts subset so heavily that no character tables remain | ⚠️ unrecoverable: no text is output rather than guessed glyph numbers |
| Vertical writing (CJK) | ⚠️ treated as horizontal |
| Predefined CJK CMaps (other than UCS2/UTF16) | ⚠️ code lengths approximated |

### Writing and signing

| Feature | Status |
|---|---|
| Incremental updates (`write::IncrementalUpdate`): original bytes untouched, new revision chained with `/Prev`, xref table or xref stream matching the file | ✅ |
| Signature preparation: signature field + widget (invisible or with a rectangle), `/Sig` dictionary, `/Contents` placeholder, exact `/ByteRange`; `adbe.pkcs7.detached` or `ETSI.CAdES.detached` | ✅ |
| Pluggable signing (`sign::Signer` trait, `sign::sign`, or `prepare` + `embed` in two steps for remote/HSM signing) | ✅ |
| Appended output (`sign_appended`, `pades::sign_appended`, `embed_appended`, `IncrementalUpdate::write_appended`): only the new revision, to append to the original file; the original is never copied, so peak memory stays at about the input size | ✅ |
| One signature shown in several places (`SignOptions::with_additional_widget`): signed once, one widget per place in the field's `/Kids`, on any pages; the image and same-size appearances are stored once. PDF 1.x only: PDF 2.0 allows one widget per signature field (ISO 32000-2 12.7.5.5), so it is refused there (`Error::InvalidInput`); sign once per place instead | ✅ |
| Several signatures in one go (`pades::sign_many`): one revision per signature, the document hashed once (running hash state per digest algorithm); output identical to repeated `pades::sign` | ✅ |
| Reading signatures (`Document::signatures`): field tree, metadata, signature bytes, coverage (whole document / earlier revision / invalid byte range) | ✅ |
| CMS/PAdES signatures (`pades`): PAdES baseline (`ETSI.CAdES.detached`, signing-certificate-v2) or classic `adbe.pkcs7.detached`; RSA (PKCS#1 v1.5), ECDSA P-256/P-384; SHA-256/384/512; PKCS#8 keys, PEM/DER certificates | ✅ |
| PAdES levels: B-B, B-T (signature timestamp), B-LT (DSS with certificates, OCSP responses, CRLs, optional VRI), B-LTA (document timestamp) | ✅ |
| RFC 3161 timestamps through a pluggable `TimestampClient` (any HTTP client), plus `LocalTimestampAuthority` for tests and internal TSAs | ✅ |
| Verification (`Document::verify_signatures`): digest, signature value, signature and document timestamps, coverage | ✅ |
| Certificate trust (`Document::validate_signatures` / `pades::validate` with a `ValidationContext`): chains built to the caller's trust roots only (from the CMS, DSS, timestamp tokens and caller intermediates), RFC 5280 path checks (validity, basic constraints and path length, key usage, name constraints, unknown critical extensions; a critical time-stamping usage for TSAs), revocation through OCSP and CRLs found in the DSS, the CMS (`adbe-revocationInfoArchival`), the caller's data or a pluggable `RevocationFetcher` (pdfrs ships no HTTP client); missing revocation data `Required` (default), `IfAvailable` or `Off`. Time model after ETSI EN 319 102-1: a trusted signature timestamp moves the validation time back, and a trusted document timestamp extends the earlier signatures and timestamps it covers, so a certificate that expired or was revoked later still validates. Results: `Trusted`, `Failed` (revoked) or `Indeterminate`, with the chain and the revocation source of every certificate | ✅ |
| &nbsp;&nbsp;• certificate policies (recognised, not processed), name constraints other than directory names, e-mail addresses and DNS names, indirect and delta CRLs, revocation of delegated OCSP responders; revocation data without `nextUpdate` counts as fresh for 24 hours | ❌ |
| Visible appearance: the caller's text only (pdfrs adds none), word-wrapped to the box with real Helvetica widths and sized automatically (4–72 pt; text that cannot fit is an error, never cut), optional JPEG image on the left or right; upright on rotated pages (`/Rotate`, or an existing widget's `/MK /R`). Without an embedded font, characters outside WinAnsiEncoding are an error (`MissingGlyph`), never drawn as a substitute. In tagged PDFs, visible signature fields join the logical structure; PDF/UA documents need a tooltip (`SignOptions::with_tooltip`) and an embedded font, as PDF/A ones do | ✅ |
| Appearance text in an embedded TrueType font (`sign::TrueTypeFont::from_file` / `from_bytes`, `Appearance::with_font`), e.g. for Central European, Greek or Cyrillic text: subset to the glyphs used (whole font if its license forbids subsetting), embedded as PDF/A requires (Type0 Identity-H, CIDFontType2, `/CIDToGIDMap /Identity`, widths from the font, `/CIDSet`, `/ToUnicode`); fonts whose license forbids embedding are refused; a character the font lacks is `Error::MissingGlyph` (PDF/A forbids `.notdef`). The default, Helvetica, is not embedded, so in a document that declares PDF/A (XMP metadata) appearance text needs a font: without one it is refused (`Error::InvalidInput`), since pdfrs bundles no font program. Signing a PDF/A-2b document (invisible, or visible with an embedded font and a JPEG, up to B-LT) keeps it conformant according to veraPDF | ✅ |
| &nbsp;&nbsp;• OpenType/CFF (`.otf`) and collection (`.ttc`) fonts, scripts that need shaping (Arabic, Hebrew, Indic), line breaking for CJK text without spaces, PNG images with transparency | ❌ |
| Certification signatures (DocMDP, permission levels 1–3) | ✅ |
| DocMDP honoured when signing (`Document::docmdp_permissions`): with P = 1 new signatures are refused (`Error::NotPermitted`) while document timestamps and DSS updates stay allowed (ISO 32000-2 Table 257); P = 2/3 allow signing; a certification must be the first signature. Reads `/Perms /DocMDP`, DocMDP signature references and PDF 2.0 field-lock `/P` (most restrictive wins) | ✅ |
| PKCS#11 tokens (`pkcs11`): RSA and ECDSA keys on HSMs and smart cards | ✅ |
| Signing pre-existing empty signature fields (`SignOptions::with_create_field(false)` + the field's fully qualified name), in a new revision; errors if the field is missing, not a signature field or already signed (and, when creating, if the name exists). Widgets stay in place; with an appearance, each gets it sized to its own rectangle | ✅ |
| Field locks (FieldMDP): a filled field's `/Lock` becomes the signature's FieldMDP reference; fields locked by earlier signatures (`All` / `Include` / `Exclude`) cannot be signed | ✅ |
| Seed values (`/SV`, ISO 32000-2 Tables 237/238) honoured when signing a pre-existing field; read with `Document::seed_value`. Errors are `Error::SeedValue` | ✅ |
| &nbsp;&nbsp;• signature dictionary: `/Reasons` (required list, or no reason for `[(.)]`), `/Filter`, `/SubFilter`, `/V` (up to 3), `/MDP` (approval or certification level) | ✅ |
| &nbsp;&nbsp;• document lock: `/LockDocument` true/false/auto, also `SignOptions::with_lock_document` (sets the field lock's `/P 1`, PDF 2.0) | ✅ |
| &nbsp;&nbsp;• `pades::sign` adapts the CMS: first listed `/SubFilter` it can produce, required `/DigestMethod`, PAdES-EPES `signature-policy-identifier` from `/SignaturePolicyOID` | ✅ |
| &nbsp;&nbsp;• `pades::sign` checks the signer: certificate `/Subject`, `/Issuer` (chain verified by signature), `/OID` policies, `/SubjectDN`, `/KeyUsage`; required `/TimeStamp` needs a TSA | ✅ |
| &nbsp;&nbsp;• other signers vouch through `Signer::check_seed_value`; the default refuses required signer constraints | ✅ |
| &nbsp;&nbsp;• required `/LegalAttestation`, `/AppearanceFilter`, `/AddRevInfo` (revocation data inside a PKCS#7 signature) | ❌ refused (signing does not take place, as the spec requires) |
| RSASSA-PSS, PKCS#12 key files, a built-in HTTP client for OCSP/CRL (plug one in through `RevocationFetcher`) | ❌ |
| Signing encrypted or repaired documents | ❌ rejected explicitly |

**External validation:**
- **pyHanko 0.38**, trusting only the test root, reports pdfrs signatures at every PAdES level as intact, valid and trusted, with valid timestamps and a passing DocMDP check.
  - Its difference analysis rates DSS and document-timestamp revisions as LTA updates, so they keep a P = 1 certification valid.
  - An invisible approval signature after a P = 2 certification is rated "form filling", which is permitted.
  - A *visible* approval signature in a **new** field after a certification is permitted by the spec (and Acrobat) but rejected by pyHanko's default policy, which is stricter on purpose (`allow_new_visible_after_certify`).
  - Visible signatures in **pre-existing** fields of a certified form pass pyHanko's default policy. pyHanko also reads back the FieldMDP lock written from the field's `/Lock`.
  - Seed values: pyHanko's check passes, with one exception. pyHanko's own forms write `/DigestMethod` entries as strings, and its validator rejects the spec's names (`[/SHA384]`), which it compares as `/sha384`. pdfrs follows the spec (an array of names) and reads both forms. A document locked by `/LockDocument` keeps its signature valid through B-LTA updates.
- **Trust validation** (generated test PKI with OCSP and CRLs, `PDFRS_TRUST_OUT=<dir> cargo test --features pades --test trust write_samples`): pyHanko, with hard-fail revocation and the document's DSS as its only revocation source, reaches the same verdict as pdfrs on every sample. That includes a signer whose certificate expired after the signature timestamp, and a timestamp authority kept valid by a later document timestamp; pyHanko checks both at the timestamp time. On the revoked-signer samples, pyHanko's full validation stops at an unrelated OCSP response (the TSA's) that it does not skip. Its CRL check alone agrees with pdfrs: revoked before the timestamp is revoked, and revoked after it is good at the timestamp time.
- **On the real-world corpus,** pdfrs verification agrees with pyHanko on every third-party signature, including multi-revision documents. The corpus signatures embed only the signer's certificate, so they cannot exercise chains or revocation.
- **Structure:** MuPDF opens every prepared document without repair or warnings, and pypdf reads it in strict mode without warnings.

RSA signing uses the `rsa` crate, which is not hardened against timing side channels (RUSTSEC-2023-0071). For keys on shared machines, prefer ECDSA keys or a PKCS#11 token.

### Forms

Feature `form`, off by default. Forms are a separate strategy: parsing a document never reads the form, and text extraction never sees field values.

| Feature | Status |
|---|---|
| Reading fields (`Document::form_fields`): fully qualified name, alternate name, type (text, check box, radio button, push button, combo box, list box, signature), flags, value and default value, options with export values, `/MaxLen`, widgets with page, rectangle and on-state; inherited attributes resolved | ✅ |
| Filling (`form::fill`, `form::fill_appended`): text (with `/MaxLen`, multiline only where allowed), check boxes and radio buttons (on-state or export value), combo boxes (including editable ones) and list boxes (multi-select updates `/I`); clearing a value. Written as one incremental update: the original bytes are untouched and only the filled fields, and widgets whose state or appearance changes, are rewritten | ✅ |
| Signed and certified documents: certification P = 1 and fields locked by an earlier signature are refused (`Error::NotPermitted`); with P = 2/3 earlier signatures keep covering their own revision | ✅ |
| Generated appearances (default) for text, combo and list fields. Fonts: with a caller-supplied TrueType font (`FillOptions::with_font`, embedded as a subset), every text uses it unless the field's own font is embedded and can draw the text; without one, the field's `/DA` font (a usable `/DR` font, or Helvetica/Courier, not embedded), and text it cannot draw is an error. pdfrs bundles no font program; single-line with automatic size and alignment, multiline with word wrap, comb, password, list rows with the selection highlighted; background, border and rotation from `/MK`. Text that does not fit is an error, never cut. `AppearanceMode::NeedAppearances` leaves appearances to the viewer instead | ✅ |
| Read-only fields: refused unless `FillOptions::with_fill_read_only(true)` | ✅ |
| Form JavaScript, calculated fields (`/CO`) and formatting actions (`/AA`) | 🚫 never run: the caller passes the final, formatted values |
| Reset (`form::reset`, `form::reset_appended`): fields get their default values, or none, like a reset-form action; all resettable fields or the ones named | ✅ |
| PDF/A documents (detected from the XMP metadata): only embedded fonts, so a caller font is required unless the field's font is embedded, and `NeedAppearances` is refused; output never silently breaks PDF/A | ✅ |
| Hybrid XFA forms (AcroForm + `/XFA`): filled after removing the XFA part, only on request (`FillOptions::with_remove_xfa`) and never in certified documents. Dynamic XFA forms are refused | ✅ |
| Flattening (`form::flatten` for the fields named, a name covering the fields below it; `form::flatten_all_except` for all the others) and removal (`form::remove`): appearances drawn into the page content exactly where viewers show them (optional content kept, hidden widgets skipped; missing or stale appearances generated first), fields and widgets removed from the form. In tagged PDFs, flattened fields stay in the logical structure (as marked content with their role) and removed ones leave it. Signed signature fields, locked fields and certified documents are refused | ✅ |
| Adding fields (`form::add_fields`): text, check boxes, radio buttons, combo and list boxes, and empty signature fields to sign later, with generated appearances; dotted names add parent fields; in tagged PDFs they join the logical structure. Refused in certified documents and for locked names | ✅ |
| PDF/UA documents (detected from the XMP metadata like PDF/A ones): appearance text needs an embedded font, and new visible fields need a tooltip | ✅ |
| Push buttons, writing rich text (`/RV`) | ❌ |

**External validation:**
- **Real-world corpus:** on its 145 fields, pypdf lists the same field names and reads the same values. Filling the text fields and check boxes there (126 with generated appearances) keeps the original bytes, needs no repair and leaves the extracted text unchanged. One document is refused with generated appearances because two of its fields are too small for any text at their fixed font size; it fills with `NeedAppearances`. pypdf and PyMuPDF read back every filled value, and MuPDF renders the generated appearances as expected. Every corpus document with fields can be flattened and have its fields removed without repair; MuPDF renders each page identically, pixel for pixel, before and after flattening, and pypdf reads every result in strict mode without warnings. veraPDF (PDF/UA-1) reports no new failure after flattening or removal on synthetic tagged forms and the tagged corpus documents.
- **pyHanko 0.38**, on certified (P = 2) forms that are filled and then reset, keeps every signature intact, valid and trusted and rates the changes as form filling. Two cases fail only its default difference policy, where pdfrs follows ISO 32000: a radio button's widget state (pyHanko doesn't track widgets without a name) and a multi-select list box's `/I` selection indices.
- **veraPDF** finds filled PDF/A-2b forms conformant when the text is drawn with an embedded font (also at level U).

### Appending pages

Feature `append`, off by default, in progress. Pages of other PDFs, whole PDFs, JPEG and PNG images and blank pages are added at the end of a document as an incremental update, which keeps existing signatures valid. Annotations and form fields of imported pages are kept working (links relinked, fields merged into the AcroForm), flattened into the page, or removed. Images get a page of their size (bounded to A4, EXIF orientation honoured), are downsampled to 72 dpi by default, and are tagged as artifacts or figures with alternative text in tagged documents.

| Feature | Status |
|---|---|
| Blank pages (`Source::blank`), pages of other PDFs (`Source::document`, `Source::pages` in any order, the target itself included), through `append::append` / `append::append_appended` (the new revision alone) | ✅ |
| Annotations (`AppendOptions::with_annotations`): `Keep` (default: links relinked to the copies, form fields joining the target's AcroForm, renamed `name_2`... on conflict, signed signatures copied unsigned), `Flatten` (stored appearances drawn into the page) or `Remove`; layers and the PDF version carried over | ✅ |
| Documents with approval signatures: accepted, each signature keeps covering its own revision. Certified documents are refused | ✅ |
| Images as pages (`Source::image`): JPEG (baseline and progressive; gray, RGB, CMYK) and PNG (every colour type and depth, interlaced, transparency as a soft mask). The page has the image's size at its resolution, bounded to A4 turned like the image; EXIF orientation honoured | ✅ |
| Image resolution (`AppendOptions::with_max_image_dpi`, default 72 dpi, `None` to keep every pixel): finer images are downsampled, JPEGs re-encoded at `with_jpeg_quality` (default 85). Otherwise JPEGs are embedded as they are and plain PNGs keep their compressed data | ✅ |
| Images in tagged documents: an artifact, or a `/Figure` with alternative text (`Source::with_alt_text`) | ✅ |
| Other image formats (TIFF, GIF, BMP, WebP), ICC profiles, PDF/A and PDF/UA targets for imported pages, tagging imported page content | ❌ (next steps) |

**External validation:** on the real-world corpus every document can be appended to itself and to the others without repair, with the existing pages' text unchanged and imported pages extracting like their source. MuPDF renders imported pages pixel-identical to their source pages, and image pages match the upright pictures (JPEG passthrough identical to MuPDF's own rendering of the file). pypdf reads every output in strict mode without warnings. veraPDF (PDF/UA-1) finds no new failure on tagged documents with appended images when the document declares a language.

## Stability

Text extraction (`pdfrs::text`: `TextExtractor`, `Document::extract_text`) and text location/search (`page_glyphs`, `search`, `search_page`, `Document::search`) are **stable**: their scope is complete for now and changes to them are deliberate.

- **API.** Breaking changes are caught by `tests/api.rs` and by `cargo semver-checks` in CI, and need a version bump.
- **Output.** The extracted text is pinned by golden files (`tests/corpus/`). Any change shows up as a diff that must be reviewed before it's accepted.
- **Scope.** Only page content is read. Form fields and annotations stay out of scope by design.

## Known limits of the stable components

These are accepted gaps, kept here as a reminder for future work. None of them causes a crash or wrong-but-confident output except where noted.

**Fonts and encodings**
- Vertical writing (CJK, Identity-V) is laid out as horizontal text.
- Predefined CJK CMaps other than the Unicode ones (UCS2/UTF16) are approximated as 2-byte Identity, so code lengths and CIDs can be wrong for those fonts. *(Can produce wrong text.)*
- CID-keyed CFF fonts without `ToUnicode` carry no glyph names, so their text cannot be recovered.
- Fonts subset without any character tables (no `ToUnicode`, no `cmap`/`post`) are unrecoverable. pdfrs outputs nothing instead of guessing.
- Simple fonts with an explicit base encoding and no unresolved `/Differences` names never consult the embedded program, so codes that encoding leaves undefined stay empty.
- Bold/italic standard-14 fonts without `/Widths` use the regular face's widths, which only affects spacing heuristics.

**Layout**
- Word gaps and line grouping are heuristics (`word_gap`, baseline tolerance) tuned on a small corpus. Positional order reads multi-column pages row by row across columns; `ReadingOrder::ContentStream` is the alternative.

**Location and search**
- Glyph boxes use estimated ascent/descent (0.8 / 0.2 of the font size), not the font descriptor's real values.
- Words hyphenated across a line break ("exam-" / "ple") are not joined.
- There is no accent-insensitive matching.
- Each `search_page` call re-interprets the page. There is no index for running many queries on the same page.

**Documents**
- Encrypted documents are rejected (`Error::Encrypted`) until the encryption milestone.

## Work in progress and roadmap

The next milestones, roughly in order:

1. **Real-world validation.** Fill `tests/corpus/` with PDFs from many producers (Word, LaTeX, browsers, scanners with OCR, Acrobat) and refine the layout heuristics against them. *(Started: the first 14 documents agree with at least one reference library on every page-content character.)*
2. ~~**TrueType / CFF / Type 1 character tables.**~~ Done: fonts without `ToUnicode` (composite and simple) fall back to the embedded font program.
3. ~~**Text location / search API.**~~ Done: `page_glyphs`, `search` / `search_page` with per-line rectangles. Text extraction and search are now **stable**; their refinements are listed under [Known limits](#known-limits-of-the-stable-components).
4. **Encryption.** Standard security handler (RC4, AES-128/256) behind a `crypto` feature with external crypto crates.
5. ~~**Incremental signing.**~~ Done: PAdES B-B to B-LTA, verification, timestamps, LTV, appearances, certification, PKCS#11. Efficiency work done: exact signature size, appended output without copying the original. Certificate trust validation done (caller roots, RFC 5280 paths, OCSP/CRL offline or through a pluggable fetcher, ETSI EN 319 102-1 time model). *Next:* RSASSA-PSS, PKCS#12.
6. **Editing.** Forms are available (feature `form`: reading, filling, generated appearances, reset, PDF/A-aware fonts, hybrid XFA, flattening and field removal, adding fields, PDF/UA); push buttons and rich text come later. Appending pages is in progress (feature `append`: blank pages, pages of other PDFs and JPEG/PNG images done; PDF/A and PDF/UA targets next). *Planned:* an owned, mutable object model and a writer (full rewrite and incremental save).
7. **Performance work.** Memory-mapped input, benchmarks, SIMD in hot loops if profiling justifies it, parallel page extraction.
8. **Rendering** (long term). Another `ContentSink` on top of the same interpreter.

## Performance

Performance is tracked in a separate benchmark repository, [pdf-bench](https://github.com/ConvoluteHumanBot/pdf-bench), which holds the harnesses, protocol and full results. It compares pdfrs with other libraries on the same documents, measuring speed and peak memory:
- **text extraction** against OpenPDF (Java), MuPDF (C, through PyMuPDF) and pypdf (Python), with a character coverage check;
- **signing** against OpenPDF and pyHanko (Python).

Results for 14 real-world documents (December 2026, Intel Core Ultra 7 255H, WSL, native release build). The speed figure is the geometric mean of per-document warm-time ratios:

| Text extraction | Speed vs pdfrs | Peak memory |
|---|---|---|
| **pdfrs** | 1× (68 ms for all 14 documents) | 4–5 MB |
| MuPDF | 5.5× slower | ~57 MB |
| OpenPDF | 12.6× slower | ~290 MB (JVM) |
| pypdf | 29× slower | ~44 MB |

| Signing (RSA-2048, SHA-256, incremental) | Speed vs pdfrs | Peak memory | Added to the file |
|---|---|---|---|
| **pdfrs** | 1× (0.9–1.5 ms per document) | 3–6 MB | 3.7 KB |
| OpenPDF | 7.4× slower | ~180 MB (JVM) | 20.6 KB |
| pyHanko | 66× slower | ~70 MB | 6.5 KB |

| Signing (ECDSA P-256, SHA-256, incremental) | Speed vs pdfrs | Peak memory | Added to the file |
|---|---|---|---|
| **pdfrs** | 1× (0.1–0.6 ms per document) | 3–6 MB | 2.7 KB |
| OpenPDF | 26× slower | ~190 MB (JVM) | 20.6 KB |
| pyHanko | 57× slower | ~70 MB | 5.3 KB |

- **pdfrs was the fastest library on every document** for both operations.
- **Signing time is mostly cryptography.** The RSA-2048 private-key operation takes ~0.8 ms and hashing ~0.25 ms per MB; parsing, writing the new revision and embedding the signature take 30–90 µs. With an ECDSA P-256 key the key operation takes ~0.09 ms, so pdfrs signs the same documents 3.3× faster in total (4.7 ms vs 15.6 ms). When you control the key, prefer P-256; RSA stays fully supported for certificates issued with RSA keys.
- **Signatures are sized exactly.** The space reserved for the signature is the CMS size computed from the key and certificate chain (plus 12 KB when a timestamp is added), not a fixed 16 KB.
- **Repeated signing is cheap.** Showing a signature in 50 places as one signature with 50 widgets is about 50× faster than 50 signatures (1.3 ms vs 76 ms with RSA-2048 on a 1.4 MB document) and adds 11 KB instead of 193 KB. When separate signatures are really needed, `pades::sign_many` hashes the document only once: 10 signatures on a 52 MB PDF take 48 ms instead of 378 ms (RSA-2048), or 35 ms instead of 369 ms (P-256).
- **Large files can be signed without a second copy.** `pades::sign_appended` returns only the new revision. On a 52 MB PDF it peaks at 55 MB of memory and takes 14 ms, against 106 MB and 33 ms when the whole signed document is built in memory (as in the table above).
- **The signed outputs are correct.** pyHanko validates every RSA output of the three libraries, and every P-256 output of pdfrs and pyHanko, as intact, valid and trusted. OpenPDF's P-256 signatures have correct values but label the algorithm with the key OID instead of `ecdsa-with-SHA256`, so pyHanko rejects them.
- **Runtimes are included.** Peak memory counts each library's runtime (JVM, Python interpreter).

Treat these as indicative numbers, not a rigorous comparison.

## Architecture

```text
src/
├── lexer.rs, parser.rs   zero-copy tokenizer and object parser
├── object.rs             Object<'a>, Dict, Name, PdfString, Stream
├── xref.rs, objstm.rs    xref tables/streams, incremental updates, repair
├── filters/              stream decoders (flate, lzw, ascii, predictor)
├── document.rs, page.rs  lazy object resolution, page tree, stream decoding
├── content/              content-stream parser + interpreter (ContentSink trait)
├── font/                 encodings, glyph list, CMaps, standard-14 metrics, embedded font programs
├── text/                 text extraction + location/search strategy
├── write/                object serialization, incremental updates
├── acroform.rs           field-tree walk, DocMDP/FieldMDP permissions (shared by signing and forms)
├── appearance/           appearance building blocks: text layout, TrueType subsetting and embedding, placement
├── append/               append strategy: blank pages, pages of other PDFs and images as a new revision
├── image/                JPEG and PNG reading, resampling, JPEG encoding (shared by signing and append)
├── form/                 form strategy: reading, filling, adding, flattening fields; generated appearances
├── tagged.rs             widgets in the logical structure of tagged PDFs (shared by signing and forms)
└── sign/                 signing strategy (prepare/embed, Signer trait), signature reading
```

Layers depend only on the layers below them:

```text
strategies   text::TextExtractor, search, sign, form, append   (future: editing, rendering)
content      ContentParser + Interpreter  ->  ContentSink events
document     Document::resolve / page / decode_stream (lazy, cached object streams)
xref         object number -> byte offset / object stream slot
parser       Object<'a> borrowing from the input bytes
```

New operations plug in on top of the shared layers:

- **Content-based** operations (rendering, search, redaction) implement `content::ContentSink` and reuse the interpreter.
- **Structural** operations (signing, metadata) call `Document::resolve` and touch only the objects they need.

Cargo features keep builds lean: `text` (on by default) adds the font layer and the content interpreter, and a signing-only build can turn it off.

## Testing

```sh
cargo test                                # all suites
cargo test --test text_extraction         # one suite
PDFRS_BLESS=1 cargo test --test corpus    # refresh golden files after an intended change
```

| Suite | Purpose |
|---|---|
| unit tests (`src/**`) | each layer in isolation: lexer, parser, filters (checked against a reference zlib), CMaps, encodings, layout |
| `tests/document.rs` | xref variants, object streams, incremental updates, repair of damaged files, page tree |
| `tests/text_extraction.rs` | one test per extraction rule: spacing, line breaking, ordering, encodings, Type0/ToUnicode, XObjects, inline images |
| `tests/robustness.rs` | deterministic fuzzing (mutations, truncations, pathological inputs): must never panic or hang |
| `tests/api.rs` | public API contract and trait guarantees (`Send + Sync`, error traits) |
| `tests/policy.rs` | project policies stay enforced (no `unsafe` code) |
| `tests/corpus.rs` | golden-file regressions over real PDFs in `tests/corpus/` |

Breaking changes are guarded at three levels:

1. **`tests/api.rs`** uses only the public API, so it stops compiling if that API changes.
2. **Public types are `#[non_exhaustive]`.** Options and errors can grow without breaking callers.
3. **CI runs `cargo semver-checks`** on every pull request, plus tests on Linux/Windows/macOS, the minimum Rust version (1.85), rustfmt, clippy and rustdoc.

### Windows note

If Smart App Control is enabled, Windows blocks locally built (unsigned) executables: test binaries, and the build scripts of the `pades` dependencies. Without `pades`, `cargo build`, `clippy` and `doc` still work on Windows. For the tests, and for anything with `pades`, use WSL (`scripts/wsl-test.sh` explains the setup; with `build-essential` installed it builds natively):

```sh
wsl bash scripts/wsl-test.sh test --all-features
```

## License

pdfrs is released under the [MIT License](LICENSE). Copyright (c) 2026 Alessandro Ragusi.

Some built-in data tables (a glyph-name subset of the Adobe Glyph List and the Core 14 font widths) are derived from Adobe sources. Their notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Unless you state otherwise, any contribution you intentionally submit for inclusion in pdfrs is licensed under the MIT License, without additional terms or conditions.

## Contributing

- Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and the full test suite before opening a pull request.
- Every bug fix comes with a test that reproduces it. Every new extraction rule gets its own test in `tests/text_extraction.rs`.
- Changes to extracted text show up as `tests/corpus` diffs. Review them, then bless them.
- Keep the core dependency-free. Propose any new dependency in an issue first.
- No `unsafe` code. Lifting this policy is a maintainer decision and must be discussed first.
