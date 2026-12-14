//! Analysis configuration: defaults, optional TOML, then explicit overrides.
use serde::Deserialize;

use super::{guard_debug, AnalyzeConfig, AnalyzeThresholds};
use crate::error::FilterRepoError;

#[derive(Debug, Default, Deserialize)]
struct FileAnalyzeConfig {
    json: Option<bool>,
    top: Option<usize>,
    thresholds: Option<AnalyzeThresholdOverrides>,
}

#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    analyze: Option<FileAnalyzeConfig>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
pub(super) struct AnalyzeThresholdOverrides {
    pub(super) warn_total_bytes: Option<u64>,
    pub(super) crit_total_bytes: Option<u64>,
    pub(super) warn_blob_bytes: Option<u64>,
    pub(super) warn_ref_count: Option<usize>,
    pub(super) warn_object_count: Option<usize>,
    pub(super) warn_tree_entries: Option<usize>,
    pub(super) warn_path_length: Option<usize>,
    pub(super) warn_duplicate_paths: Option<usize>,
    pub(super) warn_commit_msg_bytes: Option<usize>,
    pub(super) warn_max_parents: Option<usize>,
}

macro_rules! apply_threshold_field {
    ($dest:expr, $src:expr, $field:ident) => {
        if let Some(value) = $src.$field {
            $dest.$field = value;
        }
    };
}

impl AnalyzeThresholdOverrides {
    fn apply(&self, thresholds: &mut AnalyzeThresholds) {
        apply_threshold_field!(thresholds, self, warn_total_bytes);
        apply_threshold_field!(thresholds, self, crit_total_bytes);
        apply_threshold_field!(thresholds, self, warn_blob_bytes);
        apply_threshold_field!(thresholds, self, warn_ref_count);
        apply_threshold_field!(thresholds, self, warn_object_count);
        apply_threshold_field!(thresholds, self, warn_tree_entries);
        apply_threshold_field!(thresholds, self, warn_path_length);
        apply_threshold_field!(thresholds, self, warn_duplicate_paths);
        apply_threshold_field!(thresholds, self, warn_commit_msg_bytes);
        apply_threshold_field!(thresholds, self, warn_max_parents);
    }

    fn any_set(&self) -> bool {
        self != &Self::default()
    }
}

#[derive(Default)]
pub(super) struct AnalyzeOverrides {
    pub(super) json: Option<bool>,
    pub(super) top: Option<usize>,
    pub(super) thresholds: AnalyzeThresholdOverrides,
}

impl AnalyzeOverrides {
    pub(super) fn apply(&self, analyze: &mut AnalyzeConfig) {
        if let Some(json) = self.json {
            analyze.json = json;
        }
        if let Some(top) = self.top {
            analyze.top = top.max(1);
        }
        self.thresholds.apply(&mut analyze.thresholds);
    }

    /// True when any analyze-only CLI flag was supplied. These options only
    /// affect read-only analysis output, so their presence implies analyze
    /// mode rather than a history rewrite.
    pub(super) fn any_set(&self) -> bool {
        self.json.is_some() || self.top.is_some() || self.thresholds.any_set()
    }
}

pub(super) fn parse(raw: &str, debug: bool) -> Result<AnalyzeConfig, FilterRepoError> {
    // TOML errors can quote sensitive source lines. Show only the line number.
    let config: FileConfig = toml::from_str(raw).map_err(|err| {
        let location = err
            .span()
            .map(|span| {
                let line = raw.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                format!(" near line {line}")
            })
            .unwrap_or_default();
        FilterRepoError::invalid_options(format!(
            "invalid TOML configuration{location}\n{}",
            config_assignment_note("analyze.thresholds.warn_total_bytes")
        ))
    })?;

    let mut analyze = AnalyzeConfig::default();
    if let Some(file) = config.analyze {
        // Even an empty thresholds table is an explicit use of the debug option.
        if file.thresholds.is_some() {
            guard_debug("analyze.thresholds.*", debug)?;
        }
        AnalyzeOverrides {
            json: file.json,
            top: file.top,
            thresholds: file.thresholds.unwrap_or_default(),
        }
        .apply(&mut analyze);
    }
    Ok(analyze)
}

pub(super) fn config_assignment_note(config_key: &str) -> String {
    format!(
        "note: put `{}` in `.filter-repo-rs.toml` at the repo root, or in the file passed via `--config`.",
        config_assignment_example(config_key)
    )
}

fn config_assignment_example(config_key: &str) -> String {
    let example_value = if config_key.ends_with("_bytes") {
        "1048576"
    } else {
        "1"
    };
    format!("{config_key} = {example_value}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_merge_only_explicit_values_and_clamp_zero_top() {
        let mut config = parse(
            "[analyze]\njson = true\ntop = 0\n[analyze.thresholds]\nwarn_blob_bytes = 2_048\nwarn_ref_count = 3",
            true,
        ).unwrap();
        assert_eq!(config.top, 1);
        assert!(config.json);
        assert_eq!(config.thresholds.warn_blob_bytes, 2048);
        let mut overrides = AnalyzeOverrides::default();
        assert!(!overrides.any_set());
        overrides.thresholds.warn_ref_count = Some(0);
        assert!(overrides.any_set());
        overrides.json = Some(false);
        overrides.apply(&mut config);
        assert!(!config.json);
        assert_eq!(config.thresholds.warn_ref_count, 0);
        assert_eq!(config.thresholds.warn_blob_bytes, 2048);
        assert_eq!(
            config.thresholds.crit_total_bytes,
            AnalyzeConfig::default().thresholds.crit_total_bytes
        );
    }

    #[test]
    fn empty_threshold_section_still_requires_debug_mode() {
        let err = parse("[analyze.thresholds]", false).unwrap_err();
        assert!(err
            .to_string()
            .contains("analyze.thresholds.* is gated behind debug mode"));
        assert!(parse("[analyze.thresholds]", true).is_ok());
        assert!(parse("[analyze]", false).is_ok());
    }

    #[test]
    fn invalid_toml_reports_the_line_but_not_the_value() {
        let err = parse("[analyze]\n# comment\ntop = 'private-value'", false).unwrap_err();
        let message = err.to_string();
        assert!(message.starts_with("invalid TOML configuration near line 3\n"));
        assert!(message.contains("analyze.thresholds.warn_total_bytes = 1048576"));
        assert!(!message.contains("private-value"));
    }
}
