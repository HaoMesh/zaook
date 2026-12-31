use super::*;

#[derive(Deserialize)]
pub struct BatchRenameBody {
    pub(crate) items: Vec<RenameItem>,
    #[serde(default)]
    confirm: Value,
}

#[derive(Deserialize)]
pub(crate) struct RenameItem {
    pub(crate) path: String,
    pub(crate) name: String,
}

#[derive(Serialize)]
struct Renamed {
    from: PathBuf,
    to: PathBuf,
}

#[derive(Serialize)]
pub struct BatchRenamed {
    pub renamed: usize,
    items: Vec<Renamed>,
}

fn plan(body: &BatchRenameBody) -> Result<Vec<(Directory, Renamed)>, AppError> {
    confirm(matches!(body.confirm, Value::Bool(true)))?;
    if !(1..=500).contains(&body.items.len()) {
        return Err(bad("bad_request"));
    }

    let mut sources = HashSet::new();
    let mut targets = HashSet::new();
    let mut plan = Vec::with_capacity(body.items.len());
    for item in &body.items {
        if matches!(item.name.as_str(), "" | "." | "..") || item.name.contains(['/', '\0']) {
            return Err(bad("invalid_name"));
        }
        let from = checked_path(&item.path)?;
        crate::diskscan::guard_file_path(&from, true)?;
        let old = basename(&from)?;
        let parent = fs::canonicalize(from.parent().unwrap()).map_err(io_error)?;
        let dir = Directory::open(&parent).map_err(io_error)?;
        let meta = fs::symlink_metadata(dir.child(old)).map_err(io_error)?;
        if !meta.is_file() && !meta.is_dir() {
            return Err(bad("invalid_source"));
        }
        // 以实际父目录标识去重，避免 ..、软链等不同路径指向同一目标。
        let parent_meta = dir.0.metadata().map_err(io_error)?;
        let key = (parent_meta.dev(), parent_meta.ino());
        if !targets.insert((key, &item.name)) {
            return Err(error(StatusCode::CONFLICT, "target_exists"));
        }
        let name = OsStr::new(&item.name);
        if old == name {
            continue;
        }
        if lstat(&dir.child(name))?.is_some() {
            return Err(error(StatusCode::CONFLICT, "target_exists"));
        }
        if !sources.insert((key, old.to_owned())) {
            return Err(bad("bad_request"));
        }
        let to = from.with_file_name(name);
        crate::diskscan::guard_file_path(&to, false)?;
        plan.push((dir, Renamed { from, to }));
    }
    Ok(plan)
}

fn apply(plan: Vec<(Directory, Renamed)>) -> Result<BatchRenamed, AppError> {
    let mut items = Vec::with_capacity(plan.len());
    for (dir, change) in plan {
        // 固定父目录，即使同批先改了上级目录名，也不会误操作别处的同名文件。
        let from = dir.child(basename(&change.from)?);
        let to = dir.child(basename(&change.to)?);
        if let Err(err) = rename_new(&from, &to) {
            tracing::error!(error = %err, path = %change.from.display(), "batch rename failed");
            return Err(AppError::api(
                StatusCode::INTERNAL_SERVER_ERROR,
                "batch_rename_failed",
                rust_i18n::t!(
                    "files.batch_rename_failed",
                    path = change.from.display().to_string(),
                    count = items.len()
                )
                .to_string(),
            )
            .with_detail(json!({"path": change.from, "renamed": items.len()})));
        }
        items.push(change);
    }
    Ok(BatchRenamed {
        renamed: items.len(),
        items,
    })
}

pub fn batch_rename(body: BatchRenameBody) -> Result<BatchRenamed, AppError> {
    apply(plan(&body)?)
}

#[test]
fn target_created_after_preflight_is_not_overwritten_and_failure_reports_progress() {
    let dir = super::tests::Temp::new();
    fs::write(dir.path("a"), "one").unwrap();
    fs::write(dir.path("b"), "two").unwrap();
    let body = serde_json::from_value(json!({"items":[
        {"path":dir.path("a"), "name":"first"},
        {"path":dir.path("b"), "name":"second"}
    ], "confirm":true}))
    .unwrap();
    let changes = plan(&body).unwrap();
    fs::write(dir.path("second"), "concurrent").unwrap();
    let Err(AppError::Api {
        status,
        code,
        message,
        detail,
        ..
    }) = apply(changes)
    else {
        panic!("expected a failed rename");
    };
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(code, "batch_rename_failed");
    assert!(message.contains(&dir.path("b")));
    assert_eq!(detail.unwrap()["renamed"], 1);
    assert_eq!(fs::read(dir.path("first")).unwrap(), b"one");
    assert_eq!(fs::read(dir.path("b")).unwrap(), b"two");
    assert_eq!(fs::read(dir.path("second")).unwrap(), b"concurrent");
}
