//! Romaji to hiragana, the way common Japanese input methods do it: "nn" or
//! "n" before a consonant is ん, a doubled consonant is っ. No kanji.

/// Kana of each consonant with a, i, u, e, o; "-" where there is none.
const ROWS: &str = "\
k か き く け こ
 あ い う え お
s さ し す せ そ
t た ち つ て と
n な に ぬ ね の
h は ひ ふ へ ほ
m ま み む め も
y や - ゆ いぇ よ
r ら り る れ ろ
w わ うぃ - うぇ を
g が ぎ ぐ げ ご
z ざ じ ず ぜ ぞ
d だ ぢ づ で ど
b ば び ぶ べ ぼ
p ぱ ぴ ぷ ぺ ぽ
f ふぁ ふぃ ふ ふぇ ふぉ
j じゃ じ じゅ じぇ じょ
x ぁ ぃ ぅ ぇ ぉ
l ぁ ぃ ぅ ぇ ぉ
ky きゃ きぃ きゅ きぇ きょ
sy しゃ しぃ しゅ しぇ しょ
ty ちゃ ちぃ ちゅ ちぇ ちょ
ny にゃ にぃ にゅ にぇ にょ
hy ひゃ ひぃ ひゅ ひぇ ひょ
my みゃ みぃ みゅ みぇ みょ
ry りゃ りぃ りゅ りぇ りょ
gy ぎゃ ぎぃ ぎゅ ぎぇ ぎょ
zy じゃ じぃ じゅ じぇ じょ
jy じゃ じぃ じゅ じぇ じょ
dy ぢゃ ぢぃ ぢゅ ぢぇ ぢょ
by びゃ びぃ びゅ びぇ びょ
py ぴゃ ぴぃ ぴゅ ぴぇ ぴょ
sh しゃ し しゅ しぇ しょ
ch ちゃ ち ちゅ ちぇ ちょ
th てゃ てぃ てゅ てぇ てょ
dh でゃ でぃ でゅ でぇ でょ
xy ゃ - ゅ - ょ
ly ゃ - ゅ - ょ
ts - - つ - -
xt - - っ - -
lt - - っ - -";
const OTHERS: [(&str, &str); 5] = [("nn", "ん"), ("n'", "ん"), ("-", "ー"), (",", "、"), (".", "。")];

fn table() -> impl Iterator<Item = (String, &'static str)> {
    let rows = ROWS.lines().flat_map(|l| {
        let (consonant, kana) = l.split_once(' ').unwrap_or_default();
        kana.split(' ').zip("aiueo".chars()).filter(|(k, _)| *k != "-").map(move |(k, v)| (format!("{consonant}{v}"), k))
    });
    rows.chain(OTHERS.map(|(r, k)| (r.to_string(), k)))
}

/// Moves what is complete in `pending` (ASCII) to `out` as kana; the start
/// of a syllable stays.
pub fn convert(pending: &mut String, out: &mut String) {
    while let Some(first) = pending.chars().next() {
        if let Some((_, kana)) = table().find(|(r, _)| r == pending) {
            out.push_str(kana);
            pending.clear();
        } else if table().any(|(r, _)| r.starts_with(pending.as_str())) {
            return;
        } else {
            // Its first letter can't be part of a syllable with the rest.
            pending.remove(0);
            match first {
                'n' => out.push('ん'),
                c if c.is_ascii_lowercase() && pending.starts_with(c) => out.push('っ'),
                c => out.push(c),
            }
        }
    }
}

/// Ends the input: a last "n" is ん, any other rest stays as typed.
pub fn finish(pending: &mut String, out: &mut String) {
    out.push_str(if pending == "n" { "ん" } else { pending });
    pending.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> String {
        let (mut pending, mut out) = (String::new(), String::new());
        for c in s.chars() {
            pending.push(c);
            convert(&mut pending, &mut out);
        }
        finish(&mut pending, &mut out);
        out
    }

    #[test]
    fn words() {
        for (romaji, kana) in [
            ("kouen", "こうえん"),
            ("shinjukueki", "しんじゅくえき"),
            ("kitte", "きって"),
            ("onnnanohito", "おんなのひと"),
            ("hon'ya", "ほんや"),
            ("sannpo", "さんぽ"),
            ("kon,ro-ma.", "こん、ろーま。"),
            ("tsuzuki dhisuku", "つずき でぃすく"),
            ("chotto fuan 12", "ちょっと ふあん 12"),
            ("xtu", "っ"),
            ("A4 tonari", "A4 となり"),
            ("kq", "kq"),
            ("sh", "sh"),
        ] {
            assert_eq!(typed(romaji), kana, "{romaji}");
        }
    }

    #[test]
    fn every_entry_can_be_typed() {
        for (romaji, kana) in table() {
            assert_eq!(typed(&romaji), kana, "{romaji}");
        }
    }
}
