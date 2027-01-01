//! Restarting the hub through whatever supervises it, worked out while it runs.

use std::path::Path;
use std::sync::Arc;

use super::command::{Cmd, LineSink, Runner};

/// What restarts the hub after a new binary is in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restart {
    Launchd { label: String },
    Systemd { unit: String },
    Manual,
}

impl Restart {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Launchd { .. } => "launchd",
            Self::Systemd { .. } => "systemd",
            Self::Manual => "manual",
        }
    }

    /// Reads how this process was started.
    #[must_use]
    pub fn detect() -> Self {
        let env = |name: &str| std::env::var(name).ok();
        let cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        Self::from(
            cfg!(target_os = "macos"),
            env("XPC_SERVICE_NAME").as_deref(),
            env("INVOCATION_ID").as_deref(),
            &cgroup,
        )
    }

    fn from(macos: bool, xpc: Option<&str>, invocation: Option<&str>, cgroup: &str) -> Self {
        if macos {
            // launchd names its jobs here. A terminal has "0", and an app "application.…".
            let job = xpc.filter(|l| !matches!(*l, "" | "0") && !l.starts_with("application."));
            return job.map_or(Self::Manual, |label| Self::Launchd {
                label: label.to_string(),
            });
        }
        // Only a unit of the user's own manager can be restarted with `--user`.
        let unit = cgroup
            .lines()
            .filter(|line| line.contains("/user@"))
            .filter_map(|line| line.rsplit('/').next())
            .find(|last| last.ends_with(".service") && !last.starts_with("user@"));
        match (invocation, unit) {
            (Some(_), Some(unit)) => Self::Systemd {
                unit: unit.to_string(),
            },
            _ => Self::Manual,
        }
    }

    /// Asks the supervisor to restart the hub. The hub is usually stopped before this returns.
    ///
    /// # Errors
    /// If the supervisor can't be asked.
    pub async fn run(&self, runner: &dyn Runner, cwd: &Path, sink: LineSink) -> Result<(), String> {
        match self {
            Self::Manual => Ok(()),
            Self::Launchd { label } => {
                let uid = runner
                    .run(Cmd::new("id", ["-u"], cwd), Arc::new(|_| {}))
                    .await?;
                let target = format!("gui/{}/{label}", uid.trim());
                runner
                    .run(
                        Cmd::new("launchctl", ["kickstart", "-k", &target], cwd),
                        sink,
                    )
                    .await
                    .map(drop)
            }
            Self::Systemd { unit } => runner
                .run(
                    Cmd::new(
                        "systemctl",
                        ["--user", "--no-block", "restart", "--", unit.as_str()],
                        cwd,
                    ),
                    sink,
                )
                .await
                .map(drop),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_supervisor_is_read_from_how_the_hub_was_started() {
        let launchd = Restart::from(true, Some("io.example.hub"), None, "");
        assert_eq!(
            launchd,
            Restart::Launchd {
                label: "io.example.hub".to_string()
            }
        );
        for xpc in [None, Some("0"), Some(""), Some("application.com.apple.x")] {
            assert_eq!(Restart::from(true, xpc, None, ""), Restart::Manual);
        }
        let cgroup = "0::/user.slice/user-501.slice/user@501.service/app.slice/hub.service\n";
        assert_eq!(
            Restart::from(false, None, Some("abc"), cgroup),
            Restart::Systemd {
                unit: "hub.service".to_string()
            }
        );
        assert_eq!(Restart::from(false, None, None, cgroup), Restart::Manual);
        let system = "0::/system.slice/hub.service\n";
        assert_eq!(
            Restart::from(false, None, Some("abc"), system),
            Restart::Manual
        );
    }
}
