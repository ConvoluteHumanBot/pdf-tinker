# Regression corpus

Drop real-world PDFs here (`name.pdf`). The `corpus` test extracts their text and compares it with `name.txt`.

```sh
PDFRS_BLESS=1 cargo test --test corpus   # generate or refresh the expected .txt files
git diff tests/corpus                     # review every change before committing
```

Guidelines:

- Prefer small files that each exercise something specific (a producer, a font type, a broken structure).
- Only commit files you have the right to redistribute. Put confidential documents in `tests/corpus/private/` instead. That directory is gitignored but still checked by the test on your machine.
- Encrypted files are expected to produce `<error: encrypted documents are not supported yet>` until decryption lands.
