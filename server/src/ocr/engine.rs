//! The OCR pipeline for one image.
//!
//! Every graph runs on the fixed-model runtime. The four models stay loaded for
//! the lifetime of the engine; the detection and recognition shapes only affect
//! tensor sizes, not the loaded model, so there is no per-shape setup.

use image::DynamicImage;

use inference;

use super::crop::{self, Crop};
use super::det::{self, Geometry, Postprocess, TextBox};
use super::keys;
use super::layout;
use super::line_orientation;
use super::orientation;
use super::rec;

/// Default recognition confidence a line must reach to be indexed.
pub const DEFAULT_MIN_SCORE: f32 = 0.55;
/// Default longest edge of the detection input.
pub const DEFAULT_MAX_SIDE: u32 = 960;
/// Most input bytes the OCR worker accepts: one image, or one PDF whose scan
/// pages are rendered. The parent reads at most this much.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Most pixels an OCR input may decode to. The 32 MiB *file* cap says nothing
/// about decoded size: an 8192x8192 16-bit image is under a megabyte compressed
/// and over 500 MB decoded, and the recogniser then makes an RGB copy and an
/// uprighted copy of it inside a 1 GiB sandbox. This is a property of the image,
/// so an over-budget one is "no text", not a retryable environment failure.
pub const MAX_DECODED_PIXELS: u64 = 40_000_000;

/// Whether decoding this image would exceed [`MAX_DECODED_PIXELS`].
pub fn pixel_budget_exceeded(image: &DynamicImage) -> bool {
    u64::from(image.width()).saturating_mul(u64::from(image.height())) > MAX_DECODED_PIXELS
}

/// Shrink an over-budget picture to the decode budget instead of refusing it.
///
/// A very large scan still contains searchable text; the old behaviour treated it
/// as "no text" and never retried. The resize keeps the aspect ratio and uses a
/// good filter, so large print survives.
pub fn fit_to_budget(image: DynamicImage) -> DynamicImage {
    let Some((width, height)) = budget_dimensions(image.width(), image.height()) else {
        return image;
    };
    image.resize_exact(width, height, image::imageops::FilterType::Lanczos3)
}

/// The size an over-budget picture is shrunk to, or `None` when it already fits.
fn budget_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels <= MAX_DECODED_PIXELS || width == 0 || height == 0 {
        return None;
    }
    let scale = (MAX_DECODED_PIXELS as f64 / pixels as f64).sqrt();
    Some((
        ((f64::from(width) * scale).floor() as u32).max(1),
        ((f64::from(height) * scale).floor() as u32).max(1),
    ))
}

/// Most text lines recognised per image.
const MAX_LINES: usize = 300;
/// Longest edge the detector processes in one pass before the picture is tiled.
///
/// The same bound the face detector uses: above it, downscaling the whole picture
/// to the detection input would shrink small print below what DB can see, while a
/// tile keeps it at roughly the input resolution.
const DETECTION_SINGLE_PASS_MAX_EDGE: usize = 1600;
/// Picture edge above which tiling is worth the extra detection passes.
///
/// A page rendered at 200 DPI is about 2200 px on its long edge; a single pass
/// there still sees the same text scale the old 960 px render did, and tiling it
/// would cut long lines for no detection gain. Screenshots and big photos are the
/// pictures that actually lose small text to the single-pass downscale.
const DETECTION_TILE_MIN_EDGE: usize = 2400;
/// Most tiles per axis when a large picture is split.
const MAX_DETECTION_TILES: usize = 3;
/// Overlap between neighbouring tiles, as a fraction of a tile's size.
///
/// Two boxes cut by a horizontal boundary overlap by twice this fraction, so
/// [`stitch_tiles`] can put the two halves back together.
const DETECTION_TILE_OVERLAP: f32 = 0.2;
/// Page-orientation confidence below which the other quarter turns are tried.
///
/// The four-class classifier is very accurate on text pages but can be unsure on
/// a sparse page (a cover, a single line, a picture); when it is, the rotation
/// with the most detected text wins instead.
const ORIENTATION_MIN_SCORE: f32 = 0.9;
/// Line-orientation confidence below which both directions are recognised.
const LINE_ORIENTATION_MIN_SCORE: f32 = 0.8;
/// Recognition confidence below which a line is retried with padded, resized or
/// sharpened crops.
const TTA_SCORE: f32 = 0.85;
/// Most extra recognition passes one page may spend on retries.
///
/// The retries are cheap per line but a page of faded print could otherwise
/// double or triple its cost and push a long PDF into the 150-second soft
/// deadline; the cap keeps the page bounded and lets a very bad page stop early.
const MAX_TTA_RETRIES_PER_PAGE: usize = 64;
/// Sparse page size below which the line directions are used to double-check the
/// page orientation.
///
/// The four-class page classifier can be confidently wrong on a page with only
/// a few lines: the text is then read line by line, every line is turned upright,
/// and the page comes back with its lines in reverse order. When there are only a
/// few boxes, checking their direction is cheap and catches that case.
const SPARSE_PAGE_MAX_BOXES: usize = 24;
/// Most text stored in the index, shared with the document extractor.
const MAX_TEXT_BYTES: usize = crate::indexer::extract::MAX_INDEXED_CONTENT_BYTES;

/// One detection result plus the tile that produced it.
///
/// The tile index and bounds are what let [`stitch_tiles`] tell a line cut by a
/// boundary from two different lines that merely share a row.
struct TileBox {
    text_box: TextBox,
    tile: (usize, usize),
    bounds: (usize, usize, usize, usize),
}

/// Where the bytes of an image can be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The `image` crate decodes it, in the OCR child.
    InProcess,
    /// The `image` crate cannot; the media helper decodes a still first.
    Media,
}

/// Detection/recognition knobs from `[ocr]`.
#[derive(Clone, Copy, Debug)]
pub struct OcrOptions {
    pub min_score: f32,
    pub max_side: u32,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            min_score: DEFAULT_MIN_SCORE,
            max_side: DEFAULT_MAX_SIDE,
        }
    }
}

impl OcrOptions {
    /// Clamp values an operator may have written directly into the config file.
    pub fn normalized(self) -> Self {
        Self {
            min_score: self.min_score.clamp(0.0, 1.0),
            max_side: self.max_side.clamp(320, 1600),
        }
    }
}

/// Whether this path names an image OCR can read, and how.
pub fn source_for(filename: &str) -> Option<Source> {
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    if crate::thumbnail_util::is_supported_image_ext(&extension) {
        Some(Source::InProcess)
    } else if crate::thumbnail_util::is_ffmpeg_image_ext(&extension) {
        Some(Source::Media)
    } else {
        None
    }
}

/// Whether the path names an image OCR can read.
pub fn is_image(path: &str) -> bool {
    source_for(path).is_some()
}

struct Engine {
    detection: inference::Model,
    recognition: inference::Model,
    orientation: inference::Model,
    line_orientation: inference::Model,
    outputs: Vec<inference::Tensor>,
}

impl Engine {
    fn new() -> Result<Self, String> {
        Ok(Self {
            detection: inference::Model::load(inference::ModelKind::OcrDet)?,
            recognition: inference::Model::load(inference::ModelKind::OcrRec)?,
            orientation: inference::Model::load(inference::ModelKind::DocOri)?,
            line_orientation: inference::Model::load(inference::ModelKind::TextlineOri)?,
            outputs: Vec::new(),
        })
    }

    fn classify_orientation(
        &mut self,
        tensor: &[f32],
    ) -> Result<(orientation::Rotation, f32), String> {
        self.orientation.run(
            &[1, 3, orientation::SIZE, orientation::SIZE],
            tensor,
            &mut self.outputs,
        )?;
        if self.outputs.len() != 1 {
            return Err(format!(
                "the OCR orientation graph returned {} outputs, expected 1",
                self.outputs.len()
            ));
        }
        let shape = inference::shape(&self.outputs[0])?;
        if shape != vec![1, orientation::CLASSES] {
            return Err(format!(
                "the OCR orientation output has shape {shape:?}, expected [1, {}]",
                orientation::CLASSES
            ));
        }
        let probabilities = inference::values(&self.outputs[0])?;
        orientation::decode(probabilities)
            .ok_or_else(|| "the OCR orientation graph returned four unreadable scores".to_string())
    }

    fn classify_line_orientation(
        &mut self,
        tensor: &[f32],
    ) -> Result<(line_orientation::Turn, f32), String> {
        self.line_orientation.run(
            &[1, 3, line_orientation::HEIGHT, line_orientation::WIDTH],
            tensor,
            &mut self.outputs,
        )?;
        if self.outputs.len() != 1 {
            return Err(format!(
                "the OCR line orientation graph returned {} outputs, expected 1",
                self.outputs.len()
            ));
        }
        let shape = inference::shape(&self.outputs[0])?;
        if shape != vec![1, line_orientation::CLASSES] {
            return Err(format!(
                "the OCR line orientation output has shape {shape:?}, expected [1, {}]",
                line_orientation::CLASSES
            ));
        }
        let probabilities = inference::values(&self.outputs[0])?;
        line_orientation::decode(probabilities).ok_or_else(|| {
            "the OCR line orientation graph returned two unreadable scores".to_string()
        })
    }

    fn detect(&mut self, tensor: &[f32], geometry: Geometry) -> Result<Vec<TextBox>, String> {
        self.detection.run(
            &[1, 3, geometry.height, geometry.width],
            tensor,
            &mut self.outputs,
        )?;
        if self.outputs.len() != 1 {
            return Err(format!(
                "the OCR detection graph returned {} outputs, expected 1",
                self.outputs.len()
            ));
        }
        let shape = inference::shape(&self.outputs[0])?;
        if shape != vec![1, 1, geometry.height, geometry.width] {
            return Err(format!(
                "the OCR detection output has shape {shape:?}, expected [1, 1, {}, {}]",
                geometry.height, geometry.width
            ));
        }
        let probability = inference::values(&self.outputs[0])?;
        Ok(det::postprocess(
            probability,
            geometry.width,
            geometry.height,
            geometry,
            Postprocess::default(),
        ))
    }

    /// Detect text boxes, splitting a large picture into overlapping tiles first.
    ///
    /// The single pass path is unchanged; the tiled path keeps small print at
    /// roughly the detection input's scale instead of shrinking the whole picture.
    /// Boxes are returned in full-image coordinates, boundary halves joined.
    fn detect_boxes(
        &mut self,
        rgb: &[u8],
        width: usize,
        height: usize,
        max_side: u32,
    ) -> Result<Vec<TextBox>, String> {
        let edge = width.max(height);
        let grid = if edge <= DETECTION_TILE_MIN_EDGE {
            1
        } else {
            edge.div_ceil(DETECTION_SINGLE_PASS_MAX_EDGE)
                .clamp(1, MAX_DETECTION_TILES)
        };
        if grid == 1 {
            let geometry = Geometry::new(width, height, max_side);
            let tensor = det::tensor(rgb, width, height, geometry);
            return self.detect(&tensor, geometry);
        }

        let base_w = width.div_ceil(grid);
        let base_h = height.div_ceil(grid);
        let overlap_w = (base_w as f32 * DETECTION_TILE_OVERLAP).round() as usize;
        let overlap_h = (base_h as f32 * DETECTION_TILE_OVERLAP).round() as usize;
        let mut boxes = Vec::new();
        for gy in 0..grid {
            for gx in 0..grid {
                let x0 = gx.saturating_mul(base_w).saturating_sub(overlap_w);
                let y0 = gy.saturating_mul(base_h).saturating_sub(overlap_h);
                let x1 = ((gx + 1).saturating_mul(base_w) + overlap_w).min(width);
                let y1 = ((gy + 1).saturating_mul(base_h) + overlap_h).min(height);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let tile = crop_rgb(rgb, width, height, x0, y0, x1, y1);
                let (tile_width, tile_height) = (x1 - x0, y1 - y0);
                let geometry = Geometry::new(tile_width, tile_height, max_side);
                let tensor = det::tensor(&tile, tile_width, tile_height, geometry);
                for mut text_box in self.detect(&tensor, geometry)? {
                    translate_quad(&mut text_box.quad, x0 as f32, y0 as f32);
                    boxes.push(TileBox {
                        text_box,
                        tile: (gx, gy),
                        bounds: (x0, y0, x1, y1),
                    });
                }
            }
        }
        Ok(stitch_tiles(boxes))
    }

    /// Pick the quarter turn that puts the most text upright.
    ///
    /// Detection runs on a small probe rather than the full raster: the four
    /// rotations only need to rank each other, and the winning turn is then
    /// applied to the full picture once. `classifier` wins a tie.
    fn best_rotation(
        &mut self,
        rgb: &image::RgbImage,
        max_side: u32,
        classifier: orientation::Rotation,
    ) -> Result<Option<orientation::Rotation>, String> {
        let (width, height) = rgb.dimensions();
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let mut probe = rgb.clone();
        let edge = width.max(height);
        if edge > max_side {
            let geometry = Geometry::new(width as usize, height as usize, max_side);
            probe = image::imageops::resize(
                &probe,
                geometry.width as u32,
                geometry.height as u32,
                image::imageops::FilterType::Triangle,
            );
        }
        let mut best: Option<(orientation::Rotation, f32)> = None;
        for rotation in [
            orientation::Rotation::Upright,
            orientation::Rotation::Ccw90,
            orientation::Rotation::Ccw180,
            orientation::Rotation::Ccw270,
        ] {
            let turned = rotation.upright(probe.clone());
            let (probe_width, probe_height) = turned.dimensions();
            let geometry = Geometry::new(probe_width as usize, probe_height as usize, max_side);
            let tensor = det::tensor(
                turned.as_raw(),
                probe_width as usize,
                probe_height as usize,
                geometry,
            );
            let boxes = self.detect(&tensor, geometry)?;
            let score: f32 = boxes.iter().map(|text_box| text_box.score).sum();
            let better = match best {
                None => true,
                Some((current, current_score)) => {
                    score > current_score
                        || (score == current_score
                            && rotation == classifier
                            && current != classifier)
                }
            };
            if better {
                best = Some((rotation, score));
            }
        }
        Ok(best
            .filter(|(_, score)| *score > 0.0)
            .map(|(rotation, _)| rotation))
    }

    /// Whether most sampled text lines are upside down.
    ///
    /// Only used for sparse pages, where the page classifier has little to look
    /// at. Square-ish boxes are skipped: the line classifier is unreliable there
    /// and a page of short labels is exactly where the page classifier is needed.
    fn page_looks_upside_down(
        &mut self,
        rgb: &[u8],
        width: usize,
        height: usize,
        boxes: &[TextBox],
    ) -> Result<bool, String> {
        let mut sampled = 0usize;
        let mut upside_down = 0usize;
        for text_box in boxes {
            if sampled >= 8 {
                break;
            }
            let (x0, _, x1, _) = quad_bounds(text_box.quad);
            let (_, y0, _, y1) = quad_bounds(text_box.quad);
            if x1 - x0 < 2.0 * (y1 - y0).max(1.0) {
                continue;
            }
            let Some(crop) = crop::warp(rgb, width, height, text_box.quad) else {
                continue;
            };
            let tensor = line_orientation::tensor(crop.rgb.as_slice(), crop.width, crop.height);
            let (turn, _score) = self.classify_line_orientation(&tensor)?;
            sampled += 1;
            if turn == line_orientation::Turn::UpsideDown {
                upside_down += 1;
            }
        }
        Ok(sampled >= 2 && upside_down * 2 > sampled)
    }

    fn recognize_raw(&mut self, crop: &Crop) -> Result<Option<rec::Decoded>, String> {
        let bucket = rec::bucket_for(rec::target_width(crop));
        let tensor = rec::tensor(crop, bucket);
        self.recognition
            .run(&[1, 3, rec::HEIGHT, bucket], &tensor, &mut self.outputs)?;
        if self.outputs.len() != 1 {
            return Err(format!(
                "the OCR recognition graph returned {} outputs, expected 1",
                self.outputs.len()
            ));
        }
        let shape = inference::shape(&self.outputs[0])?;
        if shape.len() != 3 || shape[0] != 1 || shape[2] != keys::CLASSES {
            return Err(format!(
                "the OCR recognition output has shape {shape:?}, expected [1, T, {}]",
                keys::CLASSES
            ));
        }
        let logits = inference::values(&self.outputs[0])?;
        Ok(rec::decode(logits, shape[1], shape[2], 0.0))
    }

    fn recognize(&mut self, crop: &Crop, min_score: f32) -> Result<Option<rec::Decoded>, String> {
        Ok(self
            .recognize_raw(crop)?
            .filter(|decoded| decoded.score >= min_score))
    }

    /// Recognise one line, retrying a low-confidence result on a few crops.
    ///
    /// The retries are deliberately cheap: only lines below [`TTA_SCORE`] pay for
    /// them, and the variants change the crop presentation rather than the model.
    /// The highest-scoring reading wins, then the configured threshold is applied.
    fn recognize_line(
        &mut self,
        crop: &Crop,
        min_score: f32,
        retry_budget: &mut usize,
    ) -> Result<Option<rec::Decoded>, String> {
        let Some(mut best) = self.recognize_raw(crop)? else {
            return Ok(None);
        };
        if best.score >= TTA_SCORE {
            return Ok((best.score >= min_score).then_some(best));
        }
        let variants = [
            crop::pad_vertical(crop.clone(), 0.15),
            crop::resized(crop, crop.width * 11 / 10, crop.height),
            crop::sharpened(crop),
        ];
        for variant in variants {
            if *retry_budget == 0 {
                break;
            }
            *retry_budget -= 1;
            if let Some(candidate) = self.recognize_raw(&variant)?
                && candidate.score > best.score
            {
                best = candidate;
            }
        }
        Ok((best.score >= min_score).then_some(best))
    }
}

/// The loaded models, reusable across images.
///
/// A multi-page PDF must create this once and call [`Self::recognize`] per page:
/// `Engine::new` loads four models and copies their weights, which dominates the
/// cost of a small page. The image path can keep using [`recognize`] below.
pub struct Recognizer {
    engine: Engine,
}

impl Recognizer {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            engine: Engine::new()?,
        })
    }

    /// Run OCR over a decoded image and return the text the index stores.
    ///
    /// An image with no text is an empty string, not an error: the caller records
    /// that as "OCR ran and found nothing".
    pub fn recognize(
        &mut self,
        image: &DynamicImage,
        options: OcrOptions,
    ) -> Result<String, String> {
        if pixel_budget_exceeded(image) {
            return Err(format!(
                "image is {}x{} pixels, over the OCR decode budget",
                image.width(),
                image.height()
            ));
        }
        let rgb = super::preprocess::normalize(image.to_rgb8(), options.max_side);
        let width = rgb.width() as usize;
        let height = rgb.height() as usize;
        if width == 0 || height == 0 {
            return Ok(String::new());
        }
        let options = options.normalized();

        let orientation_tensor = orientation::tensor(rgb.as_raw(), width, height);
        let (classifier_rotation, orientation_score) =
            self.engine.classify_orientation(&orientation_tensor)?;
        let chosen = if orientation_score < ORIENTATION_MIN_SCORE {
            self.engine
                .best_rotation(&rgb, options.max_side, classifier_rotation)?
                .unwrap_or(classifier_rotation)
        } else {
            classifier_rotation
        };
        let mut rgb = chosen.upright(rgb);
        let mut width = rgb.width() as usize;
        let mut height = rgb.height() as usize;
        let mut boxes = self
            .engine
            .detect_boxes(rgb.as_raw(), width, height, options.max_side)?;
        if boxes.is_empty()
            && orientation_score >= ORIENTATION_MIN_SCORE
            && let Some(retry) = self.engine.best_rotation(&rgb, options.max_side, chosen)?
            && retry != chosen
        {
            rgb = retry.upright(rgb);
            width = rgb.width() as usize;
            height = rgb.height() as usize;
            boxes = self
                .engine
                .detect_boxes(rgb.as_raw(), width, height, options.max_side)?;
        }

        if boxes.len() <= SPARSE_PAGE_MAX_BOXES
            && self
                .engine
                .page_looks_upside_down(rgb.as_raw(), width, height, &boxes)?
        {
            rgb = orientation::Rotation::Ccw180.upright(rgb);
            width = rgb.width() as usize;
            height = rgb.height() as usize;
            boxes = self
                .engine
                .detect_boxes(rgb.as_raw(), width, height, options.max_side)?;
        }

        let mut lines = Vec::new();
        let mut retry_budget = MAX_TTA_RETRIES_PER_PAGE;
        for text_box in boxes.into_iter().take(MAX_LINES) {
            let Some(crop) = crop::warp(rgb.as_raw(), width, height, text_box.quad) else {
                continue;
            };
            let tensor = line_orientation::tensor(crop.rgb.as_slice(), crop.width, crop.height);
            let (turn, turn_score) = self.engine.classify_line_orientation(&tensor)?;
            let crop = turn.upright(crop);
            let mut decoded =
                self.engine
                    .recognize_line(&crop, options.min_score, &mut retry_budget)?;
            if turn_score < LINE_ORIENTATION_MIN_SCORE {
                let flipped = crop::flip_180(crop);
                if let Some(candidate) =
                    self.engine
                        .recognize_line(&flipped, options.min_score, &mut retry_budget)?
                    && decoded
                        .as_ref()
                        .is_none_or(|current| candidate.score > current.score)
                {
                    decoded = Some(candidate);
                }
            }
            if let Some(decoded) = decoded {
                lines.push(layout::Line {
                    text: layout::clean_line(&decoded.text),
                    quad: text_box.quad,
                });
            }
        }

        let mut text = layout::join(lines);
        if text.len() > MAX_TEXT_BYTES {
            let cut = floor_char_boundary(&text, MAX_TEXT_BYTES);
            text.truncate(cut);
        }
        Ok(text)
    }
}

/// Run OCR over one decoded image with a fresh [`Recognizer`].
///
/// Use [`Recognizer`] directly when several images are read in one request (a
/// scanned PDF), so the models are loaded once.
pub fn recognize(image: &DynamicImage, options: OcrOptions) -> Result<String, String> {
    Recognizer::new()?.recognize(image, options)
}

/// Load all four graphs and run one blank page and line orientation
/// classification, detection and recognition.
///
/// This is the startup probe of the OCR profile: it proves the confined child
/// can prepare and run every model it needs, without depending on a fixture.
pub fn probe() -> Result<usize, String> {
    let mut engine = Engine::new()?;
    let orientation = vec![0f32; 3 * orientation::SIZE * orientation::SIZE];
    engine.classify_orientation(&orientation)?;
    let line_orientation = vec![0f32; 3 * line_orientation::HEIGHT * line_orientation::WIDTH];
    engine.classify_line_orientation(&line_orientation)?;
    let geometry = Geometry {
        width: 64,
        height: 64,
        ratio_w: 1.0,
        ratio_h: 1.0,
    };
    let detection = vec![0f32; 3 * 64 * 64];
    if !engine.detect(&detection, geometry)?.is_empty() {
        return Err("the detector found text on a blank probe".to_string());
    }
    let crop = Crop {
        rgb: vec![0u8; 160 * 48 * 3],
        width: 160,
        height: 48,
    };
    if engine.recognize(&crop, 0.0)?.is_some() {
        return Err("the recognizer read a blank probe".to_string());
    }
    Ok(0)
}

/// Copy a sub-rectangle of an RGB buffer.
fn crop_rgb(
    rgb: &[u8],
    width: usize,
    height: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> Vec<u8> {
    let stride = (x1 - x0) * 3;
    let mut out = Vec::with_capacity(stride * (y1 - y0));
    for y in y0..y1 {
        let start = (y * width + x0) * 3;
        out.extend_from_slice(&rgb[start..start + stride]);
    }
    let _ = height;
    out
}

fn translate_quad(quad: &mut det::Quad, x: f32, y: f32) {
    for point in &mut quad.points {
        point.x += x;
        point.y += y;
    }
}

/// Bounds of a quad, used only for joining and deduplicating tile boxes.
fn quad_bounds(quad: det::Quad) -> (f32, f32, f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in quad.points {
        min_x = min_x.min(point.x);
        max_x = max_x.max(point.x);
        min_y = min_y.min(point.y);
        max_y = max_y.max(point.y);
    }
    (min_x, min_y, max_x, max_y)
}

/// Union of two axis-aligned boxes as a quad, top-left first.
fn union_quad(a: det::Quad, b: det::Quad) -> det::Quad {
    let (ax0, ay0, ax1, ay1) = quad_bounds(a);
    let (bx0, by0, bx1, by1) = quad_bounds(b);
    let (x0, y0, x1, y1) = (ax0.min(bx0), ay0.min(by0), ax1.max(bx1), ay1.max(by1));
    det::Quad {
        points: [
            det::Point { x: x0, y: y0 },
            det::Point { x: x1, y: y0 },
            det::Point { x: x1, y: y1 },
            det::Point { x: x0, y: y1 },
        ],
    }
}

/// Join boxes that a tile boundary cut in half, then drop overlap duplicates.
///
/// A text line crossing a horizontal tile boundary is detected as a left half in
/// one tile and a right half in the neighbour; their overlap makes the union the
/// whole line. Lines wholly inside the overlap are duplicates, not halves, and
/// the IoU pass keeps one of them.
fn stitch_tiles(mut boxes: Vec<TileBox>) -> Vec<TextBox> {
    let mut changed = true;
    while changed {
        changed = false;
        'outer: for left in 0..boxes.len() {
            for right in 0..boxes.len() {
                if left == right {
                    continue;
                }
                if !halves_of_one_line(&boxes[left], &boxes[right]) {
                    continue;
                }
                let union = union_quad(boxes[left].text_box.quad, boxes[right].text_box.quad);
                boxes[left].text_box.quad = union;
                boxes[left].text_box.score =
                    boxes[left].text_box.score.max(boxes[right].text_box.score);
                boxes.swap_remove(right);
                changed = true;
                break 'outer;
            }
        }
    }

    let mut boxes: Vec<TextBox> = boxes.into_iter().map(|entry| entry.text_box).collect();
    // Larger first: the box a tile cut short is contained in the full one, and the
    // full one is worth keeping regardless of its slightly lower score.
    boxes.sort_by(|a, b| {
        let (a_area, b_area) = (quad_area(a.quad), quad_area(b.quad));
        b_area
            .partial_cmp(&a_area)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let mut kept: Vec<TextBox> = Vec::with_capacity(boxes.len());
    for text_box in boxes {
        let bounds = quad_bounds(text_box.quad);
        let duplicate = kept.iter().any(|other| {
            let other_bounds = quad_bounds(other.quad);
            iou(bounds, other_bounds) > 0.5
                || containment(bounds, other_bounds) > 0.55
                || (contains_center(other_bounds, bounds)
                    && quad_rect_area(bounds) < 0.85 * quad_rect_area(other_bounds))
        });
        if !duplicate {
            kept.push(text_box);
        }
    }
    // The caller caps the line count by score, so undo the area ordering.
    kept.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    kept
}

/// Whether `right` is the other half of the line `left` starts.
fn halves_of_one_line(left: &TileBox, right: &TileBox) -> bool {
    // Only a horizontal neighbour, in the same tile row, can hold the other half.
    if left.tile.1 != right.tile.1 || right.tile.0 != left.tile.0 + 1 {
        return false;
    }
    let (_, ly0, lx1, ly1) = quad_bounds(left.text_box.quad);
    let (rx0, ry0, _, ry1) = quad_bounds(right.text_box.quad);
    let overlap_y = (ly1.min(ry1) - ly0.max(ry0)).max(0.0);
    let height = (ly1 - ly0).min(ry1 - ry0);
    if height <= 0.0 || overlap_y < 0.5 * height {
        return false;
    }
    // The left box has to end at its tile's right edge and the right box has to
    // start at its tile's left edge; otherwise they are two different lines in
    // the overlap region rather than halves of one. The tolerance covers the
    // detector trimming a few pixels off a clipped line.
    const EDGE_TOLERANCE: f32 = 8.0;
    let touches_right = lx1 >= left.bounds.2 as f32 - EDGE_TOLERANCE;
    let touches_left = rx0 <= right.bounds.0 as f32 + EDGE_TOLERANCE;
    // Halves overlap in the tile-overlap band; two different boxes on one row
    // normally have a gap between them.
    let joined = rx0 < lx1 - 1.0;
    touches_right && touches_left && joined
}

fn quad_area(quad: det::Quad) -> f32 {
    let (x0, y0, x1, y1) = quad_bounds(quad);
    (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
}

/// How much of the smaller rectangle the intersection covers.
///
/// A line clipped by a tile edge is contained in the full detection of the same
/// line from the neighbouring tile; their IoU can stay below the duplicate
/// threshold because the clipped box is much shorter.
fn containment(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> f32 {
    let intersection =
        (a.2.min(b.2) - a.0.max(b.0)).max(0.0) * (a.3.min(b.3) - a.1.max(b.1)).max(0.0);
    let smaller = quad_rect_area(a).min(quad_rect_area(b));
    if smaller <= 0.0 {
        0.0
    } else {
        intersection / smaller
    }
}

/// Whether `a`'s centre falls inside `b`.
fn contains_center(b: (f32, f32, f32, f32), a: (f32, f32, f32, f32)) -> bool {
    let cx = (a.0 + a.2) / 2.0;
    let cy = (a.1 + a.3) / 2.0;
    cx >= b.0 && cx <= b.2 && cy >= b.1 && cy <= b.3
}

fn quad_rect_area(rect: (f32, f32, f32, f32)) -> f32 {
    (rect.2 - rect.0).max(0.0) * (rect.3 - rect.1).max(0.0)
}

fn iou(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> f32 {
    let intersection =
        (a.2.min(b.2) - a.0.max(b.0)).max(0.0) * (a.3.min(b.3) - a.1.max(b.1)).max(0.0);
    let area = |rect: (f32, f32, f32, f32)| (rect.2 - rect.0).max(0.0) * (rect.3 - rect.1).max(0.0);
    let union = area(a) + area(b) - intersection;
    if union <= 0.0 {
        0.0
    } else {
        intersection / union
    }
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_extensions_choose_their_decoder() {
        assert_eq!(source_for("a.png"), Some(Source::InProcess));
        assert_eq!(source_for("a.JPG"), Some(Source::InProcess));
        assert_eq!(source_for("a.heic"), Some(Source::Media));
        assert_eq!(source_for("a.avif"), Some(Source::Media));
        assert_eq!(source_for("a.txt"), None);
        assert_eq!(source_for("no-extension"), None);
    }

    #[test]
    fn options_are_clamped() {
        let options = OcrOptions {
            min_score: 2.0,
            max_side: 10,
        }
        .normalized();
        assert_eq!(options.min_score, 1.0);
        assert_eq!(options.max_side, 320);
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> det::Quad {
        det::Quad {
            points: [
                det::Point { x: x0, y: y0 },
                det::Point { x: x1, y: y0 },
                det::Point { x: x1, y: y1 },
                det::Point { x: x0, y: y1 },
            ],
        }
    }

    fn tiled(
        text_box: det::Quad,
        tile: (usize, usize),
        bounds: (usize, usize, usize, usize),
    ) -> TileBox {
        TileBox {
            text_box: TextBox {
                quad: text_box,
                score: 0.9,
            },
            tile,
            bounds,
        }
    }

    #[test]
    fn the_two_halves_of_a_cut_line_are_stitched() {
        let left = tiled(rect(0.0, 10.0, 100.0, 30.0), (0, 0), (0, 0, 100, 100));
        let right = tiled(rect(80.0, 10.0, 200.0, 30.0), (1, 0), (80, 0, 200, 100));
        let boxes = stitch_tiles(vec![left, right]);
        assert_eq!(boxes.len(), 1);
        let (x0, y0, x1, y1) = quad_bounds(boxes[0].quad);
        assert_eq!((x0, y0, x1, y1), (0.0, 10.0, 200.0, 30.0));
    }

    #[test]
    fn overlapping_duplicates_keep_one_box() {
        let first = tiled(rect(10.0, 10.0, 110.0, 30.0), (0, 0), (0, 0, 200, 100));
        let second = tiled(rect(11.0, 10.0, 111.0, 30.0), (1, 0), (0, 0, 200, 100));
        let boxes = stitch_tiles(vec![first, second]);
        assert_eq!(boxes.len(), 1);
    }

    #[test]
    fn neighbouring_lines_are_not_stitched() {
        let top = tiled(rect(0.0, 10.0, 90.0, 25.0), (0, 0), (0, 0, 100, 100));
        let bottom = tiled(rect(80.0, 40.0, 200.0, 55.0), (1, 0), (80, 0, 200, 100));
        let boxes = stitch_tiles(vec![top, bottom]);
        assert_eq!(boxes.len(), 2);
    }

    #[test]
    fn a_sub_rectangle_is_copied_row_by_row() {
        let rgb = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        let copied = crop_rgb(&rgb, 2, 2, 1, 0, 2, 2);
        assert_eq!(copied, vec![3, 4, 5, 9, 10, 11]);
    }

    #[test]
    fn a_sparse_upside_down_page_is_read_top_to_bottom() {
        let bytes = include_bytes!("../../tests/fixtures/ocr/golden/en-long.png");
        let image = image::load_from_memory(bytes).expect("the sparse page decodes");
        let text = recognize(&image, OcrOptions::default()).expect("recognize");
        let first = text.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("The search index stores"),
            "the sparse page came back in reverse order: {}",
            text.chars().take(200).collect::<String>()
        );
    }

    #[test]
    fn the_sample_page_is_read() {
        let text = recognize(&sample_page(), OcrOptions::default()).expect("recognize");
        assert!(
            text.contains("Markov Entropy Decomposition"),
            "the sample page was not read: {}",
            text.chars().take(500).collect::<String>()
        );
        assert!(
            text.lines().count() >= 20,
            "the sample page produced {} lines",
            text.lines().count()
        );
        assert!(
            text.contains("cond-mat.stat-mech"),
            "the upside-down margin stamp was not turned upright: {}",
            text.chars().take(500).collect::<String>()
        );
    }

    #[test]
    fn the_orientation_model_classifies_every_quarter_turn() {
        let mut engine = Engine::new().expect("engine");
        let page = sample_page().to_rgb8();
        for (quarter_turns, expected) in [
            (0, orientation::Rotation::Upright),
            (1, orientation::Rotation::Ccw90),
            (2, orientation::Rotation::Ccw180),
            (3, orientation::Rotation::Ccw270),
        ] {
            let turned = match quarter_turns {
                0 => page.clone(),
                1 => image::imageops::rotate90(&page),
                2 => image::imageops::rotate180(&page),
                _ => image::imageops::rotate270(&page),
            };
            let tensor = orientation::tensor(
                turned.as_raw(),
                turned.width() as usize,
                turned.height() as usize,
            );
            let (rotation, score) = engine.classify_orientation(&tensor).expect("classify");
            assert_eq!(
                rotation, expected,
                "{quarter_turns} clockwise quarter turns"
            );
            assert!(score > 0.5, "the classifier was unsure: {score}");

            let upright = rotation.upright(turned);
            let tensor = orientation::tensor(
                upright.as_raw(),
                upright.width() as usize,
                upright.height() as usize,
            );
            assert_eq!(
                engine.classify_orientation(&tensor).expect("classify").0,
                orientation::Rotation::Upright,
                "the correction did not make the page upright"
            );
        }
    }

    #[test]
    fn the_line_orientation_model_reads_both_directions() {
        let mut engine = Engine::new().expect("engine");
        let page = sample_page();
        let rgb = page.to_rgb8();
        let width = rgb.width() as usize;
        let height = rgb.height() as usize;
        let geometry = Geometry::new(width, height, DEFAULT_MAX_SIDE);
        let tensor = det::tensor(rgb.as_raw(), width, height, geometry);
        let boxes = engine.detect(&tensor, geometry).expect("detect");
        let crop = boxes
            .iter()
            .filter_map(|text_box| crop::warp(rgb.as_raw(), width, height, text_box.quad))
            .filter(|crop| crop.width >= 100 && crop.height >= 8 && crop.width > 2 * crop.height)
            .max_by_key(|crop| crop.width)
            .expect("a text line");

        let tensor = line_orientation::tensor(crop.rgb.as_slice(), crop.width, crop.height);
        let (turn, score) = engine.classify_line_orientation(&tensor).expect("classify");
        assert_eq!(turn, line_orientation::Turn::Upright);
        assert!(score > 0.5, "the classifier was unsure: {score}");
        let text = engine
            .recognize(&crop, 0.0)
            .expect("recognize")
            .expect("the line has text")
            .text;

        let flipped = crop::flip_180(crop);
        let tensor =
            line_orientation::tensor(flipped.rgb.as_slice(), flipped.width, flipped.height);
        let (turn, score) = engine.classify_line_orientation(&tensor).expect("classify");
        assert_eq!(turn, line_orientation::Turn::UpsideDown);
        assert!(score > 0.5, "the classifier was unsure: {score}");

        let restored = turn.upright(flipped);
        let decoded = engine
            .recognize(&restored, 0.0)
            .expect("recognize")
            .expect("the corrected line has text");
        assert_eq!(decoded.text, text, "the half turn did not restore the line");
    }

    #[test]
    fn a_quarter_turned_page_is_read() {
        let page = sample_page();
        let turned = DynamicImage::ImageRgb8(image::imageops::rotate90(&page.to_rgb8()));
        let text = recognize(&turned, OcrOptions::default()).expect("recognize");
        assert!(
            text.contains("Markov Entropy Decomposition"),
            "the sideways page was not read: {}",
            text.chars().take(500).collect::<String>()
        );
        assert!(
            text.lines().count() >= 20,
            "the sideways page produced {} lines",
            text.lines().count()
        );
    }

    fn sample_page() -> DynamicImage {
        let bytes = include_bytes!("../../tests/fixtures/ocr/sample.png");
        image::load_from_memory(bytes).expect("fixture")
    }

    #[test]
    fn the_decode_budget_rejects_large_pages() {
        assert!(!pixel_budget_exceeded(&DynamicImage::new_rgb8(7680, 4320)));
        assert!(pixel_budget_exceeded(&DynamicImage::new_rgb8(8192, 8192)));
    }

    #[test]
    fn an_over_budget_picture_is_shrunk_to_the_budget() {
        assert_eq!(budget_dimensions(1000, 1000), None);
        let (width, height) = budget_dimensions(8192, 8192).expect("over budget");
        assert!(u64::from(width) * u64::from(height) <= MAX_DECODED_PIXELS);
        assert_eq!(width, height);
        let (width, height) = budget_dimensions(16000, 4000).expect("over budget");
        assert!(u64::from(width) * u64::from(height) <= MAX_DECODED_PIXELS);
        assert_eq!(width / height, 4);
    }
}
