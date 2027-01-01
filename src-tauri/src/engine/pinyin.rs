//! Match full pinyin and initials at query time without a separate index.
//!
//! Match a contiguous run of characters in order. Each Han character consumes any reading or its initial.
//! Allow a partial final syllable. Other characters match themselves. Advance all readings in parallel.
//! A bitset tracks matched prefix lengths without enumerating or capping pronunciation combinations.

use pinyin::ToPinyinMulti;

/// Skip pinyin for longer queries (bitset width).
pub const MAX_NEEDLE: usize = 63;

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}' | '〇')
}

/// Does the name contain a Han character with a reading? Used for `F_PY`.
pub fn has_hanzi(name: &[u8]) -> bool {
    // Common Han characters start with a UTF-8 byte of at least 0xE3.
    if !name.iter().any(|&b| b >= 0xE3) {
        return false;
    }
    name.utf8_chunks()
        .flat_map(|chunk| chunk.valid().chars())
        .any(|c| is_cjk(c) && c.to_pinyin_multi().is_some())
}

/// Accept ASCII letters and digits within the length limit, with at least one letter.
pub fn is_pinyin_needle(needle: &[u8]) -> bool {
    (1..=MAX_NEEDLE).contains(&needle.len())
        && needle.iter().all(u8::is_ascii_alphanumeric)
        && needle.iter().any(u8::is_ascii_lowercase)
}

/// Match `reading` at `needle[at..]` and return newly reachable prefix lengths.
fn advance(needle: &[u8], at: usize, reading: &str) -> u64 {
    let rest = &needle[at..];
    // Input methods commonly use v for the library's ü.
    let spell = || {
        reading
            .chars()
            .map(|c| if c == 'ü' { b'v' } else { c as u8 })
    };
    let common = rest
        .iter()
        .zip(spell())
        .take_while(|(a, b)| **a == *b)
        .count();
    let len = reading.chars().count();
    let mut next = 0;
    if common >= 1 {
        next |= 1 << (at + 1);
    }
    if common == len {
        next |= 1 << (at + len);
    } else if common == rest.len() {
        // The query ends mid-syllable.
        next |= 1 << needle.len();
    }
    next
}

/// Lowercase `name` first. The `needle` must satisfy [`is_pinyin_needle`].
/// Return `true` only if the match used at least one Han character.
pub fn matches(name: &[u8], needle: &[u8]) -> bool {
    let done = 1u64 << needle.len();
    // Separate states by whether a Han character was used. Bit i means the first i query bytes matched.
    let (mut plain, mut hanzi) = (0u64, 0u64);
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            plain |= 1; // A match can start at any character.
            let (mut next_plain, mut next_hanzi) = (0u64, 0u64);
            let readings = if is_cjk(c) { c.to_pinyin_multi() } else { None };
            if let Some(readings) = readings {
                let mut states = plain | hanzi;
                while states != 0 {
                    let at = states.trailing_zeros() as usize;
                    states &= states - 1;
                    for reading in readings {
                        next_hanzi |= advance(needle, at, reading.plain());
                    }
                }
            } else {
                let mut utf8 = [0u8; 4];
                let bytes = c.encode_utf8(&mut utf8).as_bytes();
                for (states, next) in [(plain, &mut next_plain), (hanzi, &mut next_hanzi)] {
                    let mut states = states;
                    while states != 0 {
                        let at = states.trailing_zeros() as usize;
                        states &= states - 1;
                        if needle[at..].starts_with(bytes) {
                            *next |= 1 << (at + bytes.len());
                        }
                    }
                }
            }
            if next_hanzi & done != 0 {
                return true;
            }
            (plain, hanzi) = (next_plain & !done, next_hanzi);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, needle: &str) -> bool {
        matches(name.as_bytes(), needle.as_bytes())
    }

    #[test]
    fn full_pinyin_initials_and_mixes() {
        for needle in [
            "niandu",
            "ndbg",
            "niandubaogao",
            "ndbaogao",
            "dubg",
            "niandub",
            "nian",
        ] {
            assert!(hit("年度报告.pdf", needle), "{needle}");
        }
        for needle in ["niandg", "baogaon", "xyz", "pdf"] {
            assert!(!hit("年度报告.pdf", needle), "{needle}");
        }
        assert!(hit("报告v2终稿", "gaov2z"));
        assert!(hit("2026年总结", "2026nzj"));
        assert!(hit("女儿", "nver") && hit("女儿", "ne"));
    }

    #[test]
    fn every_reading_of_polyphones() {
        for needle in ["chongqing", "zhongqing", "cq", "zq"] {
            assert!(hit("重庆火锅", needle), "{needle}");
        }
        // Even long names with many readings need no expansion.
        assert!(hit(&"行长".repeat(40), "hangzhanghangchang"));
    }

    #[test]
    fn detects_hanzi_and_usable_needles() {
        assert!(has_hanzi("a中".as_bytes()));
        for name in ["plain.txt", "Ünï", "ひらがな", "한글", "。，"] {
            assert!(!has_hanzi(name.as_bytes()), "{name}");
        }
        assert!(is_pinyin_needle(b"nd2"));
        for needle in ["", "2026", "a b", "年", "a.b"] {
            assert!(!is_pinyin_needle(needle.as_bytes()), "{needle}");
        }
        assert!(!is_pinyin_needle(&[b'a'; 64]));
    }
}
