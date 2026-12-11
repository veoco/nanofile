//! Manual OCR quality benchmark.
//!
//! Run it by hand (it is ignored and loads the models in-process):
//!
//! ```text
//! cargo test -p server --test ocr_quality -- --ignored --nocapture
//! ```
//!
//! The cases are synthetic degradations of the checked-in sample page, so the
//! expected words are stable and no model output is stored. The report prints
//! keyword recall, similarity to the clean read, line/character counts and the
//! elapsed time per case; compare a pipeline change against the numbers before
//! it. `OCR_QUALITY_TEXT=1` also prints each case's text.

use std::time::Instant;

use image::{DynamicImage, ImageEncoder};
use server::ocr::{self, OcrOptions, Recognizer};

/// Words that appear in the sample page and survive a mild degradation.
const KEYWORDS: &[&str] = &[
    "Markov",
    "Entropy",
    "Decomposition",
    "cond-mat",
    "stat-mech",
];

#[test]
#[ignore = "manual OCR quality benchmark; loads the models in-process"]
fn ocr_quality_report() {
    let only = std::env::var("OCR_QUALITY_CASE").ok();
    let sample = image::load_from_memory(include_bytes!("fixtures/ocr/sample.png"))
        .expect("the sample decodes");
    let mut recognizer = Recognizer::new().expect("the models load");
    let options = OcrOptions::default();

    let started = Instant::now();
    let reference = recognizer
        .recognize(&sample, options)
        .expect("the clean page is read");
    let baseline_ms = started.elapsed().as_millis();

    println!(
        "{:<26} {:>8} {:>10} {:>7} {:>7} {:>8}",
        "case", "keywords", "similarity", "lines", "chars", "ms"
    );
    report("baseline", &reference, &reference, baseline_ms);

    let cases = vec![
        ("downscale-50", downscale(&sample, 0.5)),
        ("jpeg-q30", jpeg(&sample, 30)),
        ("rotate-90", rotate90(&sample)),
        ("low-contrast", low_contrast(&sample)),
        ("small-text-canvas", small_text_canvas(&sample)),
    ];
    for (name, image) in cases {
        if !wanted(&only, name) {
            continue;
        }
        let started = Instant::now();
        let text = recognizer.recognize(&image, options).expect("recognition");
        let elapsed = started.elapsed().as_millis();
        report(name, &text, &reference, elapsed);
    }

    // The PDF path is measured through the same renderer the index uses.
    if !wanted(&only, "pdf-scan") {
        return;
    }
    let pdf = scan_pdf(&sample);
    let started = Instant::now();
    let pages = ocr::pdf::recognize(pdf, &[1], options).expect("pdf recognition");
    let elapsed = started.elapsed().as_millis();
    let text = pages.join("\n");
    report("pdf-scan", &text, &reference, elapsed);
}

fn wanted(only: &Option<String>, name: &str) -> bool {
    only.as_deref().is_none_or(|only| only == name)
}

fn report(name: &str, text: &str, reference: &str, elapsed_ms: u128) {
    let found = KEYWORDS.iter().filter(|word| text.contains(**word)).count();
    let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
    println!(
        "{:<26} {:>4}/{:<3} {:>9.3} {:>7} {:>7} {:>8}",
        name,
        found,
        KEYWORDS.len(),
        similarity(reference, text),
        lines,
        text.chars().count(),
        elapsed_ms
    );
    if std::env::var_os("OCR_QUALITY_TEXT").is_some() {
        println!("--- {name} ---\n{text}\n--- end ---");
    }
}

/// Normalised Levenshtein similarity, 1.0 for identical text.
fn similarity(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    1.0 - previous[b.len()] as f64 / longest as f64
}

fn downscale(image: &DynamicImage, factor: f32) -> DynamicImage {
    let rgb = image.to_rgb8();
    let width = (rgb.width() as f32 * factor).round().max(1.0) as u32;
    let height = (rgb.height() as f32 * factor).round().max(1.0) as u32;
    DynamicImage::ImageRgb8(image::imageops::resize(
        &rgb,
        width,
        height,
        image::imageops::FilterType::Triangle,
    ))
}

fn jpeg(image: &DynamicImage, quality: u8) -> DynamicImage {
    let rgb = image.to_rgb8();
    let mut bytes = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("encode jpeg");
    image::load_from_memory(&bytes).expect("decode jpeg")
}

fn rotate90(image: &DynamicImage) -> DynamicImage {
    DynamicImage::ImageRgb8(image::imageops::rotate90(&image.to_rgb8()))
}

fn low_contrast(image: &DynamicImage) -> DynamicImage {
    let mut rgb = image.to_rgb8();
    for pixel in rgb.pixels_mut() {
        for channel in &mut pixel.0 {
            let reduced = (i16::from(*channel) - 128) / 3 + 128;
            *channel = reduced.clamp(0, 255) as u8;
        }
    }
    DynamicImage::ImageRgb8(rgb)
}

/// The sample page on a white canvas three times its size: the text is still
/// full resolution, but it occupies a small part of a large picture. A
/// single-pass detector sees the text at one third the scale a tiled detector
/// gets.
fn small_text_canvas(image: &DynamicImage) -> DynamicImage {
    let rgb = image.to_rgb8();
    let mut canvas = image::RgbImage::from_pixel(
        rgb.width() * 3,
        rgb.height() * 3,
        image::Rgb([255, 255, 255]),
    );
    image::imageops::overlay(&mut canvas, &rgb, 0, 0);
    DynamicImage::ImageRgb8(canvas)
}

/// A one-page PDF with a 2550x3300 image on a letter-size page, i.e. what a
/// 300 DPI scan looks like to the renderer.
fn scan_pdf(image: &DynamicImage) -> Vec<u8> {
    let rgb = image.to_rgb8();
    let scanned = image::imageops::resize(&rgb, 2550, 3300, image::imageops::FilterType::Lanczos3);
    let mut jpeg = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88);
    encoder
        .write_image(
            scanned.as_raw(),
            scanned.width(),
            scanned.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("encode jpeg");
    pdf_with_image(&jpeg, 2550, 3300)
}

fn pdf_with_image(jpeg: &[u8], width: u32, height: u32) -> Vec<u8> {
    let content = b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec();
    let mut image = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .into_bytes();
    image.extend_from_slice(jpeg);
    image.extend_from_slice(b"\nendstream");
    let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    stream.extend_from_slice(&content);
    stream.extend_from_slice(b"\nendstream");
    objects(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        stream,
        image,
    ])
}

fn objects(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
