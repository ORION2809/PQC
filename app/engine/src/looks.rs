//! Names compared the way eyes compare them. The page has the same in `names.ts`, for all that it shows of a
//! chat. This is for the places where one name stands alone: the list of chats, a notification, the search.

use std::{collections::HashMap, sync::LazyLock};

use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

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
    ('o', "оο0σᴏօჿⲟꓳ०০೦౦"),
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
    matches!(one, '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe00}'..='\u{fe2f}')
}

/// The same for names that look the same. Nobody reads further than that.
pub(crate) fn fold(name: &str) -> String {
    let letters = name.chars().take(1000).nfkd();
    let letters = letters
        .flat_map(char::to_lowercase)
        .filter(|one| !is_on_any_letter(*one));
    let letters = letters.map(|one| LIKE.get(&one).copied().unwrap_or(one));
    // Without the blanks, points and what nobody sees.
    let plain: String = letters
        .filter(|one| one.is_alphanumeric() || is_combining_mark(*one))
        .collect();
    match plain.is_empty() {
        // Only of emoji, for example.
        true => name.nfkd().filter(|one| !one.is_whitespace()).collect(),
        false => plain,
    }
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

    #[test]
    fn names_that_look_the_same_are_the_same() {
        for (one, other) in [
            ("Alice", "Аlice"),
            ("Alice", "ALICE"),
            ("Ann", "Ánn"),
            ("Ann", "A\u{200b}nn "),
            ("Paul", "PauI"),
            ("Mia K.", "mia k"),
        ] {
            assert_eq!(fold(one), fold(other), "{one} {other}");
        }
        for (one, other) in [("Ann", "Anna"), ("🦊", "🐼"), ("రాము", "రమ"), ("Ben", "Bea")]
        {
            assert_ne!(fold(one), fold(other), "{one} {other}");
        }
        assert!(
            ["You", "yоu", "Y o u", "@ann:x.org", "Ann @ann:x"].map(passes_for_more) == [true; 5]
        );
        assert!(["Yousef", "ann@x.org", "Ann"].map(passes_for_more) == [false; 3]);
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
