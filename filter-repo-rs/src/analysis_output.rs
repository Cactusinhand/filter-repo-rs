//! CLI presentation for analysis results. This adapter receives only a
//! completed report, display settings, and optional destinations.
use colored::{Color, Colorize};
use comfy_table::{
    modifiers::UTF8_ROUND_CORNERS,
    presets::{ASCII_FULL, UTF8_FULL},
    Attribute, Cell, CellAlignment, ContentArrangement, Table,
};
use std::borrow::Cow;
use std::io::{self, Write};
use std::path::Path;

use crate::fileutil::PendingFile;
use crate::opts::AnalyzeConfig;
use crate::Interaction;
use filter_repo_core::analyze::{
    AnalysisReport, AnalysisStage, RepositoryMetrics, Warning, WarningLevel,
};

pub(crate) struct ReportFiles<'a> {
    pub directory: &'a Path,
    pub text: bool,
    pub json: bool,
}

pub(crate) fn progress(stage: AnalysisStage) {
    let (color, message) = match stage {
        AnalysisStage::Start => (Color::Cyan, "[*] Starting repository analysis..."),
        AnalysisStage::Inventory => (Color::Cyan, "[*] Gathering reachable object inventory..."),
        AnalysisStage::History => (Color::Cyan, "[*] Processing commit history..."),
        AnalysisStage::Checkout => (Color::Cyan, "[*] Analyzing working directory..."),
        AnalysisStage::Complete => (Color::Green, "[*] Analysis complete!"),
    };
    eprintln!(
        "{}",
        styled_text(message, color, false, stderr_supports_color())
    );
}

pub(crate) fn present(
    report: &AnalysisReport,
    cfg: &AnalyzeConfig,
    files: Option<ReportFiles<'_>>,
    interaction: Interaction,
) -> io::Result<()> {
    let serialize = || serde_json::to_string_pretty(report).map_err(io::Error::other);
    let stdout_json = if interaction == Interaction::Silent {
        None
    } else if cfg.json {
        let json = serialize()?;
        println!("{json}");
        Some(json)
    } else {
        print_human(report, cfg);
        None
    };

    if let Some(files) = files {
        let mut pending = Vec::new();
        if files.text {
            let path = files.directory.join("report.txt");
            let file = PendingFile::render(path, |out| write_text_report(out, report, cfg))?;
            pending.push((file, "Analysis report"));
        }
        if files.json {
            let path = files.directory.join("report.json");
            let json = match stdout_json {
                Some(json) => json,
                None => serialize()?,
            };
            let file = PendingFile::render(path, |out| out.write_all(json.as_bytes()))?;
            pending.push((file, "Analysis JSON report"));
        }
        for (file, label) in pending {
            let path = file.publish()?;
            if interaction == Interaction::Terminal {
                eprintln!("{label} written to {}", path.display());
            }
        }
    }
    Ok(())
}

fn color_output_enabled(is_terminal: bool, no_color: bool, force_color: bool) -> bool {
    if no_color {
        return false;
    }
    is_terminal || force_color
}

fn stdout_supports_color() -> bool {
    use std::io::IsTerminal;

    color_output_enabled(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var_os("FORCE_COLOR").is_some(),
    )
}

fn stderr_supports_color() -> bool {
    use std::io::IsTerminal;

    color_output_enabled(
        std::io::stderr().is_terminal(),
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var_os("FORCE_COLOR").is_some(),
    )
}

fn styled_text(text: &str, color: Color, bold: bool, enabled: bool) -> String {
    if !enabled {
        return text.to_string();
    }

    let styled = text.color(color);
    if bold {
        styled.bold().to_string()
    } else {
        styled.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Concern {
    Ok,
    Info,
    Warning,
    Critical,
}

impl Concern {
    fn label(self) -> &'static str {
        match self {
            Concern::Ok => "OK",
            Concern::Info => "Info",
            Concern::Warning => "Warning",
            Concern::Critical => "Critical",
        }
    }
}

/// Write a plain text analysis report to the given writer using the same row
/// builders as the terminal renderer.
fn write_text_report<W: Write>(
    f: &mut W,
    report: &AnalysisReport,
    cfg: &AnalyzeConfig,
) -> io::Result<()> {
    writeln!(f, "Repository analysis")?;
    writeln!(
        f,
        "Workdir: {}",
        report.metrics.workdir.as_deref().unwrap_or("N/A")
    )?;
    writeln!(f)?;

    write_plain_rows(f, "Repository summary", build_summary_rows(report, cfg))?;
    write_plain_rows(
        f,
        "Object types",
        build_object_type_rows(&report.metrics, cfg),
    )?;
    let checkout_rows = build_checkout_rows(&report.metrics, cfg);
    if !checkout_rows.is_empty() {
        write_plain_rows(f, "Checkout (HEAD)", checkout_rows)?;
    }

    if !report.metrics.largest_files.is_empty() {
        writeln!(f, "Top files by size")?;
        for file in &report.metrics.largest_files {
            writeln!(
                f,
                "- {} | {} | {} versions | {}",
                file.path,
                format_bytes(file.size),
                file.versions,
                &file.largest_oid[..file.largest_oid.len().min(8)]
            )?;
        }
        writeln!(f)?;
    }

    if !report.metrics.largest_blobs.is_empty() {
        writeln!(f, "Top blobs by size")?;
        for blob in &report.metrics.largest_blobs {
            writeln!(
                f,
                "- {} | {} | {}",
                format_bytes(blob.size),
                &blob.oid[..blob.oid.len().min(8)],
                blob.path.as_deref().unwrap_or("")
            )?;
        }
        writeln!(f)?;
    }

    if !report.metrics.largest_trees.is_empty() {
        writeln!(f, "Top trees by size")?;
        for tree in &report.metrics.largest_trees {
            writeln!(
                f,
                "- {} | {}",
                format_bytes(tree.size),
                &tree.oid[..tree.oid.len().min(8)]
            )?;
        }
        writeln!(f)?;
    }

    if !report.metrics.oversized_commit_messages.is_empty() {
        writeln!(f, "Oversized commit messages")?;
        for msg in &report.metrics.oversized_commit_messages {
            writeln!(
                f,
                "- {} bytes | {}",
                msg.length,
                &msg.oid[..msg.oid.len().min(8)]
            )?;
        }
        writeln!(f)?;
    }

    Ok(())
}

fn write_plain_rows<W: Write>(
    f: &mut W,
    title: &str,
    rows: Vec<Vec<Cow<'_, str>>>,
) -> io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    writeln!(f, "{}", title)?;
    for row in rows {
        let line = row
            .iter()
            .map(|value| value.as_ref())
            .collect::<Vec<_>>()
            .join(" | ");
        writeln!(f, "- {}", line)?;
    }
    writeln!(f)?;
    Ok(())
}

fn print_human(report: &AnalysisReport, cfg: &AnalyzeConfig) {
    println!("{}", banner("Repository analysis"));
    if let Some(path) = &report.metrics.workdir {
        println!("{}", path);
    }

    print_section("Repository summary");
    let rows = build_summary_rows(report, cfg);
    print_table(
        &[
            ("Name", CellAlignment::Left),
            ("Value", CellAlignment::Right),
            ("Concern", CellAlignment::Center),
        ],
        rows,
    );

    print_section("Object types");
    print_table(
        &[
            ("Type", CellAlignment::Left),
            ("Count", CellAlignment::Right),
            ("Total", CellAlignment::Right),
            ("Max", CellAlignment::Right),
            ("Concern", CellAlignment::Center),
        ],
        build_object_type_rows(&report.metrics, cfg),
    );

    let checkout_rows = build_checkout_rows(&report.metrics, cfg);
    if !checkout_rows.is_empty() {
        print_section("Checkout (HEAD)");
        print_table(
            &[
                ("Metric", CellAlignment::Left),
                ("Value", CellAlignment::Left),
                ("Details", CellAlignment::Left),
                ("Concern", CellAlignment::Center),
            ],
            checkout_rows,
        );
    }

    // Show largest files (unique files, grouped by path) instead of individual blob versions
    if !report.metrics.largest_files.is_empty() {
        println!(
            "Top {} files by size:",
            format_count(report.metrics.largest_files.len() as u64)
        );
        let rows: Vec<Vec<Cow<'_, str>>> = report
            .metrics
            .largest_files
            .iter()
            .enumerate()
            .map(|(idx, file)| {
                let truncated_oid = format!("{:.8}", file.largest_oid);
                vec![
                    Cow::Owned(format!("{}", idx + 1)),
                    Cow::Owned(format_bytes(file.size)),
                    Cow::Owned(file.path.clone()),
                    Cow::Owned(format!("{} ver", file.versions)),
                    Cow::Owned(truncated_oid),
                ]
            })
            .collect();
        print_table(
            &[
                ("#", CellAlignment::Right),
                ("Size", CellAlignment::Right),
                ("Path", CellAlignment::Left),
                ("Vers", CellAlignment::Center),
                ("OID", CellAlignment::Center),
            ],
            rows,
        );
    }
    if !report.metrics.largest_blobs.is_empty() {
        println!(
            "Top {} blobs by size:",
            format_count(report.metrics.largest_blobs.len() as u64)
        );
        let rows: Vec<Vec<Cow<'_, str>>> = report
            .metrics
            .largest_blobs
            .iter()
            .enumerate()
            .map(|(idx, blob)| {
                vec![
                    Cow::Owned(format!("{}", idx + 1)),
                    Cow::Owned(format_bytes(blob.size)),
                    Cow::Owned(blob.path.clone().unwrap_or_default()),
                    Cow::Owned(format!("{:.8}", blob.oid)),
                    Cow::Borrowed(
                        concern_for_warn_u64(blob.size, cfg.thresholds.warn_blob_bytes).label(),
                    ),
                ]
            })
            .collect();
        print_table(
            &[
                ("#", CellAlignment::Right),
                ("Size", CellAlignment::Right),
                ("Path", CellAlignment::Left),
                ("OID", CellAlignment::Center),
                ("Concern", CellAlignment::Center),
            ],
            rows,
        );
    }
    if !report.metrics.largest_trees.is_empty() {
        println!(
            "Top {} trees by size:",
            format_count(report.metrics.largest_trees.len() as u64)
        );
        let rows: Vec<Vec<Cow<'_, str>>> = report
            .metrics
            .largest_trees
            .iter()
            .enumerate()
            .map(|(idx, tree)| {
                let truncated_oid = format!("{:.8}", tree.oid);
                vec![
                    Cow::Owned(format!("{}", idx + 1)),
                    Cow::Owned(format_bytes(tree.size)),
                    Cow::Owned(truncated_oid),
                    Cow::Borrowed("Info"),
                ]
            })
            .collect();
        print_table(
            &[
                ("#", CellAlignment::Right),
                ("Size", CellAlignment::Right),
                ("OID", CellAlignment::Center),
                ("Concern", CellAlignment::Center),
            ],
            rows,
        );
    }

    // History oddities are summarized above; keep oversized messages as a list
    if !report.metrics.oversized_commit_messages.is_empty() {
        println!("Oversized commit messages:");
        let rows = report
            .metrics
            .oversized_commit_messages
            .iter()
            .enumerate()
            .map(|(idx, msg)| {
                let truncated_oid = format!("{:.8}", msg.oid);
                vec![
                    Cow::Owned(format!("{}", idx + 1)),
                    Cow::Owned(format_count(msg.length as u64)),
                    Cow::Owned(truncated_oid),
                    Cow::Borrowed(
                        concern_for_warn_usize(msg.length, cfg.thresholds.warn_commit_msg_bytes)
                            .label(),
                    ),
                ]
            })
            .collect();
        print_table(
            &[
                ("#", CellAlignment::Right),
                ("Bytes", CellAlignment::Right),
                ("OID", CellAlignment::Center),
                ("Concern", CellAlignment::Center),
            ],
            rows,
        );
    }
}

fn banner(title: &str) -> String {
    let banner = format!(
        "{:=^width$}",
        format!(" {} ", title),
        width = render_width()
    );
    styled_text(&banner, Color::Cyan, true, stdout_supports_color())
}

fn print_section(title: &str) {
    println!();
    let section = format!(
        "{:-^width$}",
        format!(" {} ", title),
        width = render_width()
    );
    println!(
        "{}",
        styled_text(&section, Color::Cyan, true, stdout_supports_color())
    );
}

fn print_table(headers: &[(&str, CellAlignment)], rows: Vec<Vec<Cow<'_, str>>>) {
    if rows.is_empty() {
        return;
    }
    let mut table = Table::new();
    if stdout_prefers_utf8() {
        table.load_preset(UTF8_FULL);
        table.apply_modifier(UTF8_ROUND_CORNERS);
    } else {
        table.load_preset(ASCII_FULL);
    }
    table.set_content_arrangement(ContentArrangement::Dynamic);
    table.set_width(render_width() as u16);

    let header_cells = headers
        .iter()
        .map(|(title, align)| {
            Cell::new(*title)
                .add_attribute(Attribute::Bold)
                .set_alignment(*align)
        })
        .collect::<Vec<_>>();
    table.set_header(header_cells);

    for row in rows {
        let cells = headers
            .iter()
            .zip(row)
            .map(|((_, align), value)| Cell::new(value.as_ref()).set_alignment(*align))
            .collect::<Vec<_>>();
        table.add_row(cells);
    }

    for line in table.to_string().lines() {
        println!("{}", line);
    }
}

fn render_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|width| *width >= 40)
        .unwrap_or(80)
        .min(120)
}

fn stdout_prefers_utf8() -> bool {
    use std::io::IsTerminal;

    if !io::stdout().is_terminal() {
        return false;
    }
    let locale = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_CTYPE"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default()
        .to_ascii_uppercase();
    locale.contains("UTF-8") || locale.contains("UTF8")
}

fn format_count<T: Into<u64>>(value: T) -> String {
    let digits: Vec<char> = value.into().to_string().chars().rev().collect();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.into_iter().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Render a byte count with an adaptive binary unit so small objects (commits,
/// trees, tags) are not all flattened to `0.00 MiB`.
fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.2} KiB", value / KIB)
    } else {
        format!("{} B", bytes)
    }
}

fn build_summary_rows<'a>(
    report: &'a AnalysisReport,
    cfg: &AnalyzeConfig,
) -> Vec<Vec<Cow<'a, str>>> {
    let metrics = &report.metrics;
    let mut rows: Vec<Vec<Cow<'_, str>>> = Vec::new();
    let thresholds = &cfg.thresholds;

    let highest = worst_human_concern(&report.warnings);
    rows.push(vec![
        Cow::Borrowed("Highest concern"),
        Cow::Borrowed(highest.label()),
        Cow::Borrowed(highest.label()),
    ]);
    rows.push(vec![
        Cow::Borrowed("Reachable objects"),
        Cow::Owned(format_count(metrics.total_objects)),
        Cow::Borrowed(
            concern_for_warn_usize(metrics.total_objects as usize, thresholds.warn_object_count)
                .label(),
        ),
    ]);
    rows.push(vec![
        Cow::Borrowed("Reachable object size"),
        Cow::Owned(format_bytes(metrics.total_size_bytes)),
        Cow::Borrowed(
            concern_for_warn_crit_u64(
                metrics.total_size_bytes,
                thresholds.warn_total_bytes,
                thresholds.crit_total_bytes,
            )
            .label(),
        ),
    ]);
    rows.push(vec![
        Cow::Borrowed("Physical loose objects"),
        Cow::Owned(format!(
            "{} ({})",
            format_count(metrics.loose_objects),
            format_bytes(metrics.loose_size_bytes)
        )),
        Cow::Borrowed("Info"),
    ]);
    rows.push(vec![
        Cow::Borrowed("Physical packed objects"),
        Cow::Owned(format!(
            "{} ({})",
            format_count(metrics.packed_objects),
            format_bytes(metrics.packed_size_bytes)
        )),
        Cow::Borrowed("Info"),
    ]);
    rows.push(vec![
        Cow::Borrowed("Refs"),
        Cow::Owned(format_count(metrics.refs_total as u64)),
        Cow::Borrowed(
            concern_for_warn_usize(metrics.refs_total, thresholds.warn_ref_count).label(),
        ),
    ]);
    rows.push(vec![
        Cow::Borrowed("Max commit parents"),
        Cow::Owned(format_count(metrics.max_commit_parents as u64)),
        Cow::Borrowed(
            concern_for_warn_usize(metrics.max_commit_parents, thresholds.warn_max_parents).label(),
        ),
    ]);
    rows.push(vec![
        Cow::Borrowed("Total tree entries"),
        Cow::Owned(format_count(metrics.total_tree_entries)),
        Cow::Borrowed(
            metrics
                .max_tree_entries
                .as_ref()
                .map(|tree| concern_for_warn_usize(tree.entries, thresholds.warn_tree_entries))
                .unwrap_or(Concern::Ok)
                .label(),
        ),
    ]);

    rows
}

fn build_object_type_rows(
    metrics: &RepositoryMetrics,
    cfg: &AnalyzeConfig,
) -> Vec<Vec<Cow<'static, str>>> {
    ["commit", "tree", "blob", "tag"]
        .into_iter()
        .filter_map(|kind| {
            let count = metrics.object_types.get(kind).copied().unwrap_or(0);
            if count == 0 {
                return None;
            }
            let total = metrics.object_type_sizes.get(kind).copied().unwrap_or(0);
            let max = max_object_size(metrics, kind);
            let concern = match kind {
                "blob" => concern_for_warn_u64(max, cfg.thresholds.warn_blob_bytes),
                _ => Concern::Info,
            };
            Some(vec![
                Cow::Owned(kind.to_string()),
                Cow::Owned(format_count(count)),
                Cow::Owned(format_bytes(total)),
                Cow::Owned(format_bytes(max)),
                Cow::Borrowed(concern.label()),
            ])
        })
        .collect()
}

fn build_checkout_rows<'a>(
    metrics: &'a RepositoryMetrics,
    cfg: &AnalyzeConfig,
) -> Vec<Vec<Cow<'a, str>>> {
    let mut rows = vec![
        vec![
            Cow::Borrowed("Files"),
            Cow::Owned(format_count(metrics.checkout_files)),
            Cow::Owned(format_bytes(metrics.checkout_total_size_bytes)),
            Cow::Borrowed("Info"),
        ],
        vec![
            Cow::Borrowed("Directories"),
            Cow::Owned(format_count(metrics.checkout_directories)),
            Cow::Borrowed(""),
            Cow::Borrowed("Info"),
        ],
        vec![
            Cow::Borrowed("Max path depth"),
            Cow::Owned(format_count(metrics.checkout_max_path_depth as u64)),
            Cow::Borrowed("components"),
            Cow::Borrowed("Info"),
        ],
    ];
    if metrics.checkout_symlinks > 0 {
        rows.push(vec![
            Cow::Borrowed("Symlinks"),
            Cow::Owned(format_count(metrics.checkout_symlinks)),
            Cow::Borrowed(""),
            Cow::Borrowed("Info"),
        ]);
    }
    if metrics.checkout_submodules > 0 {
        rows.push(vec![
            Cow::Borrowed("Submodules"),
            Cow::Owned(format_count(metrics.checkout_submodules)),
            Cow::Borrowed(""),
            Cow::Borrowed("Info"),
        ]);
    }
    if let Some(dir) = &metrics.directory_hotspots {
        rows.push(vec![
            Cow::Borrowed("Busiest directory"),
            Cow::Borrowed(dir.path.as_str()),
            Cow::Owned(format!("{} entries", format_count(dir.entries as u64))),
            Cow::Borrowed(
                concern_for_warn_usize(dir.entries, cfg.thresholds.warn_tree_entries).label(),
            ),
        ]);
    }
    if let Some(path) = &metrics.longest_path {
        rows.push(vec![
            Cow::Borrowed("Max path length"),
            Cow::Borrowed(path.path.as_str()),
            Cow::Owned(format!("{} chars", format_count(path.length as u64))),
            Cow::Borrowed(
                concern_for_warn_usize(path.length, cfg.thresholds.warn_path_length).label(),
            ),
        ]);
    }
    rows
}

fn max_object_size(metrics: &RepositoryMetrics, kind: &str) -> u64 {
    let objects = match kind {
        "commit" => &metrics.largest_commits,
        "tree" => &metrics.largest_trees,
        "blob" => &metrics.largest_blobs,
        "tag" => &metrics.largest_tags,
        _ => return 0,
    };
    objects.iter().map(|object| object.size).max().unwrap_or(0)
}

fn worst_human_concern(warnings: &[Warning]) -> Concern {
    warnings
        .iter()
        .filter(|warning| !warning.message.starts_with("No size-related issues"))
        .map(|warning| match warning.level {
            WarningLevel::Info => Concern::Info,
            WarningLevel::Warning => Concern::Warning,
            WarningLevel::Critical => Concern::Critical,
        })
        .max()
        .unwrap_or(Concern::Ok)
}

fn concern_for_warn_usize(value: usize, warn: usize) -> Concern {
    if warn > 0 && value >= warn {
        Concern::Warning
    } else {
        Concern::Ok
    }
}

fn concern_for_warn_u64(value: u64, warn: u64) -> Concern {
    if warn > 0 && value >= warn {
        Concern::Warning
    } else {
        Concern::Ok
    }
}

fn concern_for_warn_crit_u64(value: u64, warn: u64, critical: u64) -> Concern {
    if critical > 0 && value >= critical {
        Concern::Critical
    } else {
        concern_for_warn_u64(value, warn)
    }
}

#[cfg(test)]
fn flush_progress_writer<W: Write>(writer: &mut W) -> io::Result<bool> {
    match writer.flush() {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::{color_output_enabled, flush_progress_writer, format_bytes};
    use std::io::{ErrorKind, Write};

    #[test]
    fn format_bytes_scales_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.00 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MiB");
    }

    struct ErrorWriter {
        kind: ErrorKind,
    }

    impl Write for ErrorWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(self.kind, "forced flush error"))
        }
    }

    #[test]
    fn flush_progress_writer_treats_broken_pipe_as_non_fatal() {
        let mut writer = ErrorWriter {
            kind: ErrorKind::BrokenPipe,
        };
        let result = flush_progress_writer(&mut writer);
        assert!(result.is_ok(), "BrokenPipe should not propagate as error");
        assert!(
            !result.expect("BrokenPipe should map to non-fatal false"),
            "BrokenPipe should return false to indicate no further progress output"
        );
    }

    #[test]
    fn flush_progress_writer_propagates_other_flush_errors() {
        let mut writer = ErrorWriter {
            kind: ErrorKind::PermissionDenied,
        };
        let result = flush_progress_writer(&mut writer);
        assert!(
            result.is_err(),
            "non-BrokenPipe flush errors should propagate"
        );
    }

    #[test]
    fn color_output_enabled_respects_no_color_and_force_color() {
        assert!(color_output_enabled(true, false, false));
        assert!(!color_output_enabled(false, false, false));
        assert!(color_output_enabled(false, false, true));
        assert!(!color_output_enabled(true, true, false));
        assert!(!color_output_enabled(false, true, true));
    }
}
