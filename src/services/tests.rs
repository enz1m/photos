use super::*;

fn jpeg_with_private_metadata() -> Vec<u8> {
    let pixels =
        image::RgbImage::from_fn(12, 8, |x, y| image::Rgb([x as u8 * 15, y as u8 * 20, 60]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&pixels)
        .expect("jpeg");
    fn entry(bytes: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32) {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let fields = 134u16;
    let data = 8 + 2 + u32::from(fields) * 12 + 4;
    let gps = data + 12 + 20;
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    tiff.extend_from_slice(&fields.to_le_bytes());
    for tag in 0xc000..0xc082 {
        entry(&mut tiff, tag, 3, 1, 1);
    }
    entry(&mut tiff, 0x0112, 3, 1, 6);
    entry(&mut tiff, 0x0110, 2, 12, data);
    entry(&mut tiff, 0x0132, 2, 20, data + 12);
    entry(&mut tiff, 0x8825, 4, 1, gps);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(b"Test Camera\0");
    tiff.extend_from_slice(b"2025:06:15 12:30:00\0");
    tiff.extend_from_slice(&2u16.to_le_bytes());
    entry(&mut tiff, 1, 2, 2, u32::from(b'N'));
    entry(&mut tiff, 2, 5, 3, gps + 30);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    for numerator in [53u32, 20, 15] {
        tiff.extend_from_slice(&numerator.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
    }
    let mut output = jpeg[..2].to_vec();
    output.extend_from_slice(b"\xff\xe1");
    output.extend_from_slice(
        &u16::try_from(tiff.len() + 8)
            .expect("EXIF size")
            .to_be_bytes(),
    );
    output.extend_from_slice(b"Exif\0\0");
    output.extend_from_slice(&tiff);
    output.extend_from_slice(&jpeg[2..]);
    output
}

#[test]
fn heic_real_content_loads_edits_and_exports_even_with_wrong_extension() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("phone.jpg");
    let original = include_bytes!("../../tests/fixtures/synthetic.heic");
    std::fs::write(&path, original).expect("HEIC fixture");
    let loaded = load_photo(&path, || false).expect("HEIC decoder");
    assert_eq!(loaded.pixels.dimensions(), (64, 64));
    let output = sandbox.path().join("edited.png");
    let recipe = EditRecipe {
        resize: Some((32, 16)),
        brightness: 30.0,
        ..Default::default()
    };
    let decoded = loaded.pixels.full(|| false).expect("decoded");
    export(&decoded, &recipe, &output, || false).expect("export");
    let edited = image::open(&output).expect("PNG").into_rgba8();
    assert_eq!(edited.dimensions(), (32, 16));
    assert!(edited.get_pixel(16, 8)[0] > decoded.get_pixel(32, 32)[0]);
    let cancelled = sandbox.path().join("cancelled.png");
    assert!(export(&decoded, &recipe, &cancelled, || true).is_err());
    assert!(!cancelled.exists());
    assert_eq!(std::fs::read(path).expect("original"), original);
}

#[test]
fn thumbnail_oversized_decoder_handle_is_bounded_before_cache_admission() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("photo.heic");
    std::fs::write(
        &path,
        include_bytes!("../../tests/fixtures/solid-960x640.heic"),
    )
    .expect("real HEVC image");
    let report =
        photos_library::scan::scan(&[sandbox.path().to_owned()], Default::default(), || false);
    let photo = &report.photos[0];
    let source_size = load_photo(&path, || false)
        .expect("full resolution")
        .pixels
        .dimensions();
    assert!(source_size.0.max(source_size.1) > 512);
    let thumbnail = thumbnail(photo, None, || false).expect("thumbnail");
    let pixels = pixels_from_handle(thumbnail).expect("pixels");
    assert!(pixels.width() > 0 && pixels.height() > 0);
    assert!(pixels.width().max(pixels.height()) <= 512);
}

#[test]
fn export_metadata_privacy_handles_fields_beyond_the_display_limit() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("original.jpg");
    let original = jpeg_with_private_metadata();
    std::fs::write(&path, &original).expect("source");
    let source = load_photo(&path, || false).expect("load");
    assert!(
        !source
            .metadata
            .fields
            .iter()
            .any(|(tag, _)| tag == "GPSLatitude")
    );
    assert!(source.metadata.has_location);
    assert_eq!(source.metadata.orientation, Some(6));
    assert_eq!(source.metadata.camera.as_deref(), Some("Test Camera"));
    for format in [ExportFormat::Png, ExportFormat::Jpeg, ExportFormat::Webp] {
        for keep in [false, true] {
            let output = sandbox
                .path()
                .join(format!("copy-{keep}.{}", format.extension()));
            export_with_metadata(
                &source,
                &EditRecipe::default(),
                &output,
                ExportOptions {
                    format,
                    scale_percent: 50,
                    keep_metadata: keep,
                    ..Default::default()
                },
                || false,
            )
            .expect("export");
            let reopened = load_photo(&output, || false).expect("reopen");
            assert_eq!(reopened.pixels.dimensions(), (4, 6));
            assert_eq!(reopened.metadata.has_location, keep);
            assert_eq!(reopened.metadata.has_exif, keep);
            if keep {
                assert_eq!(reopened.metadata.orientation, Some(1));
                assert_eq!(reopened.metadata.camera.as_deref(), Some("Test Camera"));
            }
        }
    }
    assert_eq!(std::fs::read(path).expect("unchanged"), original);
}

#[test]
fn export_normalized_wide_gamut_pixels_retain_srgb_instead_of_the_source_profile() {
    use image::{ExtendedColorType, ImageEncoder};
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("original.png");
    let profile = moxcms::ColorProfile::new_display_p3()
        .encode()
        .expect("P3 profile");
    let mut original = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut original);
    encoder.set_icc_profile(profile.clone()).expect("profile");
    encoder
        .write_image(&[200, 100, 50, 127], 1, 1, ExtendedColorType::Rgba8)
        .expect("PNG");
    std::fs::write(&path, &original).expect("source");
    let source = load_photo(&path, || false).expect("load");
    let fallback = raster::decode(&original, || false).expect("bounded fallback decode");
    let original_pixels = source.pixels.full(|| false).expect("decoded");
    assert_eq!(fallback, *original_pixels);
    let pixel = original_pixels.get_pixel(0, 0);
    assert!(pixel[0] > 200 && pixel[2] < 50);
    assert_eq!(pixel[3], 127);
    assert_ne!(source.icc_profile.as_ref(), Some(&profile));
    let report = scan::scan(std::slice::from_ref(&path), Default::default(), || false);
    let photo = report.photos.first().expect("discovered P3 image");
    for _ in 0..2 {
        let cache = thumbnail_cache::Cache::new(sandbox.path().join("cache"));
        let preview = cache
            .thumbnail(photo, None, 256, 0, || false)
            .expect("thumbnail");
        assert_eq!(
            pixels_from_handle(preview).expect("pixels"),
            *original_pixels
        );
    }
    let output = sandbox.path().join("copy.png");
    export_with_metadata(
        &source,
        &EditRecipe::default(),
        &output,
        ExportOptions {
            keep_metadata: true,
            ..Default::default()
        },
        || false,
    )
    .expect("export");
    let reopened = load_photo(&output, || false).expect("reopen");
    assert_eq!(
        *reopened.pixels.full(|| false).expect("decoded"),
        *original_pixels
    );
    assert!(reopened.icc_profile.is_some());
    assert_eq!(std::fs::read(path).expect("source bytes"), original);
}

#[test]
fn avif_decodes_full_resolution_thumbnails_and_mismatched_extension() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let avif_bytes = include_bytes!("../../tests/fixtures/synthetic.avif");
    let path = sandbox.path().join("sample.avif");
    std::fs::write(&path, avif_bytes).expect("AVIF fixture");

    let report = scan::scan(&[sandbox.path().to_owned()], Default::default(), || false);
    assert_eq!(report.photos.len(), 1);
    let photo = &report.photos[0];

    let loaded = load_photo(&path, || false).expect("AVIF decode");
    assert_eq!(loaded.pixels.dimensions(), (96, 64));
    assert!(!loaded.animate);
    let original = loaded.pixels.full(|| false).expect("decoded");
    let left = original.get_pixel(24, 32);
    let right = original.get_pixel(72, 32);
    assert!(left[2] > 180 && left[0] < 60, "{left:?}");
    assert!(right[0] > 180 && right[2] < 60, "{right:?}");

    let shrunk = pixels_from_handle(thumbnail_sized(photo, None, 48, || false).expect("small"))
        .expect("pixels");
    assert_eq!(shrunk.dimensions(), (48, 32));

    let unscaled = pixels_from_handle(thumbnail_sized(photo, None, 512, || false).expect("thumb"))
        .expect("pixels");
    assert_eq!(unscaled.dimensions(), (96, 64));

    let renamed = sandbox.path().join("renamed.jpg");
    std::fs::write(&renamed, avif_bytes).expect("renamed AVIF");
    let sniffed = load_photo(&renamed, || false).expect("AVIF magic decode");
    assert_eq!(sniffed.pixels.dimensions(), (96, 64));

    assert!(formats::decode(&path, avif_bytes, None, &|| true).is_err());

    let corrupt = sandbox.path().join("corrupt.avif");
    let bad = b"\x00\x00\x00\x14ftypavif\x00\x00\x00\x00avifnot-a-valid-stream";
    std::fs::write(&corrupt, bad).expect("corrupt AVIF");
    assert!(formats::decode(&corrupt, bad, None, &|| false).is_err());
}

fn encode_gif(frames: &[([u8; 4], u32)], width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for &(rgba, delay_ms) in frames {
            let buffer = RgbaImage::from_pixel(width, height, image::Rgba(rgba));
            let frame = image::Frame::from_parts(
                buffer,
                0,
                0,
                image::Delay::from_numer_denom_ms(delay_ms, 1),
            );
            encoder.encode_frame(frame).expect("encode GIF frame");
        }
    }
    bytes
}

#[test]
fn animated_gif_decodes_frames_extracts_frame_and_bounds_long_animations() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let gif_path = sandbox.path().join("anim.gif");
    let gif_bytes = encode_gif(
        &[
            ([220, 20, 20, 255], 160),
            ([20, 220, 20, 255], 160),
            ([20, 20, 220, 255], 160),
            ([220, 220, 20, 255], 160),
        ],
        64,
        48,
    );
    std::fs::write(&gif_path, &gif_bytes).expect("write animated GIF");

    let loaded = load_photo(&gif_path, || false).expect("load animated GIF");
    assert_eq!(loaded.pixels.dimensions(), (64, 48));
    assert!(loaded.animate);

    let motion = formats::motion(&gif_path, &|| false)
        .expect("motion decode")
        .expect("multi-frame GIF should animate");
    assert!(motion.frames.len() > 1 && motion.frames.len() <= 90);
    let first = pixels_from_handle(motion.frames[0].clone()).expect("first frame");
    let last =
        pixels_from_handle(motion.frames.last().expect("last frame").clone()).expect("last pixels");
    assert_eq!(first.dimensions(), (64, 48));
    assert!(first.get_pixel(32, 24)[0] > 180 && first.get_pixel(32, 24)[2] < 60);
    assert!(last.get_pixel(32, 24)[0] > 180 && last.get_pixel(32, 24)[1] > 180);

    let extracted =
        formats::extract_frame(&gif_path, motion.frames.len() - 1, &|| false).expect("save frame");
    let saved = image::open(&extracted).expect("PNG").into_rgba8();
    assert_eq!(saved.dimensions(), (64, 48));
    assert!(saved.get_pixel(32, 24)[0] > 180 && saved.get_pixel(32, 24)[1] > 180);

    let static_path = sandbox.path().join("static.gif");
    std::fs::write(
        &static_path,
        encode_gif(&[([50, 100, 150, 255], 200)], 16, 16),
    )
    .expect("static GIF");
    assert!(
        formats::motion(&static_path, &|| false)
            .expect("static GIF motion")
            .is_none()
    );

    let long_frames: Vec<_> = (0..120)
        .map(|i| ([(i * 2) as u8, 40, 200, 255], 100))
        .collect();
    let long_path = sandbox.path().join("long.gif");
    std::fs::write(&long_path, encode_gif(&long_frames, 16, 16)).expect("long GIF");
    let bounded = formats::motion(&long_path, &|| false)
        .expect("long GIF motion")
        .expect("long GIF should animate");
    assert_eq!(bounded.frames.len(), 90);

    assert!(formats::motion(&gif_path, &|| true).is_err());
}

#[test]
fn scaled_jpeg_thumbnail_preserves_orientation_and_full_size_source() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("portrait.jpg");
    let bytes = jpeg_with_private_metadata();
    std::fs::write(&path, &bytes).expect("fixture");
    let photo = scan::inspect_file(&path).expect("inspect");
    let handle = thumbnail_sized(&photo, None, 6, || false).expect("thumbnail");
    let pixels = pixels_from_handle(handle).expect("pixels");
    assert_eq!(pixels.dimensions(), (4, 6));
    let full = load_photo(&path, || false).expect("open");
    assert_eq!(full.pixels.dimensions(), (8, 12));
    assert_eq!(photo.camera, full.metadata.camera);
    assert_eq!(std::fs::read(path).expect("original"), bytes);
}

#[test]
fn independent_preview_adjustments_match_export_within_one_level() {
    let image = RgbaImage::from_fn(256, 8, |x, y| {
        image::Rgba([x as u8, (255 - x) as u8, (y * 31) as u8, (x / 2) as u8])
    });
    let recipe = EditRecipe {
        exposure: 0.3,
        contrast: -12.0,
        brightness: 8.0,
        temperature: 23.0,
        tint: 9.0,
        ..Default::default()
    };
    let preview = recipe.preview(&image).expect("preview");
    let export = recipe.apply(&image).expect("export");
    for (a, b) in preview.pixels().zip(export.pixels()) {
        assert_eq!(a[3], b[3]);
        assert!((0..3).all(|c| a[c].abs_diff(b[c]) <= 1));
    }
}

#[test]
fn large_jpeg_uses_oriented_proxy_and_exports_the_opened_original() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let path = sandbox.path().join("large.jpg");
    let pixels = image::RgbImage::from_fn(3200, 80, |x, _| {
        image::Rgb([if x < 1600 { 230 } else { 30 }, 120, 50])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&pixels)
        .expect("jpeg");
    let tagged = jpeg_with_private_metadata();
    let end = 4 + usize::from(u16::from_be_bytes([tagged[4], tagged[5]]));
    jpeg.splice(2..2, tagged[2..end].iter().copied());
    std::fs::write(&path, &jpeg).expect("source");
    let loaded = load_photo(&path, || false).expect("open");
    assert!(matches!(loaded.pixels, SourcePixels::Jpeg { .. }));
    assert_eq!(loaded.pixels.dimensions(), (80, 3200));
    assert_eq!(loaded.proxy.dimensions(), (40, 1600));
    assert!(loaded.pixels.full(|| true).is_err());
    let expected = formats::decode(&path, &jpeg, None, &|| false).expect("original");
    std::fs::write(&path, b"replaced").expect("replace");
    let target = sandbox.path().join("full.png");
    export_with_metadata(
        &loaded,
        &EditRecipe::default(),
        &target,
        ExportOptions::default(),
        || false,
    )
    .expect("export");
    assert_eq!(
        image::open(target).expect("exported image").into_rgba8(),
        expected
    );
    assert_eq!(std::fs::read(path).expect("current source"), b"replaced");
}
