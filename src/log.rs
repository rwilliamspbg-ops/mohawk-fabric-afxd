//! Minimal structured logging to stderr.
//!
//! JSON is the default so journald/log collectors can ingest it. Text mode is
//! convenience for interactive use. Tokens and request bodies are never passed
//! in by the transport layer.

use serde_json::Value;
use std::io::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }

    fn rank(self) -> u8 {
        self as u8
    }
}

pub struct Logger {
    level: Level,
    json: bool,
}

impl Logger {
    pub fn new(level: Level, json: bool) -> Self {
        Self { level, json }
    }

    pub fn log(&self, level: Level, msg: &str, data: Value) {
        if level.rank() > self.level.rank() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        if self.json {
            let record = serde_json::json!({
                "ts": ts,
                "level": level.as_str(),
                "msg": msg,
                "data": data,
            });
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "{record}");
        } else {
            let data = if data.is_null() {
                String::new()
            } else {
                serde_json::to_string(&data).unwrap_or_else(|_| "{}".to_string())
            };
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "{} {} {data}", level.as_str().to_uppercase(), msg);
        }
    }

    pub fn error(&self, msg: &str, data: Value) {
        self.log(Level::Error, msg, data);
    }

    pub fn warn(&self, msg: &str, data: Value) {
        self.log(Level::Warn, msg, data);
    }

    pub fn info(&self, msg: &str, data: Value) {
        self.log(Level::Info, msg, data);
    }

    pub fn debug(&self, msg: &str, data: Value) {
        self.log(Level::Debug, msg, data);
    }
}
