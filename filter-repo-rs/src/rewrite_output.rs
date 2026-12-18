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
