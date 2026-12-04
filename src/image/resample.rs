//! Downsampling by area averaging: each output pixel is the mean of the
//! source pixels it covers, each weighted by the part of it that is
//! covered. Good for reducing (the only direction used), cheap, and with no
//! ringing. Works one output row at a time, so the memory beyond the result
//! is a few rows.

use super::Pixels;

/// `pixels` reduced to `width` × `height` (each at most the source's and at
/// least 1).
pub(crate) fn downscale(pixels: &Pixels, width: usize, height: usize) -> Pixels {
    let width = width.clamp(1, pixels.width.max(1));
    let height = height.clamp(1, pixels.height.max(1));
    let data = plane(
        &pixels.data,
        pixels.width,
        pixels.height,
        pixels.channels,
        width,
        height,
    );
    let alpha = pixels
        .alpha
        .as_ref()
        .map(|a| plane(a, pixels.width, pixels.height, 1, width, height));
    Pixels {
        width,
        height,
        channels: pixels.channels,
        data,
        alpha,
    }
}

/// For each of `m` output positions, the source positions (of `n`) it
/// covers and their weights, summing to 1.
fn spans(n: usize, m: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = n as f64 / m as f64;
    (0..m)
        .map(|i| {
            let (start, end) = (i as f64 * scale, ((i + 1) as f64 * scale).min(n as f64));
            let mut span = Vec::new();
            let mut j = start.floor() as usize;
            while (j as f64) < end && j < n {
                let covered = (end.min(j as f64 + 1.0) - start.max(j as f64)).max(0.0);
                if covered > 0.0 {
                    span.push((j, (covered / scale) as f32));
                }
                j += 1;
            }
            span
        })
        .collect()
}

/// One plane of interleaved samples (`c` per pixel) reduced from `w` × `h`
/// to `nw` × `nh`.
fn plane(src: &[u8], w: usize, h: usize, c: usize, nw: usize, nh: usize) -> Vec<u8> {
    let columns = spans(w, nw);
    let rows = spans(h, nh);
    let mut out = Vec::with_capacity(nw * nh * c);
    // The last source row reduced horizontally: rows on a boundary between
    // two output rows are needed twice.
    let mut cached: Option<(usize, Vec<f32>)> = None;
    let mut accum = vec![0f32; nw * c];
    for span in &rows {
        accum.fill(0.0);
        for &(j, weight) in span {
            if cached.as_ref().is_none_or(|(k, _)| *k != j) {
                let row = src.get(j * w * c..(j + 1) * w * c).unwrap_or(&[]);
                cached = Some((j, reduce_row(row, c, &columns)));
            }
            if let Some((_, reduced)) = &cached {
                for (a, r) in accum.iter_mut().zip(reduced) {
                    *a += weight * r;
                }
            }
        }
        out.extend(accum.iter().map(|&v| (v + 0.5).clamp(0.0, 255.0) as u8));
    }
    out
}

/// A source row reduced to the output width.
fn reduce_row(row: &[u8], c: usize, columns: &[Vec<(usize, f32)>]) -> Vec<f32> {
    let mut out = vec![0f32; columns.len() * c];
    for (x, span) in columns.iter().enumerate() {
        for &(j, weight) in span {
            for k in 0..c {
                let v = row.get(j * c + k).copied().unwrap_or(0);
                out[x * c + k] += weight * f32::from(v);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(width: usize, height: usize, data: Vec<u8>) -> Pixels {
        Pixels {
            width,
            height,
            channels: 1,
            data,
            alpha: None,
        }
    }

    #[test]
    fn halving_averages_blocks() {
        let p = gray(4, 2, vec![0, 10, 20, 30, 40, 50, 60, 70]);
        let r = downscale(&p, 2, 1);
        assert_eq!((r.width, r.height, r.data), (2, 1, vec![25, 45]));
    }

    #[test]
    fn fractional_coverage() {
        // 3 -> 2: output 0 = (a + b/2) / 1.5, output 1 = (b/2 + c) / 1.5.
        let p = gray(3, 1, vec![0, 90, 180]);
        assert_eq!(downscale(&p, 2, 1).data, vec![30, 150]);
    }

    #[test]
    fn channels_and_alpha() {
        let p = Pixels {
            width: 2,
            height: 1,
            channels: 3,
            data: vec![255, 0, 0, 0, 0, 255],
            alpha: Some(vec![255, 0]),
        };
        let r = downscale(&p, 1, 1);
        assert_eq!((r.data, r.alpha), (vec![128, 0, 128], Some(vec![128])));
    }

    #[test]
    fn same_size_and_uniform_images_are_unchanged() {
        let p = gray(3, 2, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(downscale(&p, 3, 2), p);
        let flat = gray(7, 5, vec![200; 35]);
        assert!(downscale(&flat, 3, 2).data.iter().all(|&v| v == 200));
    }
}
