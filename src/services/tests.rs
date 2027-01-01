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
fn a_copy_keeps_the_name_that_was_typed() {
    for (typed, saved) in [
        ("beach.JPG", "beach.JPG"),
        ("beach", "beach.png"),
        ("Trip 3.5", "Trip 3.5.png"),
        ("/run/flatpak/doc/1a2b/beach", "/run/flatpak/doc/1a2b/beach"),
    ] {
        assert_eq!(
            ExportFormat::Png.name_copy(typed.into()),
            std::path::PathBuf::from(saved)
        );
    }
}

#[test]
fn a_confirmed_copy_replaces_a_file_but_never_the_original() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let at = |name: &str| sandbox.path().join(name);
    std::fs::write(at("original.png"), b"original").expect("original");
    std::fs::write(at("old.png"), b"old").expect("old copy");
    std::fs::hard_link(at("original.png"), at("hard.png")).expect("hard link");
    std::os::unix::fs::symlink(at("original.png"), at("soft.png")).expect("symlink");
    let original = at("original.png");
    let save = |name: &str| {
        let existing = Existing::Replace {
            original: &original,
            seen: seen(&at(name)),
        };
        save_copy(&at(name), existing, |output| output.write_all(b"new"))
    };
    save("old.png").expect("replaced");
    assert_eq!(std::fs::read(at("old.png")).expect("copy"), b"new");
    for name in ["original.png", "hard.png", "soft.png"] {
        save(name).expect_err(name);
    }
    assert_eq!(std::fs::read(original).expect("original"), b"original");
}

#[test]
fn a_copy_never_replaces_a_file_that_came_or_changed_after_the_question() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let original = sandbox.path().join("original.mp4");
    let path = sandbox.path().join("copy.mp4");
    for before in [None, Some("old")] {
        if let Some(before) = before {
            std::fs::write(&path, before).expect("old copy");
        }
        let existing = Existing::Replace {
            original: &original,
            seen: seen(&path),
        };
        let saved = save_copy(&path, existing, |output| {
            let other = sandbox.path().join("other");
            std::fs::write(&other, b"new")?;
            if let Ok(meta) = path.metadata() {
                std::fs::File::open(&other)?.set_modified(meta.modified()?)?;
            }
            std::fs::rename(other, &path)?;
            output.write_all(b"export")
        })
        .expect("separate copy");
        assert_ne!(saved, path);
        assert_eq!(std::fs::read(saved).expect("export"), b"export");
        assert_eq!(std::fs::read(&path).expect("kept"), b"new");
        std::fs::remove_file(&path).expect("next round");
    }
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
                Existing::Keep,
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
fn saving_onto_an_existing_file_keeps_it_and_says_so() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let output = sandbox.path().join("holiday.png");
    std::fs::write(&output, b"kept").expect("existing file");
    let error = export(
        &image::RgbaImage::new(2, 2),
        &EditRecipe::default(),
        &output,
        || false,
    )
    .expect_err("existing file");
    assert_eq!(
        error.to_string(),
        "“holiday.png” already exists. Choose another name."
    );
    assert_eq!(std::fs::read(output).expect("existing file"), b"kept");
}

#[test]
fn unavailable_home_keeps_its_index_and_other_roots_refresh() {
    let dir = tempfile::tempdir().expect("library");
    let home = dir.path().join("home");
    let other = dir.path().join("other");
    let index = dir.path().join("index");
    std::fs::create_dir(&home).expect("home");
    std::fs::create_dir(&other).expect("other");
    std::fs::write(home.join("one.jpg"), jpeg_with_private_metadata()).expect("still");
    let roots = [home.clone(), other.clone()];
    let scan = || discovery(&home, &roots, &[], &read_index(&index), || false, |_| {});
    save_index(&index, &scan().photos).expect("index");
    std::fs::rename(&home, dir.path().join("away")).expect("disconnect");
    std::fs::write(&home, []).expect("block");
    std::fs::write(other.join("two.jpg"), jpeg_with_private_metadata()).expect("still");
    let report = scan();
    assert_eq!(report.unavailable, [home]);
    assert_eq!(report.photos.len(), 2);
}

#[test]
fn preview_names_ignore_revision_evidence() {
    let dir = tempfile::tempdir().expect("folder");
    let path = dir.path().join("photo.jpg");
    std::fs::write(&path, jpeg_with_private_metadata()).expect("photo");
    let mut photo = photos_library::scan::inspect_file(&path).expect("inspect");
    let key = thumbnail_key(&photo, None, 512);
    let mut revision = photo.revision.expect("revision");
    revision.filesystem = 0;
    photo.revision = Some(revision);
    assert!(photo.file_key().is_none());
    let saved = revision.stored();
    revision.inode += 1;
    assert!(saved.reusable(revision));
    assert!(!revision.matches_current(&path.metadata().expect("metadata")));
    photo.revision = None;
    assert_eq!(thumbnail_key(&photo, None, 512), key);
}
