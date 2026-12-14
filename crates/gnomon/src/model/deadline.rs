//! The time a stage has left, for the model calls it makes.
//!
//! The Pipeline runs each stage [`within`] its deadline. A model call made
//! from the stage, however deep, reads what is left with [`time_left`]. A
//! task-local starts no task (ADR-0016), so a call that the stage hands to a
//! task of its own would not see it.

use std::future::Future;
use std::time::Duration;

use tokio::task::futures::TaskLocalFuture;
use tokio::time::Instant;

tokio::task_local! {
    /// When the stage this task is running ends. `None` is a deadline too far
    /// off for an instant to hold.
    static STAGE_ENDS: Option<Instant>;
}

/// `stage`, whose model calls read that it ends at `ends`. It does not itself
/// end `stage` there, as [`within`] does.
pub(crate) fn ending<F: Future>(
    ends: Option<Instant>,
    stage: F,
) -> TaskLocalFuture<Option<Instant>, F> {
    STAGE_ENDS.scope(ends, stage)
}

/// Runs `stage` for at most `limit`, or gives `None`.
///
/// The deadline is looked at first. A model attempt is clipped to the same
/// instant, and the stage has then passed its deadline rather than lost a
/// model call.
pub(crate) async fn within<F: Future>(limit: Duration, stage: F) -> Option<F::Output> {
    let ends = Instant::now().checked_add(limit);
    let timer = match ends {
        Some(ends) => tokio::time::sleep_until(ends),
        None => tokio::time::sleep(limit),
    };
    tokio::select! {
        biased;
        () = timer => None,
        output = ending(ends, stage) => Some(output),
    }
}

/// How long the stage this is called from has left, or `None` outside a
/// stage.
pub(crate) fn time_left() -> Option<Duration> {
    let ends = STAGE_ENDS.try_with(|ends| *ends).ok().flatten()?;
    Some(ends.saturating_duration_since(Instant::now()))
}

/// `timeout`, or the time the stage has left when that is less.
pub(crate) fn clip(timeout: Duration) -> Duration {
    time_left().map_or(timeout, |left| left.min(timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[tokio::test(start_paused = true)]
    async fn a_stage_has_its_limit_less_the_time_it_has_spent() {
        assert_eq!(time_left(), None);
        assert_eq!(clip(seconds(60)), seconds(60));

        let read = within(seconds(10), async {
            tokio::time::sleep(seconds(3)).await;
            (time_left(), clip(seconds(2)), clip(seconds(60)))
        })
        .await;

        assert_eq!(read, Some((Some(seconds(7)), seconds(2), seconds(7))));
        assert_eq!(time_left(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_ready_only_at_the_deadline_is_too_late() {
        let late = within(seconds(1), async {
            tokio::time::sleep(time_left().unwrap()).await;
        })
        .await;

        assert_eq!(late, None);
    }

    /// A limit no instant can hold leaves the stage unbounded.
    #[tokio::test]
    async fn a_limit_too_long_for_an_instant_bounds_nothing() {
        assert_eq!(
            within(Duration::MAX, async { time_left() }).await,
            Some(None)
        );
    }
}
