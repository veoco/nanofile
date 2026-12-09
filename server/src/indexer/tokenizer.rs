//! Dictionary-free tokenization for the search analyzers.
//!
//! The design stays dictionary-free on purpose: Han and Kana runs are cut into
//! overlapping bigrams, and the query side is analyzed the same way, so a phrase
//! query over adjacent bigrams matches the same substrings without a word
//! dictionary. Latin/Cyrillic/Greek/Arabic text keeps whole-word tokens split the
//! same way `SimpleTokenizer` splits it.
//!
//! Three tokenizers live here:
//!
//! - [`CjkBigramTokenizer`] for the word fields (`content`, `filename`), also
//!   used as the filename tokenizer;
//! - [`CharTokenizer`] for the filename substring field, one token per character
//!   (combining marks stay with their base character);
//! - [`CjkUnigramTokenizer`] for the single-CJK-character field, so a query for
//!   the last character of a run does not depend on a prefix regex.
//!
//! [`NormalizeFilter`] is shared by the analyzers: NFC, full-width ASCII folding,
//! Greek final-sigma folding and Arabic/Hebrew diacritic removal all happen before
//! `LowerCaser`, so indexing and querying see the same spelling.
//!
//! The streams are lazy: a document may hold up to 8 MiB of text, and building a
//! `Token` per bigram up front would allocate hundreds of MiB. They keep one
//! reusable token instead.

use std::mem;

use tantivy::tokenizer::{Token, TokenFilter, TokenStream, Tokenizer};
use unicode_normalization::UnicodeNormalization;

/// Cuts each run of Han/Kana characters into overlapping two-character tokens
/// and leaves a one-character run as a single token.
///
/// Token positions are consecutive per emitted token, so the bigrams of
/// `北京大学` sit at positions 0, 1 and 2 and a query for the same text becomes
/// a `PhraseQuery` requiring adjacent bigrams, not merely their presence.
/// Japanese runs mix Han and Kana on purpose: splitting them apart made queries
/// that cross the boundary (e.g. `都に`) unmatchable.
#[derive(Clone, Default)]
pub(crate) struct CjkBigramTokenizer;

impl CjkBigramTokenizer {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl Tokenizer for CjkBigramTokenizer {
    type TokenStream<'a> = CjkBigramTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        CjkBigramTokenStream {
            text,
            i: 0,
            in_cjk_run: false,
            run_end: 0,
            position: 0,
            token: Token::default(),
        }
    }
}

/// Token stream produced by [`CjkBigramTokenizer`].
pub(crate) struct CjkBigramTokenStream<'a> {
    text: &'a str,
    /// Byte offset of the next character to inspect, or of the bigram to emit
    /// while `in_cjk_run` is set.
    i: usize,
    /// Whether the next bigram starts at `i` inside the run ending at `run_end`.
    in_cjk_run: bool,
    run_end: usize,
    position: usize,
    token: Token,
}

impl TokenStream for CjkBigramTokenStream<'_> {
    fn advance(&mut self) -> bool {
        loop {
            if self.in_cjk_run {
                let Some((_, cur_end)) = char_at(self.text, self.i) else {
                    self.in_cjk_run = false;
                    self.i = self.run_end;
                    continue;
                };
                if cur_end >= self.run_end {
                    // The last character of the run was the end of the last
                    // bigram; the run is finished and produces nothing more.
                    self.in_cjk_run = false;
                    self.i = self.run_end;
                    continue;
                }
                let Some((_, next_end)) = char_at(self.text, cur_end) else {
                    self.in_cjk_run = false;
                    self.i = self.run_end;
                    continue;
                };
                self.emit(self.i, next_end);
                self.i = cur_end;
                return true;
            }

            let Some((c, next)) = char_at(self.text, self.i) else {
                return false;
            };
            if is_cjk_run_char(c) {
                let run_end = self.cjk_run_end(self.i);
                let first_end = next;
                if first_end >= run_end {
                    // A one-character run stays a token of its own.
                    self.emit(self.i, first_end);
                    self.i = first_end;
                    return true;
                }
                // The first bigram starts at the run start; the stream then
                // walks its start forward one character at a time.
                self.emit(
                    self.i,
                    char_at(self.text, first_end).map_or(first_end, |(_, e)| e),
                );
                self.run_end = run_end;
                self.in_cjk_run = true;
                self.i = first_end;
                return true;
            }
            if is_word_char(c) {
                let start = self.i;
                let mut end = next;
                self.i = next;
                while let Some((next_char, after)) = char_at(self.text, self.i) {
                    if is_cjk_run_char(next_char) || !is_word_char(next_char) {
                        break;
                    }
                    end = after;
                    self.i = after;
                }
                self.emit(start, end);
                return true;
            }
            self.i = next;
        }
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

impl CjkBigramTokenStream<'_> {
    /// Byte offset just past the last Han/Kana character of the run starting at
    /// `start`.
    fn cjk_run_end(&self, start: usize) -> usize {
        let mut end = start;
        let mut i = start;
        while let Some((c, next)) = char_at(self.text, i) {
            if !is_cjk_run_char(c) {
                break;
            }
            end = next;
            i = next;
        }
        end
    }

    fn emit(&mut self, from: usize, to: usize) {
        self.token.offset_from = from;
        self.token.offset_to = to;
        self.token.position = self.position;
        self.token.position_length = 1;
        self.token.text.clear();
        self.token.text.push_str(&self.text[from..to]);
        self.position += 1;
    }
}

/// One token per character, with combining marks grouped under their base
/// character. Used by the filename substring field: the analyzer turns the raw
/// query into the same character tokens, so a phrase query over them is the
/// case-insensitive substring match the old tree walk implemented.
#[derive(Clone, Default)]
pub(crate) struct CharTokenizer;

impl Tokenizer for CharTokenizer {
    type TokenStream<'a> = CharTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        CharTokenStream {
            text,
            i: 0,
            position: 0,
            token: Token::default(),
        }
    }
}

pub(crate) struct CharTokenStream<'a> {
    text: &'a str,
    i: usize,
    position: usize,
    token: Token,
}

impl TokenStream for CharTokenStream<'_> {
    fn advance(&mut self) -> bool {
        if self.i >= self.text.len() {
            return false;
        }
        let start = self.i;
        let Some((_, mut end)) = char_at(self.text, start) else {
            return false;
        };
        // Keep a base character and its combining marks in one token so the NFC
        // filter can compose them before matching.
        while let Some((next, after)) = char_at(self.text, end) {
            if !is_combining_mark(next) {
                break;
            }
            end = after;
        }
        self.token.offset_from = start;
        self.token.offset_to = end;
        self.token.position = self.position;
        self.token.position_length = 1;
        self.token.text.clear();
        self.token.text.push_str(&self.text[start..end]);
        self.position += 1;
        self.i = end;
        true
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

/// Emits one token per Han/Kana character. The field exists so that a
/// single-character CJK query, including the last character of a run, is an
/// exact term lookup instead of a prefix regex.
#[derive(Clone, Default)]
pub(crate) struct CjkUnigramTokenizer;

impl Tokenizer for CjkUnigramTokenizer {
    type TokenStream<'a> = CjkUnigramTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        CjkUnigramTokenStream {
            text,
            i: 0,
            position: 0,
            token: Token::default(),
        }
    }
}

pub(crate) struct CjkUnigramTokenStream<'a> {
    text: &'a str,
    i: usize,
    position: usize,
    token: Token,
}

impl TokenStream for CjkUnigramTokenStream<'_> {
    fn advance(&mut self) -> bool {
        while let Some((c, next)) = char_at(self.text, self.i) {
            self.i = next;
            if !is_cjk_run_char(c) {
                continue;
            }
            self.token.offset_from = next - c.len_utf8();
            self.token.offset_to = next;
            self.token.position = self.position;
            self.token.position_length = 1;
            self.token.text.clear();
            self.token.text.push(c);
            self.position += 1;
            return true;
        }
        false
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

/// Shared analyzer normalization: NFC, full-width ASCII folding, Greek
/// final-sigma folding and Arabic/Hebrew diacritic removal.
///
/// It runs before `LowerCaser` so the casing pass sees the folded spelling. Token
/// offsets are left alone: they refer to the original text, which is what the
/// highlighter and the snippet generator use.
#[derive(Clone, Default)]
pub(crate) struct NormalizeFilter;

impl TokenFilter for NormalizeFilter {
    type Tokenizer<T: Tokenizer> = NormalizeFilterWrapper<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> Self::Tokenizer<T> {
        NormalizeFilterWrapper {
            tokenizer,
            buffer: String::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct NormalizeFilterWrapper<T> {
    tokenizer: T,
    buffer: String,
}

impl<T: Tokenizer> Tokenizer for NormalizeFilterWrapper<T> {
    type TokenStream<'a> = NormalizeFilterTokenStream<'a, T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        self.buffer.clear();
        NormalizeFilterTokenStream {
            tail: self.tokenizer.token_stream(text),
            buffer: &mut self.buffer,
        }
    }
}

pub(crate) struct NormalizeFilterTokenStream<'a, T> {
    tail: T,
    buffer: &'a mut String,
}

impl<T: TokenStream> TokenStream for NormalizeFilterTokenStream<'_, T> {
    fn advance(&mut self) -> bool {
        if !self.tail.advance() {
            return false;
        }
        let token = self.tail.token();
        if !token.text.is_ascii() {
            normalize_text(&token.text, self.buffer);
            mem::swap(&mut self.tail.token_mut().text, self.buffer);
        }
        true
    }

    fn token(&self) -> &Token {
        self.tail.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.tail.token_mut()
    }
}

/// Fill `out` with the search-normalized spelling of `text`.
fn normalize_text(text: &str, out: &mut String) {
    out.clear();
    out.reserve(text.len());
    for c in text.nfc() {
        if is_arabic_or_hebrew_diacritic(c) {
            continue;
        }
        out.push(fold_char(c));
    }
}

/// Fold one character: full-width ASCII to ASCII, Greek final sigma to sigma,
/// and the ideographic space to an ASCII space.
fn fold_char(c: char) -> char {
    match c {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(u32::from(c) - 0xFEE0).unwrap_or(c),
        'ς' => 'σ',
        c => c,
    }
}

/// The character at byte offset `i`, and the byte offset just past it.
fn char_at(text: &str, i: usize) -> Option<(char, usize)> {
    let c = text.get(i..)?.chars().next()?;
    Some((c, i + c.len_utf8()))
}

/// Whether `c` is a Han, Kana or half-width Katakana character. These scripts
/// are cut into bigrams: Han because words are not space-separated, Kana because
/// Japanese mixes the two scripts inside one word.
pub(crate) fn is_cjk_run_char(c: char) -> bool {
    is_han(c) || is_kana(c)
}

/// Whether `c` is in one of the CJK Unified Ideographs blocks (extensions
/// included). Kana and Hangul are deliberately not part of these ranges.
fn is_han(c: char) -> bool {
    matches!(c,
        '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{2A6DF}'
        | '\u{2A700}'..='\u{2B73F}'
        | '\u{2B740}'..='\u{2B81F}'
        | '\u{2B820}'..='\u{2CEAF}'
        | '\u{2CEB0}'..='\u{2EBEF}'
        | '\u{2EBF0}'..='\u{2EE5F}'
        | '\u{2F800}'..='\u{2FA1F}'
        | '\u{30000}'..='\u{3134F}'
        | '\u{31350}'..='\u{323AF}'
    )
}

/// Hiragana, Katakana, Katakana Phonetic Extensions and half-width Katakana.
fn is_kana(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}'
        | '\u{FF66}'..='\u{FF9D}'
    )
}

/// A word character: alphanumeric plus combining marks, so a decomposed accent
/// stays inside its word instead of splitting it.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c) || is_arabic_or_hebrew_diacritic(c)
}

/// Combining diacritical marks (the main U+0300 block and the extended ones).
fn is_combining_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Arabic harakat/tatweel marks and Hebrew niqqud. They are optional reading
/// aids; dropping them makes vocalized and unvocalized spellings match.
fn is_arabic_or_hebrew_diacritic(c: char) -> bool {
    matches!(c,
        '\u{064B}'..='\u{065F}'
        | '\u{0670}'
        | '\u{06D6}'..='\u{06ED}'
        | '\u{08E3}'..='\u{08FF}'
        | '\u{0591}'..='\u{05C7}'
    )
}

#[cfg(test)]
mod tests {
    use super::{CharTokenizer, CjkBigramTokenizer, CjkUnigramTokenizer, NormalizeFilter};
    use tantivy::tokenizer::{LowerCaser, TextAnalyzer, TokenStream, Tokenizer};

    /// `(text, offset_from, offset_to, position)` for every emitted token.
    fn collect_with<T: Tokenizer>(
        mut tokenizer: T,
        text: &str,
    ) -> Vec<(String, usize, usize, usize)> {
        let mut tokens = Vec::new();
        let mut stream = tokenizer.token_stream(text);
        while let Some(token) = stream.next() {
            tokens.push((
                token.text.clone(),
                token.offset_from,
                token.offset_to,
                token.position,
            ));
        }
        tokens
    }

    fn collect(text: &str) -> Vec<(String, usize, usize, usize)> {
        collect_with(CjkBigramTokenizer::new(), text)
    }

    fn collect_normalized(text: &str) -> Vec<String> {
        let mut analyzer = TextAnalyzer::builder(CjkBigramTokenizer::new())
            .filter(NormalizeFilter)
            .filter(LowerCaser)
            .build();
        let mut stream = analyzer.token_stream(text);
        let mut tokens = Vec::new();
        while let Some(token) = stream.next() {
            tokens.push(token.text.clone());
        }
        tokens
    }

    #[test]
    fn splits_cjk_runs_into_overlapping_bigrams() {
        assert_eq!(
            collect("北京大学"),
            vec![
                ("北京".to_string(), 0, 6, 0),
                ("京大".to_string(), 3, 9, 1),
                ("大学".to_string(), 6, 12, 2),
            ]
        );
    }

    #[test]
    fn one_character_cjk_run_is_a_single_token() {
        assert_eq!(collect("北"), vec![("北".to_string(), 0, 3, 0)]);
    }

    #[test]
    fn latin_words_stay_whole_and_positions_ignore_separators() {
        assert_eq!(
            collect("Hello 北京"),
            vec![
                ("Hello".to_string(), 0, 5, 0),
                ("北京".to_string(), 6, 12, 1),
            ]
        );
    }

    #[test]
    fn punctuation_separates_runs() {
        assert_eq!(
            collect("北京-大学"),
            vec![
                ("北京".to_string(), 0, 6, 0),
                ("大学".to_string(), 7, 13, 1),
            ]
        );
        assert!(collect("，。！").is_empty());
    }

    #[test]
    fn digits_and_cjk_are_separate_runs() {
        assert_eq!(
            collect("4S店"),
            vec![("4S".to_string(), 0, 2, 0), ("店".to_string(), 2, 5, 1)]
        );
    }

    #[test]
    fn mixed_scripts_keep_their_own_boundaries() {
        assert_eq!(
            collect("a北"),
            vec![("a".to_string(), 0, 1, 0), ("北".to_string(), 1, 4, 1)]
        );
    }

    #[test]
    fn cjk_extension_blocks_are_recognized() {
        // U+20000 is four bytes and belongs to CJK Unified Ideographs Extension B.
        assert_eq!(
            collect("\u{20000}好"),
            vec![("\u{20000}好".to_string(), 0, 7, 0)]
        );
    }

    #[test]
    fn empty_and_non_text_input_produce_no_tokens() {
        assert!(collect("").is_empty());
        assert!(collect("😀").is_empty());
        assert_eq!(collect("😀好"), vec![("好".to_string(), 4, 7, 0)]);
    }

    #[test]
    fn lower_caser_still_applies_to_latin_tokens() {
        let mut analyzer = TextAnalyzer::builder(CjkBigramTokenizer::new())
            .filter(LowerCaser)
            .build();
        let mut stream = analyzer.token_stream("Hello北京");
        let mut texts = Vec::new();
        while let Some(token) = stream.next() {
            texts.push(token.text.clone());
        }
        assert_eq!(texts, vec!["hello".to_string(), "北京".to_string()]);
    }

    #[test]
    fn japanese_han_and_kana_form_one_bigram_run() {
        assert_eq!(
            collect_normalized("東京都に行く"),
            vec![
                "東京".to_string(),
                "京都".to_string(),
                "都に".to_string(),
                "に行".to_string(),
                "行く".to_string(),
            ]
        );
    }

    #[test]
    fn fullwidth_ascii_folds_to_ascii() {
        assert_eq!(collect_normalized("Ｈｅｌｌｏ"), vec!["hello".to_string()]);
    }

    #[test]
    fn decomposed_accents_are_composed_before_matching() {
        assert_eq!(collect_normalized("cafe\u{301}"), vec!["café".to_string()]);
    }

    #[test]
    fn greek_final_sigma_folds_to_sigma() {
        assert_eq!(collect_normalized("ΟΔΟΣ"), vec!["οδοσ".to_string()]);
        assert_eq!(collect_normalized("οδός"), vec!["οδόσ".to_string()]);
    }

    #[test]
    fn arabic_vocalization_is_dropped() {
        assert_eq!(collect_normalized("مَرْحَبًا"), vec!["مرحبا".to_string()]);
    }

    #[test]
    fn char_tokenizer_keeps_one_token_per_character() {
        assert_eq!(
            collect_with(CharTokenizer, "a b"),
            vec![
                ("a".to_string(), 0, 1, 0),
                (" ".to_string(), 1, 2, 1),
                ("b".to_string(), 2, 3, 2),
            ]
        );
        // A base character and its combining mark are one token, so the NFC
        // filter can compose them.
        assert_eq!(
            collect_with(CharTokenizer, "e\u{301}x"),
            vec![
                ("e\u{301}".to_string(), 0, 3, 0),
                ("x".to_string(), 3, 4, 1),
            ]
        );
    }

    #[test]
    fn unigram_tokenizer_emits_each_han_and_kana_character() {
        assert_eq!(
            collect_with(CjkUnigramTokenizer, "测a试あ"),
            vec![
                ("测".to_string(), 0, 3, 0),
                ("试".to_string(), 4, 7, 1),
                ("あ".to_string(), 7, 10, 2),
            ]
        );
    }
}
