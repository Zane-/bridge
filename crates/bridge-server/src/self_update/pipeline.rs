//! Pull, build, install the app on each device, install the hub, restart.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::command::{Cmd, Runner};
use super::devices::Device;
use super::job::{JobLog, JobState};
use super::repo;
use super::restart::Restart;

/// Long enough for the app to read that the hub is about to restart.
const RESTART_NOTICE: Duration = Duration::from_secs(3);
/// How long a hub that asked to be restarted waits before saying it wasn't.
const RESTART_LIMIT: Duration = Duration::from_mins(2);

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
            self.settle(replace_binary(&built, self.binary))?;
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
        // A restart that works ends this process long before the wait does.
        let why = match asked {
            Ok(()) => {
                tokio::time::sleep(RESTART_LIMIT).await;
                "nothing stopped it".to_string()
            }
            Err(err) => err,
        };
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

/// Puts `built` where the hub runs from, keeping the old binary as `<name>.previous`.
fn replace_binary(built: &Path, binary: &Path) -> Result<(), String> {
    if built == binary {
        return Ok(());
    }
    let read = |path: &Path| std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()));
    let new = read(built)?;
    // Installing the same build twice must not replace the older one worth going back to.
    if read(binary).is_ok_and(|old| old == new) {
        return Ok(());
    }
    let sibling = |suffix: &str| {
        let mut name = binary.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        binary.with_file_name(name)
    };
    let failed = |e: std::io::Error| format!("could not install to {}: {e}", binary.display());
    if binary.is_file() {
        std::fs::copy(binary, sibling(".previous")).map_err(failed)?;
    }
    let staged = sibling(".new");
    std::fs::copy(built, &staged).map_err(failed)?;
    std::fs::rename(&staged, binary).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_binary_is_kept_and_reinstalling_the_same_build_keeps_it() {
        let dir = std::env::temp_dir().join(format!("bridge-update-bin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let (built, binary) = (dir.join("built"), dir.join("bridge"));
        std::fs::write(&built, "new").unwrap_or_default();
        std::fs::write(&binary, "old").unwrap_or_default();
        for _ in 0..2 {
            assert_eq!(replace_binary(&built, &binary), Ok(()));
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        assert_eq!(read("bridge"), "new");
        assert_eq!(read("bridge.previous"), "old");
        let _ = std::fs::remove_dir_all(dir);
    }
}
