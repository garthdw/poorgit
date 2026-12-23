use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;

/// lazygit's `gui.theme`, for the parts poorgit draws. Each setting is a list of colours and
/// attributes, such as `[green, bold]` or `["#5ef1ff"]`; one that is left out takes cyberdream's.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemeConfig {
    pub active_border_color: Option<Vec<String>>,
    pub inactive_border_color: Option<Vec<String>>,
    pub searching_active_border_color: Option<Vec<String>>,
    pub options_text_color: Option<Vec<String>>,
    pub selected_line_bg_color: Option<Vec<String>>,
    /// The background of a diff's selected lines, or `selectedLineBgColor` when left out.
    /// poorgit's own: lazygit has no such setting.
    pub selected_diff_line_bg_color: Option<Vec<String>>,
    pub inactive_view_selected_line_bg_color: Option<Vec<String>>,
    pub unstaged_changes_color: Option<Vec<String>>,
    pub default_fg_color: Option<Vec<String>>,
    pub cherry_picked_commit_bg_color: Option<Vec<String>>,
    pub cherry_picked_commit_fg_color: Option<Vec<String>>,
    /// Colours, a name or `#rrggbb`, for branches by a regex on their names. The first match
    /// in the order written counts.
    #[schemars(with = "BTreeMap<String, String>")]
    pub branch_color_patterns: ColorPatterns,
}

/// lazygit's `branchColorPatterns`: regex patterns and the colour, a name or `#rrggbb`, that a
/// branch name matching each takes, in the order written, the first match winning.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColorPatterns(pub Vec<(String, String)>);

impl<'de> Deserialize<'de> for ColorPatterns {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Patterns;
        impl<'de> serde::de::Visitor<'de> for Patterns {
            type Value = ColorPatterns;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a map of regex patterns to colours")
            }

            // A map, read in the order written, which a `HashMap` would lose.
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ColorPatterns, A::Error> {
                let mut patterns = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    patterns.push(entry);
                }
                Ok(ColorPatterns(patterns))
            }
        }
        deserializer.deserialize_map(Patterns)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Background {
    Dark,
    Light,
}
