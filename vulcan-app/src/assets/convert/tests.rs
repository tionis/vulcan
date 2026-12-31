use super::*;
use std::fs;
use tempfile::TempDir;
use vulcan_core::{scan_vault, ScanMode};

fn vault(files: &[(&str, Vec<u8>)], config: &str) -> (TempDir, VaultPaths) {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join(".vulcan")).expect(".vulcan");
    fs::write(temp.path().join(".vulcan/config.toml"), config).expect("config");
    for (path, contents) in files {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, contents).expect("write");
    }
    let paths = VaultPaths::new(temp.path());
    scan_vault(&paths, ScanMode::Full).expect("scan");
    (temp, paths)
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).expect("encode");
    out.into_inner()
}

/// A 4x4 PNG; `translucent` makes its left half transparent.
fn png(translucent: bool) -> Vec<u8> {
    let image = image::RgbaImage::from_fn(4, 4, |x, _| {
        image::Rgba([200, 30, 30, if translucent && x < 2 { 0 } else { 255 }])
    });
    encode(&DynamicImage::ImageRgba8(image), ImageFormat::Png)
}

fn animated_gif() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
        let frames = [[255u8, 0, 0, 255], [0, 0, 255, 255]]
            .map(|color| image::Frame::new(image::RgbaImage::from_pixel(2, 2, image::Rgba(color))));
        encoder.encode_frames(frames).expect("frames");
    }
    out
}

/// `png` with a `tEXt` chunk inserted before `IEND`.
fn png_with_text(png: &[u8]) -> Vec<u8> {
    let iend = png.len() - 12;
    let mut chunk = Vec::new();
    let data = b"Comment\0made in a test";
    chunk.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
    let mut body = b"tEXt".to_vec();
    body.extend_from_slice(data);
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    let mut out = png[..iend].to_vec();
    out.extend(chunk);
    out.extend_from_slice(&png[iend..]);
    out
}

fn request(to: ConvertFormat, dry_run: bool) -> AssetConvertRequest {
    AssetConvertRequest {
        paths: Vec::new(),
        to,
        from: Vec::new(),
        quality: None,
        trash_originals: false,
        dry_run,
        permission_profile: None,
    }
}

fn codes(asset: &ConvertedAsset) -> Vec<&str> {
    asset
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code.as_str())
        .collect()
}

#[test]
fn png_becomes_webp_and_links_follow_while_the_original_stays() {
    let note = "![[img/logo.png]]\n![logo](img/logo.png)\n";
    let (temp, paths) = vault(
        &[
            ("Note.md", note.as_bytes().to_vec()),
            ("img/logo.png", png(false)),
        ],
        "",
    );
    let preview = convert_assets(&paths, &request(ConvertFormat::Webp, true), None).expect("plan");
    assert_eq!(preview.summary.assets, 1);
    assert_eq!(preview.assets[0].status, ConvertStatus::Planned);
    assert_eq!(preview.assets[0].target.as_deref(), Some("img/logo.webp"));
    assert_eq!(preview.updated, vec!["Note.md".to_string()]);
    assert!(preview.assets[0].target_bytes.is_some());
    assert!(
        !temp.path().join("img/logo.webp").exists(),
        "a dry run writes nothing"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("Note.md")).expect("note"),
        note
    );

    let report = convert_assets(&paths, &request(ConvertFormat::Webp, false), None).expect("run");
    assert_eq!(report.written, vec!["img/logo.webp".to_string()]);
    assert_eq!(report.assets[0].status, ConvertStatus::Converted);
    assert!(codes(&report.assets[0])
        .iter()
        .all(|code| *code == "larger_output"));
    let written = fs::read(temp.path().join("img/logo.webp")).expect("webp");
    assert_eq!(
        image::guess_format(&written).expect("format"),
        ImageFormat::WebP
    );
    assert_eq!(
        image::load_from_memory(&written)
            .expect("decode")
            .to_rgba8(),
        image::load_from_memory(&png(false))
            .expect("decode")
            .to_rgba8(),
        "lossless"
    );
    // Links point at the WebP in the form a move would write.
    let rewritten = fs::read_to_string(temp.path().join("Note.md")).expect("note");
    assert_eq!(rewritten.matches("logo.webp").count(), 2, "{rewritten}");
    assert!(!rewritten.contains("logo.png"), "{rewritten}");
    assert!(temp.path().join("img/logo.png").exists(), "originals stay");
    // Nothing left to convert to WebP.
    let again = convert_assets(&paths, &request(ConvertFormat::Webp, false), None).expect("again");
    assert_eq!(again.summary.assets, 1, "only the original PNG");
    assert_eq!(again.assets[0].status, ConvertStatus::Reused);
}

#[test]
fn jpeg_output_reports_dropped_alpha_and_lossy_reencoding() {
    let (temp, paths) = vault(&[("a.png", png(true))], "");
    let report = convert_assets(
        &paths,
        &AssetConvertRequest {
            quality: Some(70),
            ..request(ConvertFormat::Jpeg, false)
        },
        None,
    )
    .expect("run");
    assert_eq!(report.quality, Some(70));
    let asset = &report.assets[0];
    assert!(codes(asset).contains(&"alpha_dropped"), "{asset:?}");
    assert!(codes(asset).contains(&"lossy_reencode"));
    assert_eq!(report.summary.lossy, 1);
    let jpeg = image::load_from_memory(&fs::read(temp.path().join("a.jpg")).expect("jpg"))
        .expect("decode")
        .to_rgb8();
    let transparent = jpeg.get_pixel(0, 0);
    assert!(
        transparent.0.iter().all(|channel| *channel > 240),
        "flattened onto white: {transparent:?}"
    );
    // An opaque source loses no alpha.
    let (_temp, paths) = vault(&[("b.png", png(false))], "");
    let report = convert_assets(&paths, &request(ConvertFormat::Jpeg, true), None).expect("plan");
    assert_eq!(report.quality, Some(DEFAULT_JPEG_QUALITY));
    assert!(!codes(&report.assets[0]).contains(&"alpha_dropped"));
}

#[test]
fn animation_and_metadata_losses_are_reported() {
    let (_temp, paths) = vault(
        &[
            ("anim.gif", animated_gif()),
            ("text.png", png_with_text(&png(false))),
        ],
        "",
    );
    let report = convert_assets(&paths, &request(ConvertFormat::Webp, true), None).expect("plan");
    let by_source = |source: &str| {
        report
            .assets
            .iter()
            .find(|asset| asset.source == source)
            .expect("asset")
    };
    assert!(codes(by_source("anim.gif")).contains(&"animation_lost"));
    assert!(codes(by_source("text.png")).contains(&"metadata_stripped"));
    assert!(!codes(by_source("anim.gif")).contains(&"metadata_stripped"));
}

#[test]
fn exif_and_icc_are_carried_over() {
    let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3])));
    let mut jpeg = Vec::new();
    {
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90);
        // A minimal big-endian TIFF header with no entries.
        encoder
            .set_exif_metadata(b"MM\0*\0\0\0\x08\0\0\0\0\0\0".to_vec())
            .expect("exif");
        encoder
            .write_image(image.as_bytes(), 4, 4, image::ExtendedColorType::Rgb8)
            .expect("encode");
    }
    let (temp, paths) = vault(&[("photo.jpg", jpeg)], "");
    let report = convert_assets(&paths, &request(ConvertFormat::Png, false), None).expect("run");
    assert!(
        !codes(&report.assets[0]).contains(&"metadata_stripped"),
        "{report:?}"
    );
    let png = fs::read(temp.path().join("photo.png")).expect("png");
    let mut decoder = image::codecs::png::PngDecoder::new(Cursor::new(png)).expect("decoder");
    assert!(decoder.exif_metadata().expect("exif").is_some());
}

#[test]
fn trash_originals_moves_them_only_once_unreferenced() {
    let (temp, paths) = vault(
        &[
            ("Note.md", b"![[a.png]]\n".to_vec()),
            ("Html.md", b"<img src=\"b.png\">\n".to_vec()),
            ("a.png", png(false)),
            ("b.png", png(true)),
        ],
        "",
    );
    let trash = AssetConvertRequest {
        trash_originals: true,
        ..request(ConvertFormat::Webp, true)
    };
    let preview = convert_assets(&paths, &trash, None).expect("plan");
    assert_eq!(preview.trashed.len(), 1);
    assert!(temp.path().join("a.png").exists());

    let report = convert_assets(
        &paths,
        &AssetConvertRequest {
            dry_run: false,
            ..trash
        },
        None,
    )
    .expect("run");
    assert_eq!(report.trashed.len(), 1);
    assert!(!temp.path().join("a.png").exists());
    assert!(temp.path().join(".trash/a.png").exists());
    let html = report
        .assets
        .iter()
        .find(|asset| asset.source == "b.png")
        .expect("b");
    assert!(html
        .kept
        .as_deref()
        .is_some_and(|reason| reason.contains("HTML")));
    assert!(temp.path().join("b.png").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("Note.md")).expect("note"),
        "![[a.webp]]\n"
    );
}

#[test]
fn existing_files_with_other_bytes_get_a_suffix() {
    let (temp, paths) = vault(
        &[
            ("a.png", png(false)),
            ("a.webp", b"RIFF\0\0\0\0WEBPnot really".to_vec()),
        ],
        "",
    );
    let report = convert_assets(
        &paths,
        &AssetConvertRequest {
            paths: vec!["a.png".into()],
            ..request(ConvertFormat::Webp, false)
        },
        None,
    )
    .expect("run");
    assert_eq!(report.written, vec!["a-1.webp".to_string()]);
    assert_eq!(
        fs::read(temp.path().join("a.webp")).expect("untouched"),
        b"RIFF\0\0\0\0WEBPnot really"
    );
}

#[test]
fn requests_are_validated_and_filtered() {
    let (_temp, paths) = vault(
        &[
            ("a.png", png(false)),
            ("b.gif", animated_gif()),
            ("dir/c.png", png(false)),
        ],
        "",
    );
    let error = convert_assets(
        &paths,
        &AssetConvertRequest {
            quality: Some(50),
            ..request(ConvertFormat::Png, true)
        },
        None,
    )
    .expect_err("quality is JPEG only");
    assert!(error.to_string().contains("JPEG output only"));
    let error = convert_assets(
        &paths,
        &AssetConvertRequest {
            quality: Some(0),
            ..request(ConvertFormat::Jpeg, true)
        },
        None,
    )
    .expect_err("quality range");
    assert!(error.to_string().contains("between 1 and 100"));
    let error = convert_assets(
        &paths,
        &AssetConvertRequest {
            from: vec!["tiff".into()],
            ..request(ConvertFormat::Png, true)
        },
        None,
    )
    .expect_err("unreadable source format");
    assert!(error.to_string().contains("tiff"));

    let only_gif = convert_assets(
        &paths,
        &AssetConvertRequest {
            from: vec!["gif".into()],
            ..request(ConvertFormat::Webp, true)
        },
        None,
    )
    .expect("gif only");
    assert_eq!(only_gif.assets.len(), 1);
    assert_eq!(only_gif.assets[0].source, "b.gif");
    let folder = convert_assets(
        &paths,
        &AssetConvertRequest {
            paths: vec!["dir/".into()],
            ..request(ConvertFormat::Webp, true)
        },
        None,
    )
    .expect("folder");
    assert_eq!(folder.assets.len(), 1);
    assert_eq!(folder.assets[0].source, "dir/c.png");
}

#[test]
fn a_profile_that_cannot_write_the_target_converts_nothing() {
    let (temp, paths) = vault(
        &[("img/a.png", png(false))],
        "[permissions.profiles.readonlyish]\nread = \"all\"\nwrite = { allow = [\"folder:Notes/**\"] }\n",
    );
    let report = convert_assets(
        &paths,
        &AssetConvertRequest {
            permission_profile: Some("readonlyish".into()),
            ..request(ConvertFormat::Webp, false)
        },
        None,
    )
    .expect("run");
    assert_eq!(report.summary.failed, 1);
    assert_eq!(
        report.assets[0]
            .error
            .as_ref()
            .map(|error| error.code.as_str()),
        Some("permission_denied")
    );
    assert!(!temp.path().join("img/a.webp").exists());
}
