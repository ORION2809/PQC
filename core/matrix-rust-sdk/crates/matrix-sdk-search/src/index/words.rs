//! How messages are cut into words, and how a search finds them.
//!
//! This isn't part of the upstream SDK, which hands the words that somebody
//! typed to tantivy's query language: a bracket or a colon made the search
//! fail, any of the words was enough, and only whole words were found.

use tantivy::{
    Index, TantivyError,
    query::{BooleanQuery, Query, RegexQuery},
    schema::Field,
    tokenizer::{
        AsciiFoldingFilter, LowerCaser, RemoveLongFilter, SimpleTokenizer, TextAnalyzer, TokenStream,
    },
};

/// The name of the tokenizer in the schema of indexes that exist already.
const NAME: &str = "default";
/// In bytes. Tantivy's own limit of 40 leaves out words of 13 letters in most
/// scripts of Asia, and whole sentences in those without spaces.
const LONGEST: usize = 2_000;

/// Sets how new messages are cut into words. Those that were added before stay
/// as they are, and are found too.
pub(super) fn prepare(index: &Index) {
    let words = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(LONGEST))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build();
    index.tokenizers().register(NAME, words);
}

/// Between these letters nobody writes spaces, so a word can stand anywhere.
fn without_spaces(letter: char) -> bool {
    matches!(letter,
        '\u{0E00}'..='\u{0EFF}'   // Thai, Lao
        | '\u{1000}'..='\u{109F}' // Burmese
        | '\u{1780}'..='\u{17FF}' // Khmer
        | '\u{3040}'..='\u{30FF}' // Hiragana, Katakana
        | '\u{3400}'..='\u{9FFF}' // Chinese characters
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{323AF}')
}

/// Finds messages that hold all the words, or none if there's no word in it.
pub(super) fn query(
    index: &Index,
    fields: &[Field],
    typed: &str,
) -> Result<Option<Box<dyn Query>>, TantivyError> {
    // Cut without changing letters, because older entries weren't folded.
    let mut words = TextAnalyzer::builder(SimpleTokenizer::default()).filter(LowerCaser).build();
    let mut stream = words.token_stream(typed);
    let mut all: Vec<Box<dyn Query>> = Vec::new();
    while let Some(token) = stream.next() {
        // Whoever pastes a page into the search still gets an answer.
        if all.len() == 20 {
            break;
        }
        let word: String = token.text.chars().take(60).collect();
        let mut forms = vec![word.clone()];
        if let Some(mut folding) = index.tokenizers().get(NAME) {
            let mut folded = folding.token_stream(&word);
            forms.extend(folded.next().map(|token| token.text.clone()).filter(|one| *one != word));
        }
        let mut any: Vec<Box<dyn Query>> = Vec::new();
        for form in forms {
            // Words hold letters and digits only, so nothing in them means
            // something in a pattern.
            let anywhere = if form.chars().any(without_spaces) { ".*" } else { "" };
            for field in fields {
                any.push(Box::new(RegexQuery::from_pattern(&format!("{anywhere}{form}.*"), *field)?));
            }
        }
        all.push(Box::new(BooleanQuery::union(any)));
    }
    if all.is_empty() {
        return Ok(None);
    }
    Ok(Some(Box::new(BooleanQuery::intersection(all))))
}
