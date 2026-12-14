//! Run the stream once, then publish its results only after the importer succeeds.
use crate::message::ShortHashMapper;
use crate::plan::{RewritePlan, RewriteResult};
use crate::ports::RewritePorts;
use crate::rewrite_error::{ApplicationError, AtStage, Stage};
use crate::stream::{self, StreamOutcome};

pub(crate) fn execute(
    plan: &RewritePlan,
    ports: RewritePorts<'_>,
    previous_map: Option<ShortHashMapper>,
) -> Result<RewriteResult, ApplicationError> {
    let mut dumps = plan
        .output_policy
        .dump_streams
        .then(|| ports.artifacts.open_dumps())
        .transpose()
        .at(Stage::OpenDumps)?;
    let mut session = ports.history.open(plan).at(Stage::OpenSession)?;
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
    )
    .map_err(ApplicationError::Stream)?;

    if let Some(dumps) = &mut dumps {
        dumps.original.flush().at(Stage::FlushOriginal)?;
    }
    session.finish(import_broken).at(Stage::FinishSession)?;
    if let Some(dumps) = &mut dumps {
        dumps.filtered.flush().at(Stage::FlushFiltered)?;
    }
    crate::finalize::publish(plan, &ports, changes, result)
}
