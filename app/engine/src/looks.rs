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

/// Dashes, dots, marks and quotes come in many kinds that look the same, and nobody misses one that isn't there.
fn is_mark(one: char) -> bool {
    one.is_ascii_punctuation() && one != '|'
        || matches!(one, '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '\u{2b9}'..='\u{2df}' | '\u{55a}'..='\u{55f}'
            | '\u{5be}' | '\u{5f3}' | '\u{5f4}' | '\u{60c}' | '\u{61b}' | '\u{61f}' | '\u{66a}'..='\u{66d}'
            | '\u{6d4}' | '\u{964}' | '\u{965}' | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}' | '\u{2212}'
            | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301f}' | '\u{30fb}'
            | '\u{a4f8}'..='\u{a4ff}' | '\u{fffc}' | '\u{1d159}')
}

fn folded(name: &str) -> String {
    let letters = name.chars().take(1000).nfkd().flat_map(char::to_lowercase);
    let seen = letters.filter(|one| !is_on_any_letter(*one) && !is_unseen(*one) && !is_mark(*one));
    let plain: String = seen
        .map(|one| LIKE.get(&one).copied().unwrap_or(one))
        .collect();
    // Letters that look like one when they stand side by side.
    plain
        .replace("rn", "m")
        .replace("vv", "w")
        .replace("ci", "d")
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

/// What the app and whoever runs the server are called.
const OFFICIAL: [&str; 9] = [
    "You",
    "Support",
    "Admin",
    "Administrator",
    "Moderator",
    "System",
    "Server",
    "Security",
    "Help",
];

/// The app's own words about somebody.
const SAID: [&str; 10] = [
    "Joined",
    "Left",
    "Removed",
    "Invited",
    "Added",
    "Blocked",
    "Deleted",
    "Verified",
    "Admin",
    "Encrypted",
];
/// What stands between several names, and the signs of a check mark.
const BETWEEN: &str = ",;•|،؛、，；✓✔✅☑🗸";

/// Whether a name holds such a thing. In “约翰·史密斯” and “Gal·la” the dot is a part of it.
fn says_more(name: &str) -> bool {
    let is_said = |word: &str| word == "·" || SAID.iter().any(|said| fold(said) == fold(word));
    name.contains(|one| BETWEEN.contains(one)) || name.split_whitespace().any(is_said)
}

/// Whether a name looks like a whole sentence. The lines about who came and went would say something else with it.
fn is_sentence(name: &str) -> bool {
    let words: Vec<_> = name.split_whitespace().collect();
    // “Mrs. Smith” isn't one, and neither is “J. R. Smith”.
    let ends = |word: &str| {
        let plain = word.trim_end_matches(['.', '!', '?', ':', '。', '！', '？', '：']);
        let is_long = plain.chars().count() > 2;
        is_long && (word.ends_with([':', '：']) || words.len() > 2 && plain.len() < word.len())
    };
    let quotes = name
        .chars()
        .filter(|one| matches!(one, '"' | '“' | '”' | '„'));
    name.chars().count() > 40
        || quotes.count() > 1
        || name.contains('。')
        || words.iter().rev().skip(1).any(|word| ends(word))
}

/// The same as on the page, where every name comes without what nobody sees.
fn tidied(name: &str) -> String {
    let letters = name.chars().take(1000);
    let letters = letters.map(|one| if one.is_control() { ' ' } else { one });
    let letters = letters.filter(|one| one.is_whitespace() || !is_unseen(*one));
    letters
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A name or an address that begins with the name of the app, or has a word that does. “Ana Crespo” has none.
fn is_like_nacre(name: &str) -> bool {
    let nacre = fold("Nacre");
    let words = name.split(|one: char| one.is_whitespace() || is_mark(one));
    std::iter::once(name)
        .chain(words)
        .any(|word| fold(word).starts_with(&*nacre))
}

/// Whether a username sounds like the app or like whoever runs the server. The server refuses these as well, but only
/// once it has taken the invite code.
pub(crate) fn sounds_official(username: &str) -> bool {
    let all = fold(username);
    is_like_nacre(username) || OFFICIAL.iter().any(|one| fold(one) == all)
}

/// Whether a name looks like nothing, like an address, like the app or its operator, or like a whole sentence.
pub(crate) fn passes_for_more(name: &str) -> bool {
    passes_for_more_as_a_group(name) || says_more(&tidied(name))
}

/// The same for the name of a group: “Mum, Dad & me” is a usual one.
pub(crate) fn passes_for_more_as_a_group(name: &str) -> bool {
    let name = &*tidied(name);
    let is_address = name.starts_with('@')
        || name
            .split_once('@')
            .is_some_and(|(_, rest)| rest.contains(':'));
    let all = fold(name);
    is_address || all.is_empty() || sounds_official(name) || is_sentence(name)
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
