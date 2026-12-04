# CLAUDE.md

Guidance for Claude Code (and humans) working on this repository. `README.md` is the user-facing overview; this file is about **how to work on the code** and **where things stand** on `main`. Work in progress on feature branches is tracked in one `<TASK>.md` per branch (see "Parallel work").

## Project in one paragraph

pdfrs is a Rust PDF library built around **operation-specific parsing strategies**: each operation (text extraction now; signing, search, editing and rendering later) parses only the objects it needs. The core (lexer, parser, xref, filters, fonts, content interpreter) is written from scratch with **no runtime dependencies**. External crates are acceptable only for specialised domains (cryptography for encryption and signing; JPEG decoding and deflate compression for appended images, feature `append`). Goals, in order: correctness on real-world (often broken) files, speed, low memory use.

## License

MIT, Copyright (c) 2026 Alessandro Ragusi (`LICENSE`, `license = "MIT"` in Cargo.toml). Data derived from third-party sources must be credited in `THIRD_PARTY_NOTICES.md` and in a header comment in the source file: Adobe Glyph List (BSD-3-Clause) in `font/glyph_list.rs`, and the Adobe Core 14 AFM widths in `font/standard.rs` and `appearance/text.rs`. Never copy code or data with incompatible licenses (GPL, LGPL, AGPL, e.g. from MuPDF or Poppler) into the crate. New dependencies must have MIT-compatible licenses.

## Commands

**Location (since 2026-12-04):** on the main development machine the checkout lives in WSL (`Ubuntu-26.04`): `~/github/pdfrs`, feature worktrees `~/github/pdfrs-<task>`, the benchmark at `~/github/pdf-bench`. Cargo runs natively there; `scripts/wsl-test.sh <cargo args>` does the same with the build in `~/pdfrs-target` (main) or `~/pdfrs-target-<folder>` (worktrees), so parallel builds never wait on each other's cargo lock. `gh` is installed and logged in, and git uses SSH.

The Rust toolchain is installed in `~/.cargo/bin` and may not be on `PATH` in a fresh shell. On Windows, in PowerShell, prepend it with `$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"`.

```sh
cargo build
cargo fmt                                            # rustfmt.toml: max_width = 120
cargo clippy --all-targets -- -D warnings            # must be clean
cargo clippy --no-default-features --all-targets -- -D warnings
cargo doc --no-deps                                  # RUSTDOCFLAGS=-D warnings in CI
cargo test                                           # on Windows: see the caveat below
PDFRS_BLESS=1 cargo test --test corpus               # rewrite golden files (review the diff!)
cargo run --release --example extract -- file.pdf [--spans] [--stream-order]
cargo run --release --example inspect -- file.pdf    # structure only, prints no document text
```

Benchmark: it lives in the separate repository [pdf-bench](https://github.com/ConvoluteHumanBot/pdf-bench), checked out locally at `../pdf-bench` (any folder name works; next to this checkout it reads the private corpus from here). Run `./setup.sh` once, then `./run.sh [--operation extract|sign]`, under Linux/WSL.
- **Compared libraries:**
  - extraction: OpenPDF (built from `../openPDF`), MuPDF (PyMuPDF) and pypdf;
  - signing: OpenPDF and pyHanko.
- **Never copy code or techniques from those libraries.** They are only called through their public APIs, for measurement.
- **When to run:** after performance-relevant changes. Compare against previous `results/*-<operation>.json` from the same machine.
- **What lives here:** only the summary tables (README "Performance" section).

**Windows caveat** (for a checkout on the Windows side; the reason the work moved to WSL): on the main development machine, Smart App Control blocks locally built executables (`os error 4551`): test binaries, and the build scripts and proc macros pulled in by the `pades` dependencies. Without `pades`, build, clippy and doc work on Windows. **Tests, and everything with `pades`/`pkcs11`, run in WSL**:

```sh
wsl.exe -d Ubuntu-26.04 --cd <repo> -- bash scripts/wsl-test.sh test --all-features [--test pades]
wsl.exe -d Ubuntu-26.04 --cd <repo> -- bash scripts/wsl-test.sh clippy --all-targets --all-features -- -D warnings
```

WSL has `build-essential` (installed by the maintainer on 2026-12-01), so the script builds natively for glibc. The musl/rust-lld fallback only remains for machines without a C toolchain. Build output goes to `~/pdfrs-target` for the main checkout and `~/pdfrs-target-<folder>` for each worktree, so parallel builds don't block each other. Do not suggest turning Smart App Control off: that cannot be undone without reinstalling Windows. SoftHSM2 is not installed locally, so the PKCS#11 end-to-end test skips; CI installs it.

## Architecture

```text
src/
├── lib.rs            public re-exports; #![forbid(unsafe_code)], #![warn(missing_docs)]
├── error.rs          Error (non_exhaustive), Result
├── geom.rs           Point, Rect, Matrix (PDF row-vector convention: a.then(&b) = apply a, then b)
├── object.rs         Object<'a>, Dict<'a> (Vec of pairs, linear lookup), Name, PdfString, Stream, ObjId
├── lexer.rs          zero-copy tokenizer; never fails; decode_* helpers; find/rfind/memchr
├── parser.rs         objects, indirect objects, stream data (Length fallback: search for "endstream")
├── xref.rs           load (startxref + /Prev chain, hybrid XRefStm) and reconstruct (scan for "n g obj")
├── objstm.rs         object streams
├── document.rs       Document<'a>: lazy resolve, repaired-xref fallback, objstm cache (Mutex), page tree (OnceLock)
├── page.rs           Page<'a> with inherited attributes resolved
├── filters/          flate (own inflate), lzw, ascii (hex/85/RLE), predictor (PNG/TIFF)
├── content/          ContentParser (operators, inline images), Interpreter (gstate, text state, XObjects),
│                     ContentSink trait + GlyphInfo (public extension point)
├── font/             Font (simple / composite), encodings, glyph_list, cmap (ToUnicode + CID), standard-14 widths;
│                     program.rs + sfnt.rs (TrueType/OpenType cmap+post) + cff.rs (charset, built-in
│                     encoding) + type1.rs (cleartext built-in encoding): Unicode fallback for fonts
│                     without ToUnicode (composite and simple); bytes.rs = bounds-checked readers
├── text/             TextExtractor, TextOptions, TextSpan; layout.rs = glyphs -> spans -> lines (optionally
│                     tracking the glyph behind every character); search.rs = SearchOptions, TextMatch,
│                     TextGlyph, normalisation + matching
├── write/            serialize.rs (Object -> bytes); IncrementalUpdate: append objects + xref section
│                     (table or stream, matching the newest section; tables start with the `0 1` free-list head) + trailer with /Prev; the revision
│                     is written on its own (write_appended), never with a copy of the original
├── acroform.rs       (feature `sign`, `form` or `append`, crate-internal) AcroForm field-tree walk,
│                     DocMDP/FieldMDP reading, shared by signing and form filling (append: DocMDP only)
├── append/           (feature `append`, not default) append::append / append_appended, Source (document,
│                     pages, blank, image), AppendOptions + Annotations (Keep / Flatten / Remove): pages appended as
│                     an incremental update. tree.rs: root /Pages (/Kids, /Count, one intermediate node above
│                     16 pages); copy.rs: Copier (lazy deep copy, new numbers, once per source; never follows
│                     catalog/page tree/structure/signatures/annotations not imported; destinations relinked);
│                     import.rs: imported pages (inherited attributes resolved), the annotation modes, form
│                     fields joining the target AcroForm (renamed on conflict); catalog.rs: catalog written
│                     once, AcroForm merge, layers (/OCProperties), /Version; image.rs: image pages (size
│                     from the resolution bounded to A4, EXIF orientation, downsampling, /Artifact or
│                     /Figure in tagged targets)
├── appearance/       (feature `sign` or `form`, crate-internal; with `append` alone only place.rs)
│                     appearance-stream building blocks shared by signing and form filling: text.rs
│                     (Helvetica widths, word wrap, automatic size), truetype.rs (TrueTypeFont: own sfnt
│                     reader + subsetter, separate from the stable font/), embed.rs (Type0/CIDFontType2
│                     embedding for PDF/A), pdfa.rs (PDF/A and PDF/UA declarations from the XMP metadata,
│                     pdfaid:part / pdfuaid:part), place.rs (feature `form` or `append`: an appearance's
│                     placement on the page, 12.5.5 and NoRotate, shared by form flattening and appended
│                     pages with flattened annotations), mod.rs (rotation); pdfa.rs is also built with
│                     `append` (PDF/UA declaration)
├── image/            (feature `sign` or `append`, crate-internal) jpeg.rs: JPEG header reader (SOF, JFIF/EXIF
│                     density, Adobe marker), JpegImage (re-exported as sign::JpegImage), DCTDecode XObject,
│                     decoding through zune-jpeg (append); exif.rs: orientation + resolution; png.rs (append):
│                     own PNG reader/decoder (all colour types, Adam7, tRNS, pHYs) and passthrough XObjects;
│                     resample.rs: area-average downsampling; encode.rs: own baseline JPEG encoder (T.81 Annex K)
│                     and Flate + PNG predictors through miniz_oxide
├── tagged.rs         (feature `sign`, `form` or `append`, crate-internal) widgets in the logical structure of
│                     tagged PDFs (structure tree load/write, new /Form elements, /Tabs /S), shared by form
│                     editing, signing and appended image pages (`/Figure` with `/Alt`)
├── form/             (feature `form`, not default) mod.rs: public types (FormField, FieldType, FieldValue,
│                     FieldFlags, ChoiceOption, FieldWidget) + Document::form_fields; read.rs: reading
│                     (inherited attributes, lenient values, widget pages); fill.rs: form::fill /
│                     fill_appended, form::reset / reset_appended, FillOptions (incl. remove_xfa),
│                     AppearanceMode (incremental update, DocMDP/FieldMDP); appearance.rs: generated
│                     text/choice appearances (/DA font from /DR or standard 14, caller TrueTypeFont,
│                     comb/multiline/list layouts, /MK look); flatten.rs: form::flatten /
│                     flatten_all_except / remove (+ _appended), FlattenOptions: appearances drawn into
│                     the page content (12.5.5 placement, /OC), fields and widgets removed from the tree,
│                     /Annots and /CO; structure.rs: logical structure of flattened/removed widgets (marked
│                     content + PrintField in their /Form elements, parent tree; on top of tagged.rs);
│                     create.rs: form::add_fields (+ _appended), NewField / NewWidget / AddOptions /
│                     Color / Alignment / ButtonStyle: new fields (parents by dotted names), widgets on
│                     pages, generated appearances (buttons drawn with paths), /DR Helvetica, structure
│                     elements in tagged PDFs
└── sign/             (feature `sign`) prepare.rs: field/widget/Sig dict with /Contents placeholder and
                      /ByteRange, certification (DocMDP), DocTimeStamp; PreparedSignature borrows the
                      original bytes and owns only the new revision; appearance.rs: visible-signature
                      layout (caller's text + JPEG, rotation), on top of appearance/; Signer trait +
                      sign(); read.rs: Document::signatures (coverage); Document::docmdp_permissions
                      (from acroform.rs, checked in prepare_with); sign::TrueTypeFont re-exported;
                      date.rs: PDF dates without external crates; seed.rs: seed values (/SV) — parsing,
                      the signature-dictionary/lock plan used by prepare, signer_constraints
    └── pades/        (feature `pades`) keys.rs: DigestAlgorithm, RawSigner, PrivateKey (PKCS#8),
                      Certificate (wrappers: RustCrypto types never in the public API); cms.rs: SignedData
                      builder + CmsSigner (PAdES/PKCS#7); timestamp.rs: TimestampClient, token fetch/check,
                      LocalTimestampAuthority, timestamp_document; verify.rs: verification; ltv.rs: DSS/VRI;
                      constraints.rs: signer-side /SV (encoding, digest, /Cert checks);
                      trust.rs: ValidationContext, RevocationFetcher, validate (ETSI time model),
                      TrustReport; path.rs: path building + RFC 5280 checks; revocation.rs: OCSP/CRL
                      evidence and status (x509-ocsp);
                      pkcs11.rs (feature `pkcs11`): Pkcs11Signer via cryptoki
```

Key flows:

- `Document::parse`: `xref::load` → on failure, or if the catalog doesn't resolve, `xref::reconstruct`. An encrypted trailer → `Error::Encrypted`.
- `Document::resolve(id)`: missing or free entry → `Object::Null` (per the spec). A parse failure retries once against a lazily built repaired xref.
- Text: `TextExtractor::page_text` → `Document::page_content` (decoded, concatenated) → `Interpreter::run` with a `SpanCollector` sink → `layout::arrange`.
- Feature `text` (default) gates `font/`, `content::Interpreter` and `text/`. The lexer, parser, document and filters are always built.

## Text extraction scope (design decision)

Text extraction, and the future text location/search, reads **only the pages' own content**: the page content streams and the form XObjects they draw (`Do`). It **never** inspects AcroForm fields (values, widgets, appearance streams) or any other annotation (FreeText, stamps, links, popups...), even when they carry visible text. Don't propose reading annotation appearance streams as an improvement. `tests/text_extraction.rs::form_fields_and_annotations_are_never_extracted` locks this in. Form-field handling belongs to separate strategies (e.g. signing, which reads the AcroForm on purpose).

## Unsafe code policy (strict)

**Never write `unsafe` code unless the maintainer explicitly asks for it in the conversation.** This covers `unsafe` blocks, functions, traits and impls, and unsafe attributes such as `#[unsafe(no_mangle)]`, `#[unsafe(export_name)]` and `#[unsafe(link_section)]` (a future C ABI will hit these). If something seems to need `unsafe` (performance, FFI, mmap), stop and propose the trade-off. Do not work around the policy.

It is enforced at three levels. Do not weaken any of them without that explicit approval:

1. `Cargo.toml` → `[lints.rust] unsafe_code = "forbid"`, which applies to every target (lib, tests, examples, benches, build scripts) and cannot be overridden by `#[allow]`.
2. `src/lib.rs` → `#![forbid(unsafe_code)]`.
3. `tests/policy.rs` fails if either guard is removed or changed.

Prefer dependencies that are themselves free of `unsafe`. Runtime dependencies need maintainer approval anyway (see the project paragraph above).

## Conventions

- **No panics on input.** Index with `.get()`, use checked or saturating arithmetic on values read from the file, and bound every allocation sized by file data. Any panic found by `tests/robustness.rs` is a bug.
- **Lenient parsing, strict limits.** Recover from malformed input (skip bad operators, repair xref, guess lengths) but enforce limits: `MAX_DEPTH` (nesting), `ParseOptions::max_decoded_stream_size`, `MAX_FORM_DEPTH`, `MAX_GSTATE_DEPTH`, `MAX_PAGES`, CMap `MAX_ENTRIES`.
- **Zero-copy first.** Borrow from `&'a [u8]`. Use `Cow` where decoding is sometimes needed. Objects from object streams are `into_owned()`.
- **API stability.** Public structs and enums that may grow are `#[non_exhaustive]`, and options use `Default` plus `with_*` builders. Anything added to the public surface needs a line in `tests/api.rs`. Keep internals `pub(crate)`.
- **Docs.** Every public item has a doc comment (`missing_docs` is on).
- **Byte-string comparisons:** compare `Option<&[u8]>` with `Some(&b"Name"[..])`. In `match` patterns `Some(b"Name")` works.
- **Lifetimes:** `Document<'a>` is invariant in `'a`. Helpers taking both `&Document<'a>` and `&Dict<'a>` must name the same `'a`.

## Testing rules

- Every bug fix comes with a regression test. Every new extraction rule gets its own small test in `tests/text_extraction.rs`.
- Integration tests build PDFs with `tests/common/mod.rs` (`PdfBuilder`, `text_document`, `single_page`, `append_update`, `build()` classic vs `build_compressed()` object streams + xref stream with predictor).
- In tests, search PDFs as bytes (`find_bytes` / `rfind_bytes`). **Never** compute byte offsets on `String::from_utf8_lossy` output: the binary header shifts them.
- Filter changes must keep the differential tests against `miniz_oxide` passing (that crate is a dev-dependency only).
- Golden corpus: `tests/corpus/*.pdf` + `.txt`. Output changes are reviewed through `git diff` after `PDFRS_BLESS=1`. Confidential PDFs go in `tests/corpus/private/` (gitignored). On a mismatch the test writes `<name>.actual.txt` (gitignored) next to the expected file. Compare the two, and only bless after confirming the change is an improvement. For private documents, summarise differences (character counts) rather than printing their text.

## Stable components: text extraction and location/search

As of 2026-12-01 the maintainer has marked **text extraction** (`text::TextExtractor`, `Document::extract_text`) and **text location/search** (`page_glyphs`, `search`, `search_page`, `Document::search`) as **stable**. Work on them is paused, and their remaining gaps are accepted, listed in README "Known limits of the stable components". Rules:

- **Don't change their behaviour or API on your own initiative**, not even to fix a known limit, unless the maintainer asks. Propose it instead.
- **Changes that touch shared layers** (fonts, content interpreter, layout, parser) must leave extraction output identical: the corpus test, including the private corpus, must pass without re-blessing. If an output change is intended, review the diff (`<name>.actual.txt`) and explain it before blessing.
- **API changes** need `tests/api.rs` updates and are breaking changes (checked by `cargo semver-checks`).
- **Keep the known-limits list current**: README section, plus the summary below.

## Parallel work (feature branches)

- **`main` is the integration branch.** Its session (in `pdfrs/`) has the overall scope: it merges feature branches, runs the full checks, and is the only one that edits this file and `README.md`.
- **One feature = one branch = one worktree** in the parent folder: branch `<task>` in `../pdfrs-<task>`, created with `git worktree add ../pdfrs-<task> -b <task>`. Each worktree gets its own Claude session, so no two sessions ever write to the same working copy.
- **Pull requests only for shared changes** (maintainer, 2026-12-03): a feature branch opens a pull request to `main` only when it refactors or touches shared files, so the other branches get synced. Work confined to its own module stays on the branch until then. The main session merges the PR locally (merge commit), runs the full checks, folds in the task file's proposed text, and pushes; pushing marks the PR merged and closes it.
- **Each branch tracks its work in `<TASK>.md`** at the repo root (e.g. `EDITING.md`). The main session writes the initial brief; from then on only that branch edits it: decisions, progress, files touched outside its area, and the text proposed for this file and the README (folded in by the main session at merge).
- **Shared files** (`Cargo.toml`, `src/lib.rs`, `src/error.rs`, `tests/api.rs`, `tests/common/mod.rs`): change them only as much as the feature needs and list every such change in the task file, so merges stay predictable. Moving code between modules, or touching the stable components, needs the maintainer's OK first.
- **Private corpus:** `tests/corpus/private/` is gitignored, so a new worktree doesn't have it; the main session copies it in. The corpus test in a worktree must still see all private documents (otherwise "extraction unchanged" isn't checked).
- **Building in a worktree:** `cd ~/github/pdfrs-<task> && bash scripts/wsl-test.sh ...` (its own `~/pdfrs-target-pdfrs-<task>`).
- **Rules every session follows** (Claude's per-folder memory doesn't carry across worktrees, so they are written here): never `std::env::set_var` in tests; follow ISO 32000 and the other specs even where a validator's defaults are stricter; external tools (pyHanko, MuPDF, pypdf, veraPDF, OpenPDF) are only called, never copied from; never print the text or personal data of private PDFs, summarise instead; commit and push only when the maintainer asks; merging into `main` happens only from the main session.

Active branches:

| Branch | Worktree | Task file | Scope |
|---|---|---|---|
| `append` | `../pdfrs-append` | `APPEND.md` | Appending pages of other PDFs, whole PDFs and images at the end of a PDF, as a new revision (not ISO embedded-file attachments) |

Closed branches (their task files stay in the repo as the record; to resume, recreate the branch from `main` with the same name and continue the task file):

| Branch | Task file | Scope | Closed |
|---|---|---|---|
| `editing` | `EDITING.md` | AcroForm editing (steps 1–10, PRs #1–#11) | 2026-12-04, maintainer satisfied with the features |

## Status (work in progress)

Done (v0.1, all tests green):

- [x] Lexer, parser, object model, xref tables/streams, object streams, incremental updates, repair
- [x] Filters: Flate, LZW, ASCIIHex, ASCII85, RunLength, PNG/TIFF predictors
- [x] Page tree with inheritance, content stream concatenation
- [x] Content interpreter with `ContentSink`, form XObjects, inline images
- [x] Fonts: simple encodings + Differences, Type0 (Identity, embedded CMaps, UCS2), ToUnicode, Type3, standard-14 widths
- [x] Text extraction: spans, positional and content-stream order, rotated text, fake-bold dedup, invisible-text option
- [x] Test suites (unit, document, text_extraction, robustness, api, policy, corpus harness) and CI workflow
- [x] No-unsafe policy enforced package-wide (`[lints.rust]`, lib.rs attribute, `tests/policy.rs`)

Next (see the README roadmap):

- [x] Embedded font programs as Unicode fallback for composite fonts without ToUnicode (TrueType/OpenType `cmap` formats 0/4/6/12 + `post` names, CFF charsets; `CIDToGIDMap`)
- [ ] Populate `tests/corpus/` with more real-world PDFs and tune layout heuristics (`text/layout.rs`: `word_gap`, line tolerance 0.5×size, span join 0.3×size). The first 14 private documents agree with OpenPDF or pypdf on every page-content character; remaining MuPDF differences come from form fields (out of scope).
- [x] Font-program fallback for *simple* fonts (`font::apply_font_program`): Type 1 / CFF built-in encodings, symbolic TrueType via the (3,0)/(1,0) cmap + Unicode cmap / `post` names, unknown `/Differences` names. Precedence per ISO 32000-1 9.6.6; the program is decoded only when it can matter. Never read the Mac (1,0) cmap back to get Unicode for simple fonts: it just reinterprets the code as Mac Roman (a corpus regression caught this, `…` became `Ö`).
- [x] Text location/search API: `TextExtractor::page_glyphs`, `search_page`, `search`, `Document::search`. Search runs on exactly the text `page_text` returns (`layout::arrange_tracked`, the single layout path). Location tracking is off for plain extraction (no speed cost). Invariant checked on the corpus: sampled words of each page are found on that page (`corpus_search_finds_extracted_words`).
- [x] **Text extraction and location/search marked stable** (see the section above)
- [ ] Encryption (`crypto` feature): RC4, AES-128/256
- [x] Signing groundwork: `write::IncrementalUpdate`, `sign::prepare` / `embed` / `sign`, `Signer` trait, `Document::signatures` with `Coverage`. Invariants:
  - **Never modify the original bytes.** Updates only append.
  - **The new xref section matches the kind of the newest one.**
  - **Repaired documents are refused.**
  - **Only these objects are touched:** the target page(s) (or their `/Annots` arrays; each page once, however many widgets it gets), the AcroForm (or its `/Fields` array) and the catalog (only when the AcroForm is created or direct). When filling an existing field: the field, its widgets (only with an appearance) and the AcroForm/catalog only if `/SigFlags` change. In tagged documents a new field's visible widgets also touch the structure tree root, the document element (or root), the parent tree and the page (`/Tabs /S`); invisible signatures and document timestamps do not. When the structure tree root is a direct object in the catalog, it becomes an indirect object and the catalog is rewritten.
  - **Tagged and PDF/UA documents (maintainer, 2026-12-03):** visible widgets of new signature fields get a `/Form` structure element; `SignOptions::tooltip` (`/TU`) is required for visible new fields in PDF/UA documents (refused with `create_field = false`). veraPDF PDF/UA-1: no new failure on the tagged corpus. pyHanko's default policy rates an earlier approval's later revision OTHER when the structure changes; kept (maintainer, 2026-12-03): pdfrs follows ISO 32000 and PDF/UA, also for `add_fields`.
  - **iText 9.8.1 and EU DSS 6.5.1 (2026-12-04, alongside pyHanko; run locally as tools, never bundled or copied: AGPL/LGPL):** iText's DocMDP/FieldMDP revisions check accepts every revision pdfrs writes; DSS classifies structure-tree updates as allowed extension changes and only warns on an added page `/Tabs` and on an appearance `/BBox` whose size changes (a regenerated appearance keeps the old box when it has the widget's size); pyHanko is the strictest. A negative control (text added to a page after signing) is caught by all three. Setup, samples and the per-sample table: `EDITING.md`, "External validators".
  - **Checked on the corpus** (`corpus_documents_can_be_signed`: signs every document and checks parse, original-bytes prefix, whole-file coverage and unchanged text) and against MuPDF and pypdf (all corpus documents open without repair or warnings).
- [x] Signing backend (feature `pades`, approved 2026-12-01): RustCrypto pure-Rust crates, chosen because the machine has no usable C toolchain for ring/aws-lc/openssl and for safety. These are the stable generation (`cms` 0.2, `der` 0.7, `x509-cert` 0.2, `rsa` 0.9, `p256`/`p384` 0.13, `sha2` 0.10); migrate when `cms` 0.3 is final.
  - **Signing:** PAdES B-B/B-T/B-LT/B-LTA, PKCS#7.
  - **Verification:** digest, signature and timestamps; certificate trust via `validate_signatures` (below).
  - **Other features:** visible appearance, DocMDP certification, PKCS#11 (feature `pkcs11`, `cryptoki` 0.10).
  - **Validation:**
    - pyHanko (in `~/pdfrs-bench/venv`) validates all levels as intact, valid and trusted.
    - On the corpus, pdfrs verification agrees with pyHanko on all real third-party signatures.
    - Re-run the pyHanko check with `PDFRS_PADES_OUT=<dir> cargo test --features pades --test pades write_samples`, then validate `<dir>/*.pdf` with `root.pem` as the trust root.
- [x] Signing efficiency (maintainer's request). Baseline measured (stage profile: `profile_sign` in pdf-bench). Time is ~90% cryptography: RSA-2048 key op ~0.8 ms, SHA-256 ~0.25 ms/MB (already at SHA-NI speed); parse + prepare + embed 30–90 µs.
  - [x] Exact signature space: `SignOptions::reserved_size` is `Option` (None = automatic). `Signer::estimated_size` sizes it in `sign`; `CmsSigner::estimated_size` builds the CMS once with a dummy signature of `RawSigner::max_signature_len` bytes, + 32 bytes slack (+ 12 KB with a timestamp). Added bytes per signature: ~33 KB → 3.7 KB.
  - [x] No copy of the original while signing: `IncrementalUpdate::write_appended` writes only the new revision (absolute offsets); `PreparedSignature<'a>` borrows the original and owns the revision; `SignedData::parts()` (original + the revision's two pieces around the placeholder) replaced `ranges()`. `embed` assembles the whole file once; `embed_appended` / `sign_appended` / `pades::sign_appended` return only the revision. 52 MB PDF: appended output 55 MB peak / 14 ms vs 106 MB / 33 ms for the whole document.
  - [x] RSA signs the hash with the borrowed key (`RsaPrivateKey::sign` + `Pkcs1v15Sign`) instead of cloning the key per signature: no measurable gain (the clone was ~µs), simpler code; output byte-identical (test against the `rsa` reference signer).
  - [x] ECDSA P-256 recommended (docs, README) when users control the key: key op ~0.09 ms vs ~0.8 ms for RSA-2048. The algorithm is the user's certificate's, never chosen by pdfrs. pdf-bench runs both (`--key p256`). OpenPDF's ECDSA output labels the algorithm with id-ecPublicKey (pyHanko rejects it; the value is correct).
  - [x] One signature, many appearances: `SignOptions::additional_widgets` / `with_additional_widget(page, rect)`. With extras the field is a separate dictionary (`/FT /Sig /T /V /Kids`) and each widget has `/Parent`; without extras the merged field+widget output is byte-identical to before (checked on the corpus). Image and same-size appearance streams are shared. Rejected for document timestamps. 50 appearances: ~50× faster than 50 signatures.
  - [x] Recheck after the form work (2026-12-04, A/B against e96c1d5, pdfrs only): invisible P-256 signatures had become 14% slower (structure tree read for every signature, two field-tree walks). Now the structure is loaded only for visible widgets and the field tree is walked once: +5% left (the DocMDP check, ~15 µs per signature). Output unchanged.
  - [x] Several signatures in one go: `pades::sign_many(doc, &[(options, &signer)])`. Keeps one running `Hasher` per digest algorithm over the bytes already final (each new revision is prepared on a re-parsed buffer, then appended); each signature hashes only its own revision on a clone of that state and is signed with `CmsSigner::sign_digest`. Output is byte-identical to repeated `pades::sign` (test with deterministic P-256 signatures). 10 signatures on 52 MB: 48 ms vs 378 ms.
- [x] DocMDP honoured when signing (maintainer's request, 2026-12-02). `acroform::docmdp_permissions` takes the most restrictive of `/Perms /DocMDP` (P default 2), DocMDP signature references, and the PDF 2.0 `/Lock /P` of signed fields; invalid P reads as 1. `prepare_with` (so every signing path) refuses new signatures under P = 1 (`Error::NotPermitted`) but allows document timestamps (ISO 32000-2 Table 257); DSS updates never check.
  - **Document timestamps add only a zero-size widget without `/AP`.** An appearance stream makes pyHanko rate the revision "form filling" instead of an LTA update, which breaks P = 1. PDF/A-2/3 exempt zero-size annotations from `/AP`.
  - **pyHanko's default diff policy rejects *visible* new signature fields after any certification.** It says itself that this is stricter than Acrobat; the spec permits it under P = 2/3. Invisible ones pass. Checked with `write_samples` (`certified_approved*.pdf`, `certified_p1_lta.pdf`).
- [x] Signing pre-existing empty signature fields (maintainer's request, 2026-12-02).
  - **API:** `SignOptions::create_field`, default `true` = old behaviour. `false` needs `field_name` (fully qualified) naming an existing, unsigned, indirect signature field, otherwise `InvalidInput`.
  - **Revision contents:** only the field (`/V`), the AcroForm (only if `/SigFlags` change) and, with an appearance, the widgets (`/AP` sized to each `/Rect`, zero-size skipped). The page is not rewritten. `rect` / `additional_widgets` are rejected, `page` is ignored.
  - **FieldMDP:** the field's `/Lock` → FieldMDP signature reference (`/Action`, `/Fields`, `/Data` = catalog). `acroform::is_locked` refuses fields locked by earlier signatures (`NotPermitted`); a listed name also covers its descendants.
  - **External check:** pyHanko's default policy accepts visible approvals in existing fields of a certified form (`existing_fields.pdf`) and reads the FieldMDP spec back.
- [x] Seed values (`/SV`) honoured (maintainer's request, 2026-12-02; ISO 32000-2 Tables 236–238). Only for existing fields (`create_field = false`); new fields have none.
  - **Split:** `seed::plan` (in `prepare_with`, so every path) handles what pdfrs writes: Reasons (`[(.)]` or empty + required → no `/Reason`), Filter (`Adobe.PPKLite`), SubFilter, V ≤ 3, MDP (P 0 = approval only), LockDocument. Signer-side constraints go through `Signer::check_seed_value` (the default refuses required ones); `CmsSigner` implements it, and `pades::sign`/`sign_appended`/`sign_many`/`timestamp_document` *adapt* via `CmsSigner::profile_for` (first producible SubFilter, required DigestMethod, policy attribute).
  - **Interpretations (literal reading, documented in code):** DigestMethod is an unordered set (pdf-issues #159) and refuses only RSA keys; `/SubjectDN` and `/OID` need *every* entry (Acrobat's JS docs read SubjectDN as any-of); `/Cert /OID` only with a non-empty `/Issuer`; `/Issuer` walks the chain checking signatures; URLType other than Browser + required URL → refused; no policy hash → empty hash value (ISO note). LockDocument = lock `/P 1` + FieldMDP (an existing indirect lock is updated in place, keeping its Action), per pdf-issues #760.
  - **Refused when required (spec: don't sign):** LegalAttestation, AppearanceFilter, AddRevInfo.
  - **Name entries read leniently from strings** too: pyHanko writes `/DigestMethod [(SHA256)]`. Its validator compares spec names as `/sha384` and reports `seed_value_ok=False` on `seed_locked_lta.pdf`; we keep the spec form.
- [x] Appearance layout (maintainer's decisions, 2026-12-02).
  - **Text only from the caller:** `Appearance::text` (a `String`, `\n` = new line). pdfrs never generates text (the old "Digitally signed by… / Date / Reason / Location" lines are gone); an appearance without text and image draws nothing. Without `Appearance::font`, characters outside WinAnsiEncoding are `Error::MissingGlyph` (no `?` substitute; maintainer, 2026-12-03).
  - **Layout:** image on the left (default) or right (`ImagePosition`), at most half the width next to text; text only; image only (centered). Text is word-wrapped with the real Helvetica widths (WinAnsi table in `appearance/text.rs`, separate from the stable `font/standard.rs`), centered vertically. Automatic size: the largest from 4 to 72 pt that fits, never breaking a word between characters unless it is wider than a line even at 4 pt. Text that cannot fit (or does not fit at an explicit `font_size`) is `InvalidInput`, never cut.
  - **Rotation:** the form XObject's `/BBox` is the box as displayed and its `/Matrix` turns it upright for the page's `/Rotate` (new fields) or, for existing fields, the widget's `/MK /R` when set, else its page's `/Rotate` (page found through `/P` or the pages' `/Annots`). Appearances are shared per size *and* rotation. Checked visually with MuPDF on all four rotations.
- [x] Embedded TrueType fonts for appearance text, PDF/A as a requirement (maintainer's decisions, 2026-12-02: option "C"; the caller supplies a `.ttf` path or bytes; eastern languages later).
  - **`appearance/truetype.rs`** (was `sign::truetype`): written from the OpenType spec, independent of the stable `font/` module (whose sfnt reader only serves extraction). Reads head/hhea/maxp/hmtx/loca/glyf/cmap (format 12, then 4)/OS/2/post/name; refuses CFF (`OTTO`), `.ttc`, fonts without a Unicode cmap, and `fsType` restricted-license (bit 1 alone) or bitmap-only (bit 9). The subset keeps the glyphs used + `.notdef` + composite components, renumbered in order (composite glyph indices patched), long `loca`, tables head/hhea/maxp/hmtx/loca/glyf + cvt/fpgm/prep/OS/2 + post v3, checksums and `checkSumAdjustment`; no `cmap` (not used by a CIDFontType2 with Identity).
  - **PDF objects (`appearance/embed.rs`, `embed_font`):** Type0 `Identity-H` → CIDFontType2 `/CIDToGIDMap /Identity` (CID = new glyph id), `/W` from `hmtx` rounded to integers (the same widths drive the layout), FontDescriptor (Flags 4, metrics from hhea/OS/2), `/FontFile2` + `/Length1`, `/CIDSet` for subsets, `/ToUnicode`. Subset tag: FNV of name + glyphs (deterministic). `fsType` bit 8 (no subsetting) → whole program, original glyph ids, no tag, no CIDSet. Written once per signature (`appearance::Shared`, with the image). Missing glyph → `Error::MissingGlyph(c)` (PDF/A forbids `.notdef`); file read failure → `Error::Io`.
  - **Checks:** synthetic font in `tests/common/test_font.rs` (shared with the unit tests via `#[path]`, so CI needs no system fonts); damaged-font mutation test (never panics). Manually with DejaVu Sans and Arial: MuPDF renders Italian, Polish, Czech, Hungarian, Greek and Cyrillic correctly, FreeType loads every subset, and text extracted after `bake()` matches through our ToUnicode.
  - **PDF/A (veraPDF 1.30.4, 2026-12-03):** a synthetic PDF/A-2b base (`pdfa_document` in `tests/pades.rs`) stays conformant after an invisible signature, a visible one with the test font, and a visible one with DejaVu Sans + JPEG at B-LT. No rule beyond the declared part/level fails under 2u/3b/3u either, so the ToUnicode maps satisfy level U. In a document that declares PDF/A, appearance text without `Appearance::font` is refused (`InvalidInput`): pdfrs bundles no font program and never writes a non-conforming appearance (maintainer, 2026-12-03; the same rule as form filling). Documents declaring PDF/UA (`pdfuaid:part`) follow the same font rule (ISO 14289-1 7.21.4.1; maintainer, 2026-12-03). Re-run: `write_samples` with `PDFRS_PADES_OUT`, `PDFRS_PDFA_ICC=<sRGB .icc>` and optionally `PDFRS_PDFA_FONT=<.ttf>`, then `verapdf --flavour 2b <dir>/pdfa_*.pdf`. veraPDF runs only as an external tool (portable JRE + veraPDF under `~/tools` in WSL).
  - **Not supported yet:** CFF/OTF, `.ttc`, shaping (Arabic, Hebrew, Indic), CJK line breaking (no spaces), no deflate encoder (font streams are stored uncompressed).
- [x] Certificate trust validation (maintainer's decisions, 2026-12-03: caller-supplied roots only; offline + pluggable fetching, no HTTP in pdfrs; ETSI EN 319 102-1 time model; OCSP parsing with RustCrypto `x509-ocsp` 0.2.1, added to `pades`).
  - **API:** `ValidationContext` (roots, intermediates, extra validation data, `RevocationFetcher`, time, `RevocationChecking` Required/IfAvailable/Off) → `pades::validate` / `Document::validate_signatures`; `VerificationReport::trust` and `TimestampReport::trust` hold a `TrustReport` (status, chain with per-certificate `RevocationStatus`, validation time, issues). `verify_signatures` is unchanged (`trust: None`).
  - **Paths (`path.rs`):** DFS through CMS + DSS + token + caller certificates to an anchor (`MAX_PATH_LEN` 16, `MAX_PATHS` 32); names compared per RFC 5280 7.1. Checks: validity at the validation time, unknown critical extensions, CA basic constraints + pathLen + keyCertSign, name constraints (directoryName, rfc822, dNS only), leaf key usage; a TSA needs a critical timeStamping EKU (RFC 3161 2.3). Policies are recognised but not processed. The anchor itself is not checked.
  - **Revocation (`revocation.rs`):** OCSP (issuer, or delegated responder with OCSPSigning issued by the issuer) and CRLs (issuer with cRLSign; IDP scope checked; indirect and delta CRLs skipped). Sources: DSS, CMS `adbe-revocationInfoArchival` / RFC 5940 OCSP, caller data, fetcher (AIA OCSP first, then CRL DPs). Fresh = produced at/after the validation time or the time within thisUpdate..nextUpdate (24 h without nextUpdate). Revoked at/before t → `Failed`; on hold → Indeterminate; revoked later → good at t. Expired certificates need archiveCutoff / expiredCertsOnCRL for a "good".
  - **Time model:** signatures newest first; a trusted document timestamp is proof of existence for everything ending before its contents; a valid trusted signature timestamp moves the signer's validation time back to the timestamp time (`time_from_timestamp`).
  - **Tests:** `tests/trust.rs` (generated PKI, OCSP + CRLs, mock fetcher, mutated revocation data never panics). Private corpus: the signatures embed only the signer's certificate, so every result is NoChain.
  - **pyHanko comparison** (`PDFRS_TRUST_OUT=<dir> cargo test --features pades --test trust write_samples`, trust `root.pem`): the classic validator with hard-fail revocation and the DSS agrees on every sample (expired signer and expired TSA when checked at the timestamp time). On the revoked samples its full validation fails on the TSA's unrelated OCSP response; its `verify_crl` alone agrees with pdfrs. Its AdES-LTA mode reports INDETERMINATE on every sample because it doesn't pick up the TSA's revocation data from the DSS (not pursued).
- [ ] Later: RSASSA-PSS, PKCS#12; trust: policy processing, indirect/delta CRLs, more name-constraint forms.
- [x] PDF 2.0 single-widget rule (maintainer's decision, 2026-12-02): ISO 32000-2 12.7.5.5 says signature fields "shall never refer to more than one annotation" (new in 2.0, absent from ISO 32000-1 12.7.4.5). `additional_widgets` on a new field is `InvalidInput` when `read::is_pdf_2` (header version, or a later catalog `/Version`); PDF 1.x keeps the feature. Existing multi-widget fields made by the form author are still filled as they are.
- [x] AcroForm editing (feature `form`, not default; forms are a separate strategy; settled 2026-12-03). Done on branch `editing`, closed 2026-12-04 (the maintainer is satisfied with the features; it can be reopened for later improvements). Decisions and details: `EDITING.md`.
  - **Step 1 merged (PR #1):** shared code moved to `appearance/` and `acroform.rs`, signing unchanged.
  - **Steps 2–4 merged (PR #2):** `Document::form_fields`; `form::fill` / `fill_appended` (incremental update, DocMDP P = 1 and FieldMDP locks refused, read-only only with `FillOptions::with_fill_read_only`, XFA refused); generated appearances (`AppearanceMode::Generate`, default) with the `/DA` font or a caller `TrueTypeFont`. Text that doesn't fit is refused, never cut: the same rule as visible signatures (if it ever changes, it changes for both). New `Error::FormField`. Clippy is clean in five combinations (all, default, none, `form` only, `sign` only).
  - **Corpus:** field names and values agree with pypdf on all 145 fields; filling keeps the original bytes and the extracted text. One private document is refused with generated appearances (two fields too small for their fixed `/DA` size).
  - **Step 5 merged (PR #3):**
    - **Reset:** `form::reset` restores defaults, like a reset-form action.
    - **XFA:** hybrid forms are filled only with `FillOptions::remove_xfa` (refused in certified documents); dynamic XFA is always refused.
    - **Fonts and PDF/A:** pdfrs bundles no font (maintainer, 2026-12-03; bundling Liberation fonts was declined). With a caller font, non-embedded field fonts are not used. PDF/A documents (XMP `pdfaid:part`) need embedded fonts (a caller font when the field's is not) and refuse `/NeedAppearances`.
    - **pyHanko:** rates certified fills and resets as form filling, except radio buttons and multi-select list boxes. Those hit limits of its default diff policy (widgets without `/T`, `/I`), where pdfrs follows ISO 32000; not pursued.
    - **veraPDF:** filled PDF/A-2b forms with an embedded font conform (also level U).
    - **Re-run:** `PDFRS_PADES_OUT=<dir> PDFRS_PDFA_ICC=<icc> [PDFRS_PDFA_FONT=<ttf>] cargo test --all-features --test pades write_`, then pyHanko on `<dir>/forms/*.pdf` (trust `root.pem`) and `verapdf --flavour 2b <dir>/forms/pdfa_*.pdf`.
  - **Step 6 merged (PR #4):** signing follows the same appearance-font rules: PDF/A documents refuse visible-signature text without `Appearance::font`, and characters Helvetica/WinAnsi can't draw are `MissingGlyph` instead of `?`. The PDF/A reader moved to `appearance/pdfa.rs`. veraPDF 2b: every signing and form PDF/A sample conforms.
  - **Step 7 merged (PR #6):** flattening and removal (maintainer, 2026-12-03: partial is the default).
    - **API:** `form::flatten(doc, names)` flattens only the fields named (a name covers the fields below it); `flatten_all_except(doc, keep)` flattens everything else (signature and locked fields always kept); `remove` drops fields without drawing.
    - **Drawing:** appearances are drawn as viewers place them (BBox/Matrix fitted to Rect), optional content is kept and hidden widgets are skipped. Missing appearances, or stale ones under `/NeedAppearances`, are generated first. Widgets with the NoRotate flag on rotated pages are turned back about their rectangle's upper-left corner (ISO 32000-1 12.5.3), as MuPDF shows them.
    - **Refused:** signed signature fields, FieldMDP locks, any certified document.
    - **Checked:** MuPDF renders of every corpus page are pixel-identical before and after flattening; pypdf strict reads every result without warnings.
    - **Fix shared with filling:** clearing a field needs no font.
  - **Step 8 merged (PR #7):** tagged documents keep their structure. A flattened widget's `/Form` element holds the drawing as marked content (MCID in the page's parent-tree entry) with `/PrintField` attributes; untagged widgets are drawn as artifacts; removed widgets (and elements left empty) leave the tree. veraPDF PDF/UA-1: no new failures on synthetic and tagged corpus documents. The parent tree and the ID tree are edited in place (only changed nodes are written, `/Limits` kept right, new keys at the end of the last leaf); detached elements leave the ID tree; a direct `/StructTreeRoot` becomes an indirect object when it changes (step 10, shared by signing through `src/tagged.rs`).
  - **Step 9 merged (PR #8):** adding fields (`form::add_fields`): text, check box, radio buttons, combo and list box, empty signature field (push buttons not supported); dotted names add missing parents; values checked as when filling; appearances generated (Helvetica or a caller font, PDF/A and PDF/UA rules as for filling; buttons drawn with paths, no font); tagged documents get a `/Form` element per widget and `/Tabs /S`. Refused in certified documents and for FieldMDP-locked names. Checked: every corpus document gets new fields with its text unchanged; pypdf and PyMuPDF read them back; veraPDF PDF/UA-1 adds only the non-embedded Helvetica rule. **PDF/UA:** documents declaring it (XMP `pdfuaid:part`) follow PDF/A's font rule in filling, flattening, adding fields and visible signatures (ISO 14289-1 7.21.4.1), and new visible fields need a tooltip.
  - **Step 10 merged (PR #11):** NoRotate widgets when flattening, structure trees edited in place (direct roots, ID tree), regenerated appearances keep a matching `/BBox` and `/Matrix` (EU DSS then rates certified fills as form filling). Validators, MuPDF renders and veraPDF PDF/UA-1 as before.
  - **Not done (possible later improvements):** push buttons, writing rich text.
- [ ] Appending pages, PDFs and images at the end of a document, as a new revision: in progress on branch `append` (module and feature `append`), see `APPEND.md` (maintainer, 2026-12-04; ISO file attachments are not part of it).
  - [x] Steps 1–2 (PR #12): blank pages; pages of other PDFs (`Source::document`, `Source::pages`) with three annotation modes (maintainer, 2026-12-04): `Keep` (default: annotations and form fields keep working, links relinked to the copies, fields joining the target's AcroForm, renamed `name_2`... on conflict, signed signatures copied unsigned), `Flatten` (stored appearances drawn into the content) and `Remove`. Certified targets refused. Checked on the corpus (prefix, no repair, existing text unchanged, imported pages extract like their source); MuPDF renders imported pages pixel-identical to their source; pypdf strict reads every output without warnings.
  - [x] Shared writer: classic xref sections start with the `0 1` free-list head (pypdf strict warned on every classic-table update); pyHanko, iText and DSS verdicts unchanged (A/B on the signing and form samples).
  - [x] Steps 3–4 (PR #13): JPEG and PNG images as pages (`Source::image`).
    - **Page:** the image's size at its resolution, bounded to A4 turned like the image; EXIF orientation honoured.
    - **Resolution:** images finer than `max_image_dpi` (default 72) are downsampled. JPEGs are re-encoded by pdfrs's own baseline encoder; PNGs are compressed again with miniz_oxide.
    - **Otherwise passed through:** JPEG as `DCTDecode`; plain PNGs with `/Predictor 15`.
    - **Transparency:** alpha becomes an `/SMask`, which raises the version to 1.4.
    - **Tagged targets:** `/Artifact`, or a `/Figure` with `/Alt` when the caller gives alternative text.
    - **Dependencies:** zune-jpeg 0.5 and miniz_oxide 0.8, both optional, enabled by `append`, approved 2026-12-04.
    - **`JpegImage` moved** to `src/image/jpeg.rs`; `sign::JpegImage` is a re-export with the same public API (`from_bytes`, `width`, `height`; the last two had become crate-internal in the PR and were restored on merge, now locked in `tests/api.rs`).
    - **Checked:** MuPDF renders match the upright pictures; pypdf strict reads them without warnings; veraPDF PDF/UA-1 finds no new failure.
  - [ ] PDF/A and PDF/UA targets for imported pages, tagged imported content, validators after signatures.
- [ ] Owned object model + writer for editing
- [ ] Benchmarks, mmap input, cargo-fuzz targets

Known limits of the stable components (future work, full list in README):
- **Fonts:** vertical writing laid out as horizontal; predefined CJK CMaps other than UCS2/UTF16 approximated as 2-byte Identity; CID-keyed CFF without ToUnicode unrecoverable; table-less subset fonts unrecoverable (output nothing, never guess); the simple-font program is skipped with an explicit base encoding and no unresolved Differences names; bold/italic standard-14 fonts use regular widths.
- **Layout:** word-gap and line heuristics tuned on a small corpus; positional order reads multi-column pages row by row.
- **Search:** boxes use estimated ascent/descent (0.8/0.2); no de-hyphenation; no accent-insensitive matching; no per-page index (each `search_page` re-interprets the page).
- **Documents:** encrypted documents are rejected.

## Adding a new strategy

1. **Content-based:** create a module (behind a Cargo feature), implement `content::ContentSink`, and drive it with `content::Interpreter` like `text::TextExtractor::collect` does.
2. **Structural** (e.g. signing): use `Document::trailer`, `catalog`, `resolve` and `resolve_dict`. Do not walk or materialise unrelated objects.
3. Add focused tests plus at least one robustness seed, update `tests/api.rs` for new public items, and update the status lists in this file and in `README.md` (on a feature branch: write them in the task file; the main session folds them in at merge).
