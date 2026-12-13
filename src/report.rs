// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared job state between a worker thread and the GUI / console.

use crate::ext4::Reporter;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
pub struct JobState {
    pub lines: Vec<String>,
    pub stage: String,
    /// Every stage reached so far, in order.
    pub stages: Vec<String>,
    pub done: u64,
    pub total: u64,
    pub finished: Option<Result<String, String>>,
    pub started: Option<Instant>,
    pub stage_started: Option<Instant>,
}

pub struct Job {
    pub cancel: AtomicBool,
    pub state: Mutex<JobState>,
}

impl Job {
    pub fn new() -> Arc<Job> {
        Arc::new(Job {
            cancel: AtomicBool::new(false),
            state: Mutex::new(JobState::default()),
        })
    }
}

/// Reporter that records into a Job, optionally echoes to stdout and a log file.
pub struct JobReporter {
    pub job: Arc<Job>,
    pub verbose: bool,
    pub echo: bool,
    pub logfile: Option<Mutex<File>>,
    pub prefix: String,
}

impl JobReporter {
    pub fn new(job: Arc<Job>) -> Self {
        JobReporter {
            job,
            verbose: false,
            echo: false,
            logfile: None,
            prefix: String::new(),
        }
    }
    fn push(&self, msg: &str) {
        let line = format!("{}{}", self.prefix, msg);
        if self.echo {
            println!("{line}");
        }
        if let Some(f) = &self.logfile {
            if let Ok(mut f) = f.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
        if let Ok(mut s) = self.job.state.lock() {
            s.lines.push(line);
        }
    }
    fn stage_impl(&self, msg: &str) {
        if let Ok(mut s) = self.job.state.lock() {
            s.stage = msg.to_string();
            s.stages.push(msg.to_string());
            s.done = 0;
            s.total = 0;
            s.stage_started = Some(Instant::now());
            if s.started.is_none() {
                s.started = Some(Instant::now());
            }
        }
        self.push(msg);
    }
    pub fn debug(&self, msg: &str) {
        if let Some(f) = &self.logfile {
            if let Ok(mut f) = f.lock() {
                let _ = writeln!(f, "[debug] {msg}");
            }
        }
    }
}

impl Reporter for JobReporter {
    fn info(&self, msg: &str) {
        self.push(msg);
    }
    fn stage(&self, msg: &str) {
        self.stage_impl(msg);
    }
    fn verbose(&self, msg: &str) {
        if self.verbose {
            self.push(msg);
        } else {
            self.debug(msg);
        }
    }
    fn progress(&self, done: u64, total: u64) {
        if let Ok(mut s) = self.job.state.lock() {
            s.done = done;
            s.total = total;
        }
    }
    fn cancelled(&self) -> bool {
        self.job.cancel.load(Ordering::Relaxed)
    }
}

pub fn human(bytes: u64) -> String {
    let units = ["B", "K", "M", "G", "T"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes}B")
    } else {
        format!("{v:.1}{}", units[u])
    }
}
