//! Counting the lines that differ between two texts.

/// The most lines for which two texts are compared line by line, as the product of their sizes.
const MAX_DIFF_CELLS: usize = 4_000_000;

/// The lines added and removed between two texts. Lines shared at the start and at the end are
/// skipped. The lines in between are compared by longest common subsequence, or counted as
/// replaced when there are too many.
pub fn line_stats(old: &str, new: &str) -> (usize, usize) {
    let before: Vec<&str> = old.lines().collect();
    let after: Vec<&str> = new.lines().collect();
    let head = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let tail = before[head..]
        .iter()
        .rev()
        .zip(after[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let before = &before[head..before.len() - tail];
    let after = &after[head..after.len() - tail];
    if before.is_empty() || after.is_empty() || before.len() * after.len() > MAX_DIFF_CELLS {
        return (after.len(), before.len());
    }
    let mut row = vec![0usize; after.len() + 1];
    for a in before {
        let mut diagonal = 0;
        for (at, b) in after.iter().enumerate() {
            let above = row[at + 1];
            row[at + 1] = if a == b {
                diagonal + 1
            } else {
                above.max(row[at])
            };
            diagonal = above;
        }
    }
    let common = row[after.len()];
    (after.len() - common, before.len() - common)
}
