//! Customizable human user profiles (display name and raster avatar image) stored in `SQLite`.

use bridge_core::{
    BridgeError, BridgeResult, MAX_PROFILE_AVATAR_BYTES, MAX_PROFILE_DISPLAY_NAME_LEN,
    StoredUserAvatar, UpsertUserProfile, UserProfile, now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, require_non_empty};

/// Sniffs a safe raster image MIME type strictly from file magic bytes (rejecting SVG/HTML/etc.).
#[must_use]
pub(crate) fn detect_safe_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn normalize_handle(handle: &str) -> BridgeResult<String> {
    let normalized = require_non_empty("handle", handle)?.to_ascii_lowercase();
    Ok(normalized)
}

fn format_avatar_url(handle: &str, version: Option<&str>) -> Option<String> {
    let ver = version?.trim();
    if ver.is_empty() {
        return None;
    }
    Some(format!("/api/profiles/{handle}/avatar?v={ver}"))
}

fn validate_display_name(raw: &str) -> BridgeResult<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_PROFILE_DISPLAY_NAME_LEN {
        return Err(BridgeError::InvalidInput(format!(
            "display_name must be at most {MAX_PROFILE_DISPLAY_NAME_LEN} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "display_name must not contain control characters".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) fn get_user_profile(
    conn: &Connection,
    handle: &str,
) -> BridgeResult<Option<UserProfile>> {
    let key = normalize_handle(handle)?;
    let row = conn
        .query_row(
            "SELECT handle, display_name, avatar_version, updated_at
             FROM user_profiles
             WHERE handle = ?1",
            params![key],
            |row| {
                let handle: String = row.get(0)?;
                let display_name: Option<String> = row.get(1)?;
                let avatar_version: Option<String> = row.get(2)?;
                let updated_at: String = row.get(3)?;
                Ok(UserProfile {
                    avatar_url: format_avatar_url(&handle, avatar_version.as_deref()),
                    handle,
                    display_name,
                    updated_at,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query user_profile", &err))?;
    Ok(row)
}

pub(crate) fn list_user_profiles(conn: &Connection) -> BridgeResult<Vec<UserProfile>> {
    let mut stmt = conn
        .prepare(
            "SELECT handle, display_name, avatar_version, updated_at
             FROM user_profiles
             ORDER BY handle ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_user_profiles", &err))?;
    stmt.query_map([], |row| {
        let handle: String = row.get(0)?;
        let display_name: Option<String> = row.get(1)?;
        let avatar_version: Option<String> = row.get(2)?;
        let updated_at: String = row.get(3)?;
        Ok(UserProfile {
            avatar_url: format_avatar_url(&handle, avatar_version.as_deref()),
            handle,
            display_name,
            updated_at,
        })
    })
    .and_then(Iterator::collect)
    .map_err(|err| map_sqlite_err("list user_profiles", &err))
}

pub(crate) fn get_user_avatar(
    conn: &Connection,
    handle: &str,
) -> BridgeResult<Option<StoredUserAvatar>> {
    let key = normalize_handle(handle)?;
    let row = conn
        .query_row(
            "SELECT handle, avatar_content_type, avatar_data, updated_at
             FROM user_profiles
             WHERE handle = ?1
               AND avatar_data IS NOT NULL
               AND avatar_content_type IS NOT NULL",
            params![key],
            |row| {
                Ok(StoredUserAvatar {
                    handle: row.get(0)?,
                    content_type: row.get(1)?,
                    data: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query user_avatar", &err))?;
    Ok(row)
}

struct StoredProfileRow {
    display_name: Option<String>,
    avatar_content_type: Option<String>,
    avatar_data: Option<Vec<u8>>,
    avatar_version: Option<String>,
}

fn validate_avatar_bytes(bytes: &[u8]) -> BridgeResult<&'static str> {
    if bytes.is_empty() {
        return Err(BridgeError::InvalidInput(
            "avatar image must not be empty".to_string(),
        ));
    }
    if bytes.len() > MAX_PROFILE_AVATAR_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "avatar image exceeds maximum size of {MAX_PROFILE_AVATAR_BYTES} bytes"
        )));
    }
    detect_safe_image_mime(bytes).ok_or_else(|| {
        BridgeError::InvalidInput(
            "avatar must be a valid PNG, JPEG, WebP, or GIF image".to_string(),
        )
    })
}

pub(crate) fn upsert_user_profile(
    conn: &mut Connection,
    handle: &str,
    member_id: Option<&str>,
    input: &UpsertUserProfile,
) -> BridgeResult<UserProfile> {
    let key = normalize_handle(handle)?;

    let validated_display_name = match &input.display_name {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => Some(validate_display_name(raw)?),
    };

    let validated_avatar: Option<Option<(&'static str, &[u8])>> = match &input.avatar {
        None => None,
        Some(None) => Some(None),
        Some(Some(bytes)) => Some(Some((validate_avatar_bytes(bytes)?, bytes.as_slice()))),
    };

    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_user_profile tx", &err))?;

    let existing: Option<StoredProfileRow> = tx
        .query_row(
            "SELECT display_name, avatar_content_type, avatar_data, avatar_version
             FROM user_profiles
             WHERE handle = ?1",
            params![key],
            |row| {
                Ok(StoredProfileRow {
                    display_name: row.get(0)?,
                    avatar_content_type: row.get(1)?,
                    avatar_data: row.get(2)?,
                    avatar_version: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("load existing user_profile", &err))?;

    let (prev_name, prev_ct, prev_data, prev_ver) = match existing {
        Some(row) => (
            row.display_name,
            row.avatar_content_type,
            row.avatar_data,
            row.avatar_version,
        ),
        None => (None, None, None, None),
    };

    let next_display_name = match validated_display_name {
        Some(name) => name,
        None => prev_name,
    };

    let (next_ct, next_data, next_ver) = match validated_avatar {
        Some(Some((mime, bytes))) => {
            let ver = Uuid::new_v4().simple().to_string();
            let short_ver = ver[..12].to_string();
            (
                Some(mime.to_string()),
                Some(bytes.to_vec()),
                Some(short_ver),
            )
        }
        Some(None) => (None, None, None),
        None => (prev_ct, prev_data, prev_ver),
    };

    tx.execute(
        "INSERT INTO user_profiles
            (handle, display_name, avatar_content_type, avatar_data, avatar_version, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(handle) DO UPDATE SET
            display_name = excluded.display_name,
            avatar_content_type = excluded.avatar_content_type,
            avatar_data = excluded.avatar_data,
            avatar_version = excluded.avatar_version,
            updated_at = excluded.updated_at",
        params![key, next_display_name, next_ct, next_data, next_ver, now],
    )
    .map_err(|err| map_sqlite_err("upsert user_profile", &err))?;

    if let (Some(mid), Some(new_name)) = (member_id, next_display_name.as_deref()) {
        tx.execute(
            "UPDATE members SET display_name = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![new_name, mid],
        )
        .map_err(|err| map_sqlite_err("sync member display_name", &err))?;
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_user_profile tx", &err))?;

    Ok(UserProfile {
        avatar_url: format_avatar_url(&key, next_ver.as_deref()),
        handle: key,
        display_name: next_display_name,
        updated_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::detect_safe_image_mime;

    #[test]
    fn sniffs_raster_image_magic_bytes_and_rejects_svg() {
        assert_eq!(
            detect_safe_image_mime(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00]),
            Some("image/png")
        );
        assert_eq!(
            detect_safe_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some("image/jpeg")
        );
        assert_eq!(detect_safe_image_mime(b"GIF89a\x01\x00"), Some("image/gif"));
        assert_eq!(
            detect_safe_image_mime(b"RIFF\x24\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(
            detect_safe_image_mime(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            None
        );
        assert_eq!(detect_safe_image_mime(b"<html>bad</html>"), None);
    }
}
