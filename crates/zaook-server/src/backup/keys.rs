//! Checking a backup must never initialize or replace a missing master key.
use super::*;
use crate::secret::SecretStore;

fn key_error() -> AppError {
    AppError::api(
        StatusCode::CONFLICT,
        "backup_master_key",
        "主密钥缺失、无效或与备份不匹配。请安全地从源机器单独迁移数据目录中的 master.key（0600），或设置相同的 ZAOOK_MASTER_KEY，再重试。",
    )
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

// Older snapshots have no fingerprint. Check actual encrypted values, including
// settings stored as JSON. A pre-initialization DB with no secrets needs no key.
fn check_secrets(snapshot: &Path, store: Option<&SecretStore>) -> Result<(), AppError> {
    let db = open_source(snapshot)?;
    for (table, column, sql) in [
        ("users", "totp_secret", "SELECT totp_secret FROM users"),
        (
            "connections",
            "token_enc",
            "SELECT token_enc FROM connections WHERE token_enc <> ''",
        ),
        (
            "hub_channels",
            "config_enc",
            "SELECT config_enc FROM hub_channels",
        ),
        (
            "database_instances",
            "password",
            "SELECT password FROM database_instances",
        ),
        (
            "mail_accounts",
            "password_enc",
            "SELECT password_enc FROM mail_accounts",
        ),
        (
            "ssl_acme_accounts",
            "key_pem",
            "SELECT key_pem FROM ssl_acme_accounts",
        ),
        (
            "ssl_dns_accounts",
            "credentials",
            "SELECT credentials FROM ssl_dns_accounts",
        ),
        (
            "notify_channels",
            "config_json",
            "SELECT j.atom FROM notify_channels, json_tree(config_json) j WHERE j.key IN ('pass','url') AND j.type='text'",
        ),
        (
            "settings",
            "value",
            "SELECT j.atom FROM settings s, json_tree(s.value) j WHERE s.key IN ('alerts.notify','security.ext_auth') AND j.key IN ('url','token','client_secret_enc','bind_password_enc') AND j.type='text'",
        ),
    ] {
        let present: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |row| row.get(0),
        )?;
        if !present {
            continue;
        }
        let mut stmt = db.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let value = row.get_ref(0)?.as_str().map_err(|_| key_error())?;
            if value.starts_with("v1:") {
                store
                    .ok_or_else(key_error)?
                    .decrypt(value)
                    .map_err(|_| key_error())?;
            }
        }
    }
    Ok(())
}

pub(super) fn fingerprint(source: &Path, snapshot: &Path) -> Result<Option<String>, AppError> {
    let key = current(source)?;
    check_secrets(snapshot, key.as_ref().map(|(_, store)| store))?;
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
    check_secrets(snapshot, key.as_ref().map(|(_, store)| store))
}
