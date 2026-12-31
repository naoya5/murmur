//! Ephemeral, literal substring matching: no saved terms, synonyms, stemming or distance score.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Rank {
    Words,
    FoldedPhrase,
    LiteralPhrase,
}

pub(super) struct Query<'a> {
    literal: &'a str,
    folded: String,
    words: Vec<String>,
}

impl<'a> Query<'a> {
    pub(super) fn new(text: &'a str) -> Option<Self> {
        let literal = text.trim();
        if literal.is_empty() || literal.len() > 1024 || literal.chars().count() > 256 {
            return None;
        }
        let folded = fold(literal);
        let words: Vec<_> = folded.split_whitespace().map(str::to_owned).collect();
        if words.is_empty() || words.len() > 8 {
            return None;
        }
        Some(Self {
            literal,
            folded,
            words,
        })
    }

    pub(super) fn rank(&self, text: &str) -> Option<Rank> {
        let folded = fold(text);
        if folded.contains(&self.folded) {
            Some(if self.has_literal_match(text) {
                Rank::LiteralPhrase
            } else {
                Rank::FoldedPhrase
            })
        } else if self.words.len() > 1 && self.words.iter().all(|w| folded.contains(w)) {
            Some(Rank::Words)
        } else {
            None
        }
    }
    // A raw substring that STARTS/ENDS inside a composed kana is not a literal
    // occurrence, even when a separate position in the same turn matches after folding.
    fn has_literal_match(&self, text: &str) -> bool {
        let mut start = 0;
        while let Some(offset) = text[start..].find(self.literal) {
            let left = start + offset;
            let right = left + self.literal.len();
            let joins = |a: Option<char>, b: Option<char>| match (a, b) {
                (Some(a), Some(b)) => compose(fold_char(a), fold_char(b)).is_some(),
                _ => false,
            };
            if !joins(
                text[..left].chars().next_back(),
                self.literal.chars().next(),
            ) && !joins(
                self.folded.chars().next_back(),
                text[right..].chars().next(),
            ) {
                return true;
            }
            // Overlapping literal candidates can have different boundaries.
            start = left + self.literal.chars().next().map_or(1, char::len_utf8);
        }
        false
    }
}

// U+FF61..FF9F in Unicode order. Decomposed and halfwidth voice marks are
// composed ONLY with an eligible kana; e.g. か must not become a match for が.
const HALF_KANA: &[char; 63] = &[
    '。', '「', '」', '、', '・', 'ヲ', 'ァ', 'ィ', 'ゥ', 'ェ', 'ォ', 'ャ', 'ュ', 'ョ', 'ッ', 'ー',
    'ア', 'イ', 'ウ', 'エ', 'オ', 'カ', 'キ', 'ク', 'ケ', 'コ', 'サ', 'シ', 'ス', 'セ', 'ソ', 'タ',
    'チ', 'ツ', 'テ', 'ト', 'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ハ', 'ヒ', 'フ', 'ヘ', 'ホ', 'マ', 'ミ',
    'ム', 'メ', 'モ', 'ヤ', 'ユ', 'ヨ', 'ラ', 'リ', 'ル', 'レ', 'ロ', 'ワ', 'ン', '\u{3099}',
    '\u{309a}',
];

fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let c = fold_char(c);
        if matches!(c, '\u{3099}' | '\u{309a}')
            && let Some(previous) = out.chars().next_back()
            && let Some(voiced) = compose(previous, c)
        {
            out.pop();
            out.push(voiced);
        } else {
            out.push(c);
        }
    }
    out
}

fn fold_char(c: char) -> char {
    match c {
        '！'..='～' => ((c as u32 - 0xfee0) as u8 as char).to_ascii_lowercase(),
        'ぁ'..='ゖ' | 'ゝ'..='ゞ' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
        '｡'..='ﾟ' => HALF_KANA[c as usize - 0xff61],
        '\u{3000}' => ' ',
        _ => c.to_ascii_lowercase(),
    }
}

fn compose(c: char, mark: char) -> Option<char> {
    let cp = c as u32;
    let h = matches!(c, 'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ');
    match mark {
        '\u{309a}' if h => char::from_u32(cp + 2),
        '\u{3099}' if h || "カキクケコサシスセソタチツテトヽ".contains(c) => {
            char::from_u32(cp + 1)
        }
        '\u{3099}' if c == 'ウ' => Some('ヴ'),
        '\u{3099}' if ('ワ'..='ヲ').contains(&c) => char::from_u32(cp + 8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_rank_requires_the_same_occurrence_on_kana_boundaries() {
        for (q, text) in [("か", "か\u{3099} カ"), ("ﾊ", "ﾊﾟ ハ"), ("ﾞ", "ｶﾞ \u{3099}")]
        {
            assert!(Query::new(q).unwrap().rank(text) == Some(Rank::FoldedPhrase));
        }
        assert!(Query::new("か").unwrap().rank("か\u{3099} カ か") == Some(Rank::LiteralPhrase));
        assert!(Query::new("ﾞﾞ").unwrap().rank("ｶﾞﾞﾞ") == Some(Rank::LiteralPhrase));
    }

    #[test]
    fn matching_is_bounded_and_does_not_remove_meaningful_differences() {
        for (q, t) in [
            ("ｶﾞｲﾄﾞ", "か\u{3099}いど"),
            ("ヴ", "ｳﾞ"),
            ("ﾊﾟ", "は\u{309a}"),
            ("ヷ", "ﾜﾞ"),
            ("ABC123", "ａｂＣ１２３"),
        ] {
            assert!(Query::new(q).unwrap().rank(t) == Some(Rank::FoldedPhrase));
        }
        for (q, t) in [
            ("か", "が"),
            ("か", "か\u{3099}"),
            ("ﾊ", "ﾊﾟ"),
            ("は", "ぱ"),
            ("PR", "peer"),
            ("a_b", "a%b"),
            ("結果", "結末"),
        ] {
            assert!(Query::new(q).unwrap().rank(t).is_none());
        }
        let q = Query::new("API ガイド").unwrap();
        assert!(q.rank("API ガイドの完成") == Some(Rank::LiteralPhrase));
        assert!(q.rank("ＡＰＩ　ｶﾞｲﾄﾞ") == Some(Rank::FoldedPhrase));
        assert!(q.rank("がいどをapiに") == Some(Rank::Words));
        assert!(q.rank("がいどだけ").is_none());
        for s in ["", "　", "a b c d e f g h i", &"あ".repeat(257)] {
            assert!(Query::new(s).is_none());
        }
    }
}
