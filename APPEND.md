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
3. **Importing pages:** deep copy with new numbers, shared objects copied once, inherited attributes written on the page, streams copied as stored, structure links / outlines / destinations / labels / AcroForm not copied. Agreed. **Annotations (maintainer, 2026-12-04):** at least three modes:
   - keep them all, AcroForm included, relinked to the new file;
   - flatten everything, then merge;
   - delete everything, then merge.

   Implemented as `AppendOptions::annotations`: `Annotations::Keep` (the default), `Flatten` and `Remove`; see step 2.
4. **Images:** JPEG as is; PNG passthrough with predictors where possible; other formats not at first. Agreed. **Moving `JpegImage`** out of `sign/appearance.rs` into a shared crate-internal module (keeping `sign::JpegImage` as a re-export, signing output unchanged): approved. **Open:** PNGs that need re-encoding (write a deflate encoder, or refuse them at first).
5. **Page size and placement:** **open** (the image's own size at its resolution, or a given page size with the image fitted; EXIF orientation honoured or ignored).
6. **Signed and certified documents:** certified documents refused (any P); appending after approval signatures allowed; check pyHanko, iText and DSS. Agreed.
7. **PDF/A, PDF/UA:** imported PDF pages refused unless the caller opts in. Agreed. **Open:** how images are handled in tagged / PDF/UA documents (tagged `/Figure` with `/Alt`, or `/Artifact`).
8. **Page tree:** new pages under the root `/Pages` (or one new intermediate node), `/Count` updated, the rest untouched. Agreed.
9. **Size limits:** caps on copied objects, image dimensions and decoded PNG size. Agreed.
10. **Shared writer (maintainer, 2026-12-04):** every classic cross-reference section that `IncrementalUpdate` writes starts with the `0 1` / `0000000000 65535 f` subsection. pypdf (strict) warned "Xref table not zero-indexed" on every incremental update with a classic table, including those from signing and form editing. Done (see step 2).

## Progress

(Steps done, what each touched, checks run.)

### Step 1: skeleton and blank pages (2026-12-04, done)

- **Module** `src/append/` (feature `append`, not default): `mod.rs` holds the public API, `tree.rs` the page tree changes.
- **API so far:**
  - `append::append(doc, &[Source], &AppendOptions) -> Result<Vec<u8>>` and `append_appended` (the revision alone).
  - `Source<'s, 'b>` is an opaque struct built by constructors, so new kinds of source don't break the API. So far there is only `Source::blank(width, height)`, in points. The lifetimes are already there for the documents that page sources will borrow.
  - `AppendOptions` is `#[non_exhaustive]` + `Default`, with no fields yet.
- **Page tree:**
  - New pages become the last kids of the root `/Pages` node and its `/Count` grows. With more than 16 new pages (`INTERMEDIATE_NODE_THRESHOLD`), they go below one new `/Pages` node, which becomes the root's last kid, so the root that every append rewrites stays small.
  - An indirect `/Kids` array or `/Count` integer is rewritten in place, and then the root itself isn't rewritten at all.
  - A root held directly in the catalog (not allowed by the spec, but it happens) becomes an indirect object, so the catalog is rewritten.
  - A root that is a `/Page`, or has no `/Kids` and isn't typed `/Pages`, is refused (`InvalidInput`).
  - A missing or invalid `/Count` is replaced by the number of pages found (the only case where the whole tree is walked).
  - A result with more than `MAX_PAGES` (1 000 000) pages is refused with `LimitExceeded`.
- **Inherited attributes:** every new page sets its own `/MediaBox` and `/Resources`. When the root sets a `/CropBox` or a `/Rotate`, which the new page would inherit, the page sets its own: the media box and `0`.
- **Blank pages:** `<< /Type /Page /Parent /MediaBox /Resources << >> >>` with no `/Contents`. Each side must be between 3 and 14 400 pt (ISO 32000-1 Annex C, Table C.1); anything else, NaN and infinity included, is `InvalidInput`.
- **Refusals:** an empty source list (`InvalidInput`). Certified documents at any DocMDP level, through `acroform::docmdp_permissions`, which also counts DocMDP references and the PDF 2.0 `/Lock /P` (`NotPermitted`). Repaired documents (`InvalidInput`, from `IncrementalUpdate::new`). Encrypted documents are already refused by `Document::parse`.
- **Approval signatures:** documents that have only approval signatures are accepted, and the signature then covers `Coverage::Revision` (tested).
- **Tests:**
  - `tests/append.rs`, 11 tests:
    - classic and compressed targets, covering the xref kind, the exact objects rewritten, and `append_appended` being equal to the revision;
    - chained appends;
    - the intermediate node;
    - indirect `/Kids` and `/Count`;
    - inherited `/Rotate` and `/CropBox`;
    - a direct root;
    - a wrong `/Count`;
    - an empty document;
    - refusals;
    - approval-signed and certified documents (P 1/2/3);
    - `write_samples`, which runs only with `PDFRS_APPEND_OUT`.
  - `tests/api.rs::append_api`.
  - The robustness `exercise` appends a blank page to every mutation, and the result must parse without repair.
  - `tests/corpus.rs::corpus_documents_get_a_blank_page`: on every corpus document, including the 14 private ones, the original bytes stay a prefix, no repair is needed, there is exactly one more page and it is the new one, every existing page's text is identical, and the new page has none. Repaired and certified documents are skipped. It passes with no documents.
- **Checks:**
  - `cargo test --all-features` in WSL: all green, corpus included, with no re-blessing.
  - Clippy is clean with all features, default, none, `append` only, `append,text`, `form` only and `sign` only.
  - `cargo doc` with `-D warnings` is clean.
- **External tools:** the `write_samples` outputs (classic, compressed, 20 pages, inherited `/Rotate` + `/CropBox`):
  - MuPDF 1.28.6 opens and renders them all, with no repair and no warnings.
  - pypdf 7.2.0 (strict) reads them all with the right boxes and rotations. On the classic-xref samples it logged "Xref table not zero-indexed". In strict mode it warns about every classic xref section whose first subsection doesn't start at object 0, so the warning came from the shared `IncrementalUpdate` (signed and form-edited files got it too), not from append. Such a section is legal: ISO 32000-1 7.5.4 asks for one subsection starting at 0 only in a file that was never updated. Fixed in the shared writer in step 2 (decision 10).

### Step 2: pages of other PDFs, three annotation modes, the writer fix (2026-12-04, done)

- **Shared writer (decision 10):** `write_xref_table` starts every classic section with `0 1\n0000000000 65535 f\r\n`.
  - It's a separate subsection, so the other runs are unchanged. Xref streams are unchanged.
  - Unit test `write::tests::tables_start_with_the_free_list_head`. The whole suite passes unchanged.
  - **A/B with the validators:** the same signing and form samples (`PDFRS_PADES_OUT ... --test pades write_`, 30 + `forms/`) were written with the old tree (`git archive HEAD`) and with the new one. pyHanko, iText 9.8.1 and DSS 6.5.1 give identical output on both. pypdf strict no longer warns.
- **API:**
  - `Source::document(&doc)` (every page) and `Source::pages(&doc, indices)` (in the order given). `doc` may be the target itself.
  - `AppendOptions::annotations` / `with_annotations`, taking `Annotations::{Keep (default), Flatten, Remove}`. The enum is `#[non_exhaustive]`.
  - `Source` is invariant in `'b`, because `Document` is. Writing `Source::blank(..)` inline infers fine. A helper that returns `Source<'static, 'static>` can't share a slice with sources that borrow a document; make the helper generic over its lifetimes instead (as the test helper `blank_a4` does).
- **Module layout:** `src/append/`:
  - `mod.rs`: API and orchestration;
  - `tree.rs`: the page tree;
  - `copy.rs`: `Copier`, the deep copy;
  - `import.rs`: per-source import and the annotation modes;
  - `catalog.rs`: catalog, AcroForm, layers, version. The catalog is written at most once.
- **Deep copy (`copy.rs`):**
  - References are copied lazily: the first use allocates the new number, and `drain` copies the queue. Each object is copied once per source, so a font on every page is copied once.
  - Streams are copied as stored, and their `/Length` is rewritten.
  - **Never followed (the reference becomes `null`):**
    - dictionaries of type `Catalog`, `Pages`, `Page` (pages not imported; imported pages map to their copy), `StructTreeRoot`, `StructElem`, `MCR`, `OBJR`, `Thread`, `Bead`, `DPart(Root)`, `Sig`, `DocTimeStamp`, `Outlines` and `ObjStm`;
    - anything with `/ByteRange`;
    - annotations and form fields that are not imported.
  - **Dropped keys:**
    - `/StructParent(s)`, everywhere;
    - `/Parent`, outside annotations and fields;
    - on pages: `/B`, `/DPart`, `/StructParents`.
  - **Limits:**
    - `MAX_COPIED_OBJECTS` = 2 000 000 per append, else `LimitExceeded`;
    - a name tree lookup reads at most 10 000 nodes at depth 32 or less.
  - The deep copy is iterative; only direct objects recurse, and those are bounded by the parser's nesting limit.
- **Imported pages:**
  - `/MediaBox` always, `/CropBox` when it differs from the media box, and `/Rotate` when it isn't 0, all resolved through the source tree. The target-root overrides from step 1 are kept.
  - The page's own `/Resources` entry is copied as it is, so an indirect dictionary stays shared. Inherited resources are copied as a direct dictionary.
  - Every other page entry is copied (`/Group`, `/UserUnit`, `/Metadata`, `/AA`, `/Thumb`...).
  - Each source is refused if it is repaired, has out-of-range pages, lists a page twice, or adds no page.
- **`Annotations::Keep`:**
  - Every annotation keeps working, `/P` → its new page.
  - **Links:** explicit destinations, `/Dests` names and `/Names /Dests` strings become explicit destinations to the copy, when their page is imported by the same source. Otherwise the link is dropped, and so is a go-to action elsewhere.
  - **Form fields:**
    - the `/Parent` chain of each imported widget is copied, and `/Kids` is filtered to what leads to imported widgets;
    - the top-level fields join the target's `/Fields`, renamed `name_2`, `name_3`... when the target (or an earlier source) has a top-level field of that name;
    - the source AcroForm's `/DA` and `/Q` are set on the tops that inherited them, its `/DR` names the target lacks are added (a name both have keeps the target's), its `/CO` is appended, and `/NeedAppearances` is carried over;
    - `/SigFlags` gets SignaturesExist when a signature field comes in;
    - signed signature fields are copied unsigned (no `/V`, and the widget has no `/AP`/`/AS`).
  - Only the target AcroForm is rewritten, or its `/Fields`, `/CO`, `/DR` or `/DR` category objects when indirect; the catalog changes only when the AcroForm is new or direct.
- **`Annotations::Flatten`:**
  - The normal appearance of each shown annotation is drawn, using the same 12.5.5 placement, NoRotate handling, `/OC` wrapping and `q`/`Q` framing as `form::flatten`. Popups and Hidden/NoView annotations are skipped. An appearance stream without `/Subtype` gets `/Subtype /Form`.
  - No annotations or fields come in.
  - **Not done:** generating missing appearances, for `/NeedAppearances` forms. It is documented: flatten the source with `form::flatten` first.
  - **Shared with form flattening (maintainer, 2026-12-04: move the code):** `src/appearance/place.rs` holds `numbers`, `placement`, `no_rotate`, `num` and `fresh_name`, which used to be in `form/flatten.rs` (and `numbers` in `form/appearance.rs`). `form` and `append` both use it. Form output is unchanged; append now reads arrays with the form reader (finite numbers only).
- **`Annotations::Remove`:** the pages are imported without annotations.
- **Layers:**
  - Copied OCGs are added to the target's `/OCProperties`: `/OCGs`, then `/OFF` (or `/ON` when the base state is OFF) so each starts as in its source, then `/Order` when the target has one.
  - The properties dictionary, its `/D` and its arrays are rewritten in place when indirect, and created when missing.
- **Version:** when a source's version (header or catalog `/Version`) is later than the target's, the catalog gets `/Version`.
- **Tests:**
  - `tests/append.rs`, now 23 tests:
    - targets and sources in all four classic/compressed combinations, with inherited attributes, the shared font copied once, and the outline, page labels, catalog and source tree not copied;
    - chosen pages and their order, mixed sources, the same page from two sources;
    - self-append;
    - source refusals;
    - 20 imported pages;
    - Keep: every link kind relinked, the popup and its parent, the fields (with `form`: `form_fields` lists `name, sig, group.a, group.b`), `/DA`, `/DR`, `/SigFlags`, an unsigned copy of the signature;
    - links to pages not imported dropped, and the field kids filtered;
    - renaming across the target and two sources;
    - Flatten: drawn text extracts, the hidden stamp isn't drawn, `/Subtype` is added;
    - Remove;
    - layers (a new `/OCProperties`, or an existing indirect one with BaseState OFF and `/Order`);
    - the version raised;
    - `write_samples`, which also writes the fixtures and every corpus document imported in each mode.
  - `tests/api.rs::append_api` (extended).
  - **Robustness:** a new seed (links with named destinations, a popup, a NoRotate stamp with a layer, a rotated tree). `exercise` also appends each mutated document to itself in every mode, and the result must parse without repair.
  - `tests/corpus.rs::corpus_documents_get_imported_pages`:
    - each corpus document is appended to itself in the three modes, and to the next document in Keep mode;
    - the original bytes stay a prefix, no repair is needed, and the existing pages' text is unchanged;
    - imported pages extract exactly like their source pages, except in Flatten mode, where annotations become content.
    - It passes on the 14 private documents and with none.
- **External checks (2026-12-04):**
  - **Samples:** `write_samples` → every fixture and corpus document (numbered, never named) imported after two pages in each mode.
  - **MuPDF 1.28.6:**
    - every output opens without repair or warnings (corpus 00–03 warn about their own parent trees, and their sources warn the same);
    - each imported page renders pixel-identical to its source page (40 dpi; Keep and Flatten against the source with annotations, Remove against it without) in every mode, except two expected cases:
      - Keep, on pages whose only difference is a signed signature widget (corpus 09, 11, 12, and the fixture), whose appearance is dropped by design;
      - Flatten on corpus 13, page 1: an unsigned signature field without `/AP`, for which MuPDF draws its own placeholder and pdfrs draws nothing (stored appearances only).
  - **pypdf 7.2.0 strict:** reads every output and extracts every page with no warnings.
- **Not done yet (later steps):**
  - PDF/A and PDF/UA targets: refuse imported pages unless the caller opts in (decision 7, step 5);
  - tagging imported content in tagged targets;
  - validators on documents appended after a signature (decision 6, step 5);
  - images (steps 3–4).

## Shared files touched

Every change outside this feature's own module(s), so the main session can merge predictably (`Cargo.toml`, `src/lib.rs`, `src/error.rs`, `tests/api.rs`, `tests/common/mod.rs`, anything in `sign/`, `write/`, `appearance/`, `filters/`):

- `Cargo.toml`: new feature `append = []` (not default); `[[test]] append` (`required-features = ["append", "sign", "text"]`).
- `src/lib.rs`: `#[cfg(feature = "append")] pub mod append;`. `mod acroform` is also built with `append`, for the DocMDP check, with `allow(dead_code)` when neither `sign` nor `form` is on.
- `src/lib.rs` (again): `mod appearance` is also built with `append`.
- `src/appearance/mod.rs`, new `src/appearance/place.rs`, `src/form/flatten.rs`, `src/form/appearance.rs` (moving code, maintainer's OK 2026-12-04): the flattening placement helpers moved to `appearance::place` and are built with `form` or `append`. With `append` alone, the rest of `appearance/` is not built (`cfg` on its submodules). `form::flatten` and `form::appearance` import them from there. The unit tests moved with them.
- `src/document.rs`: `MAX_PAGES` is `pub(crate)` (was private), so the append limit matches what the reader accepts.
- `src/write/mod.rs` (decision 10): `write_xref_table` starts with the `0 1` free-list head subsection. This changes the bytes of every classic-table revision (signing, forms, append); validator verdicts are unchanged, as the A/B in step 2 shows. New unit test `tables_start_with_the_free_list_head`.
- `tests/api.rs`: `append_api` (`#[cfg(feature = "append")]`).
- `tests/robustness.rs`: in `exercise`, a blank page and the document appended to itself in every mode; a new `annotated` seed (`#[cfg(feature = "append")]` for the exercise).
- `tests/corpus.rs`: `corpus_documents_get_a_blank_page` and `corpus_documents_get_imported_pages` (`#[cfg(feature = "append")]`).

## Proposed text for CLAUDE.md and README.md

Written here when the work is ready to merge; the main session folds it in.

**CLAUDE.md, Architecture tree** (after `acroform.rs`):

```text
├── append/           (feature `append`, not default) append::append / append_appended, Source (document,
│                     pages, blank), AppendOptions + Annotations (Keep / Flatten / Remove): pages appended as
│                     an incremental update. tree.rs: root /Pages (/Kids, /Count, one intermediate node above
│                     16 pages); copy.rs: Copier (lazy deep copy, new numbers, once per source; never follows
│                     catalog/page tree/structure/signatures/annotations not imported; destinations relinked);
│                     import.rs: imported pages (inherited attributes resolved), the annotation modes, form
│                     fields joining the target AcroForm (renamed on conflict); catalog.rs: catalog written
│                     once, AcroForm merge, layers (/OCProperties), /Version
```

**CLAUDE.md, Architecture tree, `appearance/` entry:** add after `pdfa.rs (...)`: `place.rs (feature `form` or `append`: an appearance's placement on the page, 12.5.5 and NoRotate, shared by form flattening and appended pages with flattened annotations)`, and in `lib.rs`/the module gate: `appearance/` is also built with `append` (only `place.rs`).

**CLAUDE.md, Status:** replace the "Appending pages…" line with:

```markdown
- [ ] Appending pages, PDFs and images at the end of a document, as a new revision (branch `append`, `APPEND.md`; ISO file attachments are not part of it).
  - [x] Steps 1–2 (PR): blank pages; pages of other PDFs (`Source::document`, `Source::pages`) with three annotation modes (maintainer, 2026-12-04): `Keep` (default: annotations and form fields keep working, links relinked to the copies, fields joining the target's AcroForm, renamed `name_2`... on conflict, signed signatures copied unsigned), `Flatten` (stored appearances drawn into the content) and `Remove`. Certified targets refused. Checked on the corpus (prefix, no repair, existing text unchanged, imported pages extract like their source); MuPDF renders imported pages pixel-identical to their source; pypdf strict reads every output without warnings.
  - [x] Shared writer: classic xref sections start with the `0 1` free-list head (pypdf strict warned on every classic-table update); pyHanko, iText and DSS verdicts unchanged (A/B on the signing and form samples).
  - [ ] Images (JPEG, PNG), PDF/A and PDF/UA targets, tagged targets, validators after signatures.
```

**README.md, features list:**

```markdown
- **Appending pages** (feature `append`): pages of other PDFs, whole PDFs and blank pages at the end of a document, as an incremental update that keeps existing signatures valid. Annotations and form fields of imported pages are kept working (links relinked, fields merged into the AcroForm), flattened into the page, or removed.
```
