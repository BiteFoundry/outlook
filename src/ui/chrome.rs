//! Pure leaf UI text & geometry chrome helpers with zero dependency on `ui::app` or `ui::render`.

pub use bitefoundry_tui_chrome::truncate_width;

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
