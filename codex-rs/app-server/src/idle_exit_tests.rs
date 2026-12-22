use super::IDLE_EXIT_GRACE;
use super::IdleExit;
use std::time::Duration;
use tokio::time::timeout;

const ALMOST: Duration = IDLE_EXIT_GRACE.saturating_sub(Duration::from_millis(1));

#[tokio::test(start_paused = true)]
async fn an_idle_server_expires_after_one_grace_period() {
    let mut idle = IdleExit::new(/*enabled*/ true);
    idle.observe(/*idle*/ true);
    assert!(timeout(ALMOST, idle.expired()).await.is_err());
    // Unrelated events while idle must not extend the grace period.
    idle.observe(/*idle*/ true);
    assert!(
        timeout(Duration::from_millis(2), idle.expired())
            .await
            .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn use_restarts_the_grace_period() {
    let mut idle = IdleExit::new(/*enabled*/ true);
    idle.observe(/*idle*/ true);
    assert!(timeout(ALMOST, idle.expired()).await.is_err());
    idle.observe(/*idle*/ false);
    assert!(timeout(IDLE_EXIT_GRACE * 2, idle.expired()).await.is_err());
    idle.observe(/*idle*/ true);
    assert!(timeout(ALMOST, idle.expired()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_resident_server_never_expires() {
    let mut idle = IdleExit::new(/*enabled*/ false);
    idle.observe(/*idle*/ true);
    assert!(timeout(IDLE_EXIT_GRACE * 2, idle.expired()).await.is_err());
}
