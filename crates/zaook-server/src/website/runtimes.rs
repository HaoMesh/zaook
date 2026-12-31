//! 探测本机可用的 PHP-FPM socket 与 Node/Python/Go 可执行文件。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RuntimeTool {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct RuntimeInventory {
    pub php_fpm: Vec<RuntimeTool>,
    pub node: Vec<RuntimeTool>,
    pub python: Vec<RuntimeTool>,
    pub go: Vec<RuntimeTool>,
}

const MAX_TOOLS: usize = 12;

fn php_fpm_label(dir: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(dir).unwrap_or(path);
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let stem = name.strip_suffix(".sock").unwrap_or(name);
    if let Some(rest) = stem.strip_prefix("php")
        && let Some((version, tail)) = rest.split_once("-fpm")
    {
        let version = version.trim_matches('-');
        let pool = tail.trim_start_matches('-').trim_end_matches('-');
        let base = if version.is_empty() {
            "PHP-FPM".to_string()
        } else {
            format!("PHP {version}-FPM")
        };
        return if pool.is_empty() {
            base
        } else {
            format!("{base} ({pool})")
        };
    }
    if let Some(tail) = stem.strip_prefix("php-fpm") {
        let pool = tail.trim_start_matches('-');
        let parent = rel
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let pool = if pool.is_empty() { parent } else { pool };
        return if pool.is_empty() {
            "PHP-FPM".to_string()
        } else {
            format!("PHP-FPM ({pool})")
        };
    }
    let parent = rel
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if parent.starts_with("php-fpm") {
        return format!("PHP-FPM ({stem})");
    }
    format!("PHP-FPM ({})", rel.display())
}

fn php_fpm_candidate(rel: &Path) -> bool {
    let bytes = rel.to_string_lossy();
    let name = rel.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !name.ends_with(".sock") {
        return false;
    }
    let first = rel
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .unwrap_or("");
    (name.starts_with("php") && name.contains("fpm"))
        || first.starts_with("php-fpm")
        || bytes.contains("php-fpm")
}

fn visit_sockets(dir: &Path, root: &Path, found: &mut BTreeMap<String, String>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            visit_sockets(&path, root, found, depth + 1);
        } else if kind.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            if php_fpm_candidate(rel) {
                let value = format!("unix:{}", path.display());
                found
                    .entry(value.clone())
                    .or_insert_with(|| php_fpm_label(root, &path));
            }
        }
    }
}

pub(super) fn detect_php_fpm(dir: &Path) -> Vec<RuntimeTool> {
    let mut found = BTreeMap::new();
    visit_sockets(dir, dir, &mut found, 0);
    found
        .into_iter()
        .map(|(value, label)| RuntimeTool { label, value })
        .collect()
}

fn matches_tool(name: &str, tool: &str) -> bool {
    match tool {
        "node" => {
            name == "node"
                || name == "nodejs"
                || name.strip_prefix("node").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        }
        "python" => {
            name == "python"
                || name == "python3"
                || name.strip_prefix("python3.").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        }
        "go" => {
            name == "go"
                || name.strip_prefix("go").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        }
        _ => false,
    }
}

pub(super) fn detect_bins(dirs: &[PathBuf], tool: &str) -> Vec<RuntimeTool> {
    let mut found = BTreeSet::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::metadata(entry.path()) else {
                continue;
            };
            if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if matches_tool(name, tool) {
                found.insert(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    found
        .into_iter()
        .take(MAX_TOOLS)
        .map(|value| RuntimeTool {
            label: format!(
                "{name} · {value}",
                name = Path::new(&value)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
            value,
        })
        .collect()
}

pub(super) fn detect() -> RuntimeInventory {
    let php_dir = std::env::var_os("ZAOOK_PHP_FPM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/php"));
    let bin_dirs = std::env::var_os("ZAOOK_BIN_DIRS")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_else(|| {
            ["/usr/local/bin", "/usr/bin", "/bin", "/opt/bin"]
                .map(PathBuf::from)
                .to_vec()
        });
    RuntimeInventory {
        php_fpm: detect_php_fpm(&php_dir),
        node: detect_bins(&bin_dirs, "node"),
        python: detect_bins(&bin_dirs, "python"),
        go: detect_bins(&bin_dirs, "go"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::website::tests::temp_dir;
    use std::os::unix::fs::PermissionsExt;

    fn executable(dir: &Path, name: &str, mode: u32) {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn detects_php_sockets_and_executables() {
        let dir = temp_dir("runtimes");
        let php = dir.join("php");
        fs::create_dir_all(php.join("php-fpm")).unwrap();
        fs::write(php.join("php8.3-fpm.sock"), "").unwrap();
        fs::write(php.join("php8.2-fpm.sock"), "").unwrap();
        fs::write(php.join("php-fpm/www.sock"), "").unwrap();
        fs::write(php.join("php8.1-fpm.sock.tmp"), "").unwrap();
        let bins = dir.join("bin");
        fs::create_dir_all(&bins).unwrap();
        for (name, mode) in [
            ("node", 0o755),
            ("node22", 0o755),
            ("nodejs", 0o755),
            ("node.txt", 0o755),
            ("node_noexec", 0o644),
            ("python3.12", 0o755),
            ("python3", 0o755),
            ("python", 0o755),
            ("python_noexec", 0o644),
            ("go", 0o755),
            ("go1.22", 0o644),
            ("go1.23", 0o755),
        ] {
            executable(&bins, name, mode);
        }
        fs::create_dir_all(bins.join("python3.13")).unwrap();

        let fpm = detect_php_fpm(&php);
        assert_eq!(
            fpm,
            [
                RuntimeTool {
                    label: "PHP-FPM (www)".into(),
                    value: format!("unix:{}/php-fpm/www.sock", php.display())
                },
                RuntimeTool {
                    label: "PHP 8.2-FPM".into(),
                    value: format!("unix:{}/php8.2-fpm.sock", php.display())
                },
                RuntimeTool {
                    label: "PHP 8.3-FPM".into(),
                    value: format!("unix:{}/php8.3-fpm.sock", php.display())
                },
            ]
        );
        let node = detect_bins(std::slice::from_ref(&bins), "node");
        assert_eq!(node.len(), 3);
        assert!(
            node.iter()
                .any(|t| t.value == format!("{}/node", bins.display())
                    && t.label == format!("node · {}/node", bins.display()))
        );
        assert!(
            node.iter()
                .any(|t| t.value == format!("{}/node22", bins.display()))
        );
        let python = detect_bins(std::slice::from_ref(&bins), "python");
        assert_eq!(python.len(), 3);
        assert!(
            python
                .iter()
                .any(|t| t.value == format!("{}/python3.12", bins.display()))
        );
        let go = detect_bins(std::slice::from_ref(&bins), "go");
        assert_eq!(go.len(), 1);
        assert_eq!(go[0].value, format!("{}/go", bins.display()));
        assert!(detect_php_fpm(&dir.join("missing")).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
