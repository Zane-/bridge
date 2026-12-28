//! Tests for disk-backed attachment blobs, 50 MiB per-file limit, and Hub-wide total storage quota.

use std::error::Error;

use bridge_core::{
    BridgeError, BridgeStore, CreateAttachment, DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES, FileKind,
    MAX_ATTACHMENT_BYTES, ProjectFilesQuery,
};
use bridge_store::SqliteStore;
use uuid::Uuid;

#[tokio::test]
async fn disk_backed_attachments_enforce_quota_and_reclaim_on_delete() -> Result<(), Box<dyn Error>>
{
    assert_eq!(MAX_ATTACHMENT_BYTES, 50 * 1024 * 1024);
    assert_eq!(
        DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES,
        50 * 1024 * 1024 * 1024
    );

    let tmp_dir = std::env::temp_dir().join(format!("bridge-att-store-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;
    let db_path = tmp_dir.join("bridge.db");
    let store = SqliteStore::open(&db_path)?;
    store.set_max_attachment_storage_bytes(1_000);

    let pdf_bytes = vec![0x25u8; 600];
    let pdf = store
        .create_attachment(CreateAttachment {
            project_slug: "alpha".to_string(),
            uploader_id: "zane".to_string(),
            filename: "handbook.pdf".to_string(),
            content_type: "application/pdf".to_string(),
            data: pdf_bytes.clone(),
        })
        .await?;

    // Blob lives on disk in sibling attachments/ dir, and reads back identically.
    let blob_file = tmp_dir.join("attachments").join(&pdf.id);
    assert!(
        blob_file.is_file(),
        "expected disk blob at {}",
        blob_file.display()
    );
    assert_eq!(std::fs::metadata(&blob_file)?.len(), 600);
    let loaded = store.get_attachment(&pdf.id).await?;
    assert_eq!(loaded.data, pdf_bytes);

    let usage = store.attachment_storage_usage().await?;
    assert_eq!(usage.used_bytes, 600);
    assert_eq!(usage.limit_bytes, 1_000);
    assert_eq!(usage.max_file_bytes, MAX_ATTACHMENT_BYTES as u64);

    // Second upload exceeding the 1,000-byte total cap fails and leaves no orphan blob on disk.
    let err = store
        .create_attachment(CreateAttachment {
            project_slug: "beta".to_string(),
            uploader_id: "kai".to_string(),
            filename: "guide.epub".to_string(),
            content_type: String::new(),
            data: vec![0x50u8; 500],
        })
        .await
        .expect_err("expected quota error");
    assert!(
        matches!(err, BridgeError::InvalidInput(ref msg) if msg.contains("storage quota exceeded")),
        "expected InvalidInput quota error, got {err:?}"
    );
    let blob_entries: Vec<_> = std::fs::read_dir(tmp_dir.join("attachments"))?
        .filter_map(Result::ok)
        .collect();
    assert_eq!(
        blob_entries.len(),
        1,
        "failed upload must not leave orphan blob files"
    );

    // Deleting the first attachment unlinks the disk blob and frees quota immediately.
    store.delete_attachment(&pdf.id).await?;
    assert!(
        !blob_file.exists(),
        "deleted attachment blob should be removed from disk"
    );
    assert_eq!(store.attachment_storage_usage().await?.used_bytes, 0);

    // Now the 500-byte EPUB fits and is classified as a Document.
    let epub = store
        .create_attachment(CreateAttachment {
            project_slug: "alpha".to_string(),
            uploader_id: "kai".to_string(),
            filename: "guide.epub".to_string(),
            content_type: String::new(),
            data: vec![0x50u8; 500],
        })
        .await?;
    assert_eq!(epub.content_type, "application/epub+zip");
    let listed = store
        .list_project_files(ProjectFilesQuery {
            project_slug: "alpha".to_string(),
            ..ProjectFilesQuery::default()
        })
        .await?;
    assert_eq!(listed.files.len(), 1);
    assert_eq!(listed.files[0].kind, FileKind::Document);
    let reported = listed.storage.expect("storage summary");
    assert_eq!(reported.used_bytes, 500);
    assert_eq!(reported.project_used_bytes, 500);
    assert_eq!(reported.limit_bytes, 1_000);

    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(())
}

#[tokio::test]
async fn in_memory_attachments_enforce_total_storage_quota() -> Result<(), Box<dyn Error>> {
    let store = SqliteStore::open_in_memory()?;
    store.set_max_attachment_storage_bytes(50);

    let first = store
        .create_attachment(CreateAttachment {
            project_slug: "alpha".to_string(),
            uploader_id: "zane".to_string(),
            filename: "notes.docx".to_string(),
            content_type: String::new(),
            data: vec![1u8; 30],
        })
        .await?;
    assert_eq!(
        first.content_type,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert_eq!(store.get_attachment(&first.id).await?.data.len(), 30);

    let err = store
        .create_attachment(CreateAttachment {
            project_slug: "alpha".to_string(),
            uploader_id: "zane".to_string(),
            filename: "too-big.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            data: vec![2u8; 25],
        })
        .await
        .expect_err("expected quota error");
    assert!(matches!(err, BridgeError::InvalidInput(_)));
    Ok(())
}
