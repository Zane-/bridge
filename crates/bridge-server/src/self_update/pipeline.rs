//! Pull, build, install the app on each device, install the hub, restart.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::watch;

use super::command::{Cmd, Runner};
use super::devices::Device;
use super::install::replace_binary;
use super::job::{JobLog, JobState};
use super::repo;
use super::restart::Restart;

/// Long enough for the app to read that the hub is about to restart.
const RESTART_NOTICE: Duration = Duration::from_secs(3);
/// How long a hub that asked to be restarted waits before saying it wasn't.
const RESTART_LIMIT: Duration = Duration::from_mins(2);
/// How long after the restart command fails the hub may still be told to stop. The supervisor
/// signals the command along with the hub, so it can die first.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// What to update.
#[derive(Debug, Clone)]
pub struct Plan {
    pub server: bool,
    pub devices: Vec<Device>,
}

pub struct Pipeline<'a> {
    pub runner: &'a dyn Runner,
    pub log: &'a JobLog,
    pub source: &'a Path,
    /// The binary the hub runs from, which is replaced.
    pub binary: &'a Path,
    pub restart: &'a Restart,
    /// Turns `true` once the hub has been told to stop.
    pub stopping: watch::Receiver<bool>,
    /// Apple team that signs the app, if the Xcode project names none.
    pub team_id: Option<&'a str>,
}

impl Pipeline<'_> {
    /// Runs one command as a step of its own.
    async fn step(&self, name: &str, cmd: Cmd) -> Result<String, String> {
        self.log.step(name);
        let result = self.runner.run(cmd, self.log.sink()).await;
        self.log.end_step(result.clone().map(|_| None));
        result
    }

    /// Records the outcome of work done in-process as the current step.
    fn settle<T>(&self, result: Result<T, String>) -> Result<T, String> {
        self.log
            .end_step(result.as_ref().map(|_| None).map_err(Clone::clone));
        result
    }

    pub async fn run(&self, plan: &Plan) {
        match self.update(plan).await {
            Ok(failed_devices) => self.finish(plan, &failed_devices).await,
            Err(err) => self.log.finish(JobState::Failed, Some(err)),
        }
    }

    /// Returns the names of devices the app could not be installed on.
    async fn update(&self, plan: &Plan) -> Result<Vec<String>, String> {
        self.pull().await?;
        let built = if plan.server {
            Some(self.build_hub().await?)
        } else {
            None
        };
        let failed = self.install_apps(&plan.devices).await?;
        if let Some(built) = built {
            self.log.step("Installing the new hub");
            let binary = self.binary.to_path_buf();
            let installed = tokio::task::spawn_blocking(move || replace_binary(&built, &binary))
                .await
                .unwrap_or_else(|err| Err(format!("could not install the new hub: {err}")));
            self.settle(installed)?;
        }
        Ok(failed)
    }

    async fn pull(&self) -> Result<(), String> {
        self.log.step("Getting the latest code");
        let branch = repo::default_branch(self.runner, self.source).await;
        let pulled = async {
            if let Some(blocker) = repo::blocker(self.runner, self.source, &branch).await {
                return Err(blocker);
            }
            repo::fetch(self.runner, self.source, &branch).await?;
            repo::fast_forward(self.runner, self.source, &branch).await?;
            repo::head(self.runner, self.source).await
        }
        .await;
        let sha = self.settle(pulled)?;
        self.log.target(&sha);
        Ok(())
    }

    async fn build_hub(&self) -> Result<PathBuf, String> {
        self.step(
            "Preparing the web app",
            Cmd::new("python3", ["scripts/web_bundle.py"], self.source).minutes(20),
        )
        .await?;
        let target = self.source.join("target");
        let args = [
            "build".to_string(),
            "--release".to_string(),
            "--bin".to_string(),
            "bridge".to_string(),
            "--target-dir".to_string(),
            target.display().to_string(),
        ];
        self.step(
            "Building the hub",
            Cmd::new("cargo", args, self.source).minutes(60),
        )
        .await?;
        let built = target.join("release").join("bridge");
        self.step(
            "Checking the new hub starts",
            Cmd::new(built.display().to_string(), ["--version"], self.source),
        )
        .await?;
        Ok(built)
    }

    /// Brings the native project up to date, then builds and installs per device. A failure on
    /// one device leaves the others and the hub update going.
    async fn install_apps(&self, devices: &[Device]) -> Result<Vec<String>, String> {
        if devices.is_empty() {
            return Ok(Vec::new());
        }
        let app = self.source.join("app");
        if let Err(err) = self.prepare_app(&app).await {
            self.log
                .line(&format!("The iOS app could not be prepared: {err}"));
            return Ok(devices.iter().map(|d| d.name.clone()).collect());
        }
        let mut failed = Vec::new();
        for device in devices {
            if self.install_app(&app, device).await.is_err() {
                failed.push(device.name.clone());
            }
        }
        Ok(failed)
    }

    async fn prepare_app(&self, app: &Path) -> Result<(), String> {
        if needs_install(app) {
            self.step(
                "Installing app packages",
                Cmd::new("npm", ["ci", "--no-audit", "--no-fund"], app).minutes(20),
            )
            .await?;
        }
        let prebuilt = self
            .step(
                "Updating the iOS project",
                Cmd::new("npx", ["expo", "prebuild", "--platform", "ios"], app).minutes(30),
            )
            .await;
        // Prebuild rewrites the scripts in package.json, which would block the next pull.
        let restored = self
            .runner
            .run(
                Cmd::new("git", ["checkout", "--quiet", "--", "package.json"], app),
                self.log.sink(),
            )
            .await;
        prebuilt?;
        restored.map(drop)
    }

    async fn install_app(&self, app: &Path, device: &Device) -> Result<(), String> {
        let destination = format!("id={}", device.udid);
        let mut args: Vec<String> = [
            "-workspace",
            "ios/Bridge.xcworkspace",
            "-scheme",
            "Bridge",
            "-configuration",
            "Release",
            "-destination",
            destination.as_str(),
            "-derivedDataPath",
            "ios/build",
            "-allowProvisioningUpdates",
            "-allowProvisioningDeviceRegistration",
            "-quiet",
            "build",
        ]
        .map(str::to_string)
        .to_vec();
        if let Some(team) = self.team_id {
            args.push(format!("DEVELOPMENT_TEAM={team}"));
            args.push("CODE_SIGN_STYLE=Automatic".to_string());
        }
        self.step(
            &format!("Building the app for {}", device.name),
            Cmd::new("xcodebuild", args, app).minutes(60),
        )
        .await?;
        let install = [
            "devicectl",
            "device",
            "install",
            "app",
            "--device",
            device.udid.as_str(),
            "ios/build/Build/Products/Release-iphoneos/Bridge.app",
        ];
        self.step(
            &format!("Installing on {}", device.name),
            Cmd::new("xcrun", install, app).minutes(10),
        )
        .await
        .map(drop)
    }

    async fn finish(&self, plan: &Plan, failed: &[String]) {
        let apps = (!failed.is_empty()).then(|| {
            format!(
                "The app was not installed on {}. Unlock it, keep it on the same network, and try \
                 again.",
                failed.join(", ")
            )
        });
        if !plan.server {
            let state = if failed.is_empty() {
                JobState::Succeeded
            } else {
                JobState::Failed
            };
            self.log.finish(state, apps);
            return;
        }
        if *self.restart == Restart::Manual {
            let note = "Restart the hub to run the new version.".to_string();
            let message = apps.map_or_else(|| note.clone(), |apps| format!("{apps} {note}"));
            self.log.finish(JobState::Succeeded, Some(message));
            return;
        }
        self.log.finish(JobState::Restarting, apps);
        tokio::time::sleep(RESTART_NOTICE).await;
        let asked = self
            .restart
            .run(self.runner, self.source, self.log.sink())
            .await;
        let (why, grace) = match asked {
            Ok(()) => ("nothing stopped it".to_string(), RESTART_LIMIT),
            Err(err) => (err, STOP_GRACE),
        };
        // Stopping means the restart worked: the job stays `Restarting` for the new hub to settle.
        if stops_within(self.stopping.clone(), grace).await {
            return;
        }
        self.log.finish(
            JobState::Failed,
            Some(format!(
                "Installed, but the hub did not restart: {why}. Restart it yourself."
            )),
        );
    }
}

/// Whether `node_modules` is older than the lockfile. A linked one belongs to another checkout.
fn needs_install(app: &Path) -> bool {
    let modules = app.join("node_modules");
    if modules.is_symlink() {
        return false;
    }
    let modified = |path: PathBuf| path.metadata().and_then(|m| m.modified()).ok();
    match (
        modified(modules.join(".package-lock.json")),
        modified(app.join("package-lock.json")),
    ) {
        (Some(installed), Some(lock)) => installed < lock,
        _ => true,
    }
}

async fn stops_within(mut stopping: watch::Receiver<bool>, grace: Duration) -> bool {
    let stopped = async move {
        // With nobody left to send a stop there is none to see, but the wait still applies.
        if stopping.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::time::timeout(grace, stopped).await.is_ok()
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::super::command::LineSink;
    use super::*;

    /// A supervisor whose restart command is killed, with or without the hub being told to stop.
    struct KilledRestart {
        stop: watch::Sender<bool>,
        stops_the_hub: bool,
    }

    #[async_trait]
    impl Runner for KilledRestart {
        async fn run(&self, cmd: Cmd, _sink: LineSink) -> Result<String, String> {
            if cmd.program != "launchctl" {
                return Ok("501\n".to_string());
            }
            if self.stops_the_hub {
                let stop = self.stop.clone();
                // The command dies before the hub has handled its own signal.
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let _ = stop.send(true);
                });
            }
            Err("`launchctl` failed (signal: 15)".to_string())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_killed_restart_command_is_not_a_failure_when_the_hub_is_stopping() {
        for (stops_the_hub, expected) in [(true, JobState::Restarting), (false, JobState::Failed)] {
            let dir =
                std::env::temp_dir().join(format!("bridge-update-stop-{}", uuid::Uuid::new_v4()));
            let log = JobLog::load(dir.clone(), None);
            assert!(log.begin());
            let (stop, stopping) = watch::channel(false);
            let runner = KilledRestart {
                stop,
                stops_the_hub,
            };
            let restart = Restart::Launchd {
                label: "io.example.hub".to_string(),
            };
            let pipeline = Pipeline {
                runner: &runner,
                log: &log,
                source: &dir,
                binary: &dir,
                restart: &restart,
                stopping,
                team_id: None,
            };
            let plan = Plan {
                server: true,
                devices: Vec::new(),
            };
            pipeline.finish(&plan, &[]).await;
            assert_eq!(log.snapshot().map(|j| j.state), Some(expected));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
