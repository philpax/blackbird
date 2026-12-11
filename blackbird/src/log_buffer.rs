//! The session's log, kept in memory for the logs panel: a tracing layer
//! writes each event into a bounded [`LogBuffer`], which the panel reads.

use std::{
    collections::VecDeque,
    fmt::{Debug, Write as _},
    sync::{Arc, Mutex, MutexGuard},
};

use tracing::Subscriber;
use tracing_subscriber::{Layer, layer::Context};

/// Maximum number of log entries to keep in the buffer.
pub(crate) const MAX_LOG_ENTRIES: usize = 1000;

/// A log entry with level, target, and message.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub level: tracing::Level,
    pub target: &'static str,
    /// The event's message, followed by its structured fields as
    /// ` key=value` pairs, as tracing-subscriber's fmt layer renders them.
    pub message: String,
}

/// The entries of a [`LogBuffer`].
#[derive(Debug, Default)]
pub struct Log {
    /// The entries, oldest first.
    pub entries: VecDeque<LogEntry>,
    /// How many entries have been evicted to make room for newer ones, so
    /// that a reader can tell how far the entries moved since it last read
    /// them.
    pub evicted: usize,
}

/// Shared log buffer that can be written to by the tracing layer and read by the UI.
#[derive(Clone)]
pub struct LogBuffer {
    log: Arc<Mutex<Log>>,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self {
            log: Arc::new(Mutex::new(Log {
                entries: VecDeque::with_capacity(MAX_LOG_ENTRIES),
                evicted: 0,
            })),
        }
    }

    /// Push a new log entry, evicting old entries if the buffer is full.
    fn push(&self, entry: LogEntry) {
        let mut log = self.lock();
        if log.entries.len() >= MAX_LOG_ENTRIES {
            log.entries.pop_front();
            log.evicted += 1;
        }
        log.entries.push_back(entry);
    }

    /// Get the number of log entries.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Locks the log. Logging from any thread blocks while the guard is
    /// held, so hold it only to read. A thread that panicked while logging
    /// leaves the log intact (a push either happened or didn't), so a
    /// poisoned lock is still usable.
    pub fn lock(&self) -> MutexGuard<'_, Log> {
        self.log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A tracing layer that writes log messages to a `LogBuffer`.
pub struct LogBufferLayer {
    buffer: LogBuffer,
}

impl LogBufferLayer {
    pub fn new(buffer: LogBuffer) -> Self {
        Self { buffer }
    }
}

impl<S> Layer<S> for LogBufferLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let level = *metadata.level();
        let mut visitor = EventVisitor::default();
        event.record(&mut visitor);

        self.buffer.push(LogEntry {
            level,
            target: metadata.target(),
            message: visitor.finish(),
        });
    }
}

/// A visitor that renders a tracing event's message and structured fields.
#[derive(Default)]
struct EventVisitor {
    message: String,
    /// The non-message fields, each rendered as ` key=value`.
    fields: String,
}

impl EventVisitor {
    fn record_field(&mut self, name: &str, value: &dyn Debug) {
        // tracing-log attaches the originating `log` record's metadata as
        // `log.*` fields; tracing-subscriber's fmt layer hides them too.
        if name.starts_with("log.") {
            return;
        }
        let _ = write!(self.fields, " {name}={value:?}");
    }

    /// The message followed by the fields.
    fn finish(mut self) -> String {
        if self.message.is_empty() {
            return self.fields.trim_start().to_string();
        }
        self.message.push_str(&self.fields);
        self.message
    }
}

impl tracing::field::Visit for EventVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            self.record_field(field.name(), value);
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.record_field(field.name(), &value);
        }
    }
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::{layer::SubscriberExt as _, registry::Registry};

    use super::*;

    /// Logs through a [`LogBufferLayer`] and returns the stored entries.
    fn capture(log: impl FnOnce()) -> Vec<LogEntry> {
        let buffer = LogBuffer::new();
        let subscriber = Registry::default().with(LogBufferLayer::new(buffer.clone()));
        tracing::subscriber::with_default(subscriber, log);
        buffer.lock().entries.iter().cloned().collect()
    }

    /// Structured fields are kept after the message, as `key=value` pairs.
    #[test]
    fn structured_fields_follow_the_message() {
        let entries = capture(|| {
            let error = "connection refused";
            tracing::warn!(error = %error, attempt = 3, path = "a/b", "failed to fetch");
        });

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].level, tracing::Level::WARN);
        assert_eq!(entries[0].target, module_path!());
        assert_eq!(
            entries[0].message,
            r#"failed to fetch error=connection refused attempt=3 path="a/b""#
        );
    }

    /// Once the buffer is full, each new entry evicts the oldest, and the
    /// evictions are counted.
    #[test]
    fn a_full_buffer_counts_its_evictions() {
        let buffer = LogBuffer::new();
        let subscriber = Registry::default().with(LogBufferLayer::new(buffer.clone()));
        tracing::subscriber::with_default(subscriber, || {
            for i in 0..MAX_LOG_ENTRIES + 3 {
                tracing::info!("entry {i}");
            }
        });
        let log = buffer.lock();
        assert_eq!(log.entries.len(), MAX_LOG_ENTRIES);
        assert_eq!(log.evicted, 3);
        assert_eq!(log.entries[0].message, "entry 3");
    }

    /// An event with only fields renders them without a leading space.
    #[test]
    fn fields_without_a_message() {
        let entries = capture(|| tracing::info!(count = 2));
        assert_eq!(entries[0].message, "count=2");
    }
}
