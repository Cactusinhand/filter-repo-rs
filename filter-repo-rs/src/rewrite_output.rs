//! Present rewrite notices on their original channels.

use filter_repo_core::ports::RewriteEvent;
use std::path::Path;

use crate::{FilterRepoResult, Interaction, SignatureWarning, ValidatedRewritePlan};

pub(crate) fn run(
    plan: &ValidatedRewritePlan,
    source: &Path,
    target: &Path,
) -> FilterRepoResult<()> {
    // The library binds repository locations at validation time. Keep the
    // user's original relative spelling in CLI notices.
    let emit = |mut notice| {
        match &mut notice {
            RewriteEvent::BackupSaved(path)
                if !plan.backup_path.as_deref().is_some_and(Path::is_absolute) =>
            {
                display_path(path, plan.source(), source);
            }
            RewriteEvent::DumpStreams(path)
            | RewriteEvent::PathCompatibility { report: path, .. } => {
                display_path(path, plan.target(), target);
            }
            _ => {}
        }
        event(notice);
    };
    let result = crate::rewrite::run(plan, Interaction::Terminal, &emit)?;
    if plan.safety_policy.dry_run {
        crate::preview::present(plan, result);
    }
    Ok(())
}

fn display_path(path: &mut String, bound: &Path, configured: &Path) {
    if configured.is_relative() {
        if let Ok(suffix) = Path::new(path).strip_prefix(bound) {
            *path = configured.join(suffix).display().to_string();
        }
    }
}

fn event(event: RewriteEvent) {
    match event {
        RewriteEvent::Signature { warning, preview } => {
            let action = if preview { "would strip" } else { "strips" };
            match warning {
                SignatureWarning::CommitCheckUnavailable => eprintln!(
                    "WARNING: this Git cannot report signed commits. A rewrite may strip commit signatures."
                ),
                SignatureWarning::EmbeddedMergeTags => eprintln!(
                    "WARNING: this rewrite {action} embedded merge tags (mergetag headers). Keep the original history to verify the merged tags."
                ),
                SignatureWarning::Commits | SignatureWarning::Tags => {
                    let kind = if warning == SignatureWarning::Tags { "tag" } else { "commit" };
                    eprintln!("WARNING: this rewrite {action} {kind} signatures. Re-sign published objects after verification.");
                }
            }
        }
        RewriteEvent::BackupSaved(path) => println!("Backup bundle saved to {path}"),
        RewriteEvent::DumpStreams(dir) => eprintln!(
            "WARNING: --dump-streams saves potentially sensitive history in {dir}. Do not share these files."
        ),
        RewriteEvent::BlobSizeFallback(error) => eprintln!(
            "Warning: batch blob size pre-computation failed ({error}), falling back to on-demand sizing"
        ),
        RewriteEvent::InvalidBlobSize(sha) => eprintln!("WARNING: failed to parse blob size for {sha:?}"),
        RewriteEvent::PathCompatibility {policy, sanitized, skipped, report} => eprintln!(
            "warning: path compatibility policy '{policy}' (sanitized: {sanitized}, skipped: {skipped}); details: {report}"
        ),
        RewriteEvent::FetchingOrigin => eprintln!("NOTICE: Fetching all refs from origin into an isolated repository for the sensitive rewrite"),
        RewriteEvent::PartialSensitive => eprintln!("WARNING: --sensitive is limited to the selected local revisions. History outside this scope may retain the original data. No remote refs will be fetched."),
        RewriteEvent::DroppedBlobTags(count) => {
            let noun=if count==1 {"tag"}else{"tags"};
            eprintln!("WARNING: blob filters exclude {count} {noun} pointing to removed blobs.");
        }
        RewriteEvent::PathBlobTags => eprintln!("WARNING: a selected tag points to a blob removed by path. Path rules alone do not remove tagged content. Review --strip-blobs-with-ids or --replace-text."),
        RewriteEvent::MissingOrigin => eprintln!("WARNING: --sensitive: no 'origin' remote found, skipping ref fetch"),
        RewriteEvent::RemovingOrigin => eprintln!("NOTICE: Removing 'origin' remote. See docs if you want to push back there."),
        RewriteEvent::Completed => eprintln!("New history written ({}).", env!("CARGO_PKG_VERSION")),
    }
}
