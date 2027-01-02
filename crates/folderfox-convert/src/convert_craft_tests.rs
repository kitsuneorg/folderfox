//! Tests of `convert_craft`.

use super::*;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("folderfox-convert-{tag}-{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(src: &Path, dst: &Path) -> Result<(), String> {
    convert(src, dst, &AtomicBool::new(false))
}

fn exts(src: &str) -> Vec<&'static str> {
    targets(src).iter().map(|t| t.ext).collect()
}

#[test]
fn targets_tables() {
    assert_eq!(exts("docx"), ["odt", "rtf", "md", "html"]);
    assert_eq!(exts("htm"), ["docx", "odt", "rtf", "md"]);
    assert_eq!(exts("doc"), ["docx", "odt", "rtf", "md", "html"]);
    assert_eq!(exts("xlsx"), ["ods", "csv", "json", "md", "html"]);
    assert_eq!(exts("csv"), ["xlsx", "ods", "json", "md", "html"]);
    assert_eq!(exts("jpeg"), ["png", "jpg", "webp", "avif", "jxl", "bmp", "tiff", "ico", "pdf"]);
    assert_eq!(exts("tif"), ["png", "jpg", "webp", "avif", "jxl", "bmp", "tiff", "ico", "pdf"]);
    assert_eq!(exts("CR2").len(), 9);
    assert!(targets("exe").is_empty());
    assert!(targets("").is_empty());
    let md = targets("docx").into_iter().find(|t| t.ext == "md").unwrap();
    assert!(md.lossy);
    let odt = targets("docx").into_iter().find(|t| t.ext == "odt").unwrap();
    assert!(!odt.lossy);
    assert!(targets("png").iter().find(|t| t.ext == "jpg").unwrap().lossy);
    assert!(targets("png").iter().find(|t| t.ext == "ico").unwrap().lossy);
    let pdf = targets("png").into_iter().find(|t| t.ext == "pdf").unwrap();
    assert!(pdf.lossy);
    assert_eq!(pdf.label, "PDF");
    assert!(!targets("png").iter().find(|t| t.ext == "bmp").unwrap().lossy);
    assert!(targets("xlsx").iter().all(|t| t.lossy));
    assert!(targets("csv").iter().filter(|t| matches!(t.ext, "xlsx" | "ods")).all(|t| !t.lossy));
    assert!(targets("csv").iter().filter(|t| matches!(t.ext, "json" | "md" | "html")).all(|t| t.lossy));
}

#[test]
fn sheets_export_json_markdown_html() {
    let dir = scratch("sheet-export");
    let csv = dir.join("a.csv");
    std::fs::write(&csv, "name,note,qty\napple,\"a|b <c> & \"\"d\"\"\",3\nbanana,plain,2.5\n").unwrap();
    for ext in ["json", "md", "html"] {
        let out = dir.join(format!("from_csv.{ext}"));
        run(&csv, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 0, "{ext}");
    }
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("from_csv.json")).unwrap()).unwrap();
    let rows = json.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "apple");
    assert_eq!(rows[0]["note"], "a|b <c> & \"d\"");
    assert_eq!(rows[0]["qty"], 3);
    assert_eq!(rows[1]["qty"], 2.5);
    let md = std::fs::read_to_string(dir.join("from_csv.md")).unwrap();
    assert!(md.contains("| name | note | qty |"), "{md}");
    assert!(md.contains("| --- | --- | --- |"), "{md}");
    assert!(md.contains("a\\|b <c> & \"d\""), "{md}");
    let html = std::fs::read_to_string(dir.join("from_csv.html")).unwrap();
    assert!(html.starts_with("<!doctype html>"), "{html}");
    assert!(html.contains("<thead>") && html.contains("<tbody>"), "{html}");
    assert!(html.contains("a|b &lt;c&gt; &amp; &quot;d&quot;"), "{html}");

    // The same exports from a workbook (xlsx) read back by our own writer.
    let xlsx = dir.join("a.xlsx");
    run(&csv, &xlsx).unwrap();
    for ext in ["json", "md", "html"] {
        let out = dir.join(format!("from_xlsx.{ext}"));
        run(&xlsx, &out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("apple"), "{ext}: {text}");
    }
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("from_xlsx.json")).unwrap()).unwrap();
    assert_eq!(json[0]["qty"], 3);

    // Multi-sheet workbooks, header cleanup and escaping.
    let mut first = Sheet { name: "First".into(), cells: BTreeMap::new() };
    first.cells.insert((0, 0), Value::text("name"));
    first.cells.insert((0, 2), Value::text("name"));
    first.cells.insert((1, 0), Value::text("line1\nline2|pipe"));
    first.cells.insert((1, 1), Value::Bool(true));
    first.cells.insert((1, 2), Value::Number(4.5));
    let mut second = Sheet { name: "Second".into(), cells: BTreeMap::new() };
    second.cells.insert((0, 0), Value::text("a"));
    second.cells.insert((0, 1), Value::text("b"));
    second.cells.insert((1, 0), Value::text("<b>\"x\"&'</b>'"));
    let sheets = vec![first, second];
    let json: serde_json::Value = serde_json::from_slice(&write_json(&sheets).unwrap()).unwrap();
    assert_eq!(json["First"][0]["col_2"], true);
    assert_eq!(json["First"][0]["name_2"], 4.5);
    assert_eq!(json["First"][0]["name"], "line1\nline2|pipe");
    assert!(json["Second"][0]["b"].is_null());
    let md = String::from_utf8(write_md(&sheets).unwrap()).unwrap();
    assert!(md.contains("## First") && md.contains("## Second"), "{md}");
    assert!(md.contains("line1<br>line2\\|pipe"), "{md}");
    let html = String::from_utf8(write_html(&sheets).unwrap()).unwrap();
    assert!(html.contains("<h2>First</h2>") && html.contains("<h2>Second</h2>"), "{html}");
    assert!(html.contains("&lt;b&gt;&quot;x&quot;&amp;&#39;&lt;/b&gt;&#39;"), "{html}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn markdown_docx_markdown_keeps_text() {
    let dir = scratch("md");
    let md = dir.join("a.md");
    std::fs::write(&md, "First paragraph here.\n\nSecond paragraph, with words.\n").unwrap();
    let docx = dir.join("a.docx");
    run(&md, &docx).unwrap();
    let back = dir.join("b.md");
    run(&docx, &back).unwrap();
    let text = std::fs::read_to_string(&back).unwrap();
    assert!(text.contains("First paragraph here."), "{text}");
    assert!(text.contains("Second paragraph, with words."), "{text}");
    // Other text targets also come out.
    for ext in ["odt", "rtf", "html"] {
        let out = dir.join(format!("c.{ext}"));
        run(&docx, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 0);
    }
    // odt -> md reads the file our own writer made.
    let odt_back = dir.join("d.md");
    run(&dir.join("c.odt"), &odt_back).unwrap();
    assert!(std::fs::read_to_string(&odt_back).unwrap().contains("Second paragraph"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn csv_xlsx_csv_keeps_cells() {
    let dir = scratch("csv");
    let csv = dir.join("a.csv");
    std::fs::write(&csv, "name,qty,note\nтест,3,\"a, b\"\nx,2.5,007\n").unwrap();
    let xlsx = dir.join("a.xlsx");
    run(&csv, &xlsx).unwrap();
    let back = dir.join("b.csv");
    run(&xlsx, &back).unwrap();
    let text = std::fs::read_to_string(&back).unwrap();
    let text = text.trim_start_matches('\u{feff}');
    assert_eq!(text, "name,qty,note\r\nтест,3,\"a, b\"\r\nx,2.5,007\r\n");
    // csv -> ods -> csv, and ods -> xlsx.
    let ods = dir.join("a.ods");
    run(&csv, &ods).unwrap();
    let back2 = dir.join("c.csv");
    run(&ods, &back2).unwrap();
    assert_eq!(std::fs::read_to_string(&back2).unwrap().trim_start_matches('\u{feff}'), text);
    run(&ods, &dir.join("d.xlsx")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn dense_exports_reject_large_sparse_grids_and_repeated_headers() {
    let mut sheet = Sheet { name: "test".into(), cells: BTreeMap::new() };
    sheet.cells.insert(((MAX_ROWS - 1) as u32, (MAX_COLS - 1) as u32), Value::text("x"));
    let sheets = [sheet];
    assert!(write_json(&sheets).is_err());
    assert!(write_md(&sheets).is_err());
    assert!(write_html(&sheets).is_err());
    let mut sheet = Sheet { name: "test".into(), cells: BTreeMap::new() };
    sheet.cells.insert((0, 0), Value::text("h".repeat(8192)));
    sheet.cells.insert((20000, 0), Value::text("x"));
    assert!(write_json(&[sheet]).is_err());
}

#[test]
fn csv_export_caps_sparse_sheet_fields_and_bytes() {
    // Sparse sheet with cells at the far right edge: the default field cap
    // must reject it cleanly instead of building gigabytes of commas.
    let mut sparse = Sheet { name: "Sheet1".into(), cells: BTreeMap::new() };
    for r in 0..700u32 {
        sparse.cells.insert((r, MAX_COLS as u32 - 1), Value::text("x"));
    }
    let err = write_csv(&[sparse]).unwrap_err();
    assert!(err.contains("большая") || err.contains("large"), "{err}");

    // The byte cap also stops oversized output through the testable helper.
    let wide = || {
        let mut sheet = Sheet { name: "Sheet1".into(), cells: BTreeMap::new() };
        sheet.cells.insert((0, 100), Value::text("0123456789"));
        sheet
    };
    assert!(write_csv_limited(&[wide()], 1000, 64).is_err());
    assert!(write_csv_limited(&[wide()], 100, 4096).is_err(), "field cap counts empty fields");
    let ok = write_csv_limited(&[wide()], 101, 4096).unwrap();
    assert!(String::from_utf8(ok).unwrap().contains("0123456789"));
}

#[test]
fn png_jpg_png_keeps_dimensions() {
    let dir = scratch("img");
    let png = dir.join("a.png");
    image::RgbaImage::from_fn(37, 21, |x, y| image::Rgba([x as u8 * 5, y as u8 * 9, 128, if x < 5 { 0 } else { 255 }])).save(&png).unwrap();
    let jpg = dir.join("a.jpg");
    run(&png, &jpg).unwrap();
    let back = dir.join("b.png");
    run(&jpg, &back).unwrap();
    assert_eq!(image::image_dimensions(&back).unwrap(), (37, 21));
    for ext in ["webp", "bmp", "tiff", "ico"] {
        let out = dir.join(format!("c.{ext}"));
        run(&png, &out).unwrap();
        assert_eq!(image::image_dimensions(&out).unwrap(), (37, 21), "{ext}");
    }
    // And back from the lossless ones.
    run(&dir.join("c.webp"), &dir.join("d.png")).unwrap();
    run(&dir.join("c.tiff"), &dir.join("e.png")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ico_output_fits_256() {
    let dir = scratch("ico");
    let png = dir.join("big.png");
    image::RgbImage::from_pixel(600, 300, image::Rgb([10, 20, 30])).save(&png).unwrap();
    let ico = dir.join("big.ico");
    run(&png, &ico).unwrap();
    let (w, h) = image::image_dimensions(&ico).unwrap();
    assert!(w <= 256 && h <= 256, "{w}x{h}");
    assert_eq!((w, h), (256, 128));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn png_to_pdf_is_valid() {
    let dir = scratch("pdf");
    // A transparent PNG: the clear pixels must not turn black.
    let png = dir.join("a.png");
    image::RgbaImage::from_fn(37, 21, |x, y| image::Rgba([x as u8 * 6, y as u8 * 10, 128, if x < 5 { 0 } else { 255 }]))
        .save(&png)
        .unwrap();
    let pdf = dir.join("a.pdf");
    run(&png, &pdf).unwrap();
    let bytes = std::fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-1.4"), "header");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("/Filter /DCTDecode"), "image filter");
    assert!(text.contains("/ColorSpace /DeviceRGB"), "colour space");
    assert!(text.contains("/BitsPerComponent 8"), "bits");
    assert!(text.contains("/Width 37 /Height 21"), "dimensions");
    assert!(text.contains("xref\n0 6\n"), "xref table");
    assert!(text.contains("/Im0 Do"), "content stream");
    assert!(text.ends_with("%%EOF\n"), "eof");

    // startxref points at the xref table, and every xref entry points at its object.
    let marker = "startxref\n";
    let at = text.rfind(marker).expect("startxref") + marker.len();
    let digits: String = text[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
    let xref_off: usize = digits.parse().expect("offset");
    assert_eq!(&bytes[xref_off..xref_off + 4], b"xref");
    let xref_at = text.rfind("xref\n0 6\n").expect("xref table");
    let mut lines = text[xref_at + "xref\n0 6\n".len()..].lines();
    lines.next().unwrap(); // free entry 0
    for n in 1..=5 {
        let line = lines.next().unwrap();
        let off: usize = line[..10].parse().unwrap();
        assert!(bytes[off..].starts_with(format!("{n} 0 obj").as_bytes()), "object {n} at {off}");
        assert!(line.ends_with(" n "), "in-use entry: {line:?}");
    }

    // Page size is proportional to the pixels (96 DPI) and stays in PDF's valid range.
    assert_eq!(pdf_page_size(1280, 720), (960.0, 540.0));
    assert_eq!(pdf_page_size(1, 1), (72.0, 72.0));
    let (big_w, big_h) = pdf_page_size(200_000, 100_000);
    assert!(big_w <= 14_400.0 && big_h <= 14_400.0, "{big_w}x{big_h}");
    assert!((big_w / big_h - 2.0).abs() < 0.001, "aspect kept: {big_w}x{big_h}");

    // The CLI path sees the target too.
    assert!(targets("png").iter().any(|t| t.ext == "pdf"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cancel_and_existing_dst() {
    let dir = scratch("cancel");
    let png = dir.join("a.png");
    image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3])).save(&png).unwrap();
    let dst = dir.join("a.jpg");
    let cancel = AtomicBool::new(true);
    assert!(convert(&png, &dst, &cancel).is_err());
    assert!(!dst.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");

    std::fs::write(&dst, b"keep me").unwrap();
    assert!(run(&png, &dst).is_err());
    assert_eq!(std::fs::read(&dst).unwrap(), b"keep me");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

    // Garbage input is an error, not a panic, and leaves nothing behind.
    let bad = dir.join("bad.docx");
    std::fs::write(&bad, b"not a document").unwrap();
    assert!(run(&bad, &dir.join("bad.md")).is_err());
    assert!(run(&png, &dir.join("a.docx")).is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    std::fs::remove_dir_all(&dir).ok();
}

/// A small EXIF block: turned by 90 degrees, made by "Cam".
fn exif_turned() -> Vec<u8> {
    let mut e = b"II*\0\x08\0\0\0\x02\0".to_vec();
    e.extend(b"\x0f\x01\x02\0\x04\0\0\0Cam\0");
    e.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0");
    e.extend([0; 4]);
    e
}

#[test]
fn photo_choices_are_applied() {
    use image::{ImageDecoder as _, ImageEncoder as _};
    let dir = std::env::temp_dir().join(format!("folderfox-photo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("a.jpg");
    // Not a real one: only its place in the file matters here.
    let profile = b"0123456789abcdefRGB profile".to_vec();
    let img = image::RgbImage::from_fn(400, 200, |x, y| image::Rgb([(x / 2) as u8, y as u8, (x * y) as u8]));
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(File::create(&src).unwrap(), 95);
    enc.set_exif_metadata(exif_turned()).unwrap();
    enc.set_icc_profile(profile.clone()).unwrap();
    enc.write_image(img.as_raw(), 400, 200, image::ExtendedColorType::Rgb8).unwrap();
    let no = AtomicBool::new(false);
    let go = |name: &str, o: Photo| {
        let dst = dir.join(name);
        convert_photo(&src, &dst, &o, None, &no).unwrap();
        let mut d = image::ImageReader::open(&dst).unwrap().into_decoder().unwrap();
        let (size, exif, icc) = (d.dimensions(), d.exif_metadata().unwrap(), d.icc_profile().unwrap());
        (size, exif, icc, std::fs::metadata(&dst).unwrap().len())
    };
    // Its own format, with the turn of the camera applied once.
    let plain = go("b.jpg", Photo { quality: 90, ..Default::default() });
    assert_eq!((plain.0, &plain.1), ((200, 400), &None));
    assert_eq!(plain.2.as_deref(), Some(&profile[..]), "the colours keep their meaning");
    let small = go("c.jpg", Photo { quality: 40, ..Default::default() });
    assert!(small.3 < plain.3);
    // Size, a turn by hand, EXIF kept but not its orientation.
    for ext in ["jpg", "png", "webp", "avif", "jxl"] {
        let o = Photo { format: ext.into(), side: 100, turn: 90, exif: true, ..Default::default() };
        let got = go(&format!("d.{ext}"), o);
        assert_eq!(got.0, (100, 50), "{ext}");
        let exif = got.1.expect(ext);
        // The photo stream learns the shape from the first bytes.
        assert_eq!(crate::viewers::raw::photo_facts(&dir.join(format!("d.{ext}"))).0, Some(2.), "{ext}");
        assert!(exif.windows(3).any(|w| w == b"Cam"), "{ext}");
        assert!(!matches!(image::metadata::Orientation::from_exif_chunk(&exif), Some(o) if o != image::metadata::Orientation::NoTransforms), "{ext}");
        if ext == "webp" {
            assert_eq!(got.2.as_deref(), Some(&profile[..]), "{ext}");
        }
    }
    // Never larger than it was; gray goes into every format.
    for ext in crate::convert::PHOTO_FORMATS {
        let o = Photo { format: ext.to_string(), side: 4000, gray: true, exif: true, ..Default::default() };
        let got = go(&format!("e.{ext}"), o);
        assert_eq!(got.0, if *ext == "ico" { (128, 256) } else { (200, 400) }, "{ext}");
        let px = decode_image(&dir.join(format!("e.{ext}")), ext, 0).unwrap().img.to_rgb8();
        assert!(px.pixels().all(|p| p[0].abs_diff(p[1]) < 6 && p[1].abs_diff(p[2]) < 6), "{ext}");
    }
    // Same-format image re-encoding succeeds to a distinct path, but refuses in-place overwrite.
    assert!(convert(&src, &dir.join("f.jpg"), &no).is_ok());
    assert!(convert(&src, &src, &no).is_err());
    assert!(is_photo("HEIC") && !is_photo("mp4") && !is_photo("docx"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transparent_parts_take_the_chosen_colour() {
    let clear = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 0])));
    assert_eq!(flatten_on(&clear, 255).get_pixel(0, 0).0, [255; 3]);
    assert_eq!(flatten_on(&clear, 0).get_pixel(0, 0).0, [0; 3]);
}

/// How far two pictures are apart on average, in steps of 255.
fn apart(a: &image::RgbaImage, b: &image::RgbaImage) -> f64 {
    assert_eq!(a.dimensions(), b.dimensions());
    a.as_raw().iter().zip(b.as_raw()).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / a.as_raw().len() as f64
}

#[test]
fn new_formats_keep_the_picture() {
    crate::init_hooks();
    let dir = scratch("codecs");
    let no = AtomicBool::new(false);
    let img = image::RgbaImage::from_fn(161, 97, |x, y| {
        image::Rgba([(x + 40) as u8, (y * 2) as u8, 200 - x as u8, if x < 80 { 255 } else { (y * 2 + 60) as u8 }])
    });
    let src = dir.join("a.png");
    img.save(&src).unwrap();
    for (ext, lossless, most) in [("jxl", true, 0.), ("webp", true, 0.), ("webp", false, 4.), ("avif", false, 3.)] {
        let dst = dir.join(format!("b{lossless}.{ext}"));
        let o = Photo { format: ext.into(), quality: 95, lossless, ..Default::default() };
        convert_photo(&src, &dst, &o, None, &no).unwrap();
        let back = decode_image(&dst, ext, 0).unwrap().img.to_rgba8();
        // The viewer reads them too, whatever the name says.
        let named = dir.join(format!("c{lossless}{ext}.jpg"));
        std::fs::copy(&dst, &named).unwrap();
        assert_eq!(crate::viewers::util::decode_image_path(&named).unwrap().0.to_rgba8(), back, "{ext}");
        assert!(apart(&img, &back) <= most, "{ext} {lossless}: {}", apart(&img, &back));
    }
    let svg = dir.join("d.svg");
    std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#f00"/></svg>"##).unwrap();
    for (side, size) in [(0, (20, 10)), (200, (200, 100))] {
        let got = decode_image(&svg, "svg", side).unwrap().img.to_rgba8();
        assert_eq!((got.dimensions(), got.get_pixel(1, 1).0), (size, [255, 0, 0, 255]));
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Damaged files end as an error: nothing hangs, nothing gets out.
#[test]
fn damaged_photos_do_not_panic_and_empty_photos_are_rejected() {
    let dir = scratch("damaged");
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 * 3, y as u8 * 5, 90])));
    let avif = crate::photo_codecs::write_avif(&img, 85, None).unwrap();
    let jxl = crate::photo_codecs::write_jxl(&img, None).unwrap();
    // Another brand in front, as some programs write it.
    let mut mif1 = avif.clone();
    mif1[8..12].copy_from_slice(b"mif1");
    mif1[16..20].copy_from_slice(b"avif");
    let path = dir.join("m.avif");
    std::fs::write(&path, &mif1).unwrap();
    assert_eq!(crate::viewers::util::decode_image_path(&path).unwrap().0.width(), 64);
    for (ext, good) in [("avif", &avif), ("jxl", &jxl)] {
        let path = dir.join(format!("d.{ext}"));
        for i in 0..good.len().min(600) {
            let mut bad = good.clone();
            let at = good.len() - 1 - i * good.len() / good.len().min(600);
            bad[at] ^= 0x5A;
            if i % 7 == 0 {
                bad.truncate(at);
            }
            std::fs::write(&path, &bad).unwrap();
            let _ = crate::viewers::util::decode_image_path(&path);
            let _ = crate::viewers::raw::photo_facts(&path);
        }
        std::fs::write(&path, []).unwrap();
        assert!(crate::viewers::util::decode_image_path(&path).is_err());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wide_colours_become_srgb() {
    let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let green = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 4, image::Rgb([100, 200, 100])));
    let got = crate::photo_codecs::to_srgb(green, &p3).to_rgb8().get_pixel(0, 0).0;
    assert!(got[0] < 80 && got[1] >= 200, "{got:?}");
}

/// Files written by another program: `cargo test -- --ignored ffmpeg`.
#[test]
#[ignore = "needs ffmpeg with libaom and libjxl"]
fn reads_what_ffmpeg_writes() {
    let dir = scratch("ffmpeg");
    let no = AtomicBool::new(false);
    let src = dir.join("a.png");
    // Smooth, or the halved colour planes count as a difference.
    let img = image::RgbaImage::from_fn(4000, 3000, |x, y| image::Rgba([(x / 16) as u8, (y / 12) as u8, ((x + y) / 28) as u8, 255]));
    img.save(&src).unwrap();
    for (name, args) in [
        ("420.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p"),
        ("444.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv444p"),
        ("10bit.avif", "-c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p10le"),
        ("709.avif", "-vf scale=out_color_matrix=bt709 -colorspace bt709 -c:v libaom-av1 -still-picture 1 -cpu-used 8 -crf 10 -pix_fmt yuv420p"),
        ("a.jxl", "-c:v libjxl -distance 1"),
        ("a.jp2", "-c:v jpeg2000 -pix_fmt rgb24"),
    ] {
        let dst = dir.join(name);
        let out = std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-i"]).arg(&src).args(args.split(' ')).arg(&dst).output().unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        let start = std::time::Instant::now();
        let back = decode_image(&dst, &canon(name.rsplit('.').next().unwrap()), 0).unwrap().img.to_rgba8();
        println!("{name}: off by {:.2}, {:?}", apart(&img, &back), start.elapsed());
        assert!(apart(&img, &back) < 2.5, "{name}");
        // Within the limits of the viewer too.
        assert_eq!(crate::viewers::util::decode_image_path(&dst).unwrap().0.width(), 4000, "{name}");
    }
    for (ext, lossless) in [("jpg", false), ("webp", false), ("avif", false), ("jxl", false), ("jxl", true), ("webp", true), ("png", true)] {
        let dst = dir.join(format!("w{lossless}.{ext}"));
        let o = Photo { format: ext.into(), lossless, ..Default::default() };
        let start = std::time::Instant::now();
        convert_photo(&src, &dst, &o, Some(Path::new("ffmpeg")), &no).unwrap();
        let took = start.elapsed();
        let back = decode_image(&dst, ext, 0).unwrap().img.to_rgba8();
        println!("write {ext} {lossless}: {} KB, off by {:.2}, {took:?}", std::fs::metadata(&dst).unwrap().len() / 1024, apart(&img, &back));
        assert!(apart(&img, &back) < 2.5, "{ext}");
    }
    std::fs::remove_dir_all(&dir).ok();
}
