use super::*;
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use tokio::{io::AsyncWriteExt, task::spawn_blocking};

pub const UPLOAD_LIMIT: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
pub struct UploadQuery {
    pub path: String,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Serialize)]
pub struct Uploaded {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

fn prepare(path: &Path, confirmed: bool) -> Result<(StagedFile, File, bool), AppError> {
    let name = basename(path)?;
    let parent = fs::canonicalize(path.parent().unwrap()).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            error(StatusCode::NOT_FOUND, "parent_not_found")
        } else {
            io_error(e)
        }
    })?;
    let dir = Directory::open(&parent).map_err(io_error)?;
    let original = lstat(&dir.child(name))?;
    if let Some(meta) = &original {
        regular(meta)?;
        confirm(confirmed)?;
    }
    let temp = format!(
        ".{}.zaook-upload-{}",
        name.to_string_lossy(),
        random_hex(16)
    );
    let (staged, file) = StagedFile::new(dir, &temp)?;
    Ok((staged, file, original.is_some()))
}

pub async fn upload<E>(
    query: &UploadQuery,
    stream: impl Stream<Item = Result<Bytes, E>>,
    limit: u64,
) -> Result<Uploaded, AppError> {
    let path = checked_path(&query.path)?;
    let directory_suffix = query.path.ends_with('/') || query.path.ends_with("/.");
    let confirmed = query.confirm;
    let (path, staged, file, replace) = spawn_blocking(move || {
        if directory_suffix {
            return Err(bad(if lstat(&path)?.is_some_and(|m| m.is_dir()) {
                "is_directory"
            } else {
                "invalid_path"
            }));
        }
        let (staged, file, replace) = prepare(&path, confirmed)?;
        Ok((path, staged, file, replace))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    let mut file = tokio::fs::File::from_std(file);
    let mut hash = Sha256::new();
    let mut size = 0;
    tokio::pin!(stream);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| bad("file_io_error"))?;
        size += chunk.len() as u64;
        if size > limit {
            return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"));
        }
        file.write_all(&chunk).await.map_err(io_error)?;
        hash.update(&chunk);
    }
    file.flush().await.map_err(io_error)?;
    let file = file.into_std().await;
    spawn_blocking(move || {
        file.sync_all().map_err(io_error)?;
        file.set_permissions(Permissions::from_mode(0o644))
            .map_err(io_error)?;
        let name = basename(&path)?;
        if replace && let Some(meta) = lstat(&staged.dir.child(name))? {
            regular(&meta)?;
        }
        // 新建时即便上传期间出现同名文件，也不能覆盖。
        staged.commit(name, replace)?;
        Ok(Uploaded {
            path,
            size,
            sha256: hex::encode(hash.finalize()),
        })
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}
