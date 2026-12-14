//! Where the session's logging goes: the log file and the logs panel, and, with
//! the `profiling` feature, a file of its own for the profiling of track loads.

use std::{
    fs::{self, File},
    io,
    sync::Mutex,
};

#[cfg(any(feature = "profiling", test))]
use blackbird_core::PROFILE_TARGETS;
use blackbird_shared::paths;
use tracing::Subscriber;
#[cfg(any(feature = "profiling", test))]
use tracing::level_filters::LevelFilter;
#[cfg(any(feature = "profiling", test))]
use tracing_subscriber::filter::Targets;
use tracing_subscriber::{
    EnvFilter, Layer,
    fmt::{self, MakeWriter},
    layer::SubscriberExt as _,
    registry,
    registry::LookupSpan,
    util::SubscriberInitExt as _,
};

use crate::log_buffer::{LogBuffer, LogBufferLayer};

/// Starts logging to `log_buffer` and to the files in the data directory,
/// replacing those of the last session.
pub fn init(log_buffer: LogBuffer) -> io::Result<()> {
    let dir = paths::data_dir();
    fs::create_dir_all(&dir)?;
    let create = |name: &str| File::create(dir.join(name)).map(Mutex::new);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("blackbird=info"));

    let subscriber = registry().with(log_layer(log_buffer, create("blackbird.log")?, filter));
    #[cfg(feature = "profiling")]
    let subscriber = subscriber.with(profile_layer(create("blackbird-profile.log")?));
    subscriber.init();
    Ok(())
}

/// Logs what `filter` enables to `log_buffer` and `log`.
fn log_layer<S, W>(log_buffer: LogBuffer, log: W, filter: EnvFilter) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    LogBufferLayer::new(log_buffer)
        .and_then(fmt::layer().with_writer(log).with_ansi(false))
        .with_filter(filter)
}

/// Logs the profiling to `profile`, whatever the log's filter enables.
#[cfg(any(feature = "profiling", test))]
fn profile_layer<S, W>(profile: W) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'a> MakeWriter<'a> + 'static,
{
    fmt::layer()
        .with_writer(profile)
        .with_ansi(false)
        .with_filter(
            Targets::new().with_targets(PROFILE_TARGETS.map(|target| (target, LevelFilter::DEBUG))),
        )
}

#[cfg(test)]
mod tests {
    use std::{fs::File, sync::Arc};

    use blackbird_test_support::TestDir;
    use tracing::subscriber::with_default;

    use super::*;

    #[test]
    fn profiling_is_only_written_to_its_own_file() {
        let dir = TestDir::new();
        let path = |name: &str| dir.path().join(name);
        let create = |name: &str| Arc::new(File::create(path(name)).unwrap());
        let log_buffer = LogBuffer::new();

        let filter = EnvFilter::new("blackbird=info");
        let subscriber = registry()
            .with(log_layer(log_buffer.clone(), create("log"), filter))
            .with(profile_layer(create("profile")));
        with_default(subscriber, || {
            tracing::info!(target: "blackbird::app", "an ordinary message");
            tracing::debug!(target: PROFILE_TARGETS[0], "a load step");
            tracing::debug!(target: PROFILE_TARGETS[1], "a request");
        });

        let log = fs::read_to_string(path("log")).unwrap();
        assert!(log.contains("an ordinary message"));
        assert_eq!(log.lines().count(), 1);
        assert_eq!(log_buffer.len(), 1);

        let profile = fs::read_to_string(path("profile")).unwrap();
        assert!(profile.contains("a load step"));
        assert!(profile.contains("a request"));
        assert_eq!(profile.lines().count(), 2);
    }
}
