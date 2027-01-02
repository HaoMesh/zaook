//! 只搜索普通文件和目录。所有符号链接（包括目录链接）均不返回、不进入。
use super::*;
use std::time::{Duration, Instant};

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    All,
    File,
    Dir,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct FindQuery {
    root: String,
    q: String,
    kind: Kind,
    min_size: Option<u64>,
    max_size: Option<u64>,
    mtime_after: Option<i64>,
    mtime_before: Option<i64>,
    limit: Option<usize>,
}

impl FindQuery {
    pub(crate) fn root(&self) -> &str {
        &self.root
    }
}

#[derive(Debug, Serialize)]
struct Found {
    name: String,
    path: PathBuf,
    kind: &'static str,
    size: u64,
    mtime_ms: i64,
}

#[derive(Debug, Default, Serialize)]
pub struct FindResult {
    items: Vec<Found>,
    truncated: bool,
    scanned: u64,
    elapsed_ms: u64,
}

impl FindQuery {
    fn matches(&self, name: &str, meta: &Metadata, size: u64) -> bool {
        !(matches!(self.kind, Kind::File) && meta.is_dir()
            || matches!(self.kind, Kind::Dir) && meta.is_file())
            && self.min_size.is_none_or(|min| size >= min)
            && self.max_size.is_none_or(|max| size <= max)
            && self.mtime_after.is_none_or(|after| meta.mtime() >= after)
            && self
                .mtime_before
                .is_none_or(|before| meta.mtime() <= before)
            && (self.q.is_empty() || name.to_lowercase().contains(&self.q))
    }
}

fn excluded(path: &Path) -> bool {
    crate::diskscan::is_vault(path)
        || ["/proc", "/sys", "/dev", "/run"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

// 逐层以 O_NOFOLLOW 打开，避免根路径中的链接和 .. 绕过虚拟目录过滤。
fn open_root(root: &Path) -> Result<(PathBuf, Directory), AppError> {
    let mut path = PathBuf::from("/");
    let mut dir = Directory::open(&path).map_err(io_error)?;
    for part in root.iter().skip(1) {
        dir = Directory::open(&dir.path().join(part)).map_err(io_error)?;
        if part == ".." {
            path.pop();
        } else {
            path.push(part);
        }
    }
    Ok((path, dir))
}

pub fn find(query: FindQuery) -> Result<FindResult, AppError> {
    scan(query, 200_000, Duration::from_secs(8))
}

fn scan(mut query: FindQuery, max_entries: u64, timeout: Duration) -> Result<FindResult, AppError> {
    let started = Instant::now();
    let limit = query.limit.unwrap_or(200);
    if !(1..=1000).contains(&limit) {
        return Err(bad("bad_request"));
    }
    let (mut path, root) = open_root(&checked_path(&query.root)?)?;
    query.q = query.q.to_lowercase();
    let mut result = FindResult::default();
    let mut stack = Vec::new();
    if !excluded(&path)
        && let Ok(entries) = fs::read_dir(root.path())
    {
        stack.push((root, entries));
    }

    // 栈只保存当前分支，遇到无法枚举或已消失的条目时继续搜索其余部分。
    while let Some((parent, entries)) = stack.last_mut() {
        if started.elapsed() >= timeout || result.scanned >= max_entries {
            result.truncated = true;
            break;
        }
        let Some(child) = entries.next() else {
            stack.pop();
            path.pop();
            continue;
        };
        result.scanned += 1;
        let Ok(child) = child else { continue };
        let Ok(meta) = child.metadata() else { continue };
        if !meta.is_file() && !meta.is_dir() {
            continue;
        }
        let Ok(name) = child.file_name().into_string() else {
            continue;
        };
        path.push(&name);
        if meta.is_dir() && excluded(&path) {
            path.pop();
            continue;
        }
        let size = if meta.is_dir() { 0 } else { meta.len() };
        if query.matches(&name, &meta, size) {
            if result.items.len() == limit {
                result.truncated = true;
                break;
            }
            result.items.push(Found {
                name,
                path: path.clone(),
                kind: kind(&meta),
                size,
                mtime_ms: mtime_ms(&meta),
            });
        }
        if meta.is_dir()
            && let Ok(dir) = Directory::open(&parent.child(path.file_name().unwrap()))
            && let Ok(entries) = fs::read_dir(dir.path())
        {
            stack.push((dir, entries));
        } else {
            path.pop();
        }
    }
    result.items.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    result.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(result)
}

#[test]
fn scan_stops_on_each_budget_even_when_no_name_matches() {
    let dir = super::tests::Temp::new();
    for n in 0..201 {
        fs::write(dir.path(&n.to_string()), []).unwrap();
    }
    let query = || FindQuery {
        root: dir.path(""),
        q: "missing".into(),
        ..Default::default()
    };
    for (max, time, expected) in [(3, Duration::from_secs(8), 3), (200_000, Duration::ZERO, 0)] {
        let result = scan(query(), max, time).unwrap();
        assert!(result.truncated);
        assert_eq!(result.scanned, expected);
        assert!(result.items.is_empty());
    }
    let result = find(FindQuery {
        q: String::new(),
        ..query()
    })
    .unwrap();
    assert!(result.truncated);
    assert_eq!(result.items.len(), 200);
    let result = find(FindQuery {
        q: String::new(),
        limit: Some(201),
        ..query()
    })
    .unwrap();
    assert!(!result.truncated);
    assert_eq!(result.items.len(), 201);
}
