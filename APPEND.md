# APPEND.md — appending pages, documents and images

Task file of the `append` branch (worktree `../pdfrs-append`; created as `attachment` and renamed on 2026-12-04 to match the module and feature name). Written by the main session as the initial brief; from now on only this branch edits it (see CLAUDE.md, "Parallel work").

## Goal (maintainer, 2026-12-04)

Add pages at the **end** of a PDF, as a **new revision** (incremental update):

- pages of another PDF (all of them, or the ones chosen);
- whole PDF documents;
- images, each becoming a page;
- (to confirm) blank pages.

**Not in scope:** ISO 32000 file attachments (embedded files, `/EmbeddedFiles`, `FileAttachment` annotations, PDF/A-3 associated files). This work only appends pages; real attachments may come later. To avoid confusing the two, the branch, the module and the Cargo feature are all called `append`, never `attachment` (decision 1).

## Constraints (from CLAUDE.md, apply here too)

- **No `unsafe`.** No new runtime dependency without the maintainer's approval (image decoding, compression: write it yourself or ask).
- **Never modify the original bytes.** Updates only append (`write::IncrementalUpdate`, the same machinery as signing and form filling). The new xref section matches the newest one. Repaired and encrypted documents are refused.
- **Touch only what is needed:** the new objects, the page tree nodes that change (normally the root `/Pages`: `/Kids`, `/Count`; an indirect `/Kids` array is rewritten in place), and nothing else unless a decision says so.
- **A separate strategy:** parse only what the operation needs. Don't walk or materialise unrelated objects of either document.
- **Text extraction and search are stable:** don't change them. They're the main test oracle: the existing pages' text must be unchanged, and an imported page must extract exactly like the source page.
- **No panics on input** (both the target and the source document, and image files): bounds-checked reads, limits on sizes, robustness seeds.
- Follow ISO 32000 even where a validator is stricter. External tools (pypdf, MuPDF, veraPDF, pyHanko, iText, DSS) are only called, never copied from.
- Never print the text or personal data of private PDFs; summarise.

## Decisions proposed by the main session (see "Decisions" below for the answers)

Proposals in *italics*; record each answer here with its date.

1. **Name:** module and feature. *`append` (module `pdfrs::append`, feature `append`, not default), so that `attachment(s)` stays free for ISO embedded files.*
2. **API shape.** *One function taking a list of sources, writing one revision: `append::append(doc, &[Source], &AppendOptions) -> Result<Vec<u8>>` + `append_appended` (only the revision, like `sign_appended` / `fill_appended`). `Source::pages(&Document, range/indices)`, `Source::document(&Document)`, `Source::image(Image, PagePlacement)`, maybe `Source::blank(width, height)`.*
3. **Importing pages from another PDF:**
   - *deep-copy the objects reachable from each page (contents, resources, fonts, XObjects, patterns...) with new object numbers; objects shared between imported pages (a font used on every page) are copied once;*
   - *inherited attributes (`/Resources`, `/MediaBox`, `/CropBox`, `/Rotate`) are written on the copied page itself, because it gets a new parent;*
   - *streams are copied as stored (no decoding or re-encoding);*
   - *dropped: `/Parent` (replaced), `/StructParents` and other structure links, `/B` (article beads), `/Thumb`?;*
   - *annotations: to decide. Widgets would bring fields that aren't in the target's AcroForm, and links to pages of the source break. Proposal: drop widgets and links with internal destinations, keep the rest; or drop all annotations by default, with an option to keep them.*
   - *outlines, named destinations, page labels, the structure tree and the AcroForm of the source are not copied.*
4. **Images.** *JPEG (baseline and progressive) is embedded as is (`DCTDecode`, as `sign::JpegImage` already does). PNG is embedded without re-compressing when possible: its zlib data becomes a `FlateDecode` stream with `/DecodeParms << /Predictor 15 /Colors /BitsPerComponent /Columns >>` (gray, RGB, palette with `/Indexed`, 8-bit, not interlaced). Alpha, interlacing, 16-bit and `tRNS` need decoding (the inflater exists) and writing again; pdfrs has no deflate encoder yet: either write one (stored blocks are trivial; real compression is more work) or refuse these PNGs at first. Other formats (TIFF, GIF, BMP, WebP) not supported at first.*
   - **Moving code:** reusing the JPEG reader means moving `JpegImage` out of `sign/appearance.rs` into a shared crate-internal module (keeping `sign::JpegImage` as a re-export). That needs the maintainer's OK (CLAUDE.md: moving code between modules).
5. **Image page size and placement.** *Options: the image's own size at its resolution (JFIF / pHYs density, else 72 dpi), or a given page size (A4, Letter, custom) with the image fitted (keeping proportions, centered, optional margin). The EXIF orientation of JPEGs: honour it with `/Rotate` or a matrix, or ignore it?*
6. **Signed and certified documents.** *A certified document (DocMDP, any P) is refused: no permission level allows adding pages (only instantiating page templates, which this is not). After approval signatures only, appending is allowed (ISO 32000 sets no limit; earlier signatures keep covering their revision; validators will report the change: check with pyHanko, iText and DSS what they say). FieldMDP locks are irrelevant (no fields are touched).*
7. **PDF/A, PDF/UA and tagged documents.** Pages from another PDF can break PDF/A (fonts not embedded, transparency, colour spaces) and PDF/UA (untagged content). *Proposal: in documents declaring PDF/A or PDF/UA (`appearance/pdfa.rs` reads both), refuse imported PDF pages, unless the caller opts in. For images, PDF/A needs an output intent compatible with the colour space; PDF/UA needs the image tagged as a `/Figure` with `/Alt` text. In tagged documents, either tag new content (figure + alt text for images) or mark it as `/Artifact`. To decide.*
8. **Page tree shape.** *Append the new pages to the root `/Pages` `/Kids` (or, with many pages, under one new intermediate `/Pages` node added to the root), updating `/Count`. The rest of the tree is untouched.*
9. **Size limits.** *A cap on the number of objects copied per source (like `MAX_PAGES`), on image dimensions (width × height × components bounded before any allocation), and on decoded PNG size.*

## Suggested steps

1. Settle decisions 1–3 with the maintainer; skeleton module + feature; append blank pages (page tree update, `/Count`, xref matching, classic and compressed documents).
2. Import pages from another PDF (deep copy, inherited attributes, shared objects copied once, object streams in the source, repaired/encrypted sources refused).
3. JPEG images (after decision 4's move), page size and placement.
4. PNG images (passthrough first; decoding cases per decision 4).
5. Signed, certified, PDF/A, PDF/UA and tagged documents (decisions 6–7).
6. External checks: pypdf (strict) and MuPDF open every result without warnings or repair; MuPDF renders of imported pages are pixel-identical to the source pages; veraPDF on PDF/A samples; pyHanko, iText, DSS on signed samples.

## Tests to have

- `tests/append.rs` (new): every source kind, classic and compressed (`build()` / `build_compressed()`) targets and sources, indirect `/Kids`, inherited attributes, shared resources copied once, refusals.
- **Invariants on the corpus (private included):**
  - appending every corpus document to every other (or to a fixed one) keeps the original bytes as a prefix, needs no repair, keeps every existing page's text identical, and each imported page's text equals that page's text in its source;
  - the corpus loop must pass with no documents (CI has no private corpus).
- Robustness: append on every mutation of the seeds (as target and as source); damaged JPEG/PNG never panic.
- `tests/api.rs` for every public item.

## Decisions

(Record the maintainer's answers here, numbered as above, with the date.)

The maintainer agreed to the proposals above on 2026-12-04. Where a proposal offered alternatives, the choice is still open and must be settled before that step:

1. **Name:** module `pdfrs::append`, feature `append` (not default). Agreed; the branch, worktree and task file were renamed to `append` too (maintainer, 2026-12-04).
2. **API:** one function taking a list of sources, one revision; `append` + `append_appended`; sources for pages, whole documents, images (and blank pages). Agreed.
3. **Importing pages:** deep copy with new numbers, shared objects copied once, inherited attributes written on the page, streams copied as stored, structure links / outlines / destinations / labels / AcroForm not copied. Agreed. **Open:** annotations (drop widgets and internal links and keep the rest, or drop all by default with an option).
4. **Images:** JPEG as is; PNG passthrough with predictors where possible; other formats not at first. Agreed. **Moving `JpegImage`** out of `sign/appearance.rs` into a shared crate-internal module (keeping `sign::JpegImage` as a re-export, signing output unchanged): approved. **Open:** PNGs that need re-encoding (write a deflate encoder, or refuse them at first).
5. **Page size and placement:** **open** (the image's own size at its resolution, or a given page size with the image fitted; EXIF orientation honoured or ignored).
6. **Signed and certified documents:** certified documents refused (any P); appending after approval signatures allowed; check pyHanko, iText and DSS. Agreed.
7. **PDF/A, PDF/UA:** imported PDF pages refused unless the caller opts in. Agreed. **Open:** how images are handled in tagged / PDF/UA documents (tagged `/Figure` with `/Alt`, or `/Artifact`).
8. **Page tree:** new pages under the root `/Pages` (or one new intermediate node), `/Count` updated, the rest untouched. Agreed.
9. **Size limits:** caps on copied objects, image dimensions and decoded PNG size. Agreed.

## Progress

(Steps done, what each touched, checks run.)

## Shared files touched

Every change outside this feature's own module(s), so the main session can merge predictably (`Cargo.toml`, `src/lib.rs`, `src/error.rs`, `tests/api.rs`, `tests/common/mod.rs`, anything in `sign/`, `write/`, `appearance/`, `filters/`):

(none yet)

## Proposed text for CLAUDE.md and README.md

Written here when the work is ready to merge; the main session folds it in.
