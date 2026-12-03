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

_None yet._

## Progress

_Not started._

## Shared files touched

Every change outside this feature's own module(s), so the main session can merge predictably (`Cargo.toml`, `src/lib.rs`, `src/error.rs`, `tests/api.rs`, `tests/common/mod.rs`, anything in `sign/` or `write/`):

_None yet._

## Proposed text for CLAUDE.md and README.md

Written here when the work is ready to merge; the main session folds it in.
