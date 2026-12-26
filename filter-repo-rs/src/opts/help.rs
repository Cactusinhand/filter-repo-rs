//! Help and version presentation, including terminal styling.

#[derive(Debug, Clone)]
struct HelpOption {
    name: String,
    description: Vec<String>,
}

#[derive(Debug, Clone)]
struct HelpSection {
    title: String,
    options: Vec<HelpOption>,
}

/// ANSI escape codes for terminal styling
const ANSI_BOLD_BRIGHT_BLUE: &str = "\x1b[1;94m";
const ANSI_RESET: &str = "\x1b[0m";
const ANSI_DIM: &str = "\x1b[2m";

/// Check if color output should be disabled
fn color_disabled() -> bool {
    std::env::var("NO_COLOR").is_ok() || std::env::var("TERM").unwrap_or_default() == "dumb"
}

/// Known parameter placeholder keywords to highlight
const PARAM_KEYWORDS: &[&str] = &[
    "FILE",
    "DIR",
    "PATH",
    "REF",
    "PREFIX",
    "GLOB",
    "REGEX",
    "BYTES",
    "DURATION",
    "TIMESTAMP",
    "OLD",
    "NEW",
    "D",
    "N",
    "MODE",
    "COUNT",
    "LENGTH",
    "DAYS",
    "HOURS",
    "MINUTES",
    "SECONDS",
    "DURATION",
    "SIZE",
    "ID",
    "IDS",
    "EMAIL",
    "NAME",
    "REASON",
    "VARIANT",
    "COMMIT",
    "GIT_DIR",
    "GIT_WORK_TREE",
];

/// Highlight parameter placeholders in option names
/// Examples:
///   "--replace-text FILE" -> "--replace-text \x1b[1mFILE\x1b[0m"
///   "--prune-empty {always|auto|never}" -> "--prune-empty \x1b[2m{always|auto|never}\x1b[0m"
fn highlight_option_name(name: &str) -> String {
    // Only highlight if it looks like a CLI option (starts with -)
    if !name.starts_with('-') || color_disabled() {
        return name.to_string();
    }

    let mut result = name.to_string();

    // Highlight braced options like {always|auto|never}
    result = highlight_braced_options(&result);

    // Highlight known parameter keywords
    for keyword in PARAM_KEYWORDS {
        result = highlight_keyword(&result, keyword);
    }

    result
}

/// Highlight content within braces like {always|auto|never}
fn highlight_braced_options(s: &str) -> String {
    let mut result = String::new();
    let chars = s.chars().peekable();
    let mut in_braces = false;
    let mut brace_buffer = String::new();

    for ch in chars {
        if ch == '{' && !in_braces {
            in_braces = true;
            brace_buffer.push(ch);
        } else if ch == '}' && in_braces {
            brace_buffer.push(ch);
            result.push_str(ANSI_DIM);
            result.push_str(&brace_buffer);
            result.push_str(ANSI_RESET);
            brace_buffer.clear();
            in_braces = false;
        } else if in_braces {
            brace_buffer.push(ch);
        } else {
            result.push(ch);
        }
    }

    // Unclosed braces - still highlight them
    if in_braces && !brace_buffer.is_empty() {
        result.push_str(ANSI_DIM);
        result.push_str(&brace_buffer);
        result.push_str(ANSI_RESET);
    }

    result
}

/// Highlight a specific keyword in the string (using bold blue color)
fn highlight_keyword(s: &str, keyword: &str) -> String {
    let pattern = format!(" {} ", keyword);
    let replacement = format!(" {}{}{} ", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET);

    // Handle keyword at end of string or before specific separators
    let mut result = s.replace(&pattern, &replacement);

    // Handle keyword followed by common separators like : ) ]
    for sep in [':', ')', ']', ',', '.'] {
        let pattern2 = format!(" {}{}", keyword, sep);
        let replacement2 = format!(" {}{}{}{}", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET, sep);
        result = result.replace(&pattern2, &replacement2);
    }

    // Handle keyword at end of string
    if result.ends_with(keyword) {
        let replacement_end = format!("{}{}{}", ANSI_BOLD_BRIGHT_BLUE, keyword, ANSI_RESET);
        result = format!(
            "{}{}",
            &result[..result.len() - keyword.len()],
            replacement_end
        );
    }

    result
}

fn format_help_option(option: &HelpOption, _align_width: usize) -> String {
    let mut result = String::new();
    let indent = "  ";
    let desc_indent = "    "; // 4 spaces for description alignment

    if option.description.is_empty() {
        return format!("{}{}", indent, highlight_option_name(&option.name));
    }

    // Handle empty name (description-only lines)
    if option.name.is_empty() {
        for line in &option.description {
            result.push_str(&format!("{}{}\n", desc_indent, line));
        }
        return result;
    }

    // Option name on its own line (with highlighted parameters)
    result.push_str(&format!(
        "{}{}\n",
        indent,
        highlight_option_name(&option.name)
    ));

    // All description lines with consistent indentation
    for line in &option.description {
        result.push_str(&format!("{}{}\n", desc_indent, line));
    }

    result
}

fn format_help_section(section: &HelpSection) -> String {
    if section.options.is_empty() {
        return format!("{}\n", section.title);
    }

    // Calculate the maximum width needed for alignment
    let max_name_width = section
        .options
        .iter()
        .map(|opt| opt.name.len())
        .max()
        .unwrap_or(0);

    // Ensure minimum alignment width for readability
    let align_width = (max_name_width + 2).max(25);

    let mut result = String::new();
    result.push_str(&format!("{}\n", section.title));

    for option in &section.options {
        result.push_str(&format_help_option(option, align_width));
    }

    result.push('\n');
    result
}

fn get_base_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection {
            title: "Repository & ref selection:".to_string(),
            options: vec![
                HelpOption {
                    name: "--source DIR".to_string(),
                    description: vec!["Source Git working directory (default: .)".to_string()],
                },
                HelpOption {
                    name: "--target DIR".to_string(),
                    description: vec!["Target Git working directory (default: .)".to_string()],
                },
                HelpOption {
                    name: "--ref, --refs REF".to_string(),
                    description: vec![
                        "Ref to export. Repeatable. Defaults to --all.".to_string(),
                        "One value per flag. Replaces the default and implies --partial."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-data".to_string(),
                    description: vec![
                        "Reuse local blob IDs when the target has the objects.".to_string(),
                        "Automatic for in-place path and metadata rewrites without reports or stream dumps.".to_string(),
                        "Incompatible with --replace-text.".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Path selection & rewriting:".to_string(),
            options: vec![
                HelpOption {
                    name: "--path PREFIX".to_string(),
                    description: vec![
                        "Match a byte prefix, including longer filenames. Repeatable.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--path-glob GLOB".to_string(),
                    description: vec![
                        "Include by glob. Repeatable. * and ? stay within one path component.".to_string(),
                        "** can cross directories. The slash in **/ is optional.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--path-regex REGEX".to_string(),
                    description: vec!["Include by Rust regex. Repeatable.".to_string()],
                },
                HelpOption {
                    name: "--invert-paths".to_string(),
                    description: vec!["Invert path selection (drop matches)".to_string()],
                },
                HelpOption {
                    name: "--path-rename OLD:NEW".to_string(),
                    description: vec!["Rename path prefix in file changes".to_string()],
                },
                HelpOption {
                    name: "--subdirectory-filter D".to_string(),
                    description: vec!["Equivalent to --path D/ --path-rename D/:".to_string()],
                },
                HelpOption {
                    name: "--to-subdirectory-filter D".to_string(),
                    description: vec!["Equivalent to --path-rename :D/".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Blob filtering & redaction:".to_string(),
            options: vec![
                HelpOption {
                    name: "--replace-text FILE".to_string(),
                    description: vec![
                        "Literal/regex (feature-gated) replacements for blobs".to_string(),
                        "Literal rules also match binary files containing NUL.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--max-blob-size BYTES".to_string(),
                    description: vec!["Drop blobs larger than BYTES and delete their paths by default".to_string()],
                },
                HelpOption {
                    name: "--keep-last-small-blob".to_string(),
                    description: vec![
                        "With --max-blob-size, skip oversized updates and keep the previous version.".to_string(),
                        "Unavailable with --sensitive. Explicit blob ID removals still delete paths.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--strip-blobs-with-ids FILE".to_string(),
                    description: vec![
                        "Drop blobs by full ID (40 or 64 hex digits, one per line)".to_string()
                    ],
                },
            ],
        },
        HelpSection {
            title: "Commit, tag & ref updates:".to_string(),
            options: vec![
                HelpOption {
                    name: "--replace-message FILE".to_string(),
                    description: vec![
                        "Apply literal and regex rules to commit and annotated tag messages.".to_string(),
                        "Rewrites also update unambiguous references to earlier commits.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--mailmap FILE".to_string(),
                    description: vec![
                        "Use mailmap file to rewrite author/committer names and emails".to_string(),
                        "Format: New Name <new@email> <old@email>".to_string(),
                        "(see git-filter-repo and git-shortlog documentation)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--author-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite author name/email using rules file".to_string(),
                        "Format: oldName==>newName (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--committer-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite committer name/email using rules file".to_string(),
                        "Format: oldName==>newName (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--email-rewrite FILE".to_string(),
                    description: vec![
                        "Rewrite email addresses using rules file".to_string(),
                        "Format: oldEmail==>newEmail (one per line)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--tag-rename OLD:NEW".to_string(),
                    description: vec!["Rename tags with given prefix".to_string()],
                },
                HelpOption {
                    name: "--branch-rename OLD:NEW".to_string(),
                    description: vec!["Rename branches with given prefix".to_string()],
                },
                HelpOption {
                    name: "--date-shift DURATION".to_string(),
                    description: vec![
                        "Shift all commit timestamps by duration".to_string(),
                        "Format: \"+2 hours\", \"-1 day 3 hours\", \"+30 minutes\"".to_string(),
                    ],
                },
                HelpOption {
                    name: "--date-set TIMESTAMP".to_string(),
                    description: vec![
                        "Set all commit timestamps to fixed value".to_string(),
                        "Format: Unix timestamp or ISO 8601 (e.g., 2024-01-01T00:00:00Z)"
                            .to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Commit pruning & merges:".to_string(),
            options: vec![
                HelpOption {
                    name: "--prune-empty {always|auto|never}".to_string(),
                    description: vec![
                        "Control pruning of empty non-merge commits (default: auto)".to_string(),
                        "  always: Always prune empty commits".to_string(),
                        "  auto: Prune empty commits (smart defaults)".to_string(),
                        "  never: Keep all empty commits".to_string(),
                    ],
                },
                HelpOption {
                    name: "--prune-degenerate {always|auto|never}".to_string(),
                    description: vec![
                        "Control pruning of empty degenerate merges (default: auto)".to_string(),
                        "  Duplicate parents count once. A pruned side may become an ancestor".to_string(),
                        "  of the first parent. Keep independent sides and merge changes.".to_string(),
                        "  always: Always prune degenerate merges".to_string(),
                        "  auto: Prune degenerate merges unless --no-ff is set".to_string(),
                        "  never: Keep all degenerate merges".to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-ff".to_string(),
                    description: vec![
                        "Keep degenerate merges (do not fast-forward merges)".to_string(),
                        "Overrides --prune-degenerate=auto for merge commits".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Execution behavior & output:".to_string(),
            options: vec![
                HelpOption {
                    name: "--write-report".to_string(),
                    description: vec![
                        "Write report.txt under .git/filter-repo/ (preview/ for dry runs)"
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--write-report-json".to_string(),
                    description: vec![
                        "Write report.json beside the text summary. No stream dumps.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--path-compat-policy {sanitize|skip|error}".to_string(),
                    description: vec![
                        "Windows path compatibility policy for rebuilt paths".to_string(),
                        "Current scope: enforced only when running on Windows hosts".to_string(),
                    ],
                },
                HelpOption {
                    name: "--cleanup".to_string(),
                    description: vec![
                        "Run post-import cleanup (reflog expire + git gc)".to_string(),
                        "Defaults to on only for full in-place rewrites. Dry runs always skip cleanup."
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--quiet".to_string(),
                    description: vec!["Reduce output noise".to_string()],
                },
                HelpOption {
                    name: "-f, --force".to_string(),
                    description: vec![
                        "Skip freshness checks. A forced reset can discard tracked edits.".to_string()
                    ],
                },
                HelpOption {
                    name: "--enforce-sanity".to_string(),
                    description: vec![
                        "Explicitly enable safety checks (default behavior)".to_string()
                    ],
                },
                HelpOption {
                    name: "--dry-run".to_string(),
                    description: vec![
                        "Preview local history without importing or updating rewrite metadata"
                            .to_string(),
                    ],
                },
                HelpOption {
                    name: "--preview-json".to_string(),
                    description: vec![
                        "Dry-run with one JSON result on stdout for path selector matches."
                            .to_string(),
                        "Counts file changes before path renaming, not rewritten commits."
                            .to_string(),
                        "Check inherited_path_changes for range edits even when status is no_match.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--dump-streams".to_string(),
                    description: vec![
                        "Save original and filtered exports in debug/. Both may contain secrets."
                            .to_string(),
                        "Allow disk space for both streams. --no-data still exposes paths and messages.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--detect-secrets".to_string(),
                    description: vec![
                        "Scan all reachable local history. Ref and path filters are rejected.".to_string(),
                        "Create a private detected-secrets.txt draft, even in dry runs.".to_string(),
                        "A detected value over 4096 bytes stops the scan without a new draft.".to_string(),
                        "FRRS_DETECT_MAX_OBJECT_SIZE limits each object (default 128 MiB).".to_string(),
                        "Set positive bytes or a K, M, G suffix. Exceeding the limit aborts the scan.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--detect-pattern REGEX".to_string(),
                    description: vec![
                        "Additional regex pattern for --detect-secrets".to_string(),
                        "Repeatable. Use capture group 1 when defined, otherwise the whole match.".to_string(),
                        "A missing or empty capture or an empty match stops the scan.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--partial".to_string(),
                    description: vec!["Use local refs only and keep origin. Other history may still contain old data.".to_string()],
                },
                HelpOption {
                    name: "--sensitive".to_string(),
                    description: vec![
                        "Full rewrites fetch origin in isolation unless --no-fetch is set.".to_string(),
                        "Partial rewrites stay local. Both modes keep origin.".to_string(),
                    ],
                },
                HelpOption {
                    name: "--no-fetch".to_string(),
                    description: vec![
                        "In sensitive mode, skip fetching refs from origin".to_string()
                    ],
                },
            ],
        },
        HelpSection {
            title: "Safety & backup:".to_string(),
            options: vec![
                HelpOption {
                    name: "--backup".to_string(),
                    description: vec![
                        "Create a backup bundle of selected refs before".to_string(),
                        "rewriting (skipped with --dry-run)".to_string(),
                    ],
                },
                HelpOption {
                    name: "--backup-path PATH".to_string(),
                    description: vec![
                        "Destination directory or file for the bundle.".to_string(),
                        "If PATH is a directory, a timestamped filename".to_string(),
                        "is generated. If PATH has an extension, that".to_string(),
                        "exact file is written. Defaults to".to_string(),
                        ".git/filter-repo/backup-<timestamp>.bundle".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Repository analysis:".to_string(),
            options: vec![
                HelpOption {
                    name: "--analyze".to_string(),
                    description: vec!["Collect repository metrics instead of rewriting".to_string()],
                },
                HelpOption {
                    name: "--analyze-json".to_string(),
                    description: vec!["Emit JSON-formatted analysis report".to_string()],
                },
                HelpOption {
                    name: "--analyze-top N".to_string(),
                    description: vec![
                        "Number of largest blobs/trees to show (default: 10)".to_string()
                    ],
                },
            ],
        },
    ]
}

fn get_debug_help_sections() -> Vec<HelpSection> {
    vec![
        HelpSection {
            title: "Debug / fast-export passthrough (require --debug-mode or FRRS_DEBUG=1):"
                .to_string(),
            options: vec![
                HelpOption {
                    name: "--date-order".to_string(),
                    description: vec![
                        "Request date-order traversal from git fast-export".to_string()
                    ],
                },
                HelpOption {
                    name: "--no-reencode".to_string(),
                    description: vec!["Disable re-encoding of commit/tag messages".to_string()],
                },
                HelpOption {
                    name: "--no-quotepath".to_string(),
                    description: vec!["Disable Git's path quoting for non-ASCII".to_string()],
                },
                HelpOption {
                    name: "--no-mark-tags".to_string(),
                    description: vec!["Do not mark annotated tags in fast-export".to_string()],
                },
                HelpOption {
                    name: "--mark-tags".to_string(),
                    description: vec!["Explicitly mark annotated tags in fast-export".to_string()],
                },
            ],
        },
        HelpSection {
            title: "Debug / analysis thresholds (require --debug-mode or FRRS_DEBUG=1):"
                .to_string(),
            options: vec![HelpOption {
                name: "".to_string(), // Empty name for description-only line
                description: vec![
                    "Configure analyze.thresholds.* via .filter-repo-rs.toml or --config."
                        .to_string(),
                    "Legacy --analyze-*-warn CLI flags remain for compatibility but emit warnings."
                        .to_string(),
                ],
            }],
        },
        HelpSection {
            title: "Debug / cleanup behavior (require --debug-mode or FRRS_DEBUG=1):".to_string(),
            options: vec![
                HelpOption {
                    name: "--no-reset".to_string(),
                    description: vec!["Skip final 'git reset --hard' in target".to_string()],
                },
                HelpOption {
                    name: "--cleanup-aggressive".to_string(),
                    description: vec![
                        "Extend cleanup with git gc --aggressive and".to_string(),
                        "--expire-unreachable=now".to_string(),
                    ],
                },
            ],
        },
        HelpSection {
            title: "Debug / stream overrides (require --debug-mode or FRRS_DEBUG=1):".to_string(),
            options: vec![HelpOption {
                name: "--fe_stream_override FILE".to_string(),
                description: vec!["Read fast-export stream from FILE instead of git".to_string()],
            }],
        },
    ]
}

fn get_misc_help_section() -> HelpSection {
    HelpSection {
        title: "Misc:".to_string(),
        options: vec![
            HelpOption {
                name: "--config FILE".to_string(),
                description: vec![
                    "Load options from TOML config file (default: <source>/.filter-repo-rs.toml)"
                        .to_string(),
                ],
            },
            HelpOption {
                name: "--debug-mode".to_string(),
                description: vec!["Enable debug/test flags (same as FRRS_DEBUG=1)".to_string()],
            },
            HelpOption {
                name: "-h, --help".to_string(),
                description: vec!["Show this help message".to_string()],
            },
            HelpOption {
                name: "-V, --version".to_string(),
                description: vec!["Show version information".to_string()],
            },
        ],
    }
}

fn get_examples_help_section() -> HelpSection {
    HelpSection {
        title: "Examples:".to_string(),
        options: vec![
            HelpOption {
                name: "Analyze only".to_string(),
                description: vec!["filter-repo-rs --analyze --analyze-top 20".to_string()],
            },
            HelpOption {
                name: "Preview moving src/ to the repository root".to_string(),
                description: vec![
                    "filter-repo-rs --preview-json --path src/ --path-rename src/:".to_string(),
                ],
            },
            HelpOption {
                name: "Dry-run secret detection".to_string(),
                description: vec!["filter-repo-rs --detect-secrets --dry-run".to_string()],
            },
        ],
    }
}

pub fn print_version() {
    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
}

pub fn print_help(debug_mode: bool) {
    println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    println!("Usage: filter-repo-rs [options]");
    println!();

    // Print base help sections
    for section in get_base_help_sections() {
        print!("{}", format_help_section(&section));
    }

    // Print debug sections if in debug mode
    if debug_mode {
        for section in get_debug_help_sections() {
            print!("{}", format_help_section(&section));
        }
    }

    // Print misc section
    print!("{}", format_help_section(&get_misc_help_section()));

    // Print usage examples
    print!("{}", format_help_section(&get_examples_help_section()));
}
