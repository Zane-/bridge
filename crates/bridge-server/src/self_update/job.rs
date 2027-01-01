//! The one update in progress, kept on disk so it can be read after the restart.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::command::LineSink;

const TAIL_LINES: usize = 40;
const LINE_LIMIT: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    /// Installed; waiting for the supervisor to bring the new hub up.
    Restarting,
    Succeeded,
    Failed,
    /// The hub stopped in the middle.
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub state: StepState,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub state: JobState,
    pub steps: Vec<Step>,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// The commit being installed, once known.
    pub target_sha: Option<String>,
    /// What the person should know when it is over.
    pub message: Option<String>,
    #[serde(default)]
    pub log_tail: VecDeque<String>,
}

impl Job {
    /// Whether it is still using the checkout, or waiting for the restart.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self.state, JobState::Running | JobState::Restarting)
    }
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

/// Shared handle on the current job. Every change is written to disk; the full output goes to
/// `update.log` beside it.
#[derive(Clone)]
pub struct JobLog {
    job: Arc<Mutex<Option<Job>>>,
    dir: PathBuf,
}

impl JobLog {
    /// Reads the last job, and settles one the previous hub left unfinished.
    pub fn load(dir: PathBuf, running_sha: Option<&str>) -> Self {
        let mut job: Option<Job> = std::fs::read_to_string(dir.join("job.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok());
        if let Some(job) = job.as_mut() {
            match job.state {
                JobState::Running => {
                    job.state = JobState::Interrupted;
                    job.message = Some("The hub stopped before the update finished.".to_string());
                }
                JobState::Restarting => {
                    if job.target_sha.is_some() && job.target_sha.as_deref() == running_sha {
                        job.state = JobState::Succeeded;
                    } else {
                        job.state = JobState::Failed;
                        job.message = Some(
                            "The hub restarted, but is not running the new build.".to_string(),
                        );
                    }
                }
                _ => {}
            }
            job.finished_at.get_or_insert_with(now);
        }
        let log = Self {
            job: Arc::new(Mutex::new(job)),
            dir,
        };
        log.persist();
        log
    }

    pub fn snapshot(&self) -> Option<Job> {
        self.job.lock().ok().and_then(|job| job.clone())
    }

    /// Starts a new job, or returns `false` while one is under way.
    pub fn begin(&self) -> bool {
        let Ok(mut guard) = self.job.lock() else {
            return false;
        };
        if guard.as_ref().is_some_and(Job::is_active) {
            return false;
        }
        *guard = Some(Job {
            state: JobState::Running,
            steps: Vec::new(),
            started_at: now(),
            finished_at: None,
            target_sha: None,
            message: None,
            log_tail: VecDeque::new(),
        });
        drop(guard);
        let _ = std::fs::create_dir_all(&self.dir);
        let _ = std::fs::write(self.dir.join("update.log"), "");
        self.persist();
        true
    }

    fn change(&self, edit: impl FnOnce(&mut Job)) {
        if let Ok(mut guard) = self.job.lock()
            && let Some(job) = guard.as_mut()
        {
            edit(job);
        }
        self.persist();
    }

    fn persist(&self) {
        let Some(job) = self.snapshot() else {
            return;
        };
        let _ = std::fs::create_dir_all(&self.dir);
        let staged = self.dir.join("job.json.tmp");
        if let Ok(raw) = serde_json::to_vec_pretty(&job)
            && std::fs::write(&staged, raw).is_ok()
        {
            let _ = std::fs::rename(staged, self.dir.join("job.json"));
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn step(&self, name: &str) {
        self.line(&format!("── {name}"));
        self.change(|job| {
            job.steps.push(Step {
                name: name.to_string(),
                state: StepState::Running,
                detail: None,
            });
        });
    }

    /// Closes the step under way.
    pub fn end_step(&self, result: Result<Option<String>, String>) {
        let (state, detail) = match result {
            Ok(detail) => (StepState::Done, detail),
            Err(err) => (StepState::Failed, Some(err)),
        };
        if let Some(detail) = &detail {
            self.line(detail);
        }
        self.change(|job| {
            if let Some(step) = job.steps.last_mut() {
                step.state = state;
                step.detail = detail;
            }
        });
    }

    pub fn target(&self, sha: &str) {
        self.change(|job| job.target_sha = Some(sha.to_string()));
    }

    pub fn finish(&self, state: JobState, message: Option<String>) {
        self.change(|job| {
            job.state = state;
            job.message = message;
            if state != JobState::Restarting {
                job.finished_at = Some(now());
            }
        });
    }

    pub fn line(&self, line: &str) {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.dir.join("update.log"))
        {
            let _ = writeln!(file, "{line}");
        }
        if let Ok(mut guard) = self.job.lock()
            && let Some(job) = guard.as_mut()
        {
            if job.log_tail.len() >= TAIL_LINES {
                job.log_tail.pop_front();
            }
            job.log_tail
                .push_back(line.chars().take(LINE_LIMIT).collect());
        }
    }

    pub fn sink(&self) -> LineSink {
        let log = self.clone();
        Arc::new(move |line| log.line(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("bridge-update-job-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn a_restart_counts_as_success_only_on_the_new_build() {
        for (running, expected) in [("new", JobState::Succeeded), ("old", JobState::Failed)] {
            let dir = scratch();
            let log = JobLog::load(dir.clone(), None);
            assert!(log.begin());
            assert!(!log.begin(), "one update at a time");
            log.target("new");
            log.finish(JobState::Restarting, None);
            let after = JobLog::load(dir.clone(), Some(running));
            assert_eq!(after.snapshot().map(|j| j.state), Some(expected));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_job_cut_off_by_a_restart_is_interrupted_and_a_new_one_may_start() {
        let dir = scratch();
        let log = JobLog::load(dir.clone(), None);
        assert!(log.begin());
        log.step("Building");
        let after = JobLog::load(dir.clone(), None);
        assert_eq!(
            after.snapshot().map(|j| j.state),
            Some(JobState::Interrupted)
        );
        assert!(after.begin());
        let _ = std::fs::remove_dir_all(dir);
    }
}
