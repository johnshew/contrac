//! The window's colours for the light and dark app themes. Everything is a
//! neutral grey except `alarm`: colour appears only when something needs
//! attention.

use crate::chart_d2d::Palette;

/// Colours as `0xRRGGBB`.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Theme {
    /// Background of the whole client area, the chart included.
    pub window: u32,
    pub text: u32,
    /// Secondary text: unselected ranges, older outages, the loss figure.
    pub muted: u32,
    /// Offline status and the duration of an outage still in the time range.
    pub alarm: u32,
    /// The separator above the status line.
    pub hairline: u32,
    /// Background of a text field: one step off the window colour.
    pub field: u32,
    /// The one-pixel outline of a text field.
    pub field_border: u32,
    /// Behind a button the pointer is over: one step off the window colour.
    pub hover: u32,
    /// Behind a button that is held down: one step further.
    pub pressed: u32,
    /// The text of a button that cannot be used: plainly dimmer than `muted`.
    pub disabled: u32,
    pub pill_idle: u32,
    pub pill_hover: u32,
    pub pill_drag: u32,
    pub chart: &'static Palette,
}

impl Theme {
    pub const LIGHT: Theme = Theme {
        window: 0xFFFFFF,
        text: 0x1A1A1A,
        muted: 0x5C5C5C,
        alarm: 0xC42B1C,
        hairline: 0xE5E5E5,
        field: 0xF3F3F3,
        field_border: 0xC8C8C8,
        hover: 0xF0F0F0,
        pressed: 0xE8E8E8,
        disabled: 0xA8A8A8,
        pill_idle: 0xC4C4C4,
        pill_hover: 0xA0A0A0,
        pill_drag: 0x7D7D7D,
        chart: &Palette::LIGHT,
    };

    pub const DARK: Theme = Theme {
        window: 0x202020,
        text: 0xF2F2F2,
        muted: 0xA6A6A6,
        alarm: 0xFF6B5E,
        hairline: 0x383838,
        field: 0x2C2C2C,
        field_border: 0x505050,
        hover: 0x2D2D2D,
        pressed: 0x383838,
        disabled: 0x5E5E5E,
        pill_idle: 0x575757,
        pill_hover: 0x777777,
        pill_drag: 0x969696,
        chart: &Palette::DARK,
    };

    pub fn for_dark(dark: bool) -> &'static Theme {
        if dark { &Theme::DARK } else { &Theme::LIGHT }
    }
}

/// A test hook: `light` or `dark` in this environment variable overrides the
/// system app theme, so both can be captured without changing the user's
/// Windows settings.
pub const THEME_OVERRIDE_VARIABLE: &str = "CONTRAC_TEST_THEME";

/// Which theme to use, given the override's value and the system setting.
pub fn use_dark(theme_override: Option<&str>, system_dark: bool) -> bool {
    match theme_override {
        Some("dark") => true,
        Some("light") => false,
        _ => system_dark,
    }
}

#[cfg(test)]
fn luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let value = ((rgb >> shift) & 0xff) as f64 / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG contrast ratio between two colours, from 1.0 to 21.0.
#[cfg(test)]
fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart_d2d::Color;

    fn hex(color: Color) -> u32 {
        let channel = |value: f32| (value * 255.0).round() as u32;
        (channel(color.r) << 16) | (channel(color.g) << 8) | channel(color.b)
    }

    fn is_grey(rgb: u32) -> bool {
        let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
        r == g && g == b
    }

    #[test]
    fn contrast_is_the_wcag_ratio() {
        assert!((contrast(0x000000, 0xFFFFFF) - 21.0).abs() < 0.01);
        assert!((contrast(0x777777, 0xFFFFFF) - 4.48).abs() < 0.01);
        assert_eq!(contrast(0x123456, 0x123456), 1.0);
    }

    #[test]
    fn every_text_colour_has_at_least_4_5_to_1_contrast() {
        for theme in &[Theme::LIGHT, Theme::DARK] {
            for &(name, colour) in &[
                ("text", theme.text),
                ("muted", theme.muted),
                ("alarm", theme.alarm),
            ] {
                // On the window, and on a text field (an address that is
                // not valid is shown in the alarm colour).
                for &surface in &[theme.window, theme.field] {
                    let ratio = contrast(colour, surface);
                    assert!(
                        ratio >= 4.5,
                        "{} is {:.2}:1 on {:06X}",
                        name,
                        ratio,
                        surface
                    );
                }
            }
            assert_ne!(theme.field, theme.window);
            let chart = theme.chart;
            assert!(contrast(hex(chart.axis_text), hex(chart.background)) >= 4.5);
            assert!(contrast(hex(chart.tooltip_text), hex(chart.tooltip_background)) >= 4.5);
        }
    }

    #[test]
    fn a_button_under_the_pointer_or_held_down_shows_it_and_stays_readable() {
        for theme in &[Theme::LIGHT, Theme::DARK] {
            // Three different surfaces, each a step further from the window.
            assert_ne!(theme.hover, theme.window);
            assert_ne!(theme.pressed, theme.window);
            assert_ne!(theme.pressed, theme.hover);
            assert!(contrast(theme.pressed, theme.window) > contrast(theme.hover, theme.window));
            for &surface in &[theme.hover, theme.pressed] {
                // A button's text is `text` or `muted`, never `alarm`.
                for &(name, colour) in &[("text", theme.text), ("muted", theme.muted)] {
                    let ratio = contrast(colour, surface);
                    assert!(
                        ratio >= 4.5,
                        "{} is {:.2}:1 on {:06X}",
                        name,
                        ratio,
                        surface
                    );
                }
            }
            // A button that cannot be used is plainly dimmer than any that
            // can, and still there to be seen.
            let (disabled, muted) = (
                contrast(theme.disabled, theme.window),
                contrast(theme.muted, theme.window),
            );
            assert!(
                disabled < muted / 1.5,
                "{:.2} against {:.2}",
                disabled,
                muted
            );
            assert!(disabled >= 2.0, "{:.2}", disabled);
        }
    }

    #[test]
    fn red_is_the_only_colour() {
        for theme in &[Theme::LIGHT, Theme::DARK] {
            for colour in &[
                theme.window,
                theme.text,
                theme.muted,
                theme.hairline,
                theme.field,
                theme.field_border,
                theme.hover,
                theme.pressed,
                theme.disabled,
            ] {
                assert!(is_grey(*colour), "{:06X}", colour);
            }
            assert!(!is_grey(theme.alarm));
            let chart = theme.chart;
            for colour in &[
                chart.background,
                chart.grid,
                chart.axis_text,
                chart.range_bar,
                chart.average,
                chart.hover_line,
                chart.tooltip_background,
                chart.tooltip_border,
                chart.tooltip_text,
            ] {
                assert!(is_grey(hex(*colour)), "{:06X}", hex(*colour));
            }
            assert!(!is_grey(hex(chart.outage)));
        }
    }

    #[test]
    fn the_chart_sits_on_the_window_colour_and_its_data_outweighs_the_grid() {
        for theme in &[Theme::LIGHT, Theme::DARK] {
            let chart = theme.chart;
            let background = hex(chart.background);
            assert_eq!(background, theme.window);
            let grid = contrast(hex(chart.grid), background);
            assert!(grid < 1.3, "grid is {:.2}:1", grid);
            assert!(contrast(hex(chart.range_bar), background) > 1.8);
            assert!(contrast(hex(chart.average), background) > 7.0);
        }
    }

    #[test]
    fn the_test_override_wins_only_when_it_names_a_theme() {
        assert!(use_dark(Some("dark"), false));
        assert!(!use_dark(Some("light"), true));
        assert!(use_dark(Some("purple"), true));
        assert!(!use_dark(Some(""), false));
        assert!(use_dark(None, true));
        assert!(!use_dark(None, false));
    }
}
