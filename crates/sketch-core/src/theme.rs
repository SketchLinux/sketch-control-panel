//! Material Design 3 Expressive color and typography tokens with optional
//! DankMaterialShell (`~/.cache/dms/dms-colors.json`) synchronization.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Material Design 3 Expressive theme snapshot loaded from the desktop shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct M3Theme {
    pub mode: String,
    pub source: String,
    pub font_family: String,
    pub mono_font_family: String,
    pub tokens: BTreeMap<String, String>,
}

impl Default for M3Theme {
    fn default() -> Self {
        let mut tokens = BTreeMap::new();
        for (k, v) in [
            ("background", "#141218"),
            ("on_background", "#E6E0E9"),
            ("surface", "#141218"),
            ("surface_dim", "#141218"),
            ("surface_bright", "#3B383E"),
            ("surface_container_lowest", "#0F0D13"),
            ("surface_container_low", "#1D1B20"),
            ("surface_container", "#211F26"),
            ("surface_container_high", "#2B2930"),
            ("surface_container_highest", "#36343B"),
            ("on_surface", "#E6E0E9"),
            ("on_surface_variant", "#CAC4D0"),
            ("outline", "#938F99"),
            ("outline_variant", "#49454F"),
            ("primary", "#D0BCFF"),
            ("on_primary", "#381E72"),
            ("primary_container", "#4F378B"),
            ("on_primary_container", "#EADDFF"),
            ("secondary", "#CCC2DC"),
            ("on_secondary", "#332D41"),
            ("secondary_container", "#4A4458"),
            ("on_secondary_container", "#E8DEF8"),
            ("tertiary", "#EFB8C8"),
            ("on_tertiary", "#492532"),
            ("tertiary_container", "#633B48"),
            ("on_tertiary_container", "#FFD8E4"),
            ("error", "#F2B8B5"),
            ("on_error", "#601410"),
            ("error_container", "#8C1D18"),
            ("on_error_container", "#F9DEDC"),
            ("inverse_surface", "#E6E0E9"),
            ("inverse_on_surface", "#322F35"),
            ("inverse_primary", "#6750A4"),
            ("scrim", "#000000"),
        ] {
            tokens.insert(k.to_owned(), v.to_owned());
        }
        Self {
            mode: "dark".into(),
            source: "m3-expressive-default".into(),
            font_family: "Inter, system-ui, sans-serif".into(),
            mono_font_family: "JetBrains Mono, monospace".into(),
            tokens,
        }
    }
}

impl M3Theme {
    /// Loads dynamic Material You tokens from DankMaterialShell if present.
    pub fn load_from_host() -> Self {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Self::default();
        };
        Self::load_from_home(&home)
    }

    pub fn load_from_home(home: &Path) -> Self {
        let mut theme = Self::default();
        let dms_colors = home.join(".cache/dms/dms-colors.json");
        let dms_typo = home.join(".cache/dms/dms-typography.json");
        let niri_kdl = home.join(".config/niri/dms/colors.kdl");

        if let Ok(raw) = fs::read_to_string(&dms_colors)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            let mode = json
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("dark")
                .to_owned();
            if let Some(palette) = json
                .get("colors")
                .and_then(|c| c.get(&mode))
                .and_then(|p| p.as_object())
            {
                for (key, value) in palette {
                    if let Some(hex) = value.as_str()
                        && is_hex_color(hex)
                    {
                        theme.tokens.insert(key.clone(), hex.to_owned());
                    }
                }
                theme.mode = mode;
                theme.source = "dank-material-shell".into();
            }
        } else if let Ok(kdl) = fs::read_to_string(&niri_kdl) {
            apply_niri_kdl_accents(&mut theme, &kdl);
        }

        if let Ok(raw) = fs::read_to_string(&dms_typo)
            && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(font) = json.get("fontFamily").and_then(|v| v.as_str())
                && !font.is_empty()
            {
                theme.font_family = format!("'{font}', system-ui, sans-serif");
            }
            if let Some(mono) = json.get("monoFontFamily").and_then(|v| v.as_str())
                && !mono.is_empty()
            {
                theme.mono_font_family = format!("'{mono}', monospace");
            }
        }

        theme
    }
}

fn apply_niri_kdl_accents(theme: &mut M3Theme, kdl: &str) {
    let mut updated = false;
    for line in kdl.lines() {
        let trimmed = line.trim();
        if let Some(hex) = extract_quoted_hex(trimmed, "active-color")
            && hex.len() == 7
        {
            theme
                .tokens
                .entry("primary_from_kdl".into())
                .or_insert_with(|| {
                    updated = true;
                    hex.to_owned()
                });
        } else if let Some(hex) = extract_quoted_hex(trimmed, "urgent-color")
            && hex.len() == 7
        {
            theme.tokens.insert("error".into(), hex.to_owned());
            updated = true;
        }
    }
    if let Some(primary) = theme.tokens.remove("primary_from_kdl") {
        theme.tokens.insert("primary".into(), primary);
    }
    if updated {
        theme.source = "niri-dms-colors-kdl".into();
    }
}

fn extract_quoted_hex<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?.trim();
    let inner = rest.strip_prefix('"')?.split('"').next()?;
    is_hex_color(inner).then_some(inner)
}

fn is_hex_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_has_m3_expressive_tokens() {
        let theme = M3Theme::default();
        assert_eq!(
            theme.tokens.get("primary").map(String::as_str),
            Some("#D0BCFF")
        );
        assert_eq!(
            theme.tokens.get("primary_container").map(String::as_str),
            Some("#4F378B")
        );
        assert_eq!(
            theme.tokens.get("error_container").map(String::as_str),
            Some("#8C1D18")
        );
    }
}
