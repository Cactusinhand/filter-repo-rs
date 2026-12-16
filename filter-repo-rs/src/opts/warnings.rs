//! Process-wide deprecation warnings, emitted in argument order.
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use super::config::config_assignment_note;
use super::parser::Warning;

pub(super) fn present(warning: Warning<'_>) {
    match warning {
        Warning::Cleanup(mode) => warn_legacy_cleanup_usage(mode),
        Warning::Threshold { flag, config_key } => warn_legacy_analyze_threshold(flag, config_key),
    }
}

fn warn_legacy_cleanup_usage(mode: &str) {
    if !legacy_warning_once(&format!("cleanup:{mode}")) {
        return;
    }

    let message = match mode {
        "none" => "warning: --cleanup=none is deprecated. Omitting it enables cleanup for full in-place rewrites.",
        "standard" => "warning: --cleanup=standard is deprecated; use --cleanup (boolean) to request standard cleanup.",
        "aggressive" => "warning: --cleanup=aggressive is deprecated; use --cleanup-aggressive in debug mode if you need the old aggressive behavior.",
        _ => "warning: --cleanup with an explicit value is deprecated; use --cleanup or --cleanup-aggressive instead.",
    };
    eprintln!("{message}");
    eprintln!("note: use --cleanup for standard cleanup; --cleanup-aggressive remains debug-only.");
}

fn legacy_warning_once(key: &str) -> bool {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let warned_set = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut warned = warned_set.lock().expect("Mutex poisoned");
    warned.insert(key.to_string())
}

fn warn_legacy_analyze_threshold(flag: &str, config_key: &str) {
    if !legacy_warning_once(flag) {
        return;
    }

    eprintln!("warning: {flag} is deprecated; set {config_key} in your .filter-repo-rs.toml (or --config) file instead.");
    eprintln!("{}", config_assignment_note(config_key));
}
