use std::{
    collections::VecDeque,
    fmt::{Debug, Write as _},
    sync::{Arc, Mutex, MutexGuard},
};

use tracing::Subscriber;
use tracing_subscriber::Layer;

/// Maximum number of log entries to keep in the buffer.
const MAX_LOG_ENTRIES: usize = 1000;

/// A log entry with level, target, and message.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub level: tracing::Level,
    pub target: &'static str,
    /// The event's message, followed by its structured fields as
    /// ` key=value` pairs, as tracing-subscriber's fmt layer renders them.
    pub message: String,
}

/// Shared log buffer that can be written to by the tracing layer and read by the UI.
#[derive(Clone)]
pub struct LogBuffer {
    entries: Arc<Mutex<VecDeque<LogEntry>>>,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES))),
        }
    }

    /// Push a new log entry, evicting old entries if the buffer is full.
    fn push(&self, entry: LogEntry) {
        let mut entries = self.lock();
        if entries.len() >= MAX_LOG_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    /// Locks the entries, oldest first. Logging from any thread blocks while
    /// the guard is held, so hold it only to read.
    pub fn entries(&self) -> MutexGuard<'_, VecDeque<LogEntry>> {
        self.lock()
    }

    /// Get the number of log entries.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Locks the entries. A thread that panicked while logging leaves them
    /// intact (a push either happened or didn't), so a poisoned lock is
    /// still usable.
    fn lock(&self) -> MutexGuard<'_, VecDeque<LogEntry>> {
        self.entries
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
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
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
        buffer.entries().iter().cloned().collect()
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

    /// An event with only fields renders them without a leading space.
    #[test]
    fn fields_without_a_message() {
        let entries = capture(|| tracing::info!(count = 2));
        assert_eq!(entries[0].message, "count=2");
    }
}
