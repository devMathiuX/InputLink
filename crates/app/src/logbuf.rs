//! Recent log lines for the GUI (a `tracing` layer into a small ring buffer).

use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

const CAP: usize = 200;

/// One captured line.
#[derive(Clone, Debug)]
pub struct Line {
    /// Severity.
    pub level: Level,
    /// `message k=v …`.
    pub text: String,
}

/// Shared ring buffer of log lines.
#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<VecDeque<Line>>>);

impl LogBuffer {
    /// Copy of the lines (oldest first).
    pub fn lines(&self) -> Vec<Line> {
        self.0
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Most recent line at `WARN` or worse, if any.
    pub fn last_warning(&self) -> Option<Line> {
        self.0
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|l| l.level <= Level::WARN)
            .cloned()
    }

    fn push(&self, l: Line) {
        if let Ok(mut g) = self.0.lock() {
            if g.len() == CAP {
                g.pop_front();
            }
            g.push_back(l);
        }
    }
}

#[derive(Default)]
struct Fields {
    msg: String,
    rest: String,
}

impl Visit for Fields {
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        if f.name() == "message" {
            let _ = write!(self.msg, "{v:?}");
        } else {
            let _ = write!(self.rest, " {}={v:?}", f.name());
        }
    }
    fn record_str(&mut self, f: &Field, v: &str) {
        if f.name() == "message" {
            self.msg.push_str(v);
        } else {
            let _ = write!(self.rest, " {}={v}", f.name());
        }
    }
}

impl<S: Subscriber> Layer<S> for LogBuffer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        if level > Level::INFO {
            return;
        }
        let mut f = Fields::default();
        event.record(&mut f);
        self.push(Line {
            level,
            text: format!("{}{}", f.msg, f.rest),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn captures_info_and_warn() {
        let buf = LogBuffer::default();
        let sub = tracing_subscriber::registry().with(buf.clone());
        tracing::subscriber::with_default(sub, || {
            tracing::debug!("oculto");
            tracing::info!(x = 3, "hola");
            tracing::warn!("cuidado");
        });
        let l = buf.lines();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].text, "hola x=3");
        assert_eq!(buf.last_warning().unwrap().text, "cuidado");
    }
}
