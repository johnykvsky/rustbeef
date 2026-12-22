//! Text of unknown encoding, and the order people expect names in.

use std::cmp::Ordering;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::Encoding;

/// Decodes a cue sheet or playlist. `country` (like "pl") helps to tell similar encodings apart.
pub fn decode(bytes: &[u8], country: Option<&str>) -> String {
    if let Some((encoding, _)) = Encoding::for_bom(bytes) {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let encoding = detector.guess(country.map(str::as_bytes), Utf8Detection::Deny);
    encoding.decode_without_bom_handling(bytes).0.into_owned()
}

/// The country the user lives in, as far as the locale tells: "pl" for "pl_PL.UTF-8".
pub fn locale_country() -> Option<String> {
    country_from(|name| std::env::var(name).ok())
}

fn country_from(variable: impl Fn(&str) -> Option<String>) -> Option<String> {
    // Many people use their computer in English, but with the formats of their country.
    [
        "LC_ALL",
        "LC_ADDRESS",
        "LC_TIME",
        "LC_MONETARY",
        "LC_CTYPE",
        "LANG",
    ]
    .iter()
    .find_map(|name| country_of(&variable(name)?))
}

fn country_of(locale: &str) -> Option<String> {
    let (_, rest) = locale.split_once('_')?;
    let country: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
    (country.len() == 2).then(|| country.to_ascii_lowercase())
}

/// Ignores case, and puts "2" before "10".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (m, rest_a) = split_number(a);
            let (n, rest_b) = split_number(b);
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (rest_a, rest_b);
        } else {
            let order = x.to_lowercase().cmp(y.to_lowercase());
            if order != Ordering::Equal {
                return order;
            }
            (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
        }
    }
}

/// The digits without leading zeros, and what follows them.
fn split_number(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (s[..end].trim_start_matches('0'), &s[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        let text = "TITLE \"Zażółć gęślą jaźń\"\r\nPERFORMER \"Święty Mikołaj\"\r\n";
        assert_eq!(decode(text.as_bytes(), None), text);
        assert_eq!(decode(format!("\u{feff}{text}").as_bytes(), None), text);
        let (windows, _, _) = encoding_rs::WINDOWS_1250.encode(text);
        assert_eq!(decode(&windows, Some("pl")), text);
        let utf16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode(&utf16, None), text);
        // Little to go by: the country has to decide.
        let short = "PERFORMER \"Zespół\"\nTITLE \"Płyta\"\nTITLE \"Świt\"\nTITLE \"Łąka\"\n";
        let (windows, _, _) = encoding_rs::WINDOWS_1250.encode(short);
        assert_eq!(decode(&windows, Some("pl")), short);
        let russian = "TITLE \"Группа крови\"\r\nPERFORMER \"Кино\"\r\n";
        let (windows, _, _) = encoding_rs::WINDOWS_1251.encode(russian);
        assert_eq!(decode(&windows, Some("ru")), russian);
        assert_eq!(decode(&windows, None), russian);
    }

    #[test]
    fn countries() {
        assert_eq!(country_of("pl_PL.UTF-8").as_deref(), Some("pl"));
        assert_eq!(country_of("C.UTF-8"), None);
        assert_eq!(country_of("C"), None);
        let from = |set: &[(&str, &str)]| {
            country_from(|name| {
                set.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            })
        };
        assert_eq!(
            from(&[("LANG", "en_US.UTF-8"), ("LC_TIME", "pl_PL.UTF-8")]).as_deref(),
            Some("pl")
        );
        assert_eq!(
            from(&[("LANG", "de_DE.UTF-8"), ("LC_ALL", "")]).as_deref(),
            Some("de")
        );
        assert_eq!(from(&[]), None);
    }

    #[test]
    fn natural_order() {
        let mut names = [
            "10 b",
            "2 b",
            "a",
            "02 a",
            "B",
            "1",
            "Track 1",
            "track 01b",
            "",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            [
                "",
                "1",
                "02 a",
                "2 b",
                "10 b",
                "a",
                "B",
                "Track 1",
                "track 01b"
            ]
        );
    }
}
