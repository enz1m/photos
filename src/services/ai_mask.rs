//! Alpha mattes returned by local AI: outlines for display and transparent
//! cut-outs for copying and saving.
//!
//! Outlines and scrims use normalized image coordinates (0..1), so they stay
//! aligned with the viewer at every zoom, pan and display scale.

use image::{GrayImage, Luma, RgbaImage};

/// Longest side of the grid the outline is traced on.
const TRACE_SIDE: u32 = 384;
/// Longest side of the scrim drawn over the photo.
const SCRIM_SIDE: u32 = 768;
/// Contours enclosing less of the traced grid than this are speckles.
const MIN_CONTOUR_CELLS: f32 = 24.0;
/// Matte value treated as the subject edge.
const EDGE: u8 = 128;

/// A selection over the displayed photo.
#[derive(Debug, Clone)]
pub(crate) struct Selection {
    /// Full-resolution matte, the size of the photo it was computed for.
    pub matte: std::sync::Arc<GrayImage>,
    /// Tight bounds of the selected pixels in photo pixels: x, y, width, height.
    pub bounds: (u32, u32, u32, u32),
    /// Closed outlines in normalized image coordinates.
    pub contours: std::sync::Arc<Vec<Vec<[f32; 2]>>>,
    /// Darkens everything outside the selection.
    pub scrim: iced::widget::image::Handle,
}

/// Builds a selection from a matte, or `None` when it selects nothing.
pub(crate) fn selection(matte: GrayImage) -> Option<Selection> {
    let bounds = bounds(&matte)?;
    let contours = contours(&matte);
    let scrim = scrim(&matte);
    Some(Selection {
        matte: std::sync::Arc::new(matte),
        bounds,
        contours: std::sync::Arc::new(contours),
        scrim,
    })
}

/// Decodes a matte PNG and places it on a `width`×`height` canvas.
///
/// A matte for a region is placed at `region`'s origin; a matte of any other
/// size is scaled to the whole canvas.
pub(crate) fn decode_matte(
    png: &[u8],
    width: u32,
    height: u32,
    region: Option<(u32, u32, u32, u32)>,
) -> Result<GrayImage, image::ImageError> {
    let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_luma8();
    if decoded.dimensions() == (width, height) {
        return Ok(decoded);
    }
    if let Some((x, y, w, h)) = region
        && w > 0
        && h > 0
    {
        let region = if decoded.dimensions() == (w, h) {
            decoded
        } else {
            image::imageops::resize(&decoded, w, h, image::imageops::FilterType::Triangle)
        };
        let mut canvas = GrayImage::new(width, height);
        image::imageops::replace(&mut canvas, &region, i64::from(x), i64::from(y));
        return Ok(canvas);
    }
    Ok(image::imageops::resize(
        &decoded,
        width.max(1),
        height.max(1),
        image::imageops::FilterType::Triangle,
    ))
}

/// Keeps the matte inside `keep` (x, y, width, height); clears the rest.
pub(crate) fn restrict(matte: &mut GrayImage, keep: (u32, u32, u32, u32)) {
    let (x0, y0, w, h) = keep;
    let (x1, y1) = (x0.saturating_add(w), y0.saturating_add(h));
    for (x, y, pixel) in matte.enumerate_pixels_mut() {
        if x < x0 || y < y0 || x >= x1 || y >= y1 {
            *pixel = Luma([0]);
        }
    }
}

fn bounds(matte: &GrayImage) -> Option<(u32, u32, u32, u32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, pixel) in matte.enumerate_pixels() {
        if pixel.0[0] >= 16 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    (x0 <= x1 && y0 <= y1).then(|| (x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

fn fit(width: u32, height: u32, side: u32) -> (u32, u32) {
    let longest = width.max(height).max(1);
    if longest <= side {
        return (width.max(1), height.max(1));
    }
    let scale = side as f32 / longest as f32;
    (
        ((width as f32 * scale).round() as u32).max(1),
        ((height as f32 * scale).round() as u32).max(1),
    )
}

/// A dark veil outside the selection, with the matte's soft edge.
fn scrim(matte: &GrayImage) -> iced::widget::image::Handle {
    let (w, h) = fit(matte.width(), matte.height(), SCRIM_SIDE);
    let small = image::imageops::resize(matte, w, h, image::imageops::FilterType::Triangle);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for pixel in small.pixels() {
        let outside = 255 - u16::from(pixel.0[0]);
        rgba.extend_from_slice(&[0, 0, 0, (outside * 115 / 255) as u8]);
    }
    iced::widget::image::Handle::from_rgba(w, h, rgba)
}

/// Traces closed outlines of the matte at its half-opacity edge.
pub(crate) fn contours(matte: &GrayImage) -> Vec<Vec<[f32; 2]>> {
    let (w, h) = fit(matte.width(), matte.height(), TRACE_SIDE);
    let grid = image::imageops::resize(matte, w, h, image::imageops::FilterType::Triangle);
    // Pad by one cell so outlines touching the border still close.
    let (gw, gh) = (w as usize + 2, h as usize + 2);
    let value = |x: usize, y: usize| -> f32 {
        if x == 0 || y == 0 || x > w as usize || y > h as usize {
            0.0
        } else {
            f32::from(grid.get_pixel(x as u32 - 1, y as u32 - 1).0[0])
        }
    };
    let edge = f32::from(EDGE);
    let inside = |x: usize, y: usize| value(x, y) >= edge;
    // Point on the edge between two grid samples, interpolated on the matte.
    let lerp = |ax: usize, ay: usize, bx: usize, by: usize| -> (f32, f32) {
        let (va, vb) = (value(ax, ay), value(bx, by));
        let t = if (vb - va).abs() < f32::EPSILON {
            0.5
        } else {
            ((edge - va) / (vb - va)).clamp(0.0, 1.0)
        };
        (
            ax as f32 + (bx as f32 - ax as f32) * t,
            ay as f32 + (by as f32 - ay as f32) * t,
        )
    };
    // Marching squares: each cell emits up to two segments between edge midpoints.
    // Edges are keyed so segments can be chained into loops.
    type Key = (usize, usize, u8); // cell-corner x, y, 0 = horizontal edge, 1 = vertical
    let mut next: std::collections::HashMap<Key, Key> = std::collections::HashMap::new();
    for y in 0..gh - 1 {
        for x in 0..gw - 1 {
            let tl = inside(x, y);
            let tr = inside(x + 1, y);
            let br = inside(x + 1, y + 1);
            let bl = inside(x, y + 1);
            let top: Key = (x, y, 0);
            let bottom: Key = (x, y + 1, 0);
            let left: Key = (x, y, 1);
            let right: Key = (x + 1, y, 1);
            let case = u8::from(tl) << 3 | u8::from(tr) << 2 | u8::from(br) << 1 | u8::from(bl);
            // Segments run with the inside on their right, so loops stay consistent.
            let segments: &[(Key, Key)] = match case {
                0 | 15 => &[],
                1 => &[(left, bottom)],
                2 => &[(bottom, right)],
                3 => &[(left, right)],
                4 => &[(right, top)],
                5 => &[(left, top), (right, bottom)],
                6 => &[(bottom, top)],
                7 => &[(left, top)],
                8 => &[(top, left)],
                9 => &[(top, bottom)],
                10 => &[(top, right), (bottom, left)],
                11 => &[(top, right)],
                12 => &[(right, left)],
                13 => &[(right, bottom)],
                14 => &[(bottom, left)],
                _ => &[],
            };
            for &(from, to) in segments {
                next.insert(from, to);
            }
        }
    }
    let point = |key: Key| -> [f32; 2] {
        let (x, y, axis) = key;
        let (px, py) = if axis == 0 {
            lerp(x, y, x + 1, y)
        } else {
            lerp(x, y, x, y + 1)
        };
        // Back to the unpadded grid, then to normalized image coordinates.
        [
            ((px - 0.5) / w as f32).clamp(0.0, 1.0),
            ((py - 0.5) / h as f32).clamp(0.0, 1.0),
        ]
    };
    let mut loops = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let starts: Vec<Key> = next.keys().copied().collect();
    for start in starts {
        if seen.contains(&start) {
            continue;
        }
        let mut chain = Vec::new();
        let mut key = start;
        while seen.insert(key) {
            chain.push(point(key));
            match next.get(&key) {
                Some(&following) => key = following,
                None => break,
            }
        }
        if chain.len() >= 3 && area(&chain).abs() * (w * h) as f32 >= MIN_CONTOUR_CELLS {
            loops.push(smooth(&chain));
        }
    }
    loops
}

fn area(points: &[[f32; 2]]) -> f32 {
    let mut sum = 0.0;
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum / 2.0
}

/// Two rounds of Chaikin corner cutting soften the traced grid steps.
fn smooth(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut current = points.to_vec();
    for _ in 0..2 {
        let mut out = Vec::with_capacity(current.len() * 2);
        for (i, a) in current.iter().enumerate() {
            let b = current[(i + 1) % current.len()];
            out.push([a[0] * 0.75 + b[0] * 0.25, a[1] * 0.75 + b[1] * 0.25]);
            out.push([a[0] * 0.25 + b[0] * 0.75, a[1] * 0.25 + b[1] * 0.75]);
        }
        current = out;
    }
    current
}

/// The selected pixels on a transparent background, cropped to the selection.
pub(crate) fn cutout(pixels: &RgbaImage, selection: &Selection) -> RgbaImage {
    let (x0, y0, w, h) = selection.bounds;
    let matte = &selection.matte;
    let same = matte.dimensions() == pixels.dimensions();
    let mut out = RgbaImage::new(w, h);
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let (sx, sy) = (x0 + x, y0 + y);
        if sx >= pixels.width() || sy >= pixels.height() {
            continue;
        }
        let alpha = if same {
            matte.get_pixel(sx, sy).0[0]
        } else {
            let mx = (u64::from(sx) * u64::from(matte.width()) / u64::from(pixels.width())) as u32;
            let my =
                (u64::from(sy) * u64::from(matte.height()) / u64::from(pixels.height())) as u32;
            matte
                .get_pixel(
                    mx.min(matte.width().saturating_sub(1)),
                    my.min(matte.height().saturating_sub(1)),
                )
                .0[0]
        };
        let source = pixels.get_pixel(sx, sy).0;
        let combined = (u16::from(source[3]) * u16::from(alpha) / 255) as u8;
        *pixel = image::Rgba([source[0], source[1], source[2], combined]);
    }
    out
}

/// PNG bytes of [`cutout`].
pub(crate) fn cutout_png(
    pixels: &RgbaImage,
    selection: &Selection,
) -> Result<Vec<u8>, image::ImageError> {
    let image = cutout(pixels, selection);
    let mut bytes = Vec::new();
    image.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disc(size: u32, radius: f32) -> GrayImage {
        let c = size as f32 / 2.0;
        GrayImage::from_fn(size, size, |x, y| {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            Luma([((radius - d + 0.5).clamp(0.0, 1.0) * 255.0) as u8])
        })
    }

    #[test]
    fn a_disc_traces_one_round_outline_at_its_edge() {
        let selection = selection(disc(200, 60.0)).expect("selection");
        assert_eq!(selection.contours.len(), 1);
        let outline = &selection.contours[0];
        assert!(outline.len() > 40, "smooth outline");
        for p in outline {
            let r = ((p[0] - 0.5).powi(2) + (p[1] - 0.5).powi(2)).sqrt();
            assert!((r - 0.3).abs() < 0.02, "point {p:?} at radius {r}");
        }
        assert_eq!(selection.bounds, (40, 40, 120, 120));
    }

    #[test]
    fn speckles_are_dropped_and_empty_mattes_select_nothing() {
        let mut matte = disc(200, 60.0);
        matte.put_pixel(5, 5, Luma([255]));
        let traced = contours(&matte);
        assert_eq!(traced.len(), 1);
        assert!(selection(GrayImage::new(50, 50)).is_none());
    }

    #[test]
    fn subjects_touching_the_border_still_close() {
        let matte = GrayImage::from_fn(100, 100, |x, _| Luma([if x < 40 { 255 } else { 0 }]));
        let traced = contours(&matte);
        assert_eq!(traced.len(), 1);
        let xs: Vec<f32> = traced[0].iter().map(|p| p[0]).collect();
        assert!(xs.iter().any(|x| *x < 0.02));
        assert!(xs.iter().any(|x| (*x - 0.4).abs() < 0.03));
    }

    #[test]
    fn cutout_keeps_the_soft_edge_and_crops_to_the_subject() {
        let pixels = RgbaImage::from_pixel(200, 200, image::Rgba([200, 10, 20, 255]));
        let selection = selection(disc(200, 60.0)).expect("selection");
        let cut = cutout(&pixels, &selection);
        assert_eq!(cut.dimensions(), (120, 120));
        assert_eq!(cut.get_pixel(60, 60).0, [200, 10, 20, 255]);
        assert_eq!(cut.get_pixel(0, 0).0[3], 0);
        let png = cutout_png(&pixels, &selection).expect("png");
        let decoded = image::load_from_memory(&png).expect("decode").into_rgba8();
        assert_eq!(decoded.dimensions(), (120, 120));
    }

    #[test]
    fn region_mattes_are_placed_at_their_region() {
        let region = GrayImage::from_pixel(10, 20, Luma([255]));
        let mut png = Vec::new();
        region
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("png");
        let placed = decode_matte(&png, 100, 100, Some((30, 40, 10, 20))).expect("matte");
        assert_eq!(placed.dimensions(), (100, 100));
        assert_eq!(placed.get_pixel(35, 50).0[0], 255);
        assert_eq!(placed.get_pixel(5, 5).0[0], 0);
        let mut full = GrayImage::from_pixel(100, 100, Luma([255]));
        restrict(&mut full, (30, 40, 10, 20));
        assert_eq!(bounds(&full), Some((30, 40, 10, 20)));
    }
}
