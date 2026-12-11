//! Contrast normalisation for OCR inputs.
//!
//! The detector and recogniser were trained on ordinary photographs and scans.
//! A low-contrast scan (faded print, a phone photo with flat lighting) keeps the
//! same glyph shapes but leaves the network very little signal, and both models
//! lose lines. This module measures the luminance range and stretches only the
//! pictures that fall below a conservative threshold; a normal page is returned
//! unchanged, so the common path pays one histogram pass and nothing else.
//!
//! It deliberately stops at a percentile stretch: binarisation and sharpening
//! change the glyph texture the models were trained on and measured worse in the
//! quality benchmark.

use image::{Rgb, RgbImage, imageops};

/// Percentile below which a picture is treated as low contrast.
///
/// A normal scan spans almost the whole range (white paper to black ink); the
/// generated low-contrast pages in the benchmark span about 75. The midpoint
/// leaves room for a faded but usable scan without touching a normal one.
const LOW_CONTRAST_SPAN: u8 = 120;

/// Longest edge below which a picture is enlarged before detection.
///
/// A tiny image is already below the detector's input size, so the detector sees
/// it at its native few hundred pixels and a 5 px glyph may not survive the
/// network's stride. Enlarging it gives the detector the same glyph at a usable
/// scale; interpolation adds no information, but it keeps the features above the
/// downsampling floor.
const UPSCALE_EDGE: u32 = 800;

/// Stretch the luminance range of a low-contrast picture.
///
/// The mapping is linear and keeps hue: every channel is moved by the same
/// luminance-derived offset, so coloured ink does not shift. Returns the input
/// unchanged when its range is already wide enough.
pub(crate) fn normalize(image: RgbImage, max_side: u32) -> RgbImage {
    let image = normalize_contrast(image);
    upscale_small(image, max_side)
}

/// Enlarge a picture whose long edge is below [`UPSCALE_EDGE`].
fn upscale_small(image: RgbImage, max_side: u32) -> RgbImage {
    let (width, height) = image.dimensions();
    let edge = width.max(height);
    if edge == 0 || edge >= UPSCALE_EDGE {
        return image;
    }
    let target = max_side.clamp(320, 1600) as f32;
    let factor = (target / edge as f32).clamp(1.0, 3.0);
    let resized_width = (width as f32 * factor).round().max(1.0) as u32;
    let resized_height = (height as f32 * factor).round().max(1.0) as u32;
    imageops::resize(
        &image,
        resized_width,
        resized_height,
        imageops::FilterType::Lanczos3,
    )
}

pub(crate) fn normalize_contrast(image: RgbImage) -> RgbImage {
    let (low, high) = percentiles(&image);
    if high.saturating_sub(low) >= LOW_CONTRAST_SPAN || high <= low {
        return image;
    }
    let scale = 255.0 / f32::from(high - low);
    let mut out = image;
    for pixel in out.pixels_mut() {
        let luma = luminance(*pixel);
        let target = ((luma - f32::from(low)) * scale).clamp(0.0, 255.0);
        let offset = (target - luma).round() as i16;
        *pixel = Rgb([
            shift(pixel[0], offset),
            shift(pixel[1], offset),
            shift(pixel[2], offset),
        ]);
    }
    out
}

/// The 2nd and 98th percentile luminance.
fn percentiles(image: &RgbImage) -> (u8, u8) {
    let mut histogram = [0u32; 256];
    for pixel in image.pixels() {
        histogram[luminance(*pixel).round().clamp(0.0, 255.0) as usize] += 1;
    }
    let total: u32 = histogram.iter().sum();
    if total == 0 {
        return (0, 255);
    }
    let target_low = total / 50;
    let target_high = total * 49 / 50;
    let mut running = 0u32;
    let mut low = 0usize;
    let mut high = 255usize;
    for (value, count) in histogram.iter().enumerate() {
        running += count;
        if running >= target_low {
            low = value;
            break;
        }
    }
    running = 0;
    for (value, count) in histogram.iter().enumerate() {
        running += count;
        if running >= target_high {
            high = value;
            break;
        }
    }
    (low as u8, high as u8)
}

fn luminance(pixel: Rgb<u8>) -> f32 {
    (f32::from(pixel[0]) * 0.299 + f32::from(pixel[1]) * 0.587 + f32::from(pixel[2]) * 0.114)
        .clamp(0.0, 255.0)
}

fn shift(value: u8, offset: i16) -> u8 {
    (i16::from(value) + offset).clamp(0, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: u8, background: u8) -> RgbImage {
        let mut image = RgbImage::from_pixel(64, 32, Rgb([background; 3]));
        for y in 8..24 {
            for x in 8..56 {
                image.put_pixel(x, y, Rgb([text; 3]));
            }
        }
        image
    }

    #[test]
    fn a_small_picture_is_enlarged_to_the_detection_scale() {
        let image = RgbImage::from_pixel(200, 300, Rgb([255; 3]));
        let out = normalize(image, 960);
        assert_eq!(out.dimensions(), (600, 900));
    }

    #[test]
    fn a_normal_size_picture_is_not_enlarged() {
        let image = RgbImage::from_pixel(1000, 1400, Rgb([255; 3]));
        assert_eq!(normalize(image, 960).dimensions(), (1000, 1400));
    }

    #[test]
    fn a_low_contrast_page_is_stretched() {
        let image = page(96, 170);
        let (low, high) = percentiles(&image);
        assert!(high - low < LOW_CONTRAST_SPAN, "{low}..{high}");
        let out = normalize_contrast(image);
        let (low, high) = percentiles(&out);
        assert!(high - low >= LOW_CONTRAST_SPAN, "{low}..{high}");
    }

    #[test]
    fn a_normal_page_is_untouched() {
        let image = page(20, 245);
        let before = image.clone();
        let out = normalize_contrast(image);
        assert_eq!(out, before);
    }

    #[test]
    fn a_blank_page_is_untouched() {
        let image = RgbImage::from_pixel(16, 16, Rgb([255; 3]));
        assert_eq!(normalize_contrast(image.clone()), image);
    }
}
