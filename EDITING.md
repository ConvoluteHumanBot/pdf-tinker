# EDITING.md: AcroForm editing (branch `editing`)

Task file for the `editing` branch, worked on in the worktree `../pdfrs-editing`. The main session wrote this brief; from here on only the `editing` branch edits this file. Read `CLAUDE.md` first: every rule there applies, in particular "Parallel work".

## Goal

Read and fill the interactive form fields (AcroForm) of existing PDFs, written as an incremental update that leaves the original bytes untouched and keeps existing signatures valid where the document's permissions allow form filling.

The exact scope is **not decided yet**: settle the open decisions below with the maintainer before writing code, and record each answer (with the date) under "Decisions".

## Open decisions (ask the maintainer)

1. **Field types in the first version:** text, check box, radio button, combo box, list box (push buttons have no value). Rich text (`/RV`), comb and multiline text, `/MaxLen`?
2. **Appearances:** generate a new `/AP` for every filled field (needed for PDF/A and for viewers that ignore `/NeedAppearances`, which PDF 2.0 deprecates), or optionally just set `/NeedAppearances`? Which fonts: the field's `/DA` font from `/DR` when its widths and encoding are usable, the standard 14 fonts, a caller-supplied TrueType font (`sign::TrueTypeFont`)?
3. **Signed and certified documents:** honour DocMDP (P = 1 refuses any change, P = 2/3 allow form filling) and FieldMDP locks (`Document::docmdp_permissions`, `sign/read.rs::is_locked`), and check with pyHanko's difference analysis that earlier signatures stay valid.
4. **Beyond filling, later or never?** Adding or removing fields, flattening, resetting, XFA (refuse? remove `/XFA`?), JavaScript and calculation order (`/CO`, never executed), field formatting actions (`/AA`).
5. **API and module:** module name (e.g. `src/form/`), Cargo feature name, and whether reading fields (names, types, values, options, flags) is public on its own.
6. **Relation to the roadmap item "owned object model + writer":** filling can be done with `write::IncrementalUpdate` alone. Is the owned model part of this branch or a separate one?

## Constraints

- **Text extraction never reads form fields** (`CLAUDE.md`, "Text extraction scope"): filled values must not appear in `TextExtractor` output, and `tests/text_extraction.rs::form_fields_and_annotations_are_never_extracted` must keep passing.
- **Stable components** (text extraction, search) must produce identical output: the corpus test, private corpus included, passes without re-blessing.
- **Signing invariants still hold** for code shared with `sign/`: only append, the new xref section matches the newest one, repaired documents are refused, and only the objects that change are rewritten.
- **No unsafe, no new runtime dependencies** without the maintainer's approval.

## Starting points in the code

- `src/write/mod.rs`: `IncrementalUpdate` (append objects, xref section matching the file, `write_appended`).
- `src/sign/read.rs`: field tree walk (`signatures`, `find_field`, `is_locked`, `docmdp_permissions`). Written for signature fields; a general form reader may reuse the approach, but moving code out of `sign/` needs the maintainer's OK.
- `src/sign/prepare.rs`: filling an existing field touches only the field, its widgets and, when needed, the AcroForm (see `CLAUDE.md`, "Signing pre-existing empty signature fields").
- `src/sign/appearance.rs` and `src/sign/truetype.rs`: text layout with Helvetica widths, rotation via `/MK /R` or the page's `/Rotate`, TrueType subsetting and embedding (`embed_font`).

## Test material

- **Private corpus:** `tests/corpus/private/` was copied into this worktree by the main session (gitignored: never commit it). 14 PDFs, 10 of which contain an AcroForm. Never print their text or field values (they may hold personal data): report names of field types, counts and structure only.
- **Synthetic forms:** build them with `tests/common/mod.rs` (`PdfBuilder`) so CI needs no private files.
- **External checks** (only called, never copied from): pypdf and PyMuPDF to read the filled values back, MuPDF to render appearances, pyHanko for signature difference analysis, veraPDF for PDF/A. pyHanko is in `~/pdfrs-bench/venv`; veraPDF in `~/tools/verapdf` (WSL).

## Commands (from this worktree)

```sh
wsl.exe -d Ubuntu-26.04 --cd /mnt/c/Users/andxor/github/pdfrs-editing -- bash scripts/wsl-test.sh test --all-features
wsl.exe -d Ubuntu-26.04 --cd /mnt/c/Users/andxor/github/pdfrs-editing -- bash scripts/wsl-test.sh clippy --all-targets --all-features -- -D warnings
```

Build output goes to `~/pdfrs-target-pdfrs-editing`, separate from the main checkout.

## Decisions

All settled with the maintainer on 2026-12-03.

1. **Field types (first version):** text (single-line, multiline, comb; `/MaxLen` enforced: a longer value is `InvalidInput`, never cut), check box, radio button, combo box (also editable `/Edit`), list box (also multi-select `/MS`, with `/I` updated). Check boxes and radio buttons take one of the widget's existing on-state names (`/AP /N`); filling sets `/V` and `/AS`, no appearance is generated. Rich-text fields: a plain `/V` is written and a stale `/RV` removed; writing rich text is later.
2. **Appearances:** by default every filled text/choice field gets a generated `/AP`; setting only `/NeedAppearances` is an opt-in (PDF 2.0 deprecates it, PDF/A forbids it). Font, in order: the `/DA` font from `/DR` when it is a simple font with usable widths and an encoding covering the text; else a caller-supplied `TrueTypeFont`; else an error. Standard 14 fonts only when `/DA` names one.
3. **Signed and certified documents:** DocMDP P = 1 refuses filling, P = 2/3 allow it; fields locked by FieldMDP are refused. Checked with pyHanko's difference analysis on synthetic signed/certified forms. `/Perms /UR3` (usage rights) never refuses; its behaviour is recorded by a test.
4. **Beyond filling:** reset in this branch; flattening, adding and removing fields later. XFA: dynamic XFA refused; hybrid (AcroForm + `/XFA`) refused by default, with an option that removes `/XFA`. JavaScript, calculation order (`/CO`) and `/AA` formatting are never executed: calculated fields are not recomputed and the caller passes the formatted value (documented).
5. **API and module:** `src/form/`, Cargo feature `form`. Forms are a **separate strategy** (maintainer, 2026-12-03): nothing is read at parse time, other strategies (text extraction, search) never reach form code, and form functions read only the AcroForm objects they need. The `form` feature stays out of the default features: projects enable it explicitly. Reading is public on its own: `Document::form_fields()` returns each terminal field's fully qualified name, type, value, options, flags and widgets.
6. **Owned object model:** a separate branch; filling uses `write::IncrementalUpdate` only.
7. **Code shared with `sign/` (option "a"):** the text layout, Helvetica/WinAnsi tables, TrueType reader/subsetter and font embedding move out of `sign/` into a shared crate-internal module, and so does the general AcroForm field-tree walk (plus the DocMDP/FieldMDP reading both features need). `sign` keeps its public API (`sign::TrueTypeFont` re-exported) and its output stays byte-identical.

## Progress

- [x] **Step 1, shared code out of `sign/` (decision 7), 2026-12-03.** Moved without behaviour changes:
  - `src/appearance/` (crate-internal, built with `sign` or `form`): `truetype.rs` (moved with `git mv`, only doc comments changed), `text.rs` (Glyph, Metrics, `fit_text`, `wrap`, Helvetica/WinAnsi table), `embed.rs` (`embed_font`, subset tag, ToUnicode), `mod.rs` (`normalize_rotation`). `fit_text` now takes the "does not fit" error as a parameter; signing passes the old message.
  - `src/acroform.rs` (same gating): field-tree walk (`Field`, `find_field`, `field_names`, `signature_fields`), `DocMdpPermissions` + `docmdp_permissions`, FieldMDP (`is_locked`, `lock_params`, `field_lock`, `lock_permissions`).
  - `sign/` keeps `Appearance`, `JpegImage`, `build`/`shape` and `Shared`, `SignatureInfo`/`Coverage`/`signatures`, `is_pdf_2`. Public API unchanged: `sign::TrueTypeFont` and `sign::DocMdpPermissions` are re-exports.
  - Checks: clippy clean (all features, default, no default features); rustdoc clean; all tests pass (all features, corpus with private documents included). Order-insensitive text comparison of the old and new code: the only differences are the `too_long` parameter, re-exports, imports and test-module headers.
- [x] **Step 2, field reader, 2026-12-03.** `Document::form_fields()` (feature `form`, `src/form/`): every terminal field in field-tree order with fully qualified name, `/TU`, `FieldType` (Text, CheckBox, RadioButton, PushButton, ComboBox, ListBox, Signature; unknown or missing `/FT` skipped), `FieldFlags` (`/Ff`, named constants + `contains`/`bits`), `FieldValue` (None, Text, State, Choices, Signed) for `/V` and `/DV`, `/Opt` as `ChoiceOption` (export, display), `/MaxLen`, and widgets (`page`, `rect`, button `on_state` from `/AP /N` or `/D`, `/AS`).
  - Shared walk (`acroform::walk_fields`) now hands each terminal field its inherited `/FT /Ff /V /DV /DA /Q /MaxLen /RV` (nearest ancestor wins, `Field::get`) and its widget kids; signing sees the same `name`/`id`/`field_type`/`dict` as before.
  - Values read leniently (names and strings accepted for each other; text values in streams decoded). Widget pages: `/P` if it is a page, else the pages' `/Annots`, both indexes built once per call and only when needed.
  - Tests: `tests/forms.rs` (`sample_form` in `tests/common/mod.rs`, classic and compressed: every type, inheritance, widgets without `/P`, stream value, unknown/missing types, a self-referencing kid; signed vs unsigned signature field; UTF-16 and `#xx` names; values never reach text extraction); robustness seed + `form_fields` on every mutation; `tests/api.rs::form_reading_api`.
  - **Corpus (14 private PDFs) against pypdf `get_fields`, counts only:** 145 terminal fields in 10 documents (Text 112, CheckBox 18, RadioButton 6, Signature 6, PushButton 2, ComboBox 1); same field names in every document (0 only-pdfrs, 0 only-pypdf); values equal on all 137 comparable fields (signature and push buttons excluded). No XFA, no `/NeedAppearances`, no comb or rich-text fields; 4 multiline text fields; 8 fields with several widgets; 5 signed signatures, no `/Perms`. Re-run: `corpus_form_fields_read` with `PDFRS_FORMS_OUT=<dir>`, then compare the TSVs with a local script; never print them.
  - Dead code: the walk's form-only parts are `allow(dead_code)` without `form`; `acroform.rs` and `appearance/` are `allow(dead_code)` without `sign` until steps 3–4 use them (remove then). Clippy clean in all five combinations (all, default, none, `form` only, `sign` only).
- [x] **Step 3, filling, 2026-12-03.** `form::fill` / `form::fill_appended(doc, &[(name, FieldValue)], &FillOptions)` write one incremental update (`src/form/fill.rs`).
  - **Per type:** text (`/MaxLen` in characters; line breaks only with Multiline; stale `/RV` removed); check box and radio button (on-state name, `/Opt` export value mapped by widget position, or `Off`; widgets' `/AS` follow, only the first matching radio without RadiosInUnison; NoToggleToOff refuses `Off`; state names written back as their original bytes); combo and list box (export value or displayed text; Edit combos take any text; several values only with MultiSelect, then `/I` = sorted indices, otherwise a stale `/I` is removed). `FieldValue::None` clears (an inherited `/V` is overridden with an empty value instead of removed). Push buttons and signature fields refused.
  - **Refused:** DocMDP P = 1 and FieldMDP-locked fields (`NotPermitted`), `/XFA` (`Unsupported`, until step 5's option), repaired documents, unknown names, duplicates, wrong value kinds, direct field dictionaries (`Error::FormField { field, reason }`, new variant). Read-only fields are refused unless `FillOptions::fill_read_only` is set (maintainer, 2026-12-03; flag inherited like the others).
  - **Revision contents:** the filled fields; widgets only when their `/AS` changes (or the `/Kids` array holding direct ones); with `NeedAppearances`, the AcroForm (or the catalog when the AcroForm is direct), only if not already set.
  - **Appearances:** `AppearanceMode::Generate` (default) was `Unsupported` for text/choice fields until step 4; buttons need none. `AppearanceMode::NeedAppearances` works.
  - **Tests:** `tests/form_filling.rs` (13 + env-gated `write_samples`): every type, constraints, clearing, export values by position, revision contents, certified P = 2 (signature coverage stays the original revision) and P = 1, FieldMDP include lists (descendants), XFA, appended-only output; robustness fills on every mutation (output must parse without repair). **Corpus:** all 130 text fields and check boxes of the private documents filled; each result keeps the original bytes, needs no repair, reads back the new values and extracts identical text; none refused.
  - **External read-back** (`write_samples` with `PDFRS_FORMS_OUT`): pypdf and PyMuPDF read every filled value, no repair. PyMuPDF shows multi-select list values (arrays) as empty, also on the unfilled original: its limitation.
  - `acroform.rs`: the module-wide `allow(dead_code)` is gone; the seven signing-only helpers are `#[cfg(feature = "sign")]`. `appearance/` keeps its allowance until step 4.
- [x] **Step 4, generated appearances, 2026-12-03.** `AppearanceMode::Generate` (default) now writes a normal appearance (`/AP /N`) for every widget of each filled text, combo and list field (`src/form/appearance.rs`); `/NeedAppearances` is not set. Buttons keep switching `/AS` between their existing appearances.
  - **Font (decision 3):** the `/DA` font (field, else AcroForm `/DA`) when it can draw the text. A `/DR` font is used as is if it is a simple, non-subset font with `/WinAnsiEncoding`, `/FirstChar` and `/Widths` (metrics from its descriptor). Otherwise a non-embedded Helvetica/Courier (by `/BaseFont`, or the `/DA` name when `/DR` lacks it: `Helv`, `Cour`...) is written as a direct Type1 WinAnsi resource. Text the field font cannot draw (non-WinAnsi characters, an embedded subset) goes to `FillOptions::font` (a caller `TrueTypeFont`, embedded once per fill as Type0/Identity-H via `appearance::embed`). Without one it is `Error::FormField` ("the field's font cannot draw this text: set FillOptions::font"); a character missing from the caller font is `Error::MissingGlyph`.
  - **Layout (ISO 32000-1 12.7.3.3):** `/Tx BMC q <clip> W n ... Q EMC`, padding 1 inside the border. Single line: `/DA` size, or automatic (fits height and width, vertically centred), `/Q` alignment. Multiline: word-wrapped from the top, automatic size from 12 down to 4 pt. Comb: one character per `/MaxLen` cell. List box: every item from `/TI`, selected rows highlighted. Combo: the selection's displayed text. Passwords masked with `*`. **Text that does not fit is refused** (`Error::FormField`, "the text does not fit in the field"), never cut, the same rule as visible signatures (maintainer, 2026-12-03: if it ever changes, it changes for both): at a fixed `/DA` size the line(s) must fit width and height; an automatic size must fit at 4 pt or more. Empty text always fits. List boxes are exempt: rows past the box are scrolled, as in viewers.
  - **Widget look:** `/MK /BG` fill, `/MK /BC` border with `/BS` width and style (solid, dashed, underline), `/MK /R` rotation through the form XObject's `/Matrix` (same convention as signing).
  - **Revision contents:** the filled fields plus one stream per widget (and the embedded font, if any); widgets kept in a `/Kids` array get `/AP` like `/AS` did.
  - **Tests:** `generated_text_appearances`, `generated_layouts`, `comb_password_border_and_rotation`, `caller_font_for_text_the_field_font_cannot_draw`, `text_that_does_not_fit_is_refused`, `read_only_fields_need_the_option`, plus 7 unit tests (DA parsing, number format, each layout with its refusals, width tables). `corpus_documents_can_be_filled` now uses Generate (documents sorted, field names never printed): 126 fields filled with the step 3 invariants; **one private document is refused**: two of its text fields are 10 pt high with a fixed 10 pt `/DA` (Helvetica needs 9.25 pt, the area inside the 1 pt inset is 8 pt), so any text is refused there. `NeedAppearances` still fills it.
  - **External:** MuPDF renders `write_samples`' new `generated.pdf` as expected (checked visually: auto-sized text, two-line multiline, combo, highlighted list rows, embedded test font); pypdf and PyMuPDF read every value back, no repair.
  - `appearance/`: the module-wide `allow(dead_code)` is gone; the five signing-only items in `text.rs` (`MIN_AUTO_SIZE`, `MAX_AUTO_SIZE`, `fit_text`, `helvetica_glyph`, `win_ansi_code`) carry `cfg_attr(not(feature = "sign"), allow(dead_code))`. Clippy clean in all five combinations; all tests pass (WSL, all features, private corpus included); rustdoc clean.
- [x] **Step 5, reset, XFA, external checks, 2026-12-03.**
  - **Reset:** `form::reset` / `form::reset_appended(doc, names: Option<&[&str]>, &FillOptions)` give fields their `/DV`, or no value (check boxes and radio buttons off), like a reset-form action (ISO 32000-1 12.7.5.3), through the same update as `fill`. `Some(names)`: exactly those, checked like `fill`. `None`: every field `fill` could change whose value is not already its default; push buttons, signature fields, FieldMDP-locked fields and (unless `fill_read_only`) read-only fields are skipped. NoToggleToOff radios turn off on reset (as in viewers; `fill` still refuses that). Nothing to reset → the document unchanged (`reset_appended`: empty), but repaired documents are still refused.
  - **XFA (decision 5):** dynamic forms (catalog `/NeedsRendering true`) always `Unsupported`; hybrid forms `Unsupported` unless `FillOptions::remove_xfa` (`with_remove_xfa`), which drops `/XFA` from the AcroForm. Refused in certified documents (`NotPermitted`: not an allowed change); approval signatures don't forbid it. The AcroForm is now written once per update (`write_acroform`), whatever changed (`/XFA`, `/NeedAppearances`).
  - **Fonts and PDF/A (decision 3 refined; maintainer, 2026-12-03):** pdfrs bundles **no** font program, to stay as free as possible; the caller injects a `TrueTypeFont` to cover the gaps, and whatever the available fonts cannot draw is an error, never a substitute.
    - With `FillOptions::font`: every text is drawn with it, except where the field's own font is an *embedded* font that can draw it.
    - Without: the field's `/DA` font as before (usable `/DR` font, or standard Helvetica/Courier, not embedded).
    - PDF/A documents (`pdfaid:part` 1–4 in the catalog's XMP `/Metadata`, any prefix bound to the PDF/A namespace, element or attribute form; `src/form/pdfa.rs`): only embedded fonts, so a field font that is not embedded without a caller font is `Error::FormField` ("PDF/A needs embedded fonts and the field's font is not: set FillOptions::font"), and `AppearanceMode::NeedAppearances` is `Unsupported` when it would set the flag (PDF/A forbids it). Check boxes and radio buttons draw no text and are unaffected.
    - Bundling a metric-compatible font (Liberation Sans/Mono, OFL) was considered and declined by the maintainer.
  - **Tests:** `xfa_forms`, `reset_to_defaults`, `reset_skips_read_only_and_locked_fields`, `pdfa_documents_need_embedded_fonts` (+ the XMP unit test in `pdfa.rs`, which also cuts the packet at every byte); `caller_font_for_text_the_field_font_cannot_draw` covers the refined rule (and an embedded `/DR` font kept); robustness now also fills with generated appearances and resets every mutation (must parse without repair); the corpus test also resets every document (14, all keep the original bytes, need no repair, extract identical text).
  - **pyHanko 0.38.2** (samples from `tests/pades.rs::write_form_samples_for_external_validation`, `PDFRS_PADES_OUT=<dir>`, in `<dir>/forms`; trust `<dir>/root.pem`): every signature intact, valid, trusted. Certified P = 2 then filled (text, multiline, check box, combo, value in a stream), and then reset by name: **FORM_FILLING, docmdp_ok**; the PDF/A certified fill likewise. Rejected (modification level OTHER) only by two limits of pyHanko's default diff policy, where pdfrs follows ISO 32000: (1) it does not enumerate widgets without `/T`, so a radio button widget's `/AS` change is "unexplained" (ISO 32000-1 12.7.4.2.4 requires it); (2) it does not count `/I` as a value key (Table 231 requires `/I` for a multi-select value). Not pursued, like the visible-signature case.
  - **veraPDF 1.30.4** (`--flavour 2b`, with `PDFRS_PDFA_ICC`; an ICC v2 RGB profile generated by a local script for the run): the PDF/A form base, the fills with the test font and with DejaVu Sans (`PDFRS_PDFA_FONT`, Italian, Polish, Greek, Cyrillic, comb, combo, check box) and the certified fill conform; a fill without a caller font is now refused instead of written (it would fail 6.2.11.4.1, font not embedded). Under `--flavour 2u` the only failure is the declared level (metadata says B): the ToUnicode maps satisfy level U.
  - **MuPDF** renders the PDF/A and certified samples as expected (checked visually).
- [x] **Step 6, signing follows the PDF/A font rule, 2026-12-03** (maintainer's request after PR #3: appearance rules change for both strategies).
  - The PDF/A reader moved from `src/form/pdfa.rs` to `src/appearance/pdfa.rs` (`git mv`, now `pub(crate)`), shared by signing and forms.
  - `sign::appearance::Shared::for_document(doc)` records whether the document declares PDF/A (replaces `Shared::default()` at the three call sites in `prepare.rs`). In `shape`, appearance text without `Appearance::font` in a PDF/A document is `Error::InvalidInput` ("PDF/A needs embedded fonts: set Appearance::font for the appearance text"), for new fields (one or several widgets) and existing ones alike. Invisible signatures, image-only appearances and document timestamps draw no text and are unaffected; documents without the declaration keep Helvetica.
  - Tests: `tests/signing.rs::pdfa_documents_need_an_embedded_appearance_font`; `tests/pades.rs` no longer writes `pdfa_helvetica.pdf` but checks the refusal. veraPDF (2b): every signing and form PDF/A sample conforms.
  - **No substitute glyphs (maintainer, 2026-12-03):** without `Appearance::font`, a character outside WinAnsiEncoding (the Helvetica appearance) is `Error::MissingGlyph(c)` instead of being drawn as `?`, like forms and like a caller font that lacks the glyph. `appearance::text::helvetica_glyph` returns `Option<Glyph>`; `win_ansi_code` (the `?` fallback) is gone. Test: `tests/signing.rs::appearance_layout` (`Ω`, `Ł` refused; `€`, `–`, tab still drawn).

## Shared files touched

Every change outside this feature's own module(s), so the main session can merge predictably (`Cargo.toml`, `src/lib.rs`, `src/error.rs`, `tests/api.rs`, `tests/common/mod.rs`, anything in `sign/` or `write/`):

- `Cargo.toml`: new feature `form = []`, deliberately **not** in `default` (maintainer, 2026-12-03).
- `src/lib.rs`: `mod acroform;` and `mod appearance;` under `#[cfg(any(feature = "sign", feature = "form"))]`.
- `src/sign/mod.rs`: `mod truetype` removed; `DocMdpPermissions` definition moved to `src/acroform.rs` and re-exported; `docmdp_permissions` / `seed_value` call `acroform`.
- `src/sign/appearance.rs`: layout, Helvetica table, font embedding and their tests moved to `src/appearance/`.
- `src/sign/read.rs`: field walk and DocMDP/FieldMDP reading moved to `src/acroform.rs`.
- `src/sign/prepare.rs`, `src/sign/seed.rs`: `read::` → `acroform::` for the moved items.
- `src/sign/truetype.rs` → `src/appearance/truetype.rs`.
- `THIRD_PARTY_NOTICES.md`: Helvetica widths now credited in `src/appearance/text.rs`.
- `Cargo.toml`: `[[test]] forms` (required features `form`, `sign`, `text`).
- `src/lib.rs`: `pub mod form;` under `#[cfg(feature = "form")]`.
- `tests/common/mod.rs`: `sample_form(compressed)`.
- `tests/api.rs`: `form_reading_api` (cfg `form`).
- `tests/robustness.rs`: `sample_form` seed; `form_fields` and `form::fill` (output must parse without repair) in `exercise` (cfg `form`).
- `src/error.rs`: new variant `Error::FormField { field: String, reason: &'static str }` (additive; `Error` is `#[non_exhaustive]`).
- `Cargo.toml`: `[[test]] form_filling` (required features `form`, `sign`, `text`).
- `tests/api.rs`: `form_filling_api` (cfg `form`).
- `src/acroform.rs`: signing-only helpers gated with `#[cfg(feature = "sign")]` (no behaviour change).
- `src/appearance/text.rs` (step 4): `width` is `pub(crate)`; new `win_ansi(c) -> Option<u8>` (`win_ansi_code` uses it, output unchanged); signing-only items allowed dead without `sign`.
- `src/appearance/mod.rs` (step 4): module-wide `allow(dead_code)` removed.
- `src/appearance/truetype.rs` (step 4): `TrueTypeFont` doc mentions `form::FillOptions::with_font`.
- `tests/api.rs` (step 4): `FillOptions::font`, `with_font`, `fill_read_only`, `with_fill_read_only`, `form::TrueTypeFont` in `form_filling_api`.
- `tests/api.rs` (step 5): `form::reset`, `reset_appended`, `FillOptions::remove_xfa`, `with_remove_xfa`.
- `tests/common/mod.rs` (step 5): `sample_form_with(compressed, pathological)`; `sample_form(c)` = `sample_form_with(c, true)` (unchanged output). pyHanko refuses the self-referencing `loop` field.
- `tests/robustness.rs` (step 5): generated-appearance fill and `form::reset` on every mutation.
- `src/appearance/pdfa.rs` (step 6): moved from `src/form/pdfa.rs`; `src/appearance/mod.rs` declares it.
- `src/sign/appearance.rs`, `src/sign/prepare.rs` (step 6): `Shared::for_document`, the PDF/A refusal in `shape`, `Appearance::font` doc.
- `tests/common/mod.rs` (step 6): `pdfa_metadata(&mut PdfBuilder)` (XMP declaring PDF/A-2b), used by `tests/form_filling.rs` and `tests/signing.rs`.
- `tests/signing.rs` (step 6): `pdfa_documents_need_an_embedded_appearance_font`.
- `tests/pades.rs` (step 6): the Helvetica PDF/A sample became a refusal check.
- `src/appearance/text.rs` (step 6): `helvetica_glyph` returns `Option<Glyph>`; `win_ansi_code` removed; tests adjusted.
- `src/sign/appearance.rs` (step 6): Helvetica text with a character outside WinAnsiEncoding is `Error::MissingGlyph`; `Appearance::text` doc.
- `src/error.rs` (step 6): `Error::MissingGlyph` doc covers form fields and the Helvetica default (doc only).
- `tests/signing.rs` (step 6): `appearance_layout` checks the refusal instead of `?`.
- `tests/pades.rs` (step 5): `pdfa_document` now builds through `pdfa_with(icc, extra)` (page reserved before its content: object numbers shift, output otherwise the same); new `pdfa_form` and `write_form_samples_for_external_validation` (cfg `form`, does nothing without `PDFRS_PADES_OUT`).

## Proposed text for CLAUDE.md and README.md

Written here when the work is ready to merge; the main session folds it in.

Step 6: folded into `main` (commit 90e4f51); its lines, for reference:

- **CLAUDE.md, Architecture tree, `appearance/` entry:** add `pdfa.rs` (PDF/A declaration from the XMP metadata, `pdfaid:part`).
- **CLAUDE.md, Status, embedded TrueType fonts / PDF/A bullet:** replace "The Helvetica appearance fails only 6.2.11.4.1 (font not embedded), as expected." with "In a document that declares PDF/A, appearance text without `Appearance::font` is refused (`InvalidInput`): pdfrs bundles no font program and never writes a non-conforming appearance (maintainer, 2026-12-03; the same rule as form filling)."
- **README, signing appearance-font row (line ~177), add:** "In a PDF/A document a font is required for appearance text: Helvetica is not embedded, and pdfrs bundles no font. Without a font, characters outside WinAnsiEncoding are an error (`MissingGlyph`), never drawn as a substitute."
- **CLAUDE.md, Status, appearance layout bullet:** after "Text only from the caller…", add "Without `Appearance::font`, characters outside WinAnsiEncoding are `Error::MissingGlyph` (no `?` substitute; maintainer, 2026-12-03)."
Step 5: folded into `main` (commit 0a415ed); its lines, for reference:

- **CLAUDE.md, Architecture tree, `form/` entry:** `fill.rs` also has `form::reset` / `reset_appended` and the XFA option (`FillOptions::remove_xfa`).
- **CLAUDE.md, Status, AcroForm editing:** "**Step 5:** `form::reset` (defaults, like a reset-form action); hybrid XFA forms filled only with `FillOptions::remove_xfa` (refused in certified documents), dynamic XFA always refused; pdfrs bundles no font: with a caller font, non-embedded fonts are not used; PDF/A documents (XMP `pdfaid:part`) need embedded fonts (a caller font when the field's is not) and refuse `/NeedAppearances`. External checks: pyHanko rates certified fills and resets as form filling, except radio buttons and multi-select list boxes (limits of its default policy: widgets without `/T`, `/I`); veraPDF: filled PDF/A-2b forms with an embedded font conform (also level U). Re-run: `PDFRS_PADES_OUT=<dir> PDFRS_PDFA_ICC=<icc> [PDFRS_PDFA_FONT=<ttf>] cargo test --all-features --test pades write_`, then pyHanko on `<dir>/forms/*.pdf` (trust `root.pem`) and `verapdf --flavour 2b <dir>/forms/pdfa_*.pdf`."
- **README, forms line, add:** "`form::reset` restores default values. Hybrid XFA forms can be filled by removing their XFA part (`FillOptions::with_remove_xfa`); dynamic XFA forms are not supported. pdfrs bundles no font program: pass a TrueType font for text the form's font cannot draw; PDF/A documents are detected from their metadata and need one unless the form's fonts are embedded (output never silently breaks PDF/A)."

Steps 1–4: folded into `main` (the License path and the `acroform.rs` / `appearance/` / `sign/` entries in commit 5d8ad41; the `form/` entry, the README text and the Parallel-work rule in commit 8305844); their lines, for reference:

- **CLAUDE.md, License:** "the Adobe Core 14 AFM widths in `font/standard.rs` and `appearance/text.rs`" (was `sign/appearance.rs`).
- **CLAUDE.md, Architecture tree:** add
  - `acroform.rs` (feature `sign` or `form`): AcroForm field-tree walk, DocMDP/FieldMDP reading, shared by signing and form filling;
  - `appearance/` (feature `sign` or `form`): appearance-stream building blocks shared by signing and form filling: `text.rs` (Helvetica widths, word wrap, automatic size), `truetype.rs` (TrueTypeFont: own sfnt reader + subsetter, separate from the stable font/), `embed.rs` (Type0/CIDFontType2 embedding for PDF/A);
  - `form/` (feature `form`, not default): `mod.rs` public types (`FormField`, `FieldType`, `FieldValue`, `FieldFlags`, `ChoiceOption`, `FieldWidget`) and `Document::form_fields`; `read.rs` reading (inherited attributes, lenient values, widget pages); `fill.rs` `form::fill`/`fill_appended`, `FillOptions`, `AppearanceMode` (incremental update, DocMDP/FieldMDP); `appearance.rs` generated text/choice appearances (`/DA` font from `/DR` or standard 14, caller `TrueTypeFont` fallback, comb/multiline/list layouts, `/MK` look);
  - in the `sign/` entry (unchanged wording otherwise): `appearance.rs` keeps the visible-signature layout (caller's text + JPEG, rotation); `truetype.rs` is gone (moved); `read.rs` keeps `Document::signatures` and coverage.
- **README, features:** "Form fields (feature `form`, opt-in): `Document::form_fields` lists every field with its name, type, value, default, options, flags and widgets. Values are read as stored: form JavaScript is never run. Filling: `form::fill` writes the values as an incremental update (signatures that allow form filling stay valid); appearances are generated with the field's `/DA` font, or a caller-supplied TrueType font for text it cannot draw (`AppearanceMode::NeedAppearances` leaves them to the viewer instead)."
- **CLAUDE.md, Parallel work:** "A feature branch opens a pull request to `main` only when it refactors or touches shared files, so the other branches get synced; work confined to its own module stays on the branch until then." (maintainer, 2026-12-03)
