use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::sync::OwnedSemaphorePermit;

static ACTIVE_CONNECTIONS: AtomicU64 = AtomicU64::new(0);
static COMPLETED_REQUESTS: AtomicU64 = AtomicU64::new(0);
static REJECTED_REQUESTS: AtomicU64 = AtomicU64::new(0);
static TIMED_OUT_REQUESTS: AtomicU64 = AtomicU64::new(0);
static BACKEND_FAILURES: AtomicU64 = AtomicU64::new(0);

pub(crate) enum Outcome {
    Completed,
    Rejected,
    TimedOut,
    BackendFailure,
}

pub(crate) fn record(outcome: Outcome) {
    let counter = match outcome {
        Outcome::Completed => &COMPLETED_REQUESTS,
        Outcome::Rejected => &REJECTED_REQUESTS,
        Outcome::TimedOut => &TIMED_OUT_REQUESTS,
        Outcome::BackendFailure => &BACKEND_FAILURES,
    };
    counter.fetch_add(1, Relaxed);
}

pub(crate) struct ActiveConnection {
    _permit: OwnedSemaphorePermit,
}

impl ActiveConnection {
    pub(crate) fn new(permit: OwnedSemaphorePermit) -> Self {
        ACTIVE_CONNECTIONS.fetch_add(1, Relaxed);
        Self { _permit: permit }
    }
}

impl Drop for ActiveConnection {
    fn drop(&mut self) {
        ACTIVE_CONNECTIONS.fetch_sub(1, Relaxed);
    }
}

pub(crate) fn reset() {
    for counter in [
        &ACTIVE_CONNECTIONS,
        &COMPLETED_REQUESTS,
        &REJECTED_REQUESTS,
        &TIMED_OUT_REQUESTS,
        &BACKEND_FAILURES,
    ] {
        counter.store(0, Relaxed);
    }
}

#[cfg(not(test))]
#[linkme::distributed_slice(valkey_module::server_events::INFO_COMMAND_HANDLER_LIST)]
static INFO_HANDLER: fn(&valkey_module::InfoContext, bool) -> valkey_module::ValkeyResult<()> =
    add_info;

#[cfg(not(test))]
fn add_info(
    ctx: &valkey_module::InfoContext,
    for_crash_report: bool,
) -> valkey_module::ValkeyResult<()> {
    if !for_crash_report {
        ctx.builder()
            .add_section("stats")
            .field("active_connections", ACTIVE_CONNECTIONS.load(Relaxed))?
            .field("completed_requests", COMPLETED_REQUESTS.load(Relaxed))?
            .field("rejected_requests", REJECTED_REQUESTS.load(Relaxed))?
            .field("timed_out_requests", TIMED_OUT_REQUESTS.load(Relaxed))?
            .field("backend_failures", BACKEND_FAILURES.load(Relaxed))?
            .build_section()?
            .build_info()?;
    }
    Ok(())
}
