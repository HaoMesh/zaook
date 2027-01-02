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

fn prepare(path: &Path, confirmed: bool) -> Result<(StagedFile, File, Option<Metadata>), AppError> {
    let name = basename(path)?;
    let parent = fs::canonicalize(path.parent().unwrap()).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            error(StatusCode::NOT_FOUND, "parent_not_found")
        } else {
            io_error(e)
        }
    })?;
    let dir = Directory::open(&parent).map_err(io_error)?;
    let target = dir.child(name);
    crate::diskscan::guard_file_path(&target, false)?;
    let original = lstat(&target)?;
    if let Some(meta) = &original {
        regular(meta)?;
        confirm(confirmed)?;
    }
    let name = name.to_string_lossy();
    let suffix = format!(".zaook-upload-{}", random_hex(16));
    let end = name.floor_char_boundary(255 - 1 - suffix.len());
    let temp = format!(".{}{suffix}", &name[..end]);
    let (staged, file) = StagedFile::new(dir, &temp)?;
    Ok((staged, file, original))
}

pub async fn upload<E>(
    query: &UploadQuery,
    stream: impl Stream<Item = Result<Bytes, E>>,
    limit: u64,
) -> Result<Uploaded, AppError> {
    let path = checked_path(&query.path)?;
    let directory_suffix = query.path.ends_with('/') || query.path.ends_with("/.");
    let confirmed = query.confirm;
    let (path, staged, file, original) = spawn_blocking(move || {
        if directory_suffix {
            return Err(bad(if lstat(&path)?.is_some_and(|m| m.is_dir()) {
                "is_directory"
            } else {
                "invalid_path"
            }));
        }
        let (staged, file, original) = prepare(&path, confirmed)?;
        Ok((path, staged, file, original))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    let mut file = tokio::fs::File::from_std(file);
    let mut hash = Sha256::new();
    let mut size = 0;
    tokio::pin!(stream);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| bad("file_io_error"))?;
        if chunk.len() as u64 > limit - size {
            return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"));
        }
        size += chunk.len() as u64;
        file.write_all(&chunk).await.map_err(io_error)?;
        hash.update(&chunk);
    }
    file.flush().await.map_err(io_error)?;
    let file = file.into_std().await;
    spawn_blocking(move || {
        file.set_permissions(Permissions::from_mode(0o644))
            .map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        let name = basename(&path)?;
        if let Some(old) = &original {
            let current = lstat(&staged.dir.child(name))?;
            if let Some(current) = &current {
                regular(current)?;
            }
            if !current.is_some_and(|current| same_version(&current, old)) {
                return Err(error(StatusCode::CONFLICT, "file_conflict"));
            }
        }
        // 新建时即便上传期间出现同名文件，也不能覆盖。
        staged.commit(name, original.is_some())?;
        Ok(Uploaded {
            path,
            size,
            sha256: hex::encode(hash.finalize()),
        })
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}
