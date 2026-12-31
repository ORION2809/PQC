//! Names compared the way eyes compare them. The page has the same in `names.ts`, for all that it shows of a
//! chat. This is for the places where one name stands alone: the list of chats, a notification, the search.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

use unicode_normalization::UnicodeNormalization;

/// Letters of other scripts, and capitals in the size of small letters, that look like these.
const LOOKS: [(char, &str); 25] = [
    ('a', "аαɑᴀᎪꓮ⍺"),
    ('b', "ЬвβʙᏴᏏꓐ"),
    ('c', "сϲᴄᏟꓚⲥ"),
    ('d', "ԁᴅᎠᏧꓓ"),
    ('e', "еёεᴇᎬꓰҽ℮"),
    ('f', "ꜰꓝքẝ"),
    ('g', "ɡɢցᏀꓖ"),
    ('h', "һнʜᎻꓧհᏂ"),
    ('i', "іιıl1|ӏɪɩǀꓲꓡʟᏞᎥⵏן∣"),
    ('j', "јᴊᎫꓙϳ"),
    ('k', "кκᴋᏦꓗ"),
    ('m', "мᴍᎷꓟ"),
    ('n', "пηɴꓠոռ"),
    ('o', "оο0σςᴏօჿⲟꓳ०০೦౦"),
    ('p', "рρᴘᏢꓑⲣ"),
    ('q', "ԛզգ"),
    ('r', "гʀᎡᏒꓣᴦⲅ"),
    ('s', "ѕꜱᏚꓢ"),
    ('t', "тτᴛᎢꓔ"),
    ('u', "υᴜսʋꓴ"),
    ('v', "ѵνᴠᏙꓦ∨"),
    ('w', "ԝωᴡᎳꓪա"),
    ('x', "хχꓫ×"),
    ('y', "уүγʏꓬყɣ"),
    ('z', "ᴢᏃꓜ"),
];

static LIKE: LazyLock<HashMap<char, char>> = LazyLock::new(|| {
    let all = LOOKS.iter().flat_map(|(letter, all)| {
        all.chars()
            .flat_map(char::to_lowercase)
            .map(|one| (one, *letter))
    });
    all.collect()
});

/// Signs that stand on letters of any script. In scripts like Telugu there are others, and they tell names apart.
fn is_on_any_letter(one: char) -> bool {
    matches!(one, '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{64b}'..='\u{655}' | '\u{670}'
        | '\u{951}'..='\u{954}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}'
        | '\u{302a}'..='\u{302d}' | '\u{3099}' | '\u{309a}' | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}'
        | '\u{e0100}'..='\u{e01ef}')
}

/// Blanks, and what nobody sees.
fn is_unseen(one: char) -> bool {
    one.is_whitespace()
        || one.is_control()
        || matches!(one, '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{115f}' | '\u{1160}'
            | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}'
            | '\u{3164}' | '\u{e000}'..='\u{f8ff}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..)
}

fn folded(name: &str) -> String {
    let letters = name.chars().take(1000).nfkd().flat_map(char::to_lowercase);
    let seen = letters.filter(|one| !is_on_any_letter(*one) && !is_unseen(*one));
    seen.map(|one| LIKE.get(&one).copied().unwrap_or(one))
        .collect()
}

/// The same for names that look the same. The list of chats asks for each member of each group whenever it's made.
pub(crate) fn fold(name: &str) -> Arc<str> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Arc<str>>>> = LazyLock::new(Default::default);
    if let Some(known) = KNOWN.lock().expect("not poisoned").get(name) {
        return known.clone();
    }
    let folded: Arc<str> = folded(name).into();
    let mut all = KNOWN.lock().expect("not poisoned");
    if all.len() >= 20_000 {
        all.clear();
    }
    if name.len() <= 1000 {
        all.insert(name.to_owned(), folded.clone());
    }
    folded
}

/// Whether a name looks like an address, or like what the app calls the person who reads it.
pub(crate) fn passes_for_more(name: &str) -> bool {
    let is_address = name.starts_with('@')
        || name
            .split_once('@')
            .is_some_and(|(_, rest)| rest.contains(':'));
    is_address || fold(name) == fold("You")
}

#[cfg(test)]
mod tests {
    use super::{LOOKS, fold, passes_for_more};

    /// The page is asked about the same names, in `names.test.mjs`.
    #[test]
    fn names_that_look_the_same_are_the_same() {
        let all = include_str!("../../ui/tests/looks.json");
        let all: serde_json::Value = serde_json::from_str(all).unwrap();
        for (kind, is_same) in [("same", true), ("others", false)] {
            for pair in all[kind].as_array().unwrap() {
                let [one, other] = [0, 1].map(|at| pair[at].as_str().unwrap());
                assert_eq!(fold(one) == fold(other), is_same, "{one} {other}");
            }
        }
        for name in all["with_address"].as_array().unwrap() {
            assert!(passes_for_more(name.as_str().unwrap()), "{name}");
        }
        for name in all["fine"].as_array().unwrap() {
            assert!(!passes_for_more(name.as_str().unwrap()), "{name}");
        }
    }

    /// Two places that answer the same question.
    #[test]
    fn the_page_has_the_same_letters() {
        let page = include_str!("../../ui/src/names.ts");
        for (letter, all) in LOOKS {
            let line = format!("{letter}: '{all}'");
            assert!(page.contains(&line), "{line}");
        }
    }
}
