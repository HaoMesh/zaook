//! Git worktree / 分支 / diff 封装：全部固定 argv 调用 git，禁止 shell；
//! 仓库 root、worktree 路径与分支名均做白名单与正则校验。

use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::agents::{AgentError, model::FileLock};

const GIT_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    pub fn combined(&self) -> String {
        let mut s = self.stdout.clone();
        if !self.stderr.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(&self.stderr);
        }
        s
    }
}

/// 分支名校验：遵循 git-check-ref-format 的常用子集，拒绝 `..`、`@{`、`.lock`、控制字符与 shell 元字符。
pub fn validate_branch_name(branch: &str) -> Result<(), AgentError> {
    let invalid = || AgentError::Validation(format!("invalid branch name `{branch}`"));
    if branch.is_empty() || branch.len() > 128 {
        return Err(invalid());
    }
    if branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch.ends_with(".lock")
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch.contains('\\')
        || branch.contains(' ')
        || branch.contains('\t')
        || branch.contains('\n')
        || branch.contains('\r')
    {
        return Err(invalid());
    }
    let parts: Vec<&str> = branch.split('/').collect();
    for part in parts {
        if part.is_empty() || part.starts_with('.') || part.ends_with(".lock") {
            return Err(invalid());
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// 拒绝任何 `..`、绝对相对混用或空组件。
pub fn has_traversal(path: &str) -> bool {
    path.split(['/', '\\']).any(|seg| seg == "..") || path.contains('\0')
}

/// 校验仓库 root：绝对路径、存在 `.git`、不包含符号链接逃逸。
pub fn validate_repo_root(root: &str) -> Result<PathBuf, AgentError> {
    if root.is_empty() || has_traversal(root) || !Path::new(root).is_absolute() {
        return Err(AgentError::Validation(format!(
            "invalid repo root `{root}`"
        )));
    }
    let root =
        canonical_no_symlink(Path::new(root)).map_err(|e| AgentError::Validation(e.to_string()))?;
    let git_dir = root.join(".git");
    if !std::fs::symlink_metadata(git_dir).is_ok_and(|m| m.is_file() || m.is_dir()) {
        return Err(AgentError::Validation(format!(
            "repo root `{}` does not contain .git",
            root.display()
        )));
    }
    Ok(root)
}

/// 逐段检查路径不含符号链接并解析为规范路径。
pub fn canonical_no_symlink(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => current.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(part) => {
                current.push(part);
                let meta = std::fs::symlink_metadata(&current)?;
                if meta.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("symlink component rejected: {}", current.display()),
                    ));
                }
            }
            Component::ParentDir => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "parent directory component rejected",
                ));
            }
        }
    }
    Ok(current)
}

/// 校验根路径：绝对路径、无 `..`/`.`；存在时逐段拒绝符号链接，不存在时保留词法路径。
pub fn normalize_root(root: &Path) -> Result<PathBuf, AgentError> {
    if !root.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || has_traversal(&root.to_string_lossy())
    {
        return Err(AgentError::Validation(format!(
            "invalid root `{}`",
            root.display()
        )));
    }
    match canonical_no_symlink(root) {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(root.to_path_buf()),
        Err(e) => Err(AgentError::Validation(format!(
            "invalid worktree root: {e}"
        ))),
    }
}

/// 校验 worktree 路径位于给定根内，且无 `..` / 符号链接逃逸。
pub fn validate_worktree_path(path: &Path, root: &Path) -> Result<PathBuf, AgentError> {
    let canonical_root = normalize_root(root)?;
    let rel = path.strip_prefix(&canonical_root).map_err(|_| {
        AgentError::Validation(format!(
            "worktree path `{}` escapes root `{}`",
            path.display(),
            canonical_root.display()
        ))
    })?;
    if rel.as_os_str().is_empty() {
        return Err(AgentError::Validation("worktree must be below root".into()));
    }
    for part in rel.components() {
        match part {
            Component::Normal(name) => {
                let s = name.to_string_lossy();
                if !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                {
                    return Err(AgentError::Validation(format!(
                        "invalid worktree segment `{s}`"
                    )));
                }
            }
            _ => {
                return Err(AgentError::Validation(format!(
                    "worktree path `{}` escapes root",
                    path.display()
                )));
            }
        }
    }
    // 只允许尚未创建的目录缺失；符号链接和权限错误必须向上传递。
    normalize_root(path)
}

/// 通用固定 argv 进程执行器：不经 shell，带统一超时与输出上限。
pub async fn run_argv(
    cwd: &Path,
    argv: &[&str],
    input: Option<&str>,
    dur: Duration,
) -> Result<CmdOutput, AgentError> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| AgentError::Validation("empty command argv".into()))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::agents::sandbox::apply(&mut cmd, dur.as_secs());
    let mut child = cmd
        .spawn()
        .map_err(|e| AgentError::Io(format!("spawn `{program}`: {e}")))?;
    if let Some(text) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|e| AgentError::Io(format!("write stdin: {e}")))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| AgentError::Io(format!("close stdin: {e}")))?;
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout {
            let mut chunk = [0u8; 4096];
            loop {
                match r.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < MAX_OUTPUT {
                            let take = n.min(MAX_OUTPUT - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr {
            let mut chunk = [0u8; 4096];
            loop {
                match r.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < MAX_OUTPUT {
                            let take = n.min(MAX_OUTPUT - buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
        }
        buf
    });
    let wait_fut = async {
        let status = child
            .wait()
            .await
            .map_err(|e| AgentError::Io(format!("wait `{program}`: {e}")))?;
        let so = stdout_task.await.unwrap_or_default();
        let se = stderr_task.await.unwrap_or_default();
        Ok(CmdOutput {
            code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&so).into_owned(),
            stderr: String::from_utf8_lossy(&se).into_owned(),
        })
    };
    match tokio::time::timeout(dur, wait_fut).await {
        Ok(res) => res,
        Err(_) => Err(AgentError::Timeout(format!(
            "`{program}` timed out after {}s",
            dur.as_secs()
        ))),
    }
}

pub async fn run_git(cwd: &Path, args: &[&str]) -> Result<CmdOutput, AgentError> {
    let mut argv: Vec<&str> = Vec::with_capacity(args.len() + 1);
    argv.push("git");
    argv.extend_from_slice(args);
    run_argv(cwd, &argv, None, GIT_TIMEOUT).await
}

/// 生成房间 worktree 路径：`<worktree_root>/room-<id>`。
pub fn room_worktree_path(worktree_root: &str, room_id: i64) -> Result<PathBuf, AgentError> {
    let root = Path::new(worktree_root);
    let base = normalize_root(root)?;
    validate_worktree_path(&base.join(format!("room-{room_id}")), &base)
}

/// 生成强隔离成员 worktree 路径：与房间 worktree 平级，避免污染房间 `git status`。
pub fn isolated_worktree_path(
    worktree_root: &str,
    room_id: i64,
    member_id: i64,
) -> Result<PathBuf, AgentError> {
    let root = Path::new(worktree_root);
    let base = normalize_root(root)?;
    validate_worktree_path(
        &base.join(format!("room-{room_id}-member-{member_id}")),
        &base,
    )
}

pub fn isolated_branch_name(room_id: i64, member_id: i64) -> String {
    format!("agents/room-{room_id}/member-{member_id}")
}

/// 创建 room worktree 与分支；失败时清理已创建的分支和目录。
pub async fn create_worktree(
    repo_root: &Path,
    worktree_root: &str,
    room_id: i64,
    branch: &str,
    base: &str,
) -> Result<PathBuf, AgentError> {
    validate_branch_name(branch)?;
    validate_branch_name(base)?;
    let path = room_worktree_path(worktree_root, room_id)?;
    std::fs::create_dir_all(worktree_root).map_err(|e| AgentError::Io(e.to_string()))?;
    if path.exists() {
        return Err(AgentError::Validation(format!(
            "worktree path `{}` already exists",
            path.display()
        )));
    }
    let path_s = path.to_string_lossy().to_string();
    let out = run_git(
        repo_root,
        &["worktree", "add", "--no-track", "-b", branch, &path_s, base],
    )
    .await?;
    if !out.ok() {
        let _ = run_git(repo_root, &["worktree", "prune"]).await;
        let _ = run_git(repo_root, &["branch", "-D", branch]).await;
        let _ = std::fs::remove_dir_all(&path);
        return Err(AgentError::Io(format!(
            "git worktree add failed: {}",
            out.combined()
        )));
    }
    Ok(path)
}

/// 创建强隔离成员 worktree 与独立分支。
pub async fn create_isolated_worktree(
    repo_root: &Path,
    worktree_root: &str,
    room_id: i64,
    member_id: i64,
    base: &str,
) -> Result<(PathBuf, String), AgentError> {
    validate_branch_name(base)?;
    let path = isolated_worktree_path(worktree_root, room_id, member_id)?;
    std::fs::create_dir_all(worktree_root).map_err(|e| AgentError::Io(e.to_string()))?;
    let branch = isolated_branch_name(room_id, member_id);
    if path.exists() {
        return Ok((path, branch));
    }
    let path_s = path.to_string_lossy().to_string();
    let out = run_git(
        repo_root,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            &branch,
            &path_s,
            base,
        ],
    )
    .await?;
    if !out.ok() {
        let _ = run_git(repo_root, &["worktree", "prune"]).await;
        let _ = run_git(repo_root, &["branch", "-D", &branch]).await;
        return Err(AgentError::Io(format!(
            "git isolated worktree add failed: {}",
            out.combined()
        )));
    }
    Ok((path, branch))
}

/// 删除 worktree、prune 并删除分支（失败尽可能继续清理）。
pub async fn remove_worktree(
    repo_root: &Path,
    path: &Path,
    branch: &str,
) -> Result<(), AgentError> {
    let path_s = path.to_string_lossy().to_string();
    let mut errors = Vec::new();
    if path.exists() {
        let out = run_git(repo_root, &["worktree", "remove", "--force", &path_s]).await;
        if let Err(e) = out {
            errors.push(e.to_string());
        } else if !out.unwrap().ok() {
            errors.push("git worktree remove failed".into());
            let _ = std::fs::remove_dir_all(path);
        }
    }
    if let Ok(out) = run_git(repo_root, &["worktree", "prune"]).await
        && !out.ok()
    {
        errors.push(out.combined());
    }
    if validate_branch_name(branch).is_ok()
        && let Ok(out) = run_git(repo_root, &["branch", "-D", branch]).await
        && !out.ok()
    {
        errors.push(out.combined());
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AgentError::Io(format!(
            "worktree cleanup: {}",
            errors.join("; ")
        )))
    }
}

pub async fn status_porcelain(cwd: &Path) -> Result<String, AgentError> {
    let out = run_git(cwd, &["status", "--porcelain"]).await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("git status: {}", out.combined())));
    }
    Ok(out.stdout)
}

pub async fn is_clean(cwd: &Path) -> Result<bool, AgentError> {
    Ok(status_porcelain(cwd).await?.trim().is_empty())
}

pub async fn diff_names(cwd: &Path) -> Result<Vec<String>, AgentError> {
    let out = run_git(cwd, &["diff", "--name-only", "HEAD"]).await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("git diff: {}", out.combined())));
    }
    let mut files: HashSet<String> = out
        .stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    for line in status_porcelain(cwd).await?.lines() {
        if let Some(path) = line.get(3..) {
            files.insert(path.trim().to_string());
        }
    }
    let mut list: Vec<String> = files.into_iter().collect();
    list.sort();
    Ok(list)
}

pub async fn head_commit(cwd: &Path) -> Result<String, AgentError> {
    let out = run_git(
        cwd,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "HEAD^{commit}",
        ],
    )
    .await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("git rev-parse: {}", out.combined())));
    }
    Ok(out.stdout.trim().to_string())
}

pub(super) async fn clean_head(cwd: &Path, branch: &str) -> Result<String, AgentError> {
    validate_branch_name(branch)?;
    if current_branch(cwd).await? != branch || !is_clean(cwd).await? {
        return Err(AgentError::Validation(
            "工作树已变化或含未提交的改动".into(),
        ));
    }
    head_commit(cwd).await
}

pub async fn current_branch(cwd: &Path) -> Result<String, AgentError> {
    let out = run_git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    if !out.ok() {
        return Err(AgentError::Io(format!("git rev-parse: {}", out.combined())));
    }
    Ok(out.stdout.trim().to_string())
}

/// 强隔离汇总：在成员独立 worktree 提交所有变更，再合并回房间分支。
pub async fn aggregate_isolated(
    _repo_root: &Path,
    room_cwd: &Path,
    member_cwd: &Path,
    branch: &str,
    member_name: &str,
) -> Result<Option<String>, AgentError> {
    if is_clean(member_cwd).await? {
        return Ok(None);
    }
    let msg = format!("agent: isolated work from {member_name}");
    let add = run_git(member_cwd, &["add", "-A"]).await?;
    if !add.ok() {
        return Err(AgentError::Io(format!("git add: {}", add.combined())));
    }
    let commit = run_git(member_cwd, &["commit", "-m", &msg]).await?;
    if !commit.ok() {
        return Err(AgentError::Io(format!("git commit: {}", commit.combined())));
    }
    merge_branch_into(room_cwd, branch, &msg).await
}

pub async fn merge_branch_into(
    cwd: &Path,
    branch: &str,
    message: &str,
) -> Result<Option<String>, AgentError> {
    validate_branch_name(branch)?;
    let out = run_git(cwd, &["merge", "--no-ff", "-m", message, branch]).await?;
    if out.ok() {
        Ok(None)
    } else {
        let _ = run_git(cwd, &["merge", "--abort"]).await;
        Err(AgentError::Io(format!(
            "git merge --no-ff: {}",
            out.combined()
        )))
    }
}

/// 将房间分支以 `--no-ff` 合并到主仓库当前分支（必须等于 base_branch）。
pub async fn merge_into_main(
    repo_root: &Path,
    branch: &str,
    base: &str,
    message: &str,
    approved_base: Option<&str>,
) -> Result<(), AgentError> {
    validate_branch_name(branch)?;
    validate_branch_name(base)?;
    let head = current_branch(repo_root).await?;
    if head != base {
        return Err(AgentError::Validation(format!(
            "main repo HEAD is `{head}`, expected base branch `{base}`"
        )));
    }
    let out = if let Some(expected) = approved_base {
        if current_branch(repo_root).await? != base || head_commit(repo_root).await? != expected {
            return Err(AgentError::Validation("目标分支提交已变化".into()));
        }
        run_git(
            repo_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "--no-replace-objects",
                "merge",
                "--no-ff",
                "-m",
                message,
                branch,
            ],
        )
        .await?
    } else {
        run_git(repo_root, &["merge", "--no-ff", "-m", message, branch]).await?
    };
    if !out.ok() {
        let _ = run_git(repo_root, &["merge", "--abort"]).await;
        return Err(AgentError::Io(format!(
            "git merge --no-ff: {}",
            out.combined()
        )));
    }
    Ok(())
}

pub async fn reset_hard(cwd: &Path, rev: &str) -> Result<(), AgentError> {
    let out = run_git(cwd, &["reset", "--hard", rev]).await?;
    if !out.ok() {
        return Err(AgentError::Io(format!(
            "git reset --hard: {}",
            out.combined()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 文件所有权与 glob 越界检测
// ---------------------------------------------------------------------------

/// glob 匹配：按 `/` 分段；`**` 匹配零或多段，段内 `*`/`?` 不跨 `/`。
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat = pattern.strip_prefix("./").unwrap_or(pattern);
    let target = path.strip_prefix("./").unwrap_or(path);
    let p: Vec<&str> = pat.split('/').collect();
    let s: Vec<&str> = target.split('/').collect();
    let mut dp = vec![vec![false; s.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 0..=p.len() {
        for j in 0..=s.len() {
            if !dp[i][j] {
                continue;
            }
            if i < p.len() && p[i] == "**" {
                dp[i + 1][j] = true;
                if j < s.len() {
                    dp[i][j + 1] = true;
                }
            } else if i < p.len() && j < s.len() && segment_match(p[i], s[j]) {
                dp[i + 1][j + 1] = true;
            }
        }
    }
    dp[p.len()][s.len()]
}

fn segment_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let s = text.as_bytes();
    let mut dp = vec![false; s.len() + 1];
    dp[0] = true;
    for &ch in p {
        let mut next = vec![false; s.len() + 1];
        match ch {
            b'*' => {
                let mut seen = false;
                for j in 0..=s.len() {
                    seen = seen || dp[j];
                    next[j] = seen;
                }
            }
            b'?' => {
                next[1..=s.len()].copy_from_slice(&dp[..s.len()]);
            }
            other => {
                for j in 1..=s.len() {
                    next[j] = dp[j - 1] && s[j - 1] == other;
                }
            }
        }
        dp = next;
    }
    dp[s.len()]
}

pub fn owned_by_member(locks: &[FileLock], member_id: i64, path: &str) -> bool {
    locks
        .iter()
        .filter(|l| l.member_id == member_id)
        .any(|l| glob_match(&l.path_glob, path))
}

/// 写前校验：若成员声明了所有权，则目标路径必须匹配某一条锁。
pub fn write_allowed(locks: &[FileLock], member_id: i64, path: &str) -> bool {
    if !locks.iter().any(|l| l.member_id == member_id) {
        return true;
    }
    owned_by_member(locks, member_id, path)
}

/// 写后越界检测：返回成员改动中不属于其声明所有权的文件列表。
pub async fn boundary_violations(
    cwd: &Path,
    locks: &[FileLock],
    member_id: i64,
) -> Result<Vec<String>, AgentError> {
    let claimed: Vec<&FileLock> = locks.iter().filter(|l| l.member_id == member_id).collect();
    if claimed.is_empty() {
        return Ok(Vec::new());
    }
    let files = diff_names(cwd).await?;
    Ok(files
        .into_iter()
        .filter(|f| !claimed.iter().any(|l| glob_match(&l.path_glob, f)))
        .collect())
}

/// 门禁命令白名单：仅允许固定 argv，禁止 shell 解释。
pub fn parse_gate_command(command: &str) -> Result<Vec<String>, AgentError> {
    let parts: Vec<String> = command.split_whitespace().map(str::to_string).collect();
    if parts.is_empty() || parts.len() > 8 {
        return Err(AgentError::Validation("invalid gate command".into()));
    }
    let bad = parts.iter().any(|p| {
        p.chars().any(|c| {
            matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '>' | '<' | '\'' | '"' | '\n'
            )
        })
    });
    if bad {
        return Err(AgentError::Validation(
            "gate command must not contain shell metacharacters".into(),
        ));
    }
    match parts[0].as_str() {
        "bash" => {
            if parts.len() != 2
                || !parts[1].starts_with("scripts/")
                || !parts[1].ends_with(".sh")
                || parts[1].contains("..")
            {
                return Err(AgentError::Validation(
                    "gate command must be `bash scripts/<name>.sh`".into(),
                ));
            }
        }
        "cargo" => {
            if parts.len() < 2 || !matches!(parts[1].as_str(), "test" | "check" | "fmt" | "clippy")
            {
                return Err(AgentError::Validation(
                    "gate cargo subcommand not allowed".into(),
                ));
            }
        }
        _ => {
            return Err(AgentError::Validation(
                "gate program must be bash or cargo".into(),
            ));
        }
    }
    Ok(parts)
}

pub async fn run_gate(cwd: &Path, command: &str) -> Result<CmdOutput, AgentError> {
    let parts = parse_gate_command(command)?;
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    run_argv(cwd, &refs, None, Duration::from_secs(1800)).await
}

/// 门禁脚本必须是工作树内无符号链接的普通文件；返回解析后的路径供执行前复核。
pub(super) fn gate_script_path(cwd: &Path, command: &str) -> Result<Option<PathBuf>, AgentError> {
    let parts = parse_gate_command(command)?;
    if parts[0] != "bash" {
        return Ok(None);
    }
    let script = canonical_no_symlink(&cwd.join(&parts[1]))
        .map_err(|_| AgentError::Validation("门禁脚本不是受控普通文件".into()))?;
    if !script.is_file() {
        return Err(AgentError::Validation("门禁脚本不是受控普通文件".into()));
    }
    Ok(Some(script))
}

/// 校验实际门禁脚本与指定提交中登记的内容一致，拒绝被替换、忽略或符号链接文件。
pub(super) async fn verify_gate_script(
    cwd: &Path,
    head: &str,
    command: &str,
) -> Result<(), AgentError> {
    let Some(_) = gate_script_path(cwd, command)? else {
        return Ok(());
    };
    let parts = parse_gate_command(command)?;
    let rel = &parts[1];
    let expected = run_git(
        cwd,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            &format!("{head}:{rel}"),
        ],
    )
    .await?;
    let actual = run_git(cwd, &["hash-object", "--no-filters", "--", rel]).await?;
    if !expected.ok() || !actual.ok() || actual.stdout != expected.stdout {
        return Err(AgentError::Validation(
            "门禁脚本与提交不一致或已被替换".into(),
        ));
    }
    Ok(())
}

/// Bot 门禁使用源提交的独立检出，不从可并发编辑的房间或忽略文件执行脚本。
pub(super) async fn run_bound_gate(
    root: &Path,
    worktree_root: &Path,
    head: &str,
    command: &str,
    state: &crate::api::AppState,
) -> Result<CmdOutput, AgentError> {
    let path = validate_worktree_path(
        &worktree_root.join(format!("gate-{}", crate::auth::random_hex(16))),
        worktree_root,
    )?;
    let path_str = path
        .to_str()
        .ok_or_else(|| AgentError::Validation("门禁路径无效".into()))?;
    let args = [
        "-c",
        "core.hooksPath=/dev/null",
        "--no-replace-objects",
        "worktree",
        "add",
        "--detach",
        path_str,
        head,
    ];
    if !run_git(root, &args).await?.ok() {
        return Err(AgentError::Io("无法检出审批提交".into()));
    }
    let result = async {
        let invalid = || AgentError::Validation("待执行的门禁不符合审批版本或工作台已禁用".into());
        if head_commit(&path).await? != head || !is_clean(&path).await? {
            return Err(invalid());
        }
        // 必须是提交中登记的普通文件；仅检查 status 无法排除 ignored 文件、符号链接或替换。
        verify_gate_script(&path, head, command)
            .await
            .map_err(|_| invalid())?;
        if !state.modules.is_enabled("agents")
            || !super::store::enabled(&state.db)
                .await
                .map_err(|_| invalid())?
        {
            return Err(invalid());
        }
        let out = run_gate(&path, command).await?;
        if out.ok()
            && (head_commit(&path).await? != head
                || !is_clean(&path).await?
                || verify_gate_script(&path, head, command).await.is_err())
        {
            return Err(invalid());
        }
        Ok(out)
    }
    .await;
    let removed = run_git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "worktree",
            "remove",
            "--force",
            path_str,
        ],
    )
    .await?;
    if !removed.ok() {
        return Err(AgentError::Io("无法清理独立门禁工作树".into()));
    }
    result
}

/// 读取流式输出行（供适配器复用）。
pub async fn read_lines<R: AsyncBufReadExt + Unpin>(reader: &mut R, limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut buf = String::new();
    while lines.len() < limit {
        buf.clear();
        match reader.read_line(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => lines.push(buf.trim_end_matches(['\r', '\n']).to_string()),
        }
    }
    lines
}

#[cfg(test)]
pub(super) struct TempRoot(pub PathBuf);

#[cfg(test)]
impl TempRoot {
    pub fn new() -> Self {
        let name = format!("zaook-worktree-{}", crate::auth::random_hex(12));
        let path = std::env::temp_dir().canonicalize().unwrap().join(name);
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_validation_rejects_escapes() {
        assert!(validate_branch_name("feat/demo-1").is_ok());
        assert!(validate_branch_name("agents/room-1/member-2").is_ok());
        for bad in [
            "feat/../main",
            "feat//demo",
            "-x",
            "a..b",
            "a@{b",
            "a.lock",
            "main ",
            "bad;rm",
            "release/",
            "",
        ] {
            assert!(validate_branch_name(bad).is_err(), "expected reject: {bad}");
        }
    }

    #[test]
    fn path_validation_rejects_traversal_and_symlink() {
        let temp = TempRoot::new();
        let root = &temp.0.join("worktrees");
        let outside = temp.0.join("outside");
        std::fs::create_dir(root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let room = root.join("room-1");
        assert_eq!(validate_worktree_path(&room, root).unwrap(), room);
        assert!(validate_worktree_path(root, root).is_err());
        assert!(validate_worktree_path(&root.join("../outside"), root).is_err());
        assert!(validate_worktree_path(&outside, root).is_err());
        assert!(validate_repo_root(root.to_str().unwrap()).is_err());
        std::fs::create_dir(outside.join(".git")).unwrap();
        assert!(validate_repo_root(outside.to_str().unwrap()).is_ok());
        let traversal = root.join("../outside");
        assert!(validate_repo_root(traversal.to_str().unwrap()).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &room).unwrap();
            assert!(validate_worktree_path(&room, root).is_err());
            assert!(validate_worktree_path(&room.join("missing"), root).is_err());
            assert!(validate_repo_root(room.to_str().unwrap()).is_err());
            assert!(normalize_root(&room.join("new-root")).is_err());
        }
    }

    #[test]
    fn glob_match_handles_stars_and_boundaries() {
        assert!(glob_match(
            "crates/**/*.rs",
            "crates/zaook-server/src/lib.rs"
        ));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/sub/main.rs"));
        assert!(glob_match("src/?.rs", "src/a.rs"));
        assert!(!glob_match("src/?.rs", "src/ab.rs"));
        assert!(glob_match("**/Cargo.toml", "Cargo.toml"));
    }

    #[test]
    fn boundary_and_write_checks() {
        let lock = FileLock {
            id: 1,
            room_id: 1,
            member_id: 7,
            path_glob: "crates/zaook-server/**".into(),
            created_at: 0,
        };
        let other = FileLock {
            id: 2,
            room_id: 1,
            member_id: 8,
            path_glob: "crates/zaook-web/**".into(),
            created_at: 0,
        };
        let locks = vec![lock, other];
        assert!(write_allowed(
            &locks[..1],
            7,
            "crates/zaook-server/src/lib.rs"
        ));
        assert!(!write_allowed(&locks, 7, "crates/zaook-web/src/lib.rs"));
        assert!(write_allowed(&[], 7, "README.md"));
        assert!(owned_by_member(&locks, 7, "crates/zaook-server/src/lib.rs"));
    }

    #[test]
    fn gate_script_path_rejects_symlink_and_replaced_files() {
        let temp = TempRoot::new();
        let cwd = temp.0.join("room");
        std::fs::create_dir_all(cwd.join("scripts")).unwrap();
        let script = cwd.join("scripts/check.sh");
        std::fs::write(&script, "exit 0\n").unwrap();
        assert_eq!(
            gate_script_path(&cwd, "bash scripts/check.sh").unwrap(),
            Some(script.clone())
        );
        assert!(
            gate_script_path(&cwd, "cargo test --locked")
                .unwrap()
                .is_none()
        );
        std::fs::remove_file(&script).unwrap();
        assert!(gate_script_path(&cwd, "bash scripts/check.sh").is_err());
        std::fs::create_dir_all(&script).unwrap();
        assert!(gate_script_path(&cwd, "bash scripts/check.sh").is_err());
        #[cfg(unix)]
        {
            std::fs::remove_dir(&script).unwrap();
            let outside = temp.0.join("outside.sh");
            std::fs::write(&outside, "exit 0\n").unwrap();
            std::os::unix::fs::symlink(&outside, &script).unwrap();
            assert!(gate_script_path(&cwd, "bash scripts/check.sh").is_err());
            std::fs::remove_file(&script).unwrap();
            std::fs::remove_dir(cwd.join("scripts")).unwrap();
            std::os::unix::fs::symlink(&outside, cwd.join("scripts")).unwrap();
            assert!(gate_script_path(&cwd, "bash scripts/check.sh").is_err());
        }
    }

    #[test]
    fn gate_command_whitelist() {
        assert_eq!(
            parse_gate_command("bash scripts/check.sh").unwrap(),
            vec!["bash", "scripts/check.sh"]
        );
        assert!(parse_gate_command("bash scripts/check.sh && rm -rf /").is_err());
        assert!(parse_gate_command("bash /tmp/evil.sh").is_err());
        assert!(parse_gate_command("sh -c evil").is_err());
        assert!(parse_gate_command("cargo test --locked").is_ok());
    }
}
