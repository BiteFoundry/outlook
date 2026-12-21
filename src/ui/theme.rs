//! Semantic multi-depth color & style tokens for the Microsoft Outlook TUI.
//!
//! Embeds [`bitefoundry_theme::SemanticStyles`] via [`Deref`] so all 29 shared color tokens and
//! semantic style helpers (`border_style`, `title`, `nav_selection`, `muted_style`, `subtle_style`,
//! `accent_style`, `subject_style`, `code_style`, `quote_style`, `author`, etc.) are inherited
//! directly while keeping Outlook-specific roles and legacy preset parity locally.

use std::ops::Deref;
use std::path::Path;

use bitefoundry_theme::{
    BrandAccent, NamedThemeResolution, SemanticStyles, TerminalColorTier, ThemeTokens,
};
use ratatui::style::{Color, Style};

use crate::config::ThemePreset;

/// Microsoft Outlook native brand DNA overlay: Outlook Blue (`#0078D4` light / `#4BA0E8` dark)
/// paired with Fluent Teal secondary and Fluent Indigo tertiary accents.
pub const OUTLOOK_BRAND: BrandAccent = BrandAccent {
    primary_light: Color::Rgb(0, 120, 212),
    primary_dark: Color::Rgb(75, 160, 232),
    secondary_light: Color::Rgb(0, 120, 123),
    secondary_dark: Color::Rgb(79, 209, 197),
    tertiary_light: Color::Rgb(92, 45, 145),
    tertiary_dark: Color::Rgb(180, 160, 255),
    pill_fg_light: Color::Rgb(0, 120, 212),
    pill_bg_light: Color::Rgb(222, 236, 249),
    pill_fg_dark: Color::Rgb(108, 184, 246),
    pill_bg_dark: Color::Rgb(27, 52, 77),
    pill_hover_fg_light: Color::Rgb(255, 255, 255),
    pill_hover_bg_light: Color::Rgb(0, 120, 212),
    pill_hover_fg_dark: Color::Rgb(15, 24, 36),
    pill_hover_bg_dark: Color::Rgb(75, 160, 232),
    selected_fg_light: Color::Rgb(0, 69, 120),
    selected_bg_light: Color::Rgb(222, 236, 249),
    selected_fg_dark: Color::Rgb(230, 242, 252),
    selected_bg_dark: Color::Rgb(29, 57, 84),
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub styles: SemanticStyles,
    // Outlook-specific roles & legacy-compatible aliases used across TUI views/overlays
    pub bg_mention_me: Color,
    pub bg_reaction_me: Color,
    pub fg_mention_me: Color,
    pub own: Color,
    pub unread: Color,
    pub unread_divider: Color,
    pub reply: Color,
    pub date_separator: Color,
    pub toast: Color,
    pub code_bg: Color,
    pub subject: Color,
    pub fg: Color,
    pub muted: Color,
}

impl Deref for Theme {
    type Target = SemanticStyles;

    fn deref(&self) -> &Self::Target {
        &self.styles
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::midnight_dark()
    }
}

impl Theme {
    /// Builds an Outlook TUI [`Theme`] from shared [`bitefoundry_theme::ThemeTokens`],
    /// attaching [`OUTLOOK_BRAND`] DNA via [`SemanticStyles::with_brand_accent`].
    pub fn from_tokens(t: &ThemeTokens) -> Self {
        let styles = SemanticStyles::with_brand_accent(t.clone(), OUTLOOK_BRAND);
        let resolved = styles.tokens();
        let (bg_mention_me, bg_reaction_me, fg_mention_me) = if resolved.no_color {
            (Color::Reset, Color::Reset, Color::Reset)
        } else if resolved.ansi16_only {
            (Color::Yellow, Color::Blue, Color::Black)
        } else if resolved.is_light {
            (
                Color::Rgb(255, 243, 205),
                Color::Rgb(215, 231, 255),
                Color::Rgb(124, 45, 18),
            )
        } else {
            (
                Color::Rgb(59, 46, 30),
                Color::Rgb(36, 52, 77),
                resolved.warning,
            )
        };
        let own = resolved.accent_soft;
        let unread = resolved.tag_fg;
        let unread_divider = resolved.error;
        let reply = resolved.accent;
        let date_separator = resolved.divider;
        let toast = resolved.toast_color();
        let code_bg = resolved.bg_code;
        let subject = resolved.accent_soft;
        let fg = resolved.fg_primary;
        let muted = resolved.fg_muted;
        Self {
            styles,
            bg_mention_me,
            bg_reaction_me,
            fg_mention_me,
            own,
            unread,
            unread_divider,
            reply,
            date_separator,
            toast,
            code_bg,
            subject,
            fg,
            muted,
        }
    }

    /// Projects this [`Theme`] back into [`bitefoundry_theme::ThemeTokens`] (e.g. for rendering
    /// the live-preview `ThemePicker` modal).
    pub fn to_tokens(&self) -> ThemeTokens {
        self.styles.tokens().clone()
    }

    /// Resolves the active theme with precedence:
    /// 1. `NO_COLOR` env var (if set and non-empty)
    /// 2. `cli_override` (`--theme <name>`)
    /// 3. `theme_name` (`config.toml` `theme_name`)
    /// 4. Legacy `preset` via [`Theme::detect`]
    pub fn resolve_theme(
        preset: ThemePreset,
        theme_name: Option<&str>,
        cli_override: Option<&str>,
        config_dir: &Path,
    ) -> Self {
        match bitefoundry_theme::resolve_named_theme(cli_override, theme_name, config_dir) {
            NamedThemeResolution::NoColor => Self::no_color(),
            NamedThemeResolution::Auto => Self::detect(ThemePreset::Auto),
            NamedThemeResolution::Resolved(tokens) => Self::from_tokens(&tokens),
            NamedThemeResolution::Unresolved => Self::detect(preset),
        }
    }

    /// Detects terminal color capabilities when `preset == ThemePreset::Auto`, or applies explicit preset.
    pub fn detect(preset: ThemePreset) -> Self {
        Self::detect_with_env(
            preset,
            bitefoundry_theme::is_no_color_env(),
            bitefoundry_theme::detect_terminal_tier(),
        )
    }

    pub(crate) fn detect_with_env(
        preset: ThemePreset,
        no_color_env: bool,
        tier: TerminalColorTier,
    ) -> Self {
        if no_color_env {
            return Self::no_color();
        }
        match preset {
            ThemePreset::Dark => Self::midnight_dark(),
            ThemePreset::Light => Self::daylight_light(),
            ThemePreset::Ansi256 => Self::ansi256(),
            ThemePreset::Ansi16 => Self::ansi16(),
            ThemePreset::NoColor => Self::no_color(),
            ThemePreset::Auto => match tier {
                TerminalColorTier::TrueColor => Self::midnight_dark(),
                TerminalColorTier::Ansi256 => Self::ansi256(),
                TerminalColorTier::Ansi16 => Self::ansi16(),
                TerminalColorTier::NoColor => Self::no_color(),
            },
        }
    }

    pub fn midnight_dark() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::midnight_dark().with_transparent_canvas());
        theme.own = Color::Rgb(125, 207, 255);
        theme.fg_mention_me = Color::Rgb(255, 203, 107);
        theme
    }

    pub fn daylight_light() -> Self {
        let mut theme =
            Self::from_tokens(&bitefoundry_theme::daylight_light().with_transparent_canvas());
        theme.own = Color::Rgb(11, 114, 133);
        theme.unread = Color::Rgb(103, 65, 217);
        theme.unread_divider = Color::Rgb(224, 49, 49);
        theme
    }

    pub fn ansi256() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi256());
        theme.bg_mention_me = Color::Indexed(58);
        theme.bg_reaction_me = Color::Indexed(24);
        theme.fg_mention_me = Color::Indexed(221);
        theme.own = Color::Indexed(81);
        theme.reply = Color::Indexed(75);
        theme
    }

    pub fn ansi16() -> Self {
        let mut theme = Self::from_tokens(&bitefoundry_theme::ansi16());
        theme.unread_divider = Color::LightRed;
        theme.reply = Color::Blue;
        theme
    }

    pub fn no_color() -> Self {
        Self::from_tokens(&bitefoundry_theme::no_color())
    }

    /// Non-destructive selection style: tints background without clobbering child span foreground colors!
    pub fn selection(&self) -> Style {
        self.styles.row_selection_style()
    }

    /// Maps Microsoft Graph presence availability to a colorblind-safe glyph and color.
    pub fn presence_indicator(&self, availability: Option<&str>) -> (&'static str, Color) {
        self.presence_indicator_for_icons(availability, &bitefoundry_tui_chrome::UNICODE_ICONS)
    }

    /// Maps Microsoft Graph presence availability using the active [`bitefoundry_tui_chrome::IconSet`].
    pub fn presence_indicator_for_icons(
        &self,
        availability: Option<&str>,
        icons: &bitefoundry_tui_chrome::IconSet,
    ) -> (&'static str, Color) {
        if icons.is_ascii() {
            match availability {
                Some("Available" | "AvailableIdle") => ("@", self.success),
                Some("Busy" | "BusyIdle") => ("#", self.error),
                Some("DoNotDisturb") => ("x", self.error),
                Some("Away" | "BeRightBack") => ("~", self.warning),
                _ => ("o", self.fg_muted),
            }
        } else {
            match availability {
                Some("Available" | "AvailableIdle") => ("●", self.success),
                Some("Busy" | "BusyIdle") => ("●", self.error),
                Some("DoNotDisturb") => ("⊘", self.error),
                Some("Away" | "BeRightBack") => ("◐", self.warning),
                _ => ("○", self.fg_muted),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn author_colors_are_stable_and_empty_safe() {
        let theme = Theme::default();
        assert_eq!(
            theme.author("alice@contoso.com"),
            theme.author("alice@contoso.com")
        );
        let _ = theme.author("");
    }

    #[test]
    fn presence_indicators_map_teams_states_with_accessible_glyphs() {
        let theme = Theme::default();
        assert_eq!(
            theme.presence_indicator(Some("Available")),
            ("●", theme.success)
        );
        assert_eq!(theme.presence_indicator(Some("Busy")), ("●", theme.error));
        assert_eq!(
            theme.presence_indicator(Some("DoNotDisturb")),
            ("⊘", theme.error)
        );
        assert_eq!(theme.presence_indicator(Some("Away")), ("◐", theme.warning));
        assert_eq!(
            theme.presence_indicator(Some("Offline")),
            ("○", theme.fg_muted)
        );
        assert_eq!(theme.presence_indicator(None), ("○", theme.fg_muted));
    }

    #[test]
    fn selection_preserves_child_foreground_and_border_uses_accents() {
        let theme = Theme::default();
        assert_eq!(theme.selection().fg, None);
        assert_eq!(theme.selection().bg, Some(theme.bg_selected));
        assert_ne!(theme.border_style(true).fg, theme.border_style(false).fg);
    }

    #[test]
    fn presets_construct_cleanly() {
        let tier = TerminalColorTier::TrueColor;
        for preset in [
            ThemePreset::Dark,
            ThemePreset::Light,
            ThemePreset::Ansi256,
            ThemePreset::Ansi16,
            ThemePreset::NoColor,
            ThemePreset::Auto,
        ] {
            let theme = Theme::detect_with_env(preset, false, tier);
            assert_eq!(theme.no_color, preset == ThemePreset::NoColor, "{preset:?}");
            if preset == ThemePreset::Ansi16 {
                assert!(theme.ansi16_only);
            }
            assert!(
                Theme::detect_with_env(preset, true, tier).no_color,
                "{preset:?}"
            );
        }
    }

    #[test]
    fn from_tokens_and_to_tokens_preserve_semantic_roles() {
        let mocha_tokens = bitefoundry_theme::catppuccin_mocha();
        let mocha = Theme::from_tokens(&mocha_tokens);
        assert!(!mocha.no_color);
        assert!(!mocha.ansi16_only);
        assert_eq!(mocha.bg_canvas, mocha_tokens.bg_canvas);
        assert_eq!(mocha.bg_sidebar, mocha_tokens.bg_sidebar);
        assert_eq!(mocha.accent, mocha_tokens.accent);
        assert_eq!(mocha.fg_primary, mocha_tokens.fg_primary);
        assert_eq!(mocha.unread, mocha_tokens.tag_fg);
        assert_eq!(mocha.toast, mocha_tokens.accent_soft);
        let projected = mocha.to_tokens();
        assert_eq!(projected.bg_canvas, mocha_tokens.bg_canvas);
        assert_eq!(projected.accent, mocha_tokens.accent);
        assert_eq!(projected.fg_primary, mocha_tokens.fg_primary);
        assert!(!projected.is_light);

        let paper_tokens = bitefoundry_theme::warm_paper();
        let paper = Theme::from_tokens(&paper_tokens);
        assert_eq!(paper.toast, paper_tokens.accent);
        assert!(paper.to_tokens().is_light);

        let term_tokens = bitefoundry_theme::terminal_default();
        let term = Theme::from_tokens(&term_tokens);
        assert!(!term.no_color);
        assert_eq!(term.bg_canvas, Color::Reset);
        assert_eq!(term.bg_sidebar, Color::Reset);
        assert_eq!(term.fg_primary, Color::Reset);

        let mono = Theme::from_tokens(&bitefoundry_theme::no_color());
        assert!(mono.no_color);
        assert_eq!(mono.bg_mention_me, Color::Reset);
        assert_eq!(mono.fg_mention_me, Color::Reset);
    }

    #[test]
    fn resolve_theme_supports_builtins_default_custom_toml_cli_override_and_no_color() {
        let _lock = crate::config::TEST_ENV_LOCK.blocking_lock();
        let _env = crate::config::EnvVarGuard::set(&[("NO_COLOR", None)]);

        let dir = tempfile::tempdir().unwrap();
        let themes_dir = dir.path().join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        std::fs::write(
            themes_dir.join("solar-flare.toml"),
            "name = \"Solar Flare\"\nbase = \"dracula\"\naccent = \"#ff9900\"\n",
        )
        .unwrap();

        // 1. Built-in theme by canonical ID or alias
        let tokyo = Theme::resolve_theme(ThemePreset::Auto, Some("tokyo_night"), None, dir.path());
        assert_eq!(tokyo.accent, bitefoundry_theme::tokyo_night().accent);

        // 2. Terminal Inherit `default`
        let term = Theme::resolve_theme(ThemePreset::Dark, Some("default"), None, dir.path());
        assert!(!term.no_color);
        assert_eq!(term.bg_canvas, Color::Reset);
        assert_eq!(term.bg_sidebar, Color::Reset);
        assert_eq!(term.fg_primary, Color::Reset);

        // 3. User drop-in `.toml` theme in tempdir
        let custom = Theme::resolve_theme(ThemePreset::Dark, Some("solar-flare"), None, dir.path());
        assert_eq!(custom.accent, Color::Rgb(255, 153, 0));
        assert_eq!(custom.bg_canvas, bitefoundry_theme::dracula().bg_canvas);

        // 4. `--theme` CLI override takes precedence over `config.theme_name`
        let cli_wins = Theme::resolve_theme(
            ThemePreset::Dark,
            Some("solar-flare"),
            Some("nord"),
            dir.path(),
        );
        assert_eq!(cli_wins.accent, bitefoundry_theme::nord().accent);

        // 5. Legacy preset fallback when neither `theme_name` nor `cli_override` is set
        let legacy_dark = Theme::resolve_theme(ThemePreset::Dark, None, None, dir.path());
        assert_eq!(legacy_dark.bg_canvas, Color::Reset);
        assert_eq!(legacy_dark.bg_sidebar, Theme::midnight_dark().bg_sidebar);

        // 6. `NO_COLOR` overrides everything
        let _no_color = crate::config::EnvVarGuard::set(&[("NO_COLOR", Some("1"))]);
        let mono = Theme::resolve_theme(
            ThemePreset::Dark,
            Some("solar-flare"),
            Some("nord"),
            dir.path(),
        );
        assert!(mono.no_color);
        assert_eq!(mono.accent, Color::Reset);
    }

    #[test]
    fn outlook_brand_accent_overlays_neutral_presets_and_preserves_colored_themes() {
        let ed_light = Theme::from_tokens(&bitefoundry_theme::editorial_light());
        assert_eq!(ed_light.accent, Color::Rgb(0, 120, 212));
        assert_eq!(ed_light.border_focus, OUTLOOK_BRAND.primary_light);
        assert_eq!(ed_light.styles.brand_accent(), Some(&OUTLOOK_BRAND));

        let ed_dark = Theme::from_tokens(&bitefoundry_theme::editorial_dark());
        assert_eq!(ed_dark.accent, Color::Rgb(75, 160, 232));
        assert_eq!(ed_dark.border_focus, OUTLOOK_BRAND.primary_dark);
        assert_eq!(ed_dark.styles.brand_accent(), Some(&OUTLOOK_BRAND));

        let term = Theme::from_tokens(&bitefoundry_theme::terminal_default());
        assert_eq!(term.accent, Color::Rgb(75, 160, 232));
        assert_eq!(term.bg_canvas, Color::Reset);

        // Full colored presets retain their native accents while still exposing OUTLOOK_BRAND helpers.
        let tokyo_raw = bitefoundry_theme::tokyo_night();
        let tokyo = Theme::from_tokens(&tokyo_raw);
        assert_eq!(tokyo.accent, tokyo_raw.accent);
        assert_eq!(tokyo.styles.brand_accent(), Some(&OUTLOOK_BRAND));

        // Deterministic TrueColor default stays midnight_dark.
        let dark = Theme::midnight_dark();
        assert_eq!(dark.accent, bitefoundry_theme::midnight_dark().accent);
    }
}
