//! Updating Bridge from its own settings: the hub pulls its checkout, rebuilds itself, installs
//! the iOS app on the devices paired with its Mac, and restarts.
//!
//! Nothing about a machine is written in the repository. The checkout is the one the hub was
//! compiled from (`BRIDGE_SOURCE_DIR` overrides it), devices come from Xcode, and the service
//! that restarts the hub is read from how it was started.

mod command;
mod devices;
mod install;
mod job;
mod pipeline;
mod repo;
mod restart;

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::{Mutex, watch};

pub use command::{Cmd, LineSink, Runner, SystemRunner};
pub use devices::Device;
pub use job::{Job, JobState, Step, StepState};
pub use repo::Commit;
pub use restart::Restart;

use job::JobLog;
use pipeline::{Pipeline, Plan};

/// What the updater works on.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    /// The Bridge checkout to build from.
    pub source: Option<PathBuf>,
    /// The binary to replace.
    pub binary: Option<PathBuf>,
    /// The commit the running hub was built from.
    pub running_sha: Option<String>,
    pub restart: Restart,
    /// Apple team that signs the app, for a Mac whose Xcode project names none.
    pub team_id: Option<String>,
    /// Where job state and the log are kept.
    pub state_dir: PathBuf,
}

impl UpdateConfig {
    /// Reads this process and its build.
    #[must_use]
    pub fn detect(data_dir: &std::path::Path) -> Self {
        let env = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let source = env("BRIDGE_SOURCE_DIR")
            .or_else(|| option_env!("BRIDGE_SOURCE_DIR").map(str::to_string))
            .map(PathBuf::from)
            .filter(|dir| dir.join("scripts/web_bundle.py").is_file());
        Self {
            source,
            binary: std::env::current_exe().ok(),
            running_sha: option_env!("BRIDGE_BUILD_SHA")
                .filter(|sha| !sha.is_empty())
                .map(str::to_string),
            restart: Restart::detect(),
            team_id: env("BRIDGE_IOS_TEAM_ID")
                .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric())),
            state_dir: data_dir.join("update"),
        }
    }
}

/// What Settings shows.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub supported: bool,
    pub unsupported_reason: Option<String>,
    pub source_dir: Option<String>,
    pub running_sha: Option<String>,
    pub branch: Option<String>,
    /// Commits the running hub lacks, newest first.
    pub incoming: Vec<Commit>,
    /// Why GitHub could not be asked for new commits.
    pub check_error: Option<String>,
    /// Why an update would be refused.
    pub blocker: Option<String>,
    pub restart: &'static str,
    pub devices: Vec<Device>,
    pub devices_error: Option<String>,
    /// Agent turns a restart would cut off. Filled in by the route.
    pub active_runs: usize,
    pub job: Option<Job>,
}

/// Why an update did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The request asks for something that can't be done.
    Invalid(String),
    /// The hub or its checkout isn't ready for it.
    Blocked(String),
}

/// Owns the one update that can run at a time.
pub struct Updater {
    config: Option<UpdateConfig>,
    runner: Arc<dyn Runner>,
    log: Option<JobLog>,
    /// Turns `true` once the hub has been told to stop.
    stopping: watch::Receiver<bool>,
    /// Held while a request is checked and recorded, so that two can't both use the checkout.
    starting: Mutex<()>,
}

impl Updater {
    #[must_use]
    pub fn new(config: UpdateConfig, runner: Arc<dyn Runner>) -> Self {
        let log = JobLog::load(config.state_dir.clone(), config.running_sha.as_deref());
        Self {
            config: Some(config),
            runner,
            log: Some(log),
            stopping: watch::channel(false).1,
            starting: Mutex::new(()),
        }
    }

    /// Says when the hub is stopping, which is how a restart that worked is recognised.
    #[must_use]
    pub fn with_shutdown(mut self, stopping: watch::Receiver<bool>) -> Self {
        self.stopping = stopping;
        self
    }

    /// An updater that does nothing, for hubs assembled without one.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            config: None,
            runner: Arc::new(SystemRunner),
            log: None,
            stopping: watch::channel(false).1,
            starting: Mutex::new(()),
        }
    }

    fn ready(&self) -> Result<(&UpdateConfig, &JobLog, &PathBuf, &PathBuf), String> {
        let (Some(config), Some(log)) = (&self.config, &self.log) else {
            return Err("this hub can't update itself".to_string());
        };
        let Some(source) = &config.source else {
            return Err(
                "the source checkout this hub was built from is gone. Set BRIDGE_SOURCE_DIR \
                        to a Bridge checkout and restart the hub."
                    .to_string(),
            );
        };
        let Some(binary) = &config.binary else {
            return Err("the hub can't tell which file it runs from".to_string());
        };
        Ok((config, log, source, binary))
    }

    /// `check` asks GitHub for new commits first.
    pub async fn status(&self, check: bool) -> Status {
        let mut status = Status {
            supported: false,
            unsupported_reason: None,
            source_dir: None,
            running_sha: None,
            branch: None,
            incoming: Vec::new(),
            check_error: None,
            blocker: None,
            restart: Restart::Manual.name(),
            devices: Vec::new(),
            devices_error: None,
            active_runs: 0,
            job: None,
        };
        let (config, log, source, _) = match self.ready() {
            Ok(ready) => ready,
            Err(reason) => {
                status.unsupported_reason = Some(reason);
                return status;
            }
        };
        let runner = self.runner.as_ref();
        status.supported = true;
        status.source_dir = Some(source.display().to_string());
        status.running_sha.clone_from(&config.running_sha);
        status.restart = config.restart.name();
        status.job = log.snapshot();
        // Progress is polled often, and a running job is already using the checkout and Xcode.
        if !status.job.as_ref().is_some_and(Job::is_active) {
            let branch = repo::default_branch(runner, source).await;
            if check {
                status.check_error = repo::fetch(runner, source, &branch).await.err();
            }
            status.blocker = repo::blocker(runner, source, &branch).await;
            match repo::incoming(runner, source, config.running_sha.as_deref(), &branch).await {
                Ok(commits) => status.incoming = commits,
                Err(err) => {
                    status.check_error.get_or_insert(err);
                }
            }
            match devices::discover(runner, &config.state_dir).await {
                Ok(found) => status.devices = found,
                Err(err) => status.devices_error = Some(err),
            }
            status.branch = Some(branch);
        }
        status
    }

    /// Starts updating the hub and the app on the devices with these udids.
    ///
    /// # Errors
    /// [`StartError`] if there is nothing to do, a device isn't paired, the checkout can't be
    /// fast-forwarded, or an update is already running.
    pub async fn start(&self, server: bool, udids: &[String]) -> Result<Job, StartError> {
        let (config, log, source, binary) = self.ready().map_err(StartError::Blocked)?;
        if !server && udids.is_empty() {
            return Err(StartError::Invalid(
                "choose the hub or a device".to_string(),
            ));
        }
        let running = || StartError::Blocked("an update is already running".to_string());
        let _starting = self.starting.lock().await;
        if log.snapshot().is_some_and(|job| job.is_active()) {
            return Err(running());
        }
        let mut chosen: Vec<Device> = Vec::new();
        if !udids.is_empty() {
            let paired = devices::discover(self.runner.as_ref(), &config.state_dir)
                .await
                .map_err(StartError::Blocked)?;
            for udid in udids {
                let Some(device) = paired.iter().find(|d| &d.udid == udid) else {
                    return Err(StartError::Invalid(format!(
                        "no paired device has the id {udid}"
                    )));
                };
                if !chosen.contains(device) {
                    chosen.push(device.clone());
                }
            }
        }
        let branch = repo::default_branch(self.runner.as_ref(), source).await;
        if let Some(blocker) = repo::blocker(self.runner.as_ref(), source, &branch).await {
            return Err(StartError::Blocked(blocker));
        }
        if !log.begin() {
            return Err(running());
        }
        let job = log
            .snapshot()
            .ok_or_else(|| StartError::Blocked("the update could not be recorded".to_string()))?;

        let plan = Plan {
            server,
            devices: chosen,
        };
        let (runner, log) = (self.runner.clone(), log.clone());
        let (source, binary) = (source.clone(), binary.clone());
        let (restart, team_id) = (config.restart.clone(), config.team_id.clone());
        let stopping = self.stopping.clone();
        let work = tokio::spawn({
            let log = log.clone();
            async move {
                let pipeline = Pipeline {
                    runner: runner.as_ref(),
                    log: &log,
                    source: &source,
                    binary: &binary,
                    restart: &restart,
                    stopping,
                    team_id: team_id.as_deref(),
                };
                pipeline.run(&plan).await;
            }
        });
        tokio::spawn(async move {
            if work.await.is_err() {
                log.finish(
                    JobState::Failed,
                    Some(format!(
                        "The updater crashed. See {}.",
                        log.dir().join("update.log").display()
                    )),
                );
            }
        });
        Ok(job)
    }
}
