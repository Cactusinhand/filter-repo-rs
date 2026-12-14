//! Present rewrite notices on their original channels.

use filter_repo_core::ports::RewriteEvent;

pub(crate) fn event(event: RewriteEvent) {
    match event {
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
        RewriteEvent::FetchingOrigin => eprintln!("NOTICE: Fetching all refs from origin to ensure full sensitive-history coverage"),
        RewriteEvent::MissingOrigin => eprintln!("WARNING: --sensitive: no 'origin' remote found, skipping ref fetch"),
        RewriteEvent::RemovingOrigin => eprintln!("NOTICE: Removing 'origin' remote. See docs if you want to push back there."),
        RewriteEvent::Completed => eprintln!("New history written ({}).", env!("CARGO_PKG_VERSION")),
    }
}
