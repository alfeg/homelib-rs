//! Which words count as similar: another grammatical ending or a typo.

/// Longest first, so that the whole ending is cut.
const ENDINGS: [&str; 41] = [
    "ыми", "ими", "ого", "его", "ому", "ему", "ами", "ями", "ая", "яя", "ое", "ее", "ие", "ые", "ый", "ий",
    "ой", "ей", "ым", "им", "ом", "ем", "ых", "их", "ую", "юю", "ам", "ям", "ах", "ях", "ов", "ев", "а", "я",
    "о", "е", "ы", "и", "у", "ю", "ь",
];
/// Shorter stems have too many unrelated words around them.
const MIN_STEM: usize = 4;
/// Longer words are never typed whole.
const MAX_LEN: usize = 32;

/// A query word prepared for comparing with many others. Words are already folded.
pub struct Pattern {
    chars: Vec<char>,
    stem: Option<String>,
    typos: usize,
}

impl Pattern {
    /// `None` when the word is too short to have similar ones.
    pub fn new(word: &str) -> Option<Self> {
        let chars: Vec<char> = word.chars().collect();
        // A number with another digit is another number, not a typo.
        if chars.len() > MAX_LEN || chars.iter().any(|c| c.is_numeric()) {
            return None;
        }
        let typos = match chars.len() {
            0..5 => 0,
            5..9 => 1,
            _ => 2,
        };
        let stem = stem(word).map(str::to_owned);
        (typos > 0 || stem.is_some()).then_some(Self { chars, stem, typos })
    }

    /// How close `term` is, below 1 for an exact match. `None` when it is a different word.
    pub fn closeness(&self, term: &str) -> Option<f32> {
        if self.stem.as_deref().is_some_and(|own| stem(term) == Some(own)) {
            return Some(0.5);
        }
        (self.typos > 0 && self.has_typo(term)).then_some(0.25)
    }

    /// Whether `term`, or its beginning, is the word with a few letters wrong, missing, extra or
    /// swapped.
    fn has_typo(&self, term: &str) -> bool {
        let n = self.chars.len();
        let mut letters = ['\0'; MAX_LEN + 3];
        let mut m = 0;
        for c in term.chars().take(n + self.typos) {
            letters[m] = c;
            m += 1;
        }
        if m + self.typos < n {
            return false;
        }
        let term_ends = term.chars().nth(m).is_none();
        // People rarely get the first letter wrong, and it separates unrelated words well.
        let first = usize::from(letters[0] != self.chars[0]);
        if first >= self.typos {
            return false;
        }
        let limit = self.typos - first;

        // Rows are letters of the term. Two previous rows are needed for swapped letters.
        let mut before = [0usize; MAX_LEN + 1];
        let mut previous = [0usize; MAX_LEN + 1];
        let mut current = [0usize; MAX_LEN + 1];
        for (i, cell) in previous.iter_mut().enumerate() {
            *cell = i;
        }
        for j in 1..=m {
            current[0] = j;
            let mut best = j;
            for i in 1..=n {
                let same = self.chars[i - 1] == letters[j - 1];
                let mut cost =
                    (previous[i - 1] + usize::from(!same)).min(previous[i] + 1).min(current[i - 1] + 1);
                if i > 1
                    && j > 1
                    && self.chars[i - 1] == letters[j - 2]
                    && self.chars[i - 2] == letters[j - 1]
                {
                    cost = cost.min(before[i - 2] + 1);
                }
                current[i] = cost;
                best = best.min(cost);
            }
            // An unfinished word must be right at its last letter. Otherwise dropping that letter
            // would count as a typo and let in every word that starts the same.
            let finished = j == m && term_ends;
            if current[n] <= limit && (finished || self.chars[n - 1] == letters[j - 1]) {
                return true;
            }
            if best > limit && j > 1 {
                return false;
            }
            before = previous;
            previous = current;
        }
        false
    }
}

/// The word without its grammatical ending.
fn stem(word: &str) -> Option<&str> {
    let stem = ENDINGS.iter().find_map(|ending| word.strip_suffix(ending)).unwrap_or(word);
    (stem.chars().count() >= MIN_STEM).then_some(stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn similar(word: &str, term: &str) -> bool {
        Pattern::new(word).is_some_and(|p| p.closeness(term).is_some())
    }

    #[test]
    fn other_endings_are_similar() {
        for (word, term) in [
            ("стругацкие", "стругацкий"),
            ("достоевского", "достоевский"),
            ("булгакова", "булгаков"),
            ("война", "войны"),
            ("мастером", "мастер"),
        ] {
            assert!(similar(word, term), "{word} {term}");
        }
    }

    #[test]
    fn typos_are_similar() {
        for (word, term) in [
            ("булгоков", "булгаков"),
            ("пелвин", "пелевин"),
            ("чеххов", "чехов"),
            ("пушикн", "пушкин"),
            ("дастоевс", "достоевский"),
            ("стругатский", "стругацкий"),
            ("азимав", "азимов"),
        ] {
            assert!(similar(word, term), "{word} {term}");
        }
    }

    #[test]
    fn different_words_are_not_similar() {
        for (word, term) in [
            ("гек", "чек"),
            ("том", "дом"),
            ("роман", "туман"),
            ("маска", "маскировка"),
            ("пушкин", "пушной"),
            ("1984а", "1985а"),
            ("булгаков", "б"),
            ("булгаков", ""),
        ] {
            assert!(!similar(word, term), "{word} {term}");
        }
        assert!(!similar(&"а".repeat(100), &"а".repeat(99)));
    }
}
