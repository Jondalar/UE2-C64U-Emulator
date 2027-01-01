//! The C64 text screen as text, as C64RE reads it (src/project-knowledge/region.ts): a screen code per cell, matched
//! per row, case-insensitively, with runs of whitespace collapsed.

pub const SCREEN_COLS: usize = 40;
pub const SCREEN_ROWS: usize = 25;

/// Screen codes 0-31 are `@ A-Z [ £ ] ↑ ←`, 32-63 are ASCII, the rest (and the reverse half) a space.
pub fn screen_code_to_char(code: u8) -> char {
    const LOW: [char; 32] = [
        '@', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U',
        'V', 'W', 'X', 'Y', 'Z', '[', '£', ']', '↑', '←',
    ];
    let c = code & 0x7f;
    match c {
        0..=31 => LOW[usize::from(c)],
        32..=63 => char::from(c),
        _ => ' ',
    }
}

/// The codes as rows of `cols` characters (the last row may be shorter).
pub fn rows(codes: &[u8], cols: usize) -> Vec<String> {
    codes.chunks(cols.max(1)).map(|row| row.iter().map(|&c| screen_code_to_char(c)).collect()).collect()
}

/// Whitespace runs collapsed to one space, trimmed, upper-cased.
pub fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase()
}

/// Whether one row shows `needle`; an empty needle is never shown.
pub fn shows(codes: &[u8], needle: &str, cols: usize) -> bool {
    let want = normalize(needle);
    !want.is_empty() && rows(codes, cols).iter().any(|row| normalize(row).contains(&want))
}

/// The first `n` non-empty rows, right-trimmed, joined by " / " — what a failed check says it saw.
pub fn shown(codes: &[u8], cols: usize, n: usize) -> String {
    rows(codes, cols).iter().map(|r| r.trim_end().to_string()).filter(|r| !r.is_empty()).take(n).collect::<Vec<_>>().join(" / ")
}

/// FNV-1a, 64 bits, over a frame's colour indices (C64RE's `fnv1a` for "the screen is still").
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_per_row() {
        let mut codes = vec![0x20u8; 80];
        for (i, c) in "READY.".bytes().enumerate() {
            codes[i] = if c.is_ascii_uppercase() { c - 0x40 } else { c };
        }
        assert!(shows(&codes, "ready.", 40));
        assert!(!shows(&codes, "   ", 40));
        assert_eq!(shown(&codes, 40, 6), "READY.");
        // A word split over the right edge is not the word.
        let mut split = vec![0x20u8; 80];
        split[38] = 16; // P
        split[39] = 18; // R
        split[40] = 5; // E
        assert!(!shows(&split, "PRE", 40));
    }
}
