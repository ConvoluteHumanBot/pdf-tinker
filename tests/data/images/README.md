# Image fixtures

Small synthetic JPEG images (colour gradients computed from the pixel
coordinates, no third-party content) used by `tests/append.rs` and
`tests/robustness.rs`. They were written by MuPDF 1.28.6's JPEG encoder
(PyMuPDF `Pixmap.tobytes("jpeg", jpg_quality=75)`), only to get files from
an encoder other than pdfrs's own:

| File | Size | Kind |
|---|---|---|
| `rgb.jpg` | 24 × 16 | progressive, YCbCr, JFIF |
| `gray.jpg` | 20 × 12 | progressive, one component, JFIF |
| `cmyk.jpg` | 16 × 16 | progressive, four components, Adobe APP14 marker (so its values are read as inverted CMYK) |
