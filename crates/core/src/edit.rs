//! How much of a text changed between two versions, for the origin of a sent reply: a suggestion
//! sent as it was is 0.0, one rewritten from the first character to the last is 1.0.

/// Only the first `MAX_CHARS` characters of each text are compared, so the work is bounded
/// (at most `MAX_CHARS` squared steps) whatever a caller hands in.
pub const MAX_CHARS: usize = 2000;

/// The edit ratio of `after` against `before`: the Levenshtein distance (single character
/// inserts, deletes and swaps) divided by the length of the longer text, 0.0 to 1.0. Counted in
/// Unicode scalar values (`char`), never bytes, so a text in any script is measured by its
/// characters and no character is ever cut in half. Nothing is normalised: case, spaces and
/// punctuation count as written. Two empty texts are 0.0.
pub fn ratio(before: &str, after: &str) -> f32 {
    let a: Vec<char> = before.chars().take(MAX_CHARS).collect();
    let b: Vec<char> = after.chars().take(MAX_CHARS).collect();
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 0.0;
    }
    (distance(&a, &b) as f32 / longest as f32).clamp(0.0, 1.0)
}

/// Levenshtein distance with two rows, so memory is one row of the shorter side.
fn distance(a: &[char], b: &[char]) -> usize {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.is_empty() {
        return long.len();
    }
    let mut prev: Vec<usize> = (0..=short.len()).collect();
    let mut row = vec![0; short.len() + 1];
    for (i, x) in long.iter().enumerate() {
        row[0] = i + 1;
        for (j, y) in short.iter().enumerate() {
            let swap = prev[j] + usize::from(x != y);
            row[j + 1] = swap.min(prev[j + 1] + 1).min(row[j] + 1);
        }
        std::mem::swap(&mut prev, &mut row);
    }
    prev[short.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_text_is_zero_and_a_new_text_is_one() {
        assert_eq!(ratio("", ""), 0.0);
        assert_eq!(ratio("Thanks!", "Thanks!"), 0.0);
        assert_eq!(ratio("abc", "xyz"), 1.0);
        assert_eq!(ratio("", "abc"), 1.0);
        assert_eq!(ratio("abc", ""), 1.0);
    }

    #[test]
    fn a_small_edit_is_a_small_share_of_the_longer_text() {
        // One character swapped out of four.
        assert_eq!(ratio("abcd", "abxd"), 0.25);
        // Three added to seven: three edits over the ten of the longer text.
        assert_eq!(ratio("Thanks!", "Thanks a!!"), 0.3);
        assert_eq!(ratio("kitten", "sitting"), 3.0 / 7.0);
        // The order of the two texts does not matter.
        assert_eq!(ratio("sitting", "kitten"), 3.0 / 7.0);
    }

    #[test]
    fn characters_are_counted_not_bytes() {
        // Each of these is several bytes; one of three characters changed.
        assert_eq!(ratio("ভাই", "ভাক"), 1.0 / 3.0);
        assert_eq!(ratio("héllo", "hello"), 0.2);
        assert_eq!(ratio("🙂🙂", "🙂🙃"), 0.5);
    }

    #[test]
    fn long_texts_are_compared_by_their_start_only() {
        let long = "a".repeat(MAX_CHARS * 3);
        let other = format!("{}{}", "a".repeat(MAX_CHARS), "b".repeat(MAX_CHARS));
        // They differ only past the cap.
        assert_eq!(ratio(&long, &other), 0.0);
        let changed = format!("b{}", "a".repeat(MAX_CHARS * 2));
        assert!(ratio(&long, &changed) > 0.0);
    }
}
