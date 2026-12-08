//! Test help for tasks that start an inference run (RC-041).

/// Dispatches a task as the worker would retry it: while another test's inference run holds the process's one run (RC-041),
/// the task is deferred, so it is tried again once that run has ended
pub(crate) async fn dispatch_in_turn(
    st: &crate::state::AppState,
    job: &utopia_store::jobs::Job,
) -> anyhow::Result<()> {
    for _ in 0..100 {
        match crate::dispatch(st, job).await {
            Err(e) if format!("{e:#}").contains(crate::ANOTHER_RUN) => {
                utopia_store::reasoning::wait_for_runs().await
            }
            other => return other,
        }
    }
    crate::dispatch(st, job).await
}
