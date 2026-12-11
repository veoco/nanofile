//! Perspective crop of one detection quad.
//!
//! A DB box is a rotated quadrilateral, not an axis-aligned rectangle. The
//! recogniser wants an upright line, so this module computes the homography that
//! maps a destination rectangle onto the quad and samples the source through it.
//! A tall, narrow quad (vertical text) is rotated a quarter turn first.

use super::det::Quad;
use super::resample::{resize_rgb, sample_rgb};

/// An RGB crop and its size.
#[derive(Clone)]
pub(crate) struct Crop {
    pub rgb: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// Warp `quad` out of the source image.
pub(crate) fn warp(rgb: &[u8], width: usize, height: usize, quad: Quad) -> Option<Crop> {
    if width == 0 || height == 0 {
        return None;
    }
    let upright = roll_vertical(quad);
    let crop_w = ((upright.points[1].x - upright.points[0].x).powi(2)
        + (upright.points[1].y - upright.points[0].y).powi(2))
    .sqrt()
    .round()
    .max(2.0) as usize;
    let crop_h = ((upright.points[3].x - upright.points[0].x).powi(2)
        + (upright.points[3].y - upright.points[0].y).powi(2))
    .sqrt()
    .round()
    .max(2.0) as usize;

    let destination = [
        [0.0f32, 0.0],
        [crop_w as f32, 0.0],
        [crop_w as f32, crop_h as f32],
        [0.0, crop_h as f32],
    ];
    let mut equations = Vec::with_capacity(8);
    for (index, [x, y]) in destination.iter().copied().enumerate() {
        let u = upright.points[index].x;
        let v = upright.points[index].y;
        equations.push(vec![x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u]);
        equations.push(vec![0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v]);
    }
    let homography = solve(equations);

    let mut out = vec![0u8; crop_w * crop_h * 3];
    for y in 0..crop_h {
        for x in 0..crop_w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let denominator = homography[6] * px + homography[7] * py + 1.0;
            if denominator.abs() < 1e-9 {
                continue;
            }
            let source_x = (homography[0] * px + homography[1] * py + homography[2]) / denominator;
            let source_y = (homography[3] * px + homography[4] * py + homography[5]) / denominator;
            let pixel = sample_rgb(rgb, width, height, source_x, source_y);
            let offset = (y * crop_w + x) * 3;
            out[offset] = pixel[0].round().clamp(0.0, 255.0) as u8;
            out[offset + 1] = pixel[1].round().clamp(0.0, 255.0) as u8;
            out[offset + 2] = pixel[2].round().clamp(0.0, 255.0) as u8;
        }
    }
    Some(Crop {
        rgb: out,
        width: crop_w,
        height: crop_h,
    })
}

/// Add vertical padding so a line clipped by the detector keeps its ascenders.
///
/// The fill colour is the average of the crop's border rows, which is the paper
/// colour for a scan and the background colour for a screenshot.
pub(crate) fn pad_vertical(crop: Crop, fraction: f32) -> Crop {
    let padding = ((crop.height as f32 * fraction).round() as usize).max(1);
    let width = crop.width;
    let height = crop.height + padding * 2;
    let mut rgb = vec![0u8; width * height * 3];
    let mut border = [0u64; 3];
    let mut count = 0u64;
    for x in 0..width {
        for y in [0, crop.height - 1] {
            let offset = (y * width + x) * 3;
            for channel in 0..3 {
                border[channel] += u64::from(crop.rgb[offset + channel]);
            }
            count += 1;
        }
    }
    let fill = border.map(|sum| (sum / count.max(1)) as u8);
    for y in 0..height {
        for x in 0..width {
            let offset = (y * width + x) * 3;
            let source = if y < padding || y >= padding + crop.height {
                fill
            } else {
                let source_offset = ((y - padding) * width + x) * 3;
                [
                    crop.rgb[source_offset],
                    crop.rgb[source_offset + 1],
                    crop.rgb[source_offset + 2],
                ]
            };
            rgb[offset] = source[0];
            rgb[offset + 1] = source[1];
            rgb[offset + 2] = source[2];
        }
    }
    Crop { rgb, width, height }
}

/// Resample a crop, keeping its line aspect but changing its pixel size.
pub(crate) fn resized(crop: &Crop, width: usize, height: usize) -> Crop {
    Crop {
        rgb: resize_rgb(&crop.rgb, crop.width, crop.height, width, height),
        width,
        height,
    }
}

/// Unsharp mask: the recogniser sometimes reads a blurry line better when its
/// edges are slightly enhanced, but the effect is not uniform, so callers only
/// use it as a retry variant.
pub(crate) fn sharpened(crop: &Crop) -> Crop {
    let mut rgb = crop.rgb.clone();
    for y in 0..crop.height {
        for x in 0..crop.width {
            let mut blurred = [0u32; 3];
            let mut weight = 0u32;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let sx = (x as i32 + dx).clamp(0, crop.width as i32 - 1) as usize;
                    let sy = (y as i32 + dy).clamp(0, crop.height as i32 - 1) as usize;
                    let offset = (sy * crop.width + sx) * 3;
                    for channel in 0..3 {
                        blurred[channel] += u32::from(crop.rgb[offset + channel]);
                    }
                    weight += 1;
                }
            }
            let offset = (y * crop.width + x) * 3;
            for channel in 0..3 {
                let original = i32::from(crop.rgb[offset + channel]);
                let low = (blurred[channel] / weight) as i32;
                let value = original + (original - low) / 2;
                rgb[offset + channel] = value.clamp(0, 255) as u8;
            }
        }
    }
    Crop {
        rgb,
        width: crop.width,
        height: crop.height,
    }
}

/// Reverse the crop's pixels for an upside-down text line.
pub(crate) fn flip_180(mut crop: Crop) -> Crop {
    let pixels = crop.rgb.len() / 3;
    for index in 0..pixels / 2 {
        let other = pixels - 1 - index;
        for channel in 0..3 {
            crop.rgb.swap(index * 3 + channel, other * 3 + channel);
        }
    }
    crop
}

fn roll_vertical(quad: Quad) -> Quad {
    let width = ((quad.points[1].x - quad.points[0].x).powi(2)
        + (quad.points[1].y - quad.points[0].y).powi(2))
    .sqrt();
    let height = ((quad.points[3].x - quad.points[0].x).powi(2)
        + (quad.points[3].y - quad.points[0].y).powi(2))
    .sqrt();
    if height > width * 1.5 {
        Quad {
            points: [
                quad.points[1],
                quad.points[2],
                quad.points[3],
                quad.points[0],
            ],
        }
    } else {
        quad
    }
}

/// Solve the 8x8 linear system. Degenerate rows leave their unknown at zero,
/// which produces a black crop rather than a panic.
// The pivot search compares two rows of the same matrix; indices are clearer than
// the iterator rewrite clippy suggests.
#[allow(clippy::needless_range_loop)]
fn solve(rows: Vec<Vec<f32>>) -> [f32; 8] {
    const SIZE: usize = 8;
    let mut matrix = rows;
    for column in 0..SIZE {
        let mut pivot = column;
        for row in column + 1..SIZE {
            if matrix[row][column].abs() > matrix[pivot][column].abs() {
                pivot = row;
            }
        }
        matrix.swap(column, pivot);
        let scale = matrix[column][column];
        if scale.abs() < 1e-12 {
            continue;
        }
        for index in column..=SIZE {
            matrix[column][index] /= scale;
        }
        for row in 0..SIZE {
            if row == column {
                continue;
            }
            let factor = matrix[row][column];
            for index in column..=SIZE {
                matrix[row][index] -= factor * matrix[column][index];
            }
        }
    }
    let mut homography = [0f32; 8];
    for (index, value) in homography.iter_mut().enumerate() {
        *value = matrix[index][SIZE];
    }
    homography
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::det::Point;

    /// A quad corner for the tests below.
    fn point(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    #[test]
    fn an_axis_aligned_quad_crops_the_same_pixels() {
        let width = 4;
        let height = 4;
        let mut rgb = vec![0u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let offset = (y * width + x) * 3;
                rgb[offset] = (x * 10) as u8;
                rgb[offset + 1] = (y * 10) as u8;
                rgb[offset + 2] = 7;
            }
        }
        let quad = Quad {
            points: [
                point(0.0, 0.0),
                point(4.0, 0.0),
                point(4.0, 4.0),
                point(0.0, 4.0),
            ],
        };
        let crop = warp(&rgb, width, height, quad).expect("crop");
        assert_eq!((crop.width, crop.height), (4, 4));
        let offset = (2 * crop.width + 2) * 3;
        // The destination centre samples between source pixels 2 and 3.
        assert!(
            (20..=30).contains(&crop.rgb[offset]),
            "{}",
            crop.rgb[offset]
        );
        assert!(
            (20..=30).contains(&crop.rgb[offset + 1]),
            "{}",
            crop.rgb[offset + 1]
        );
        assert_eq!(crop.rgb[offset + 2], 7);
    }

    #[test]
    fn a_rotated_quad_produces_a_positive_crop() {
        let width = 16;
        let height = 16;
        let rgb = vec![128u8; width * height * 3];
        let quad = Quad {
            points: [
                point(2.0, 1.0),
                point(12.0, 3.0),
                point(10.0, 11.0),
                point(0.0, 9.0),
            ],
        };
        let crop = warp(&rgb, width, height, quad).expect("crop");
        assert!(crop.width > 2 && crop.height > 2);
        assert_eq!(crop.rgb.len(), crop.width * crop.height * 3);
    }

    #[test]
    fn vertical_padding_keeps_the_line_and_fills_with_the_border() {
        let crop = Crop {
            rgb: vec![10; 2 * 2 * 3],
            width: 2,
            height: 2,
        };
        let padded = pad_vertical(crop, 0.5);
        assert_eq!((padded.width, padded.height), (2, 4));
        assert_eq!(&padded.rgb[..6], &[10; 6]);
        assert_eq!(&padded.rgb[18..], &[10; 6]);
    }

    #[test]
    fn a_resized_crop_keeps_its_shape() {
        let crop = Crop {
            rgb: vec![128; 4 * 2 * 3],
            width: 4,
            height: 2,
        };
        let resized = resized(&crop, 8, 4);
        assert_eq!((resized.width, resized.height), (8, 4));
        assert_eq!(resized.rgb.len(), 8 * 4 * 3);
    }

    #[test]
    fn sharpening_keeps_dimensions_and_clamps_pixels() {
        let crop = Crop {
            rgb: vec![0, 0, 0, 255, 255, 255, 0, 0, 0, 255, 255, 255]
                .into_iter()
                .flat_map(|value| [value; 3])
                .collect(),
            width: 2,
            height: 2,
        };
        let sharp = sharpened(&crop);
        assert_eq!((sharp.width, sharp.height), (2, 2));
        assert_eq!(sharp.rgb.len(), crop.rgb.len());
    }

    #[test]
    fn a_half_turn_reverses_every_pixel() {
        let crop = Crop {
            rgb: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            width: 2,
            height: 2,
        };
        let flipped = flip_180(crop);
        assert_eq!((flipped.width, flipped.height), (2, 2));
        assert_eq!(flipped.rgb, vec![10, 11, 12, 7, 8, 9, 4, 5, 6, 1, 2, 3]);
    }
}
