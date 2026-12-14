//! Run the stream once, then publish its results only after the importer succeeds.
use std::io;

use crate::message::ShortHashMapper;
use crate::plan::{RewritePlan, RewriteResult};
use crate::ports::{ArtifactStore, Finalizer, HistorySource, StripIds};
use crate::stream::{self, StreamOutcome};

pub(crate) struct RewritePorts<'a> {
    pub history: &'a dyn HistorySource,
    pub artifacts: &'a dyn ArtifactStore,
    pub finalizer: &'a dyn Finalizer,
    pub strip_ids: &'a dyn StripIds,
}

pub(crate) fn execute(
    plan: &RewritePlan,
    ports: RewritePorts<'_>,
    previous_map: Option<ShortHashMapper>,
) -> io::Result<RewriteResult> {
    let mut dumps = plan
        .output_policy
        .dump_streams
        .then(|| ports.artifacts.open_dumps())
        .transpose()?;
    let mut session = ports.history.open(plan)?;
    let StreamOutcome {
        result,
        changes,
        import_broken,
    } = stream::process(
        plan,
        previous_map,
        session.split(),
        ports.strip_ids,
        ports.history.blob_sizes(plan).as_mut(),
        dumps.as_mut(),
    )?;

    if let Some(dumps) = &mut dumps {
        dumps.original.flush()?;
    }
    session.finish(import_broken)?;
    if let Some(dumps) = &mut dumps {
        dumps
            .filtered
            .flush()
            .map_err(|e| io::Error::new(e.kind(), format!("flushing debug stream failed: {e}")))?;
    }
    ports.finalizer.finalize(plan, changes, &result)?;
    Ok(result)
}
