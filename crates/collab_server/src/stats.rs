//! Live server statistics and bounded in-memory log buffer for the WebUI.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use collab_proto::{CollabMode, PeerInfo, RoomCode};

const MAX_LOG_ENTRIES: usize = 500;
const OPS_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct ServerStatsSnapshot {
    pub uptime: Duration,
    pub active_connections: usize,
    pub total_connections: u64,
    pub rooms_created: u64,
    pub total_ops: u64,
    pub ops_per_sec: f64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub rate_limited_joins: u64,
}

#[derive(Debug, Clone)]
pub struct RoomSummary {
    pub code: RoomCode,
    pub mode: CollabMode,
    pub locked: bool,
    pub seq: u64,
    pub peer_count: usize,
    pub peers: Vec<PeerInfo>,
    pub idle_secs: u64,
    pub snapshot_bytes: usize,
}

pub struct ServerStats {
    started_at: Instant,
    pub active_connections: usize,
    pub total_connections: u64,
    pub rooms_created: u64,
    pub total_ops: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub rate_limited_joins: u64,
    recent_ops: VecDeque<Instant>,
}

impl ServerStats {
    pub fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            active_connections: 0,
            total_connections: 0,
            rooms_created: 0,
            total_ops: 0,
            bytes_in: 0,
            bytes_out: 0,
            rate_limited_joins: 0,
            recent_ops: VecDeque::new(),
        }
    }

    pub fn record_op(&mut self, now: Instant) {
        self.total_ops = self.total_ops.saturating_add(1);
        self.recent_ops.push_back(now);
        self.prune_recent_ops(now);
    }

    pub fn ops_per_sec(&mut self, now: Instant) -> f64 {
        self.prune_recent_ops(now);
        self.recent_ops.len() as f64 / OPS_WINDOW.as_secs_f64()
    }

    pub fn snapshot(&mut self, now: Instant) -> ServerStatsSnapshot {
        let ops_per_sec = self.ops_per_sec(now);
        ServerStatsSnapshot {
            uptime: now.saturating_duration_since(self.started_at),
            active_connections: self.active_connections,
            total_connections: self.total_connections,
            rooms_created: self.rooms_created,
            total_ops: self.total_ops,
            ops_per_sec,
            bytes_in: self.bytes_in,
            bytes_out: self.bytes_out,
            rate_limited_joins: self.rate_limited_joins,
        }
    }

    fn prune_recent_ops(&mut self, now: Instant) {
        while let Some(&front) = self.recent_ops.front() {
            if now.saturating_duration_since(front) > OPS_WINDOW {
                let _ = self.recent_ops.pop_front();
            } else {
                break;
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub seq: u64,
    pub level: log::Level,
    pub elapsed_secs: u64,
    pub message: String,
}

pub struct LogBuffer {
    started_at: Instant,
    next_seq: u64,
    entries: VecDeque<LogEntry>,
    cap: usize,
}

impl LogBuffer {
    pub fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            next_seq: 1,
            entries: VecDeque::with_capacity(MAX_LOG_ENTRIES),
            cap: MAX_LOG_ENTRIES,
        }
    }

    pub fn push(&mut self, level: log::Level, message: String) {
        let elapsed_secs = Instant::now()
            .saturating_duration_since(self.started_at)
            .as_secs();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.entries.len() >= self.cap {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            seq,
            level,
            elapsed_secs,
            message,
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn entries_since(&self, after_seq: u64) -> Vec<LogEntry> {
        self.entries
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }
}

pub type SharedLogBuffer = Arc<Mutex<LogBuffer>>;

pub struct ServerLogger {
    logs: SharedLogBuffer,
    max_level: log::LevelFilter,
}

impl ServerLogger {
    pub fn install(
        logs: SharedLogBuffer,
        max_level: log::LevelFilter,
    ) -> Result<(), log::SetLoggerError> {
        let logger = Self { logs, max_level };
        log::set_boxed_logger(Box::new(logger))?;
        log::set_max_level(max_level);
        Ok(())
    }
}

impl log::Log for ServerLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= self.max_level
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = format!("{}", record.args());
        eprintln!("[{}] {message}", record.level());
        if let Ok(mut buf) = self.logs.lock() {
            buf.push(record.level(), message);
        }
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_ops_per_sec_prunes_old_samples() {
        let start = Instant::now();
        let mut stats = ServerStats::new(start);
        stats.record_op(start);
        stats.record_op(start + Duration::from_secs(2));
        assert!((stats.ops_per_sec(start + Duration::from_secs(5)) - 0.2).abs() < 1e-6);
        assert!((stats.ops_per_sec(start + Duration::from_secs(12)) - 0.1).abs() < 1e-6);
        assert_eq!(stats.ops_per_sec(start + Duration::from_secs(25)), 0.0);
    }

    #[test]
    fn log_buffer_bounds_filters_since_and_clears() {
        let mut buf = LogBuffer::new(Instant::now());
        for i in 0..(MAX_LOG_ENTRIES + 25) {
            buf.push(log::Level::Info, format!("msg {i}"));
        }
        let snap = buf.entries_since(0);
        assert_eq!(snap.len(), MAX_LOG_ENTRIES);
        assert_eq!(snap[0].message, "msg 25");

        let last_seq = snap.last().unwrap().seq;
        let tail = buf.entries_since(last_seq - 2);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[1].seq, last_seq);

        buf.clear();
        assert!(buf.entries_since(0).is_empty());
    }
}
