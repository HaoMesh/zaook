//! Checking a backup must never initialize or replace a missing master key.
use super::*;
use crate::secret::SecretStore;

fn key_error() -> AppError {
    crate::secret::key_mismatch()
}

// Match SecretStore::open's precedence and hash the decoded key (not the spelling
// of the hex string). Unlike open(), never generate a key during maintenance.
pub(super) fn current(db: &Path) -> Result<Option<(String, SecretStore)>, AppError> {
    let raw = match std::env::var_os("ZAOOK_MASTER_KEY") {
        Some(value) => value.into_string().map_err(|_| key_error())?,
        None => {
            let path = parent_dir(db).join("master.key");
            match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Ok(meta) if meta.is_file() && meta.len() <= 128 => {}
                _ => return Err(key_error()),
            }
            let mut text = String::new();
            backup_file(&path)
                .map_err(|_| key_error())?
                .take(129)
                .read_to_string(&mut text)
                .map_err(|_| key_error())?;
            text
        }
    };
    let store = SecretStore::from_hex(&raw).map_err(|_| key_error())?;
    let key = hex::decode(raw.trim()).map_err(|_| key_error())?;
    Ok(Some((hex::encode(Sha256::digest(key)), store)))
}

// Shared verifier lives in `secret` so the binary startup path can reach it
// without duplicating the ciphertext audit.
pub(crate) fn verify_existing_secrets(
    snapshot: &Path,
    store: Option<&SecretStore>,
) -> Result<(), AppError> {
    crate::secret::verify_existing_secrets(snapshot, store)
}

pub(super) fn fingerprint(source: &Path, snapshot: &Path) -> Result<Option<String>, AppError> {
    let key = current(source)?;
    verify_existing_secrets(snapshot, key.as_ref().map(|(_, store)| store))?;
    Ok(key.map(|(digest, _)| digest))
}

pub(super) fn preflight(
    db: &Path,
    snapshot: &Path,
    expected: Option<&str>,
) -> Result<(), AppError> {
    let key = current(db)?;
    if let Some(expected) = expected {
        if key.as_ref().map(|(digest, _)| digest.as_str()) != Some(expected) {
            return Err(key_error());
        }
        return Ok(());
    }
    verify_existing_secrets(snapshot, key.as_ref().map(|(_, store)| store))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;

    use super::verify_existing_secrets;
    use crate::secret::SecretStore;

    #[test]
    fn verify_existing_secrets_rejects_missing_or_wrong_key() {
        let dir = std::env::temp_dir().join(format!("zaook-keys-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot.db");
        let store = SecretStore::from_hex(&"07".repeat(32)).unwrap();
        let cipher = store.encrypt("private").unwrap();
        {
            let conn = Connection::open(&snapshot).unwrap();
            conn.execute_batch("CREATE TABLE users (totp_secret TEXT NOT NULL)")
                .unwrap();
            conn.execute("INSERT INTO users VALUES (?1)", [cipher])
                .unwrap();
        }
        assert_eq!(
            verify_existing_secrets(&snapshot, None).unwrap_err().code(),
            "backup_master_key"
        );
        let wrong = SecretStore::from_hex(&"09".repeat(32)).unwrap();
        assert_eq!(
            verify_existing_secrets(&snapshot, Some(&wrong))
                .unwrap_err()
                .code(),
            "backup_master_key"
        );
        verify_existing_secrets(&snapshot, Some(&store)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
