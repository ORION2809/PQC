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
        AsciiFoldingFilter, LowerCaser, RemoveLongFilter, TextAnalyzer, Token, TokenStream, Tokenizer,
    },
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// The name of the tokenizer in the schema of indexes that exist already.
const NAME: &str = "default";
/// In bytes. Tantivy's own limit of 40 leaves out words of 13 letters in most
/// scripts of Asia, and whole sentences in those without spaces.
const LONGEST: usize = 2_000;

/// Sets how new messages are cut into words. Those that were added before stay
/// as they are, and are found too.
pub(super) fn prepare(index: &Index) {
    let words = TextAnalyzer::builder(Cutter { fold: true })
        .filter(RemoveLongFilter::limit(LONGEST))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build();
    index.tokenizers().register(NAME, words);
}

/// Cuts a text into words of letters and digits, and gives each emoji a word of
/// its own.
#[derive(Clone)]
struct Cutter {
    /// Leave out what people don't type when they search, see [`folded`].
    fold: bool,
}

struct Words {
    all: Vec<Token>,
    next: usize,
}

impl Tokenizer for Cutter {
    type TokenStream<'a> = Words;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Words {
        let mut all = Vec::new();
        let mut word = Token::default();
        let mut finish = |word: &mut Token| {
            if !word.text.is_empty() {
                let position = all.len();
                all.push(Token { position, ..std::mem::take(word) });
            }
        };

        for (at, letter) in text.char_indices() {
            let end = at + letter.len_utf8();
            if is_emoji(letter) {
                finish(&mut word);
                word = Token { offset_from: at, offset_to: end, ..Token::default() };
                word.text.push(letter);
                finish(&mut word);
            } else if letter.is_alphanumeric() || (belongs(letter) && !word.text.is_empty()) {
                if word.text.is_empty() {
                    word.offset_from = at;
                }
                word.offset_to = end;
                match self.fold {
                    true => word.text.extend(folded(letter)),
                    false => word.text.push(letter),
                }
            } else {
                finish(&mut word);
            }
        }
        finish(&mut word);
        if self.fold {
            let whole: Vec<_> = numbers(text, &all)
                .into_iter()
                .filter(|(of, _)| of.len() > 1)
                .map(|(of, text)| Token {
                    offset_from: all[of.start].offset_from,
                    offset_to: all[of.end - 1].offset_to,
                    text,
                    ..Token::default()
                })
                .collect();
            for token in whole {
                all.push(Token { position: all.len(), ..token });
            }
        }

        Words { all, next: 0 }
    }
}

impl TokenStream for Words {
    fn advance(&mut self) -> bool {
        self.next += 1;
        self.next <= self.all.len()
    }

    fn token(&self) -> &Token {
        &self.all[self.next - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.all[self.next - 1]
    }
}

fn is_emoji(letter: char) -> bool {
    // Not the colors of a skin, which only change the one before.
    !matches!(letter, '\u{1F3FB}'..='\u{1F3FF}')
        && matches!(letter,
            '\u{203C}' | '\u{2049}'
            | '\u{2194}'..='\u{2199}' | '\u{21A9}' | '\u{21AA}'
            | '\u{231A}' | '\u{231B}' | '\u{2328}' | '\u{23CF}' | '\u{23E9}'..='\u{23FA}'
            | '\u{25AA}' | '\u{25AB}' | '\u{25B6}' | '\u{25C0}' | '\u{25FB}'..='\u{25FE}'
            | '\u{2600}'..='\u{27BF}'
            | '\u{2934}' | '\u{2935}' | '\u{2B05}'..='\u{2B07}' | '\u{2B1B}' | '\u{2B1C}'
            | '\u{2B50}' | '\u{2B55}'
            | '\u{1F000}'..='\u{1FAFF}')
}

/// What stands inside of a word without being a letter. In the scripts of India, two letters without
/// a vowel between them are joined by a sign, and in some of them other signs tell how a letter
/// sounds. Without those a word came apart: “प्यार” was “प” and “यार”.
fn belongs(letter: char) -> bool {
    is_accent(letter) || is_combining_mark(letter) || is_joiner(letter)
}

/// They say how the letters around them are drawn, and nobody sees them. The others belong to an
/// emoji or a digit in a box.
fn is_joiner(letter: char) -> bool {
    matches!(letter, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{20E3}')
}

/// An accent that stands after its letter as a character of its own, the way
/// macOS writes the names of files. In Hebrew and Arabic, a mark for a vowel or
/// for singing.
fn is_accent(letter: char) -> bool {
    matches!(letter,
        '\u{0300}'..='\u{036F}'
        | '\u{0591}'..='\u{05BD}'
        | '\u{05BF}'
        | '\u{05C1}' | '\u{05C2}' | '\u{05C4}' | '\u{05C5}' | '\u{05C7}'
        | '\u{0610}'..='\u{061A}'
        | '\u{064B}'..='\u{065F}'
        | '\u{0670}')
}

/// The letter the way people type it in a hurry. What [`AsciiFoldingFilter`]
/// knows isn't here: that's the Latin alphabet.
fn folded(letter: char) -> Option<char> {
    Some(match letter {
        // Without a dot of its own, the small letter would get one as an accent.
        'İ' => 'i',
        _ if is_accent(letter) || is_joiner(letter) => return None,
        'ё' | 'Ё' => 'е',
        'ґ' | 'Ґ' => 'г',
        'ά' | 'Ά' => 'α',
        'έ' | 'Έ' => 'ε',
        'ή' | 'Ή' => 'η',
        'ί' | 'Ί' | 'ϊ' | 'ΐ' | 'Ϊ' => 'ι',
        'ό' | 'Ό' => 'ο',
        'ύ' | 'Ύ' | 'ϋ' | 'ΰ' | 'Ϋ' => 'υ',
        'ώ' | 'Ώ' => 'ω',
        'ς' => 'σ',
        // Only makes a word longer.
        '\u{0640}' => return None,
        'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
        'ى' => 'ي',
        'ة' => 'ه',
        // Persian and Urdu have keys of their own for these two.
        'ی' => 'ي',
        'ک' => 'ك',
        _ => digit(letter).unwrap_or(letter),
    })
}

/// The digits of other scripts, which keyboards for Arabic, Persian and the languages of India have.
fn digit(letter: char) -> Option<char> {
    const ZEROS: [u32; 18] = [
        0x0660, 0x06F0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66,
        0x0DE6, 0x0E50, 0x0ED0, 0x1040, 0x17E0, 0x1810, 0xFF10,
    ];
    let zero = ZEROS.iter().find(|zero| (**zero..**zero + 10).contains(&u32::from(letter)))?;
    char::from_digit(u32::from(letter) - zero, 10)
}

/// What can be the number of a phone: which of the words it is made of, and all its digits. People
/// write one and the same with spaces, hyphens and brackets, or without any.
fn numbers(text: &str, words: &[Token]) -> Vec<(std::ops::Range<usize>, String)> {
    let mut all: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (nth, word) in words.iter().enumerate() {
        let digits: String = word.text.chars().filter_map(folded).collect();
        if digits.is_empty() || !digits.bytes().all(|one| one.is_ascii_digit()) {
            continue;
        }
        if let Some((of, before)) = all.last_mut()
            && of.end == nth
            && text.get(words[nth - 1].offset_to..word.offset_from).is_some_and(|between| {
                between.chars().count() <= 2
                    && between.chars().all(|sign| matches!(sign, ' ' | '\u{a0}' | '\u{202f}' | '-' | '.' | '/' | '(' | ')'))
            })
        {
            of.end = nth + 1;
            before.push_str(&digits);
        } else {
            all.push((nth..nth + 1, digits));
        }
    }
    // The longest have fifteen with the one of the country. A table of numbers is none.
    all.retain(|(_, digits)| (7..=20).contains(&digits.len()));
    all
}

/// Some letters of Hindi, Bengali, Punjabi and Odia have a dot, and keyboards write them as one
/// character or as two. Unicode never joins these two, so `nfc` doesn't either.
fn with_one_dotted_letter(text: &str) -> String {
    const LETTERS: &str = "\u{0958}\u{0959}\u{095A}\u{095B}\u{095C}\u{095D}\u{095E}\u{095F}\
        \u{09DC}\u{09DD}\u{09DF}\u{0A33}\u{0A36}\u{0A59}\u{0A5A}\u{0A5B}\u{0A5E}\u{0B5C}\u{0B5D}";
    LETTERS.chars().fold(text.to_owned(), |text, one| {
        let parts: String = std::iter::once(one).nfd().collect();
        text.replace(&parts, one.encode_utf8(&mut [0; 4]))
    })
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
    // A Mac can write a letter and its accent, or the parts of a Korean syllable, as characters of
    // their own. Each text is in the index the way it was sent.
    let mut ways = vec![typed.to_owned()];
    let joined: String = typed.nfc().collect();
    for way in [with_one_dotted_letter(&joined), joined, typed.nfd().collect()] {
        if !ways.contains(&way) {
            ways.push(way);
        }
    }
    let mut any = Vec::new();
    for way in &ways {
        any.extend(all_words(index, fields, way)?);
    }
    Ok(match any.len() {
        0 | 1 => any.pop(),
        _ => Some(Box::new(BooleanQuery::union(any))),
    })
}

/// What can stand in front of a word without a space, when letters of these scripts are written
/// before it: “明天用Zoom”. There can be other words before those: “用Zoom讲PPT”.
const RIGHT_AFTER: &str = concat!(
    "(.*[\u{0E00}-\u{0EFF}\u{1000}-\u{109F}\u{1780}-\u{17FF}\u{3040}-\u{30FF}",
    "\u{3400}-\u{9FFF}\u{F900}-\u{FAFF}\u{20000}-\u{323AF}])?"
);

/// In Arabic and Hebrew the article and some other short words are written onto the next one:
/// “المكتبة” is “the library”, and “والمكتبة” is “and the library”.
const WRITTEN_ONTO_IT: [(std::ops::RangeInclusive<char>, &str); 2] = [
    ('\u{0620}'..='\u{064A}', "[وف]?(ال|بال|كال|لل|[بلك])?"),
    ('\u{05D0}'..='\u{05EA}', "ו?[הבלמשכ]?"),
];

/// What can stand in front of this word, within what the index has as one word.
fn in_front(word: &str) -> &'static str {
    if word.chars().any(without_spaces) {
        return ".*";
    }
    // Of a shorter one, too much would be found.
    let is_long = word.chars().nth(2).is_some();
    let first = word.chars().next().unwrap_or_default();
    let onto = WRITTEN_ONTO_IT.iter().find(|(letters, _)| is_long && letters.contains(&first));
    onto.map_or(RIGHT_AFTER, |(_, onto)| onto)
}

fn all_words(
    index: &Index,
    fields: &[Field],
    typed: &str,
) -> Result<Option<Box<dyn Query>>, TantivyError> {
    // Cut without changing letters, because older entries weren't folded.
    let mut words = TextAnalyzer::builder(Cutter { fold: false }).filter(LowerCaser).build();
    let mut stream = words.token_stream(typed);
    let mut tokens = Vec::new();
    while let Some(token) = stream.next() {
        tokens.push(token.clone());
    }
    // What stands between two of them, if it isn't more than a sign.
    let sign = |one: &Token, next: &Token| {
        let mut between = typed.get(one.offset_to..next.offset_from)?.chars();
        between.next().filter(|sign| !sign.is_whitespace() && between.next().is_none())
    };
    let numbers = numbers(typed, &tokens);
    let mut whole = numbers.iter().peekable();
    let mut all: Vec<Box<dyn Query>> = Vec::new();
    for (nth, token) in tokens.iter().enumerate() {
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
        // Somebody can still be typing a word, or know only how it begins. But in “don't” the first
        // part is over, and the second one is no beginning: “done today” isn't meant.
        let after = tokens.get(nth + 1).and_then(|next| sign(token, next));
        let before = nth.checked_sub(1).and_then(|before| sign(&tokens[before], token));
        let is_ending = matches!(before, Some('\'' | '’')) && matches!(&*word, "t" | "s" | "d" | "m");
        let rest = if after.is_some() || is_ending { "" } else { ".*" };
        let mut any: Vec<Box<dyn Query>> = Vec::new();
        for form in forms {
            // Words hold letters, digits, accents or an emoji, so nothing in them
            // means something in a pattern.
            let front = in_front(&form);
            // The next part begins without a space here.
            let rest = if form.chars().any(without_spaces) { ".*" } else { rest };
            for field in fields {
                any.push(Box::new(RegexQuery::from_pattern(&format!("{front}{form}{rest}"), *field)?));
            }
        }
        all.push(Box::new(BooleanQuery::union(any)));
        let Some((of, digits)) = whole.next_if(|(of, _)| of.end == nth + 1) else {
            continue;
        };
        // Some write the code of the country in front, and others a zero in its place.
        let end = &digits[digits.len().saturating_sub(9)..];
        let parts = all.split_off(all.len() - of.len());
        let mut any: Vec<Box<dyn Query>> = vec![Box::new(BooleanQuery::intersection(parts))];
        for field in fields {
            any.push(Box::new(RegexQuery::from_pattern(&format!(".*{end}.*"), *field)?));
        }
        all.push(Box::new(BooleanQuery::union(any)));
    }
    if all.is_empty() {
        return Ok(None);
    }
    Ok(Some(Box::new(BooleanQuery::intersection(all))))
}
