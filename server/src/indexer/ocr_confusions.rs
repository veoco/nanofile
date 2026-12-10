//! Small, deliberately conservative OCR confusion table for Chinese characters.
//!
//! OCR rarely misses a Han character at random: the recogniser confuses glyphs that
//! look alike. A query that uses the correct character then misses the indexed
//! (wrong) one. Expanding one query character through these groups, and running the
//! normal phrase query on each variant, recovers that case without changing the
//! index schema.
//!
//! This is not a general spell checker. It only expands a query when the exact pass
//! found nothing, and only characters present in this table are tried.

/// Groups of characters an OCR model commonly confuses. Keep groups symmetric:
/// every member expands to every other member.
const GROUPS: &[&str] = &[
    "己已巳",
    "未末",
    "日目曰",
    "土士",
    "人入",
    "大太犬",
    "木本术",
    "口囗回",
    "力刀",
    "天夭",
    "干千于",
    "王玉主",
    "白自百",
    "田由甲申",
    "候侯",
    "拔拨",
    "辨辩辫",
    "折拆",
    "今令",
    "戌戍",
    "贝见",
    "刺剌",
    "门闩",
    "万方",
    "具县",
    "鸟乌",
    "风凤",
    "治冶",
    "免兔",
    "析折",
    "准淮",
    "分份",
    "治制",
    "末未",
    "晴睛",
    "竞竟",
    "即既",
    "历厉",
    "密蜜",
    "检捡",
];

fn group_for(character: char) -> Option<&'static str> {
    GROUPS
        .iter()
        .copied()
        .find(|group| group.contains(character))
}

/// One-character substitutions that may turn `query` into the indexed spelling.
///
/// Returns at most `max` distinct variants; the original query is never returned.
pub(crate) fn variants(query: &str, max: usize) -> Vec<String> {
    let query = query.trim();
    let char_count = query.chars().count();
    if !(2..=24).contains(&char_count) || max == 0 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for (byte_index, character) in query.char_indices() {
        let Some(group) = group_for(character) else {
            continue;
        };
        for alternative in group.chars() {
            if alternative == character {
                continue;
            }
            let mut variant = String::with_capacity(query.len() + 4);
            variant.push_str(&query[..byte_index]);
            variant.push(alternative);
            variant.push_str(&query[byte_index + character.len_utf8()..]);
            if !out.iter().any(|existing| existing == &variant) {
                out.push(variant);
                if out.len() >= max {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_common_confusions() {
        let found = variants("末来", 8);
        assert!(found.contains(&"未来".to_string()));
        let found = variants("己经", 8);
        assert!(found.contains(&"已经".to_string()));
    }

    #[test]
    fn leaves_unknown_text_alone() {
        assert!(variants("机器", 8).is_empty());
        assert!(variants("a", 8).is_empty());
    }
}
