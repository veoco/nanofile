//! Put recognised lines into a stable reading order.
//!
//! This is deliberately simpler than a page-layout analyser: lines are grouped
//! into rows by their vertical centre and each row is read left to right. Search
//! does not depend on the order, and a two-column page may be interleaved; the
//! limitation is documented for operators.

use super::det::Quad;
use crate::indexer::tokenizer::is_cjk_run_char;

/// One recognised line and the box it came from.
#[derive(Clone, Debug)]
pub(crate) struct Line {
    pub text: String,
    pub quad: Quad,
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    x0: f32,
    x1: f32,
    cy: f32,
    h: f32,
}

impl Bounds {
    fn of(quad: Quad) -> Self {
        let mut x0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y0 = f32::INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for point in quad.points {
            x0 = x0.min(point.x);
            x1 = x1.max(point.x);
            y0 = y0.min(point.y);
            y1 = y1.max(point.y);
        }
        Self {
            x0,
            x1,
            cy: (y0 + y1) / 2.0,
            h: y1 - y0,
        }
    }
}

/// Join lines into the text stored in the index.
pub(crate) fn join(lines: Vec<Line>) -> String {
    let mut lines: Vec<(Line, Bounds)> = lines
        .into_iter()
        .filter(|line| !line.text.trim().is_empty())
        .map(|line| {
            let bounds = Bounds::of(line.quad);
            (line, bounds)
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    lines.sort_by(|a, b| {
        a.1.cy
            .partial_cmp(&b.1.cy)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.1.x0
                    .partial_cmp(&b.1.x0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut rows: Vec<Vec<(Line, Bounds)>> = Vec::new();
    let mut row_cy = 0.0f32;
    let mut row_h = 0.0f32;
    for (line, bounds) in lines {
        if let Some(row) = rows.last_mut() {
            let tolerance = 0.6 * row_h.max(bounds.h);
            if (bounds.cy - row_cy).abs() <= tolerance {
                row_h = row_h.max(bounds.h);
                row.push((line, bounds));
                continue;
            }
        }
        row_cy = bounds.cy;
        row_h = bounds.h;
        rows.push(vec![(line, bounds)]);
    }

    let mut out = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.sort_by(|a, b| {
            a.1.x0
                .partial_cmp(&b.1.x0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut text = String::new();
        let mut previous: Option<Bounds> = None;
        for (line, bounds) in row {
            let segment = line.text.trim();
            if segment.is_empty() {
                continue;
            }
            if let Some(previous) = previous {
                let gap = bounds.x0 - previous.x1;
                let close = gap <= 0.8 * previous.h.min(bounds.h).max(1.0);
                let both_cjk = text.chars().next_back().is_some_and(is_cjk_run_char)
                    && segment.chars().next().is_some_and(is_cjk_run_char);
                // A detected line can arrive as several adjacent boxes. Joining
                // two Chinese boxes with a space would split the bigrams the
                // search tokenizer builds across the boundary.
                if !(close && both_cjk) {
                    text.push(' ');
                }
            }
            text.push_str(segment);
            previous = Some(bounds);
        }
        if !text.is_empty() {
            out.push(text);
        }
    }
    out.join("\n")
}

/// Drop control characters and spaces the recogniser inserted between Chinese
/// characters.
///
/// The recognition alphabet contains a space class and some lines come back with
/// a space between every Han character. The full-text tokenizer splits CJK at
/// whitespace, so such a line would index single characters and two-character
/// probes would miss; removing those interior spaces restores the bigrams.
pub(crate) fn clean_line(text: &str) -> String {
    let mut compact = String::with_capacity(text.len());
    let mut previous_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            if !previous_space && !compact.is_empty() {
                compact.push(' ');
                previous_space = true;
            }
            continue;
        }
        if character.is_control() {
            continue;
        }
        previous_space = false;
        compact.push(character);
    }
    let chars: Vec<char> = compact.chars().collect();
    let mut out = String::with_capacity(compact.len());
    for (index, character) in chars.iter().copied().enumerate() {
        if character == ' '
            && index > 0
            && index + 1 < chars.len()
            && is_cjk_run_char(chars[index - 1])
            && is_cjk_run_char(chars[index + 1])
        {
            continue;
        }
        out.push(character);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::det::Point;

    fn line(text: &str, x: f32, y: f32, width: f32, height: f32) -> Line {
        Line {
            text: text.to_string(),
            quad: Quad {
                points: [
                    Point { x, y },
                    Point { x: x + width, y },
                    Point {
                        x: x + width,
                        y: y + height,
                    },
                    Point { x, y: y + height },
                ],
            },
        }
    }

    #[test]
    fn boxes_on_one_row_are_joined_with_a_space() {
        let text = join(vec![
            line("world", 60.0, 10.0, 40.0, 10.0),
            line("hello", 10.0, 11.0, 40.0, 10.0),
        ]);
        assert_eq!(text, "hello world");
    }

    #[test]
    fn lower_rows_follow_upper_rows() {
        let text = join(vec![
            line("second", 10.0, 40.0, 40.0, 10.0),
            line("first", 10.0, 10.0, 40.0, 10.0),
        ]);
        assert_eq!(text, "first\nsecond");
    }

    #[test]
    fn adjacent_chinese_boxes_join_without_a_space() {
        let text = join(vec![
            line("文档搜索", 10.0, 10.0, 80.0, 20.0),
            line("依靠全文索引", 92.0, 10.0, 120.0, 20.0),
        ]);
        assert_eq!(text, "文档搜索依靠全文索引");
    }

    #[test]
    fn distant_chinese_boxes_keep_a_space() {
        let text = join(vec![
            line("左栏内容", 10.0, 10.0, 80.0, 20.0),
            line("右栏内容", 400.0, 10.0, 80.0, 20.0),
        ]);
        assert_eq!(text, "左栏内容 右栏内容");
    }

    #[test]
    fn latin_boxes_keep_their_space() {
        let text = join(vec![
            line("hello", 10.0, 10.0, 40.0, 10.0),
            line("world", 52.0, 10.0, 40.0, 10.0),
        ]);
        assert_eq!(text, "hello world");
    }

    #[test]
    fn a_line_keeps_chinese_bigrams_and_drops_interior_spaces() {
        assert_eq!(clean_line("文 档 搜 索"), "文档搜索");
        assert_eq!(clean_line("  hello   world  "), "hello world");
        assert_eq!(clean_line("中文 English 混排"), "中文 English 混排");
        assert_eq!(clean_line("a\u{0}b"), "ab");
    }

    #[test]
    fn empty_lines_disappear() {
        let text = join(vec![
            line("  ", 10.0, 10.0, 40.0, 10.0),
            line(" kept ", 10.0, 40.0, 40.0, 10.0),
        ]);
        assert_eq!(text, "kept");
    }
}
