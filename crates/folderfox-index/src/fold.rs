//! Unicode diacritic folding and EN<->RU keyboard layout fallback for search
//! and natural sorting.
//!
//! Implemented without extra crates so both `folderfox-index` and
//! `folderfox-engine` share one zero-dependency normalizer.

/// Returns whether `ch` is a Unicode combining diacritical mark stripped
/// during search folding.
#[inline]
fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Maps a precomposed lowercased accented letter to its folded base string.
fn fold_precomposed(ch: char) -> Option<&'static str> {
    Some(match ch {
        // Cyrillic
        'ё' => "\u{0435}",

        // Latin-1 Supplement
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => "a",
        'æ' => "ae",
        'ç' => "c",
        'è' | 'é' | 'ê' | 'ë' => "e",
        'ì' | 'í' | 'î' | 'ï' => "i",
        'ð' => "d",
        'ñ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
        'ù' | 'ú' | 'û' | 'ü' => "u",
        'ý' | 'ÿ' => "y",
        'ß' => "ss",

        // Latin Extended-A
        'ā' | 'ă' | 'ą' => "a",
        'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' => "d",
        'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ń' | 'ņ' | 'ň' | 'ŉ' => "n",
        'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ţ' | 'ť' | 'ŧ' => "t",
        'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",

        // Common Latin Extended-B
        'ș' => "s",
        'ț' => "t",
        'ơ' => "o",
        'ư' => "u",

        // Latin Extended Additional (Vietnamese vowels)
        'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => "a",
        'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' => "e",
        'ỉ' | 'ị' => "i",
        'ọ' | 'ỏ' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => "o",
        'ụ' | 'ủ' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => "u",
        'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",

        // Greek accented vowels and final sigma
        'ά' => "α",
        'έ' => "ε",
        'ή' => "η",
        'ί' | 'ΐ' | 'ϊ' => "ι",
        'ό' => "ο",
        'ύ' | 'ΰ' | 'ϋ' => "υ",
        'ώ' => "ω",
        'ς' => "σ",

        _ => return None,
    })
}

/// Folds text for diacritic- and case-insensitive search and sorting.
///
/// Lowercases the string, strips Unicode combining marks (preserving NFD `й`),
/// maps common precomposed accented characters to their base forms, and maps
/// Cyrillic `ё` to `е`.
pub fn fold_for_search(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_cyrillic_i = false;
    for ch in s.chars() {
        if is_combining_mark(ch) {
            // Preserve Cyrillic NFD `и` + combining breve as `й` so words like
            // `май` do not collapse into `маи`.
            if ch == '\u{0306}' && prev_cyrillic_i {
                out.pop();
                out.push('й');
            }
            prev_cyrillic_i = false;
            continue;
        }
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
            prev_cyrillic_i = false;
            continue;
        }
        for lower in ch.to_lowercase() {
            if is_combining_mark(lower) {
                continue;
            }
            if let Some(base) = fold_precomposed(lower) {
                out.push_str(base);
                prev_cyrillic_i = false;
            } else {
                out.push(lower);
                prev_cyrillic_i = lower == 'и';
            }
        }
    }
    out
}

#[inline]
fn map_en_to_ru(ch: char) -> Option<char> {
    Some(match ch {
        'q' => 'й', 'Q' => 'Й',
        'w' => 'ц', 'W' => 'Ц',
        'e' => 'у', 'E' => 'У',
        'r' => 'к', 'R' => 'К',
        't' => 'е', 'T' => 'Е',
        'y' => 'н', 'Y' => 'Н',
        'u' => 'г', 'U' => 'Г',
        'i' => 'ш', 'I' => 'Ш',
        'o' => 'щ', 'O' => 'Щ',
        'p' => 'з', 'P' => 'З',
        '[' => 'х', '{' => 'Х',
        ']' => 'ъ', '}' => 'Ъ',
        'a' => 'ф', 'A' => 'Ф',
        's' => 'ы', 'S' => 'Ы',
        'd' => 'в', 'D' => 'В',
        'f' => 'а', 'F' => 'А',
        'g' => 'п', 'G' => 'П',
        'h' => 'р', 'H' => 'Р',
        'j' => 'о', 'J' => 'О',
        'k' => 'л', 'K' => 'Л',
        'l' => 'д', 'L' => 'Д',
        ';' => 'ж', ':' => 'Ж',
        '\'' => 'э', '\u{0022}' => 'Э',
        'z' => 'я', 'Z' => 'Я',
        'x' => 'ч', 'X' => 'Ч',
        'c' => 'с', 'C' => 'С',
        'v' => 'м', 'V' => 'М',
        'b' => 'и', 'B' => 'И',
        'n' => 'т', 'N' => 'Т',
        'm' => 'ь', 'M' => 'Ь',
        ',' => 'б', '<' => 'Б',
        '.' => 'ю', '>' => 'Ю',
        '`' => 'ё', '~' => 'Ё',
        _ => return None,
    })
}

#[inline]
fn map_ru_to_en(ch: char) -> Option<char> {
    Some(match ch {
        'й' => 'q', 'Й' => 'Q',
        'ц' => 'w', 'Ц' => 'W',
        'у' => 'e', 'У' => 'E',
        'к' => 'r', 'К' => 'R',
        'е' => 't', 'Е' => 'T',
        'н' => 'y', 'Н' => 'Y',
        'г' => 'u', 'Г' => 'U',
        'ш' => 'i', 'Ш' => 'I',
        'щ' => 'o', 'Щ' => 'O',
        'з' => 'p', 'З' => 'P',
        'х' => '[', 'Х' => '{',
        'ъ' => ']', 'Ъ' => '}',
        'ф' => 'a', 'Ф' => 'A',
        'ы' => 's', 'Ы' => 'S',
        'в' => 'd', 'В' => 'D',
        'а' => 'f', 'А' => 'F',
        'п' => 'g', 'П' => 'G',
        'р' => 'h', 'Р' => 'H',
        'о' => 'j', 'О' => 'J',
        'л' => 'k', 'Л' => 'K',
        'д' => 'l', 'Д' => 'L',
        'ж' => ';', 'Ж' => ':',
        'э' => '\'', 'Э' => '\u{0022}',
        'я' => 'z', 'Я' => 'Z',
        'ч' => 'x', 'Ч' => 'X',
        'с' => 'c', 'С' => 'C',
        'м' => 'v', 'М' => 'V',
        'и' => 'b', 'И' => 'B',
        'т' => 'n', 'Т' => 'N',
        'ь' => 'm', 'Ь' => 'M',
        'б' => ',', 'Б' => '<',
        'ю' => '.', 'Ю' => '>',
        'ё' => '`', 'Ё' => '~',
        _ => return None,
    })
}

/// Flips text typed in the wrong EN (QWERTY) or RU (ЙЦУКЕН) keyboard layout.
///
/// Returns `Some(flipped)` only when at least one character maps.
pub fn flip_en_ru_layout(s: &str) -> Option<String> {
    let has_latin = s.chars().any(|c| c.is_ascii_alphabetic());
    let has_cyrillic = s.chars().any(|c| map_ru_to_en(c).is_some());
    // When the query is purely Cyrillic plus punctuation, keep ASCII
    // punctuation literal instead of turning `.` into `ю`.
    let map_ascii_punct = !(has_cyrillic && !has_latin);

    let mut out = String::with_capacity(s.len());
    let mut changed = false;
    for ch in s.chars() {
        if let Some(ru) = map_ru_to_en(ch) {
            out.push(ru);
            changed = true;
        } else if ch.is_ascii_alphabetic() {
            if let Some(cyr) = map_en_to_ru(ch) {
                out.push(cyr);
                changed = true;
            } else {
                out.push(ch);
            }
        } else if map_ascii_punct {
            if let Some(cyr) = map_en_to_ru(ch) {
                out.push(cyr);
                changed = true;
            } else {
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_handles_ascii_diacritics_and_yo() {
        assert_eq!(fold_for_search("Hello.TXT"), "hello.txt");
        assert_eq!(fold_for_search("Café"), "cafe");
        assert_eq!(fold_for_search("Cafe\u{0301}"), "cafe");
        assert_eq!(fold_for_search("naïve résumé"), "naive resume");
        assert_eq!(fold_for_search("Über Straße"), "uber strasse");
        assert_eq!(fold_for_search("Łódź Żółć"), "lodz zolc");
        assert_eq!(fold_for_search("İstanbul"), "istanbul");
        assert_eq!(fold_for_search("ОТЧЁТ"), "отчет");
        assert_eq!(fold_for_search("е\u{0308}ж"), "еж");
        // NFD Cyrillic `й` must stay `й`.
        assert_eq!(fold_for_search("маи\u{0306}"), "май");
        assert_eq!(fold_for_search("ΟΔΟΣ"), "οδοσ");
        assert_eq!(fold_for_search("οδος"), "οδοσ");
    }

    #[test]
    fn flip_layout_round_trips_and_skips_unmapped() {
        assert_eq!(flip_en_ru_layout("ghbdtn"), Some("привет".to_string()));
        assert_eq!(flip_en_ru_layout("Ghbdtn"), Some("Привет".to_string()));
        assert_eq!(flip_en_ru_layout("руддщ"), Some("hello".to_string()));
        assert_eq!(flip_en_ru_layout("РУДДЩ"), Some("HELLO".to_string()));
        assert_eq!(flip_en_ru_layout("jnxtn"), Some("отчет".to_string()));
        assert_eq!(flip_en_ru_layout(",fh"), Some("бар".to_string()));
        assert_eq!(flip_en_ru_layout(".hbcn"), Some("юрист".to_string()));
        assert_eq!(flip_en_ru_layout("руддщ."), Some("hello.".to_string()));
        assert_eq!(flip_en_ru_layout("12345"), None);
        assert_eq!(flip_en_ru_layout("   ---   "), None);
        assert_eq!(flip_en_ru_layout(""), None);
    }
}
