//! The iPhones and iPads paired with the hub's Mac, asked for each time: no device is written down.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::command::{Cmd, LineSink, Runner};

/// A paired iOS device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub udid: String,
    pub name: String,
    pub model: String,
    pub os_version: String,
    /// Whether Xcode can reach it right now (cable or the same network).
    pub reachable: bool,
}

fn text(value: &Value, path: &str) -> String {
    value
        .pointer(path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A udid goes into `xcodebuild -destination id=…`, so it may not carry anything else.
fn is_udid(udid: &str) -> bool {
    !udid.is_empty()
        && !udid.starts_with('-')
        && udid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Reads `devicectl list devices --json-output`.
pub fn parse(json: &str) -> Result<Vec<Device>, String> {
    let payload: Value =
        serde_json::from_str(json).map_err(|err| format!("unreadable device list: {err}"))?;
    let listed = payload
        .pointer("/result/devices")
        .and_then(Value::as_array)
        .ok_or("the device list has no devices field")?;
    let mut devices: Vec<Device> = listed
        .iter()
        .filter(|d| text(d, "/hardwareProperties/platform") == "iOS")
        // Simulators are "virtual".
        .filter(|d| text(d, "/hardwareProperties/reality") != "virtual")
        .filter(|d| text(d, "/connectionProperties/pairingState") == "paired")
        .filter_map(|d| {
            let udid = text(d, "/hardwareProperties/udid");
            if !is_udid(&udid) {
                return None;
            }
            let model = text(d, "/hardwareProperties/marketingName");
            let name = text(d, "/deviceProperties/name");
            Some(Device {
                name: if name.is_empty() { model.clone() } else { name },
                model,
                os_version: text(d, "/deviceProperties/osVersionNumber"),
                reachable: text(d, "/connectionProperties/tunnelState") != "unavailable",
                udid,
            })
        })
        .collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.udid.cmp(&b.udid)));
    Ok(devices)
}

/// Asks Xcode which devices are paired. `scratch` is a folder for its report.
pub async fn discover(runner: &dyn Runner, scratch: &Path) -> Result<Vec<Device>, String> {
    if !cfg!(target_os = "macos") {
        return Err("installing the iOS app needs the hub to run on a Mac with Xcode".to_string());
    }
    std::fs::create_dir_all(scratch).map_err(|err| format!("no scratch folder: {err}"))?;
    let report = scratch.join(format!("devices-{}.json", uuid::Uuid::new_v4()));
    let quiet: LineSink = Arc::new(|_| {});
    let args = [
        "devicectl".to_string(),
        "list".to_string(),
        "devices".to_string(),
        "--json-output".to_string(),
        report.display().to_string(),
    ];
    let ran = runner.run(Cmd::new("xcrun", args, scratch), quiet).await;
    let read = std::fs::read_to_string(&report);
    let _ = std::fs::remove_file(&report);
    ran?;
    parse(&read.map_err(|err| format!("Xcode wrote no device list: {err}"))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paired_physical_ios_devices_are_listed() {
        let device = |platform: &str, udid: &str, pairing: &str, tunnel: &str| {
            serde_json::json!({
                "hardwareProperties": {
                    "platform": platform, "udid": udid, "reality": "physical",
                    "marketingName": "iPhone 17"
                },
                "deviceProperties": { "name": udid, "osVersionNumber": "27.0" },
                "connectionProperties": { "pairingState": pairing, "tunnelState": tunnel }
            })
        };
        let json = serde_json::json!({ "result": { "devices": [
            device("iOS", "B-phone", "paired", "disconnected"),
            device("iOS", "A-ipad", "paired", "unavailable"),
            device("watchOS", "C-watch", "paired", "connected"),
            device("iOS", "D-stranger", "unpaired", "connected"),
            device("iOS", "E bad; id", "paired", "connected"),
            device("iOS", "-F-flag", "paired", "connected"),
            device("iOS", "G-unknown", "", "connected"),
        ] } });
        let devices = parse(&json.to_string()).unwrap_or_default();
        let listed: Vec<(&str, bool)> = devices
            .iter()
            .map(|d| (d.udid.as_str(), d.reachable))
            .collect();
        assert_eq!(listed, [("A-ipad", false), ("B-phone", true)]);
        assert!(parse("{}").is_err());
        assert!(parse("not json").is_err());
    }
}
