//! Manual OCR quality benchmark.
//!
//! Run it by hand (it is ignored and loads the models in-process):
//!
//! ```text
//! cargo test -p server --test ocr_quality -- --ignored --nocapture
//! ```
//!
//! The checked-in pages under `tests/fixtures/ocr/golden/` are rendered from
//! known text, so every case has a real transcript. Degraded variants (scaled,
//! JPEG, low contrast, rotated) are produced from those pages at run time.
//! `OCR_QUALITY_TEXT=1` prints each recognition, `OCR_QUALITY_CASE=<name>` runs
//! one case. The report is line-aligned: page CER alone hides reading-order
//! differences, which is why a match below 0.5 counts as a missed line.

use std::time::Instant;

use image::{DynamicImage, ImageEncoder};
use server::ocr::{self, OcrOptions, Recognizer};

struct Case {
    name: &'static str,
    tags: &'static str,
    image: DynamicImage,
    expected: &'static str,
}

#[test]
#[ignore = "manual OCR quality benchmark; loads the models in-process"]
fn ocr_quality_report() {
    let only = std::env::var("OCR_QUALITY_CASE").ok();
    let zh_clean = load(include_bytes!("fixtures/ocr/golden/zh-clean.png"));
    let zh_clean_text = include_str!("fixtures/ocr/golden/zh-clean.txt");
    let zh_long = load(include_bytes!("fixtures/ocr/golden/zh-long.png"));
    let zh_long_text = include_str!("fixtures/ocr/golden/zh-long.txt");
    let en_clean = load(include_bytes!("fixtures/ocr/golden/en-clean.png"));
    let en_clean_text = include_str!("fixtures/ocr/golden/en-clean.txt");
    let en_long = load(include_bytes!("fixtures/ocr/golden/en-long.png"));
    let en_long_text = include_str!("fixtures/ocr/golden/en-long.txt");

    let cases = vec![
        Case {
            name: "zh-clean",
            tags: "clean,zh",
            image: zh_clean.clone(),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-downscale-35",
            tags: "degraded,zh",
            image: downscale(&zh_clean, 0.35),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-jpeg-q15",
            tags: "degraded,zh",
            image: jpeg(&zh_clean, 15),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-blur",
            tags: "degraded,zh",
            image: blur(&zh_clean, 1.5),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-downscale-20",
            tags: "degraded,zh",
            image: downscale(&zh_clean, 0.2),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-scan",
            tags: "degraded,zh",
            image: scanify(&zh_clean),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-low-contrast",
            tags: "degraded,zh",
            image: low_contrast(&zh_clean),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-rotate-90",
            tags: "degraded,zh",
            image: DynamicImage::ImageRgb8(image::imageops::rotate90(&zh_clean.to_rgb8())),
            expected: zh_clean_text,
        },
        Case {
            name: "zh-long",
            tags: "long,zh",
            image: zh_long,
            expected: zh_long_text,
        },
        Case {
            name: "en-clean",
            tags: "clean,en",
            image: en_clean.clone(),
            expected: en_clean_text,
        },
        Case {
            name: "en-long",
            tags: "long,en",
            image: en_long,
            expected: en_long_text,
        },
        Case {
            name: "en-jpeg-q30",
            tags: "degraded,en",
            image: jpeg(&en_clean, 30),
            expected: en_clean_text,
        },
    ];

    let mut recognizer = Recognizer::new().expect("the models load");
    let options = OcrOptions::default();
    println!(
        "{:<18} {:<14} {:>7} {:>6} {:>7} {:>7} {:>6} {:>7}",
        "case", "tags", "kw", "lines", "lineCER", "pageCER", "chars", "ms"
    );
    for case in cases {
        if !wanted(&only, case.name) {
            continue;
        }
        let started = Instant::now();
        let text = recognizer
            .recognize(&case.image, options)
            .expect("recognition");
        report(
            case.name,
            case.tags,
            &text,
            case.expected,
            started.elapsed().as_millis(),
        );
    }

    // The PDF path goes through the same renderer the index uses.
    if wanted(&only, "pdf-scan") {
        let pdf = scan_pdf(&zh_clean);
        let started = Instant::now();
        let pages = ocr::pdf::recognize(pdf, &[1], options).expect("pdf recognition");
        report(
            "pdf-scan",
            "pdf,zh",
            &pages.join("\n"),
            zh_clean_text,
            started.elapsed().as_millis(),
        );
    }
}

fn load(bytes: &[u8]) -> DynamicImage {
    image::load_from_memory(bytes).expect("a golden page decodes")
}

fn wanted(only: &Option<String>, name: &str) -> bool {
    only.as_deref().is_none_or(|only| only == name)
}

fn report(name: &str, tags: &str, text: &str, expected: &str, elapsed_ms: u128) {
    let expected_lines: Vec<String> = expected
        .lines()
        .map(normalize)
        .filter(|line| !line.is_empty())
        .collect();
    let actual_lines: Vec<String> = text
        .lines()
        .map(normalize)
        .filter(|line| !line.is_empty())
        .collect();

    let mut used = vec![false; actual_lines.len()];
    let mut line_errors = 0.0f32;
    let mut matched = 0usize;
    for expected_line in &expected_lines {
        let mut best: Option<(usize, f32)> = None;
        for (index, actual_line) in actual_lines.iter().enumerate() {
            if used[index] {
                continue;
            }
            let distance = levenshtein(expected_line, actual_line);
            let ratio = 1.0 - distance as f32 / expected_line.chars().count().max(1) as f32;
            if best.is_none_or(|(_, score)| ratio > score) {
                best = Some((index, ratio));
            }
        }
        match best {
            Some((index, ratio)) if ratio >= 0.5 => {
                used[index] = true;
                matched += 1;
                line_errors += 1.0 - ratio;
            }
            _ => line_errors += 1.0,
        }
    }
    let line_cer = line_errors / expected_lines.len().max(1) as f32;
    let expected_page: String = expected_lines.concat();
    let actual_page: String = actual_lines.concat();
    let page_cer = levenshtein(&expected_page, &actual_page) as f32
        / expected_page.chars().count().max(1) as f32;
    let keyword_recall = keyword_recall(expected, &actual_page);

    println!(
        "{:<18} {:<14} {:>6.2} {:>3}/{:<3} {:>7.3} {:>7.3} {:>6} {:>7}",
        name,
        tags,
        keyword_recall,
        matched,
        expected_lines.len(),
        line_cer.min(1.0),
        page_cer.min(1.0),
        text.chars().count(),
        elapsed_ms
    );
    if std::env::var_os("OCR_QUALITY_TEXT").is_some() {
        println!("--- {name} ---\n{text}\n--- end ---");
    }
}

/// Fraction of the expected page's distinctive words or character n-grams that
/// appear in the recognized page. This is closer to the search use case than
/// character error rate alone.
fn keyword_recall(expected: &str, actual: &str) -> f32 {
    let mut tokens: Vec<String> = Vec::new();
    // Latin words and numbers. `expected` is the raw transcript so words are
    // still separated; `actual` is normalized and only checked for containment.
    for word in expected.split(|character: char| !character.is_alphanumeric()) {
        let word = word.to_lowercase();
        if word.len() >= 4 && !tokens.contains(&word) {
            tokens.push(word);
        }
    }
    // Chinese search still uses overlapping characters; three-character probes
    // catch a dropped or substituted character without needing a word list.
    let chars: Vec<char> = expected.chars().collect();
    for window in chars.windows(3) {
        if window.iter().all(|character| *character as u32 >= 0x4E00) {
            let token: String = window.iter().collect();
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
    }
    if tokens.is_empty() {
        return 1.0;
    }
    let found = tokens
        .iter()
        .take(80)
        .filter(|token| actual.contains(token.as_str()))
        .count();
    found as f32 / tokens.len().min(80) as f32
}

/// Keep letters and digits; drop whitespace and punctuation so CER measures the
/// words, not OCR's choice of spacing or punctuation width.
fn normalize(text: &str) -> String {
    text.chars()
        .filter_map(|character| {
            let character = match character as u32 {
                0xFF01..=0xFF5E => char::from_u32(character as u32 - 0xFEE0).unwrap_or(character),
                0x3000 => ' ',
                _ => character,
            };
            character
                .is_alphanumeric()
                .then_some(character.to_lowercase().next().unwrap_or(character))
        })
        .collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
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
    previous[b.len()]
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

fn scanify(image: &DynamicImage) -> DynamicImage {
    let blurred = image::imageops::blur(&image.to_rgb8(), 1.0);
    let mut noisy =
        image::RgbImage::from_raw(blurred.width(), blurred.height(), blurred.into_raw())
            .expect("the blurred buffer keeps its size");
    let mut state = 0x1234_5678u32;
    for pixel in noisy.pixels_mut() {
        for channel in &mut pixel.0 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 24) as i16 - 128) / 7;
            *channel = (i16::from(*channel) + noise).clamp(0, 255) as u8;
        }
    }
    jpeg(&DynamicImage::ImageRgb8(noisy), 25)
}

fn blur(image: &DynamicImage, sigma: f32) -> DynamicImage {
    DynamicImage::ImageRgb8(image::imageops::blur(&image.to_rgb8(), sigma))
}

fn low_contrast(image: &DynamicImage) -> DynamicImage {
    let mut rgb = image.to_rgb8();
    for pixel in rgb.pixels_mut() {
        for channel in &mut pixel.0 {
            let reduced = (i16::from(*channel) - 128) / 8 + 128;
            *channel = reduced.clamp(0, 255) as u8;
        }
    }
    DynamicImage::ImageRgb8(rgb)
}

/// One page with the clean Chinese scan placed on a letter page, like a 150 DPI
/// scan embedded in a PDF.
fn scan_pdf(image: &DynamicImage) -> Vec<u8> {
    let rgb = image.to_rgb8();
    let mut jpeg = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("encode jpeg");
    let content = b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec();
    let image = image_object(&jpeg, rgb.width(), rgb.height());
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

fn image_object(jpeg: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .into_bytes();
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\nendstream");
    out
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
