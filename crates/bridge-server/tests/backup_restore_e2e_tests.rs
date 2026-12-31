//! End-to-end CLI tests for `bridge backup` and `bridge restore`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bridge_core::{
    AgentRole, BridgeStore, ChatSearchQuery, CreateAttachment, CreateItem, CreateThread,
    CreateToken, ItemKind, MessageSource, PostMessage, Priority, SearchScope, UpsertProject,
};
use bridge_store::SqliteStore;
use serde_json::Value;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "bridge-backup-cli-{label}-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bridge_bin() -> &'static str {
    env!("CARGO_BIN_EXE_bridge")
}

fn run_bridge(args: &[&str]) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(bridge_bin()).args(args).output()?)
}

fn assert_ok(output: &Output, ctx: &str) {
    assert!(
        output.status.success(),
        "{ctx} failed (status={}):\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_err_contains(output: &Output, needle: &str, ctx: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains(needle),
        "{ctx}: expected failure containing {needle:?}, got status={} stdout={} stderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn seed_hub(
    hub_dir: &Path,
) -> Result<(PathBuf, String, String, String, Vec<u8>), Box<dyn Error>> {
    let db_path = hub_dir.join("bridge.db");
    let store = SqliteStore::open(&db_path)?;

    let webhook_secret = "DISCORD_SECRET_VALUE_424242";
    store
        .upsert_project(UpsertProject {
            slug: "orbit".to_string(),
            name: "Orbit".to_string(),
            repo: Some("acme/orbit".to_string()),
            default_branch: Some("main".to_string()),
            goal: Some("Ship reliable backups".to_string()),
            codepaths: None,
            conventions: None,
            discord_channel_id: Some("999888777".to_string()),
            discord_webhook_url: Some(format!(
                "https://discord.com/api/webhooks/1234567890/{webhook_secret}"
            )),
        })
        .await?;

    let token = store
        .create_token(CreateToken {
            name: "local-admin".to_string(),
            agent_id: "alex".to_string(),
            role: AgentRole::Admin,
            model: None,
        })
        .await?;

    store
        .create_item(CreateItem {
            project_slug: "orbit".to_string(),
            external_id: None,
            title: "Verify WAL backups".to_string(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P1,
            description: "Ensure restore checks integrity".to_string(),
            author_id: "alex".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: vec![],
            acceptance_criteria: vec![],
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    store
        .create_thread(CreateThread {
            project_slug: "orbit".to_string(),
            title: "Disaster recovery".to_string(),
            body: "Document backup checks".to_string(),
            tags: vec!["ops".to_string()],
            category: Some("architecture".to_string()),
            author_id: "alex".to_string(),
            author_model: None,
            pinned: false,
        })
        .await?;

    store
        .post_message(PostMessage {
            project_slug: "orbit".to_string(),
            channel: "general".to_string(),
            author_id: "alex".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "unique-backup-search-phrase".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    let payload = b"binary-\x00-\xff-attachment-data".to_vec();
    let att = store
        .create_attachment(CreateAttachment {
            project_slug: "orbit".to_string(),
            uploader_id: "alex".to_string(),
            filename: "diagram.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            data: payload.clone(),
        })
        .await?;

    // Place sibling secrets and an orphan temp file alongside the live DB.
    fs::write(hub_dir.join("admin.token"), &token.plaintext)?;
    fs::write(hub_dir.join("agent.token"), "brg_othersecret")?;
    fs::write(
        hub_dir.join("apns.p8"),
        "-----BEGIN PRIVATE KEY-----\nFAKE_APNS_KEY\n-----END PRIVATE KEY-----\n",
    )?;
    fs::write(
        hub_dir.join("dispatch.toml"),
        "enabled = false\ntoken_file = \"admin.token\"\n",
    )?;
    fs::write(hub_dir.join("attachments").join("orphan.tmp"), b"inflight")?;

    Ok((
        db_path,
        token.plaintext,
        webhook_secret.to_string(),
        att.id,
        payload,
    ))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn backup_and_restore_round_trip_excludes_secrets_and_preserves_data()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new("roundtrip")?;
    let hub_dir = root.0.join("hub");
    fs::create_dir_all(&hub_dir)?;
    let (db_path, token_plaintext, webhook_secret, att_id, att_payload) =
        seed_hub(&hub_dir).await?;

    let backup_dir = root.0.join("backups").join("snap-1");
    let out = run_bridge(&[
        "backup",
        backup_dir.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
    ])?;
    assert_ok(&out, "bridge backup");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("cleared discord_webhook_url"));
    assert!(stdout.contains("orbit"));

    // Refuses to overwrite an existing backup path.
    let dup = run_bridge(&[
        "backup",
        backup_dir.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
    ])?;
    assert_err_contains(&dup, "refusing to overwrite", "duplicate backup");

    // Check owner-only permissions on backup dir, manifest, DB, and attachment blobs.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&backup_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(backup_dir.join("attachments"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        for file in [
            backup_dir.join("bridge.db"),
            backup_dir.join("manifest.json"),
            backup_dir.join("attachments").join(&att_id),
        ] {
            assert_eq!(
                fs::metadata(&file)?.permissions().mode() & 0o777,
                0o600,
                "expected 0600 on {}",
                file.display()
            );
        }
    }

    // Verify no secret files or secret strings exist anywhere inside the backup directory.
    assert!(!backup_dir.join("admin.token").exists());
    assert!(!backup_dir.join("agent.token").exists());
    assert!(!backup_dir.join("apns.p8").exists());
    assert!(!backup_dir.join("dispatch.toml").exists());
    assert!(!backup_dir.join("attachments").join("orphan.tmp").exists());
    for file in [
        backup_dir.join("bridge.db"),
        backup_dir.join("manifest.json"),
        backup_dir.join("attachments").join(&att_id),
    ] {
        let raw = fs::read(&file)?;
        for forbidden in [
            webhook_secret.as_bytes(),
            token_plaintext.as_bytes(),
            b"FAKE_APNS_KEY",
            b"brg_othersecret",
        ] {
            assert!(
                !raw.windows(forbidden.len()).any(|w| w == forbidden),
                "secret leaked in {}",
                file.display()
            );
        }
    }

    let manifest: Value = serde_json::from_slice(&fs::read(backup_dir.join("manifest.json"))?)?;
    assert_eq!(manifest["format_version"], 1);
    assert_eq!(
        manifest["cleared_discord_webhooks"],
        serde_json::json!(["orbit"])
    );

    // --verify-only passes without creating target data.
    let restored_dir = root.0.join("restored");
    let restored_db = restored_dir.join("bridge.db");
    let verify = run_bridge(&[
        "restore",
        backup_dir.to_str().unwrap(),
        "--db",
        restored_db.to_str().unwrap(),
        "--verify-only",
    ])?;
    assert_ok(&verify, "bridge restore --verify-only");
    assert!(!restored_db.exists());

    // Restore into a fresh location succeeds without --force.
    let restore = run_bridge(&[
        "restore",
        backup_dir.to_str().unwrap(),
        "--db",
        restored_db.to_str().unwrap(),
    ])?;
    assert_ok(&restore, "bridge restore fresh");
    let restore_stdout = String::from_utf8_lossy(&restore.stdout);
    assert!(restore_stdout.contains("reconfigure discord_webhook_url"));
    assert!(restore_stdout.contains("orbit"));

    let restored_store = SqliteStore::open(&restored_db)?;
    let proj = restored_store
        .get_project("orbit")
        .await?
        .expect("orbit restored");
    assert_eq!(proj.discord_webhook_url, None);
    assert_eq!(proj.discord_channel_id.as_deref(), Some("999888777"));
    let auth = restored_store
        .authenticate_token(&token_plaintext)
        .await?
        .expect("original token still authenticates after restore");
    assert_eq!(auth.agent_id, "alex");
    let att = restored_store.get_attachment(&att_id).await?;
    assert_eq!(att.data, att_payload);
    let hits = restored_store
        .search_chat(ChatSearchQuery {
            project_slug: Some("orbit".to_string()),
            query: "unique-backup-search-phrase".to_string(),
            scope: SearchScope::All,
            limit: 10,
        })
        .await?;
    assert_eq!(hits.len(), 1);
    drop(restored_store);

    // Replace existing DB with stale sidecars and sibling secrets.
    let target_dir = root.0.join("existing");
    fs::create_dir_all(target_dir.join("attachments"))?;
    let target_db = target_dir.join("bridge.db");
    fs::write(&target_db, b"old-db")?;
    fs::write(target_dir.join("bridge.db-wal"), b"stale-wal-bytes")?;
    fs::write(target_dir.join("bridge.db-shm"), b"stale-shm-bytes")?;
    fs::write(target_dir.join("attachments").join("old-blob"), b"old")?;
    fs::write(target_dir.join("admin.token"), b"keep-my-token")?;
    fs::write(target_dir.join("apns.p8"), b"keep-my-key")?;
    fs::write(target_dir.join("dispatch.toml"), b"keep-my-config")?;

    // Without --force, existing target is untouched.
    let refused = run_bridge(&[
        "restore",
        backup_dir.to_str().unwrap(),
        "--db",
        target_db.to_str().unwrap(),
    ])?;
    assert_err_contains(&refused, "--force", "restore without --force");
    assert_eq!(fs::read(&target_db)?, b"old-db");

    // With --force, stale sidecars are cleared into rollback dir, secrets remain untouched.
    let forced = run_bridge(&[
        "restore",
        backup_dir.to_str().unwrap(),
        "--db",
        target_db.to_str().unwrap(),
        "--force",
    ])?;
    assert_ok(&forced, "bridge restore --force");
    assert!(!target_dir.join("bridge.db-wal").exists());
    assert!(!target_dir.join("bridge.db-shm").exists());
    assert!(!target_dir.join("attachments").join("old-blob").exists());
    assert_eq!(fs::read(target_dir.join("admin.token"))?, b"keep-my-token");
    assert_eq!(fs::read(target_dir.join("apns.p8"))?, b"keep-my-key");
    assert_eq!(
        fs::read(target_dir.join("dispatch.toml"))?,
        b"keep-my-config"
    );

    let rollback_dirs: Vec<PathBuf> = fs::read_dir(&target_dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".bridge-pre-restore-"))
        })
        .collect();
    assert_eq!(rollback_dirs.len(), 1);
    assert_eq!(fs::read(rollback_dirs[0].join("bridge.db"))?, b"old-db");
    assert_eq!(
        fs::read(rollback_dirs[0].join("bridge.db-wal"))?,
        b"stale-wal-bytes"
    );
    assert_eq!(
        fs::read(rollback_dirs[0].join("attachments").join("old-blob"))?,
        b"old"
    );

    let forced_store = SqliteStore::open(&target_db)?;
    assert_eq!(
        forced_store.get_attachment(&att_id).await?.data,
        att_payload
    );

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restore_rejects_tampered_backups_before_touching_existing_data()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new("tamper")?;
    let hub_dir = root.0.join("hub");
    fs::create_dir_all(&hub_dir)?;
    let (db_path, _, _, att_id, _) = seed_hub(&hub_dir).await?;

    let good = root.0.join("good");
    assert_ok(
        &run_bridge(&[
            "backup",
            good.to_str().unwrap(),
            "--db",
            db_path.to_str().unwrap(),
        ])?,
        "create baseline backup",
    );

    // Pre-populate a live target DB that must stay untouched after every rejected restore.
    let target_dir = root.0.join("target");
    fs::create_dir_all(target_dir.join("attachments"))?;
    let target_db = target_dir.join("bridge.db");
    fs::write(&target_db, b"precious-target-db")?;
    fs::write(target_dir.join("attachments").join("keep"), b"keep")?;

    let check_rejected = |tampered: &Path, expected_err: &str, label: &str| {
        let out = run_bridge(&[
            "restore",
            tampered.to_str().unwrap(),
            "--db",
            target_db.to_str().unwrap(),
            "--force",
        ])
        .expect("run bridge restore");
        assert_err_contains(&out, expected_err, label);
        assert_eq!(fs::read(&target_db).unwrap(), b"precious-target-db");
        assert_eq!(
            fs::read(target_dir.join("attachments").join("keep")).unwrap(),
            b"keep"
        );
    };

    // 1. Flipped byte in bridge.db.
    let bad_db = root.0.join("bad-db");
    copy_dir_recursive(&good, &bad_db)?;
    let mut bytes = fs::read(bad_db.join("bridge.db"))?;
    bytes[100] ^= 0xff;
    fs::write(bad_db.join("bridge.db"), bytes)?;
    check_rejected(&bad_db, "SHA-256 mismatch", "tampered db");

    // 2. Flipped byte in attachment blob.
    let bad_att = root.0.join("bad-att");
    copy_dir_recursive(&good, &bad_att)?;
    let mut att_bytes = fs::read(bad_att.join("attachments").join(&att_id))?;
    att_bytes[0] ^= 0x01;
    fs::write(bad_att.join("attachments").join(&att_id), att_bytes)?;
    check_rejected(&bad_att, "SHA-256 mismatch", "tampered attachment");

    // 3. Missing attachment blob.
    let missing_att = root.0.join("missing-att");
    copy_dir_recursive(&good, &missing_att)?;
    fs::remove_file(missing_att.join("attachments").join(&att_id))?;
    check_rejected(
        &missing_att,
        "missing attachment blob",
        "missing attachment",
    );

    // 4. Unexpected extra file in attachments/.
    let extra_att = root.0.join("extra-att");
    copy_dir_recursive(&good, &extra_att)?;
    fs::write(extra_att.join("attachments").join("rogue"), b"rogue")?;
    check_rejected(&extra_att, "unexpected file", "extra attachment");

    // 5. Unexpected secret file dropped in backup root.
    let extra_root = root.0.join("extra-root");
    copy_dir_recursive(&good, &extra_root)?;
    fs::write(extra_root.join("leaked.token"), b"brg_nope")?;
    check_rejected(&extra_root, "unexpected entry", "extra root file");

    // 6. Wrong format_version in manifest.json.
    let bad_ver = root.0.join("bad-ver");
    copy_dir_recursive(&good, &bad_ver)?;
    let mut manifest: Value = serde_json::from_slice(&fs::read(bad_ver.join("manifest.json"))?)?;
    manifest["format_version"] = serde_json::json!(99);
    fs::write(
        bad_ver.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    check_rejected(&bad_ver, "format_version", "bad format_version");

    // 7. Tampered manifest.json row count (checksum still matches bridge.db).
    let bad_counts = root.0.join("bad-counts");
    copy_dir_recursive(&good, &bad_counts)?;
    let mut counts_manifest: Value =
        serde_json::from_slice(&fs::read(bad_counts.join("manifest.json"))?)?;
    counts_manifest["counts"]["projects"] = serde_json::json!(99);
    fs::write(
        bad_counts.join("manifest.json"),
        serde_json::to_vec_pretty(&counts_manifest)?,
    )?;
    check_rejected(
        &bad_counts,
        "row counts do not match",
        "tampered manifest counts",
    );

    // 8. Missing attachments/ directory when manifest lists a disk blob.
    let no_att_dir = root.0.join("no-att-dir");
    copy_dir_recursive(&good, &no_att_dir)?;
    fs::remove_dir_all(no_att_dir.join("attachments"))?;
    check_rejected(
        &no_att_dir,
        "missing required attachments/",
        "missing attachments dir",
    );

    // 9. Unknown field in manifest.json.
    let unknown_field = root.0.join("unknown-field");
    copy_dir_recursive(&good, &unknown_field)?;
    let mut extra_manifest: Value =
        serde_json::from_slice(&fs::read(unknown_field.join("manifest.json"))?)?;
    extra_manifest["unexpected"] = serde_json::json!(true);
    fs::write(
        unknown_field.join("manifest.json"),
        serde_json::to_vec_pretty(&extra_manifest)?,
    )?;
    check_rejected(&unknown_field, "unknown field", "unknown manifest field");

    // 10. Symlink replacing attachment blob.
    #[cfg(unix)]
    {
        let sym_att = root.0.join("sym-att");
        copy_dir_recursive(&good, &sym_att)?;
        let target_blob = root.0.join("outside-blob");
        fs::copy(sym_att.join("attachments").join(&att_id), &target_blob)?;
        fs::remove_file(sym_att.join("attachments").join(&att_id))?;
        std::os::unix::fs::symlink(&target_blob, sym_att.join("attachments").join(&att_id))?;
        check_rejected(&sym_att, "regular file", "symlink attachment");
    }

    Ok(())
}
