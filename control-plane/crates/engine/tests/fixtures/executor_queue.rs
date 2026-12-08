use engine::executor::BackgroundExecutor;

// A newly enqueued item becomes eligible on the next scheduler ticks.
pub(super) async fn process_due_item(executor: &BackgroundExecutor) -> anyhow::Result<bool> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if executor.process_next_item().await? {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
