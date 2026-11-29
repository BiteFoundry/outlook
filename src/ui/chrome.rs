//! Pure leaf UI text & geometry chrome helpers with zero dependency on `ui::app` or `ui::render`.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if s.width() <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    let budget = max_w.saturating_sub(1);
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_width_handles_multibyte_unicode() {
        assert_eq!(truncate_width("αβγδε", 4), "αβγ…");
        assert_eq!(truncate_width("FullWidth：日本語", 12), "FullWidth：…");
        assert_eq!(truncate_width("abc", 5), "abc");
    }
}
