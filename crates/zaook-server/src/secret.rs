//! 凭据加密存储：AES-256-GCM + 32 字节主密钥。
//!
//! 主密钥来源优先级：`ZAOOK_MASTER_KEY`（64 位 hex）→ `<data_dir>/master.key`（首次自动创建，0600）。
//! 密文编码为 `v1:<base64(12 字节随机 nonce || ciphertext + tag)>`，永不向前端返回明文。

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::{Rng, rng};

use crate::error::AppError;

const KEY_ENV: &str = "ZAOOK_MASTER_KEY";
const KEY_FILE: &str = "master.key";
const NONCE_LEN: usize = 12;
const CIPHER_PREFIX: &str = "v1:";

#[derive(Clone, Debug)]
pub struct SecretStore {
    key: [u8; 32],
}

impl SecretStore {
    /// 加载或初始化主密钥；密钥文件权限固定 0600。
    pub fn open(data_dir: &Path) -> Result<Self, AppError> {
        let key = if let Some(raw) = std::env::var_os(KEY_ENV) {
            parse_hex_key(raw.to_string_lossy().as_ref())?
        } else {
            fs::create_dir_all(data_dir).map_err(|e| secret_err(e.to_string()))?;
            let path = data_dir.join(KEY_FILE);
            if path.exists() {
                let hex = fs::read_to_string(&path).map_err(|e| secret_err(e.to_string()))?;
                parse_hex_key(hex.trim())?
            } else {
                let mut bytes = [0u8; 32];
                rng().fill_bytes(&mut bytes);
                let hex = hex::encode(bytes);
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|e| secret_err(e.to_string()))?;
                file.write_all(hex.as_bytes())
                    .and_then(|_| file.flush())
                    .map_err(|e| secret_err(e.to_string()))?;
                bytes
            }
        };
        Ok(Self { key })
    }

    /// 从显式 hex 密钥构造（便于测试与部署注入）。
    pub fn from_hex(hex: &str) -> Result<Self, AppError> {
        Ok(Self {
            key: parse_hex_key(hex)?,
        })
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String, AppError> {
        if plaintext.is_empty() {
            return Ok(String::new());
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|e| secret_err(e.to_string()))?;
        let mut raw_nonce = [0u8; NONCE_LEN];
        rng().fill_bytes(&mut raw_nonce);
        let tag = cipher
            .encrypt(
                &Nonce::from(raw_nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: b"zaook.secret.v1",
                },
            )
            .map_err(|e| secret_err(e.to_string()))?;
        let mut combined = Vec::with_capacity(NONCE_LEN + tag.len());
        combined.extend_from_slice(&raw_nonce);
        combined.extend_from_slice(&tag);
        Ok(format!("{CIPHER_PREFIX}{}", STANDARD.encode(combined)))
    }

    pub fn decrypt(&self, ciphertext: &str) -> Result<String, AppError> {
        if ciphertext.is_empty() {
            return Ok(String::new());
        }
        let encoded = ciphertext
            .strip_prefix(CIPHER_PREFIX)
            .ok_or_else(|| secret_err("不支持的凭据密文格式"))?;
        let combined = STANDARD
            .decode(encoded)
            .map_err(|_| secret_err("凭据密文解码失败"))?;
        if combined.len() < NONCE_LEN + 16 {
            return Err(secret_err("凭据密文长度不合法"));
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|e| secret_err(e.to_string()))?;
        let mut raw_nonce = [0u8; NONCE_LEN];
        raw_nonce.copy_from_slice(&combined[..NONCE_LEN]);
        let plain = cipher
            .decrypt(
                &Nonce::from(raw_nonce),
                Payload {
                    msg: &combined[NONCE_LEN..],
                    aad: b"zaook.secret.v1",
                },
            )
            .map_err(|_| secret_err("凭据解密失败，请检查主密钥"))?;
        String::from_utf8(plain).map_err(|_| secret_err("凭据明文不是合法 UTF-8"))
    }
}

fn parse_hex_key(hex: &str) -> Result<[u8; 32], AppError> {
    let bytes = hex::decode(hex.trim()).map_err(|_| secret_err("ZAOOK_MASTER_KEY 不是合法 hex"))?;
    bytes
        .try_into()
        .map_err(|_| secret_err("主密钥必须为 32 字节（64 位 hex）"))
}

fn secret_err(message: impl Into<String>) -> AppError {
    AppError::api(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "secret_error",
        message,
    )
}

/// 解析服务数据目录（与 CLI `--data-dir` / `ZAOOK_DATA_DIR` 一致）。
pub fn default_data_dir() -> PathBuf {
    std::env::var_os("ZAOOK_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/zaook"))
}

#[cfg(test)]
mod tests {
    use super::SecretStore;

    fn key() -> String {
        hex::encode([7u8; 32])
    }

    #[test]
    fn encrypt_decrypt_roundtrip_and_random_nonce() {
        let store = SecretStore::from_hex(&key()).unwrap();
        let a = store.encrypt("p@ss:授权码/!中文").unwrap();
        let b = store.encrypt("p@ss:授权码/!中文").unwrap();
        assert_ne!(a, b, "每次加密必须使用随机 nonce");
        assert!(a.starts_with("v1:"));
        assert!(!a.contains("授权码"));
        assert_eq!(store.decrypt(&a).unwrap(), "p@ss:授权码/!中文");
        assert_eq!(store.decrypt(&b).unwrap(), "p@ss:授权码/!中文");
        assert_eq!(store.encrypt("").unwrap(), "");
        assert_eq!(store.decrypt("").unwrap(), "");
    }

    #[test]
    fn wrong_key_and_corrupted_payload_are_rejected() {
        let store = SecretStore::from_hex(&key()).unwrap();
        let other = SecretStore::from_hex(&hex::encode([9u8; 32])).unwrap();
        let enc = store.encrypt("secret").unwrap();
        assert!(other.decrypt(&enc).is_err());
        assert!(store.decrypt("plain-text").is_err());
        assert!(store.decrypt("v1:AAAA").is_err());
    }
}
