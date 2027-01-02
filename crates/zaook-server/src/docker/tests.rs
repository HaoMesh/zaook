use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use axum::http::StatusCode;
use serde_json::json;

use super::*;
use crate::error::AppError;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zaook-docker-{prefix}-{}",
            crate::auth::random_hex(8)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn canonical(&self) -> PathBuf {
        fs::canonicalize(&self.path).expect("canonical temp dir")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rejected<T>(result: Result<T, AppError>, status: StatusCode, code: &str) -> AppError {
    let err = result.err().expect("expected an error");
    assert_eq!(err.status(), status, "{err}");
    assert_eq!(err.code(), code, "{err}");
    err
}

#[test]
fn validates_container_ids_projects_and_scopes() {
    for good in ["a", "web-1", "my_proj.2", "A0._-"] {
        assert!(check_id(good).is_ok(), "{good}");
    }
    let max_len = "a".repeat(128);
    assert!(check_id(&max_len).is_ok());
    let too_long = "a".repeat(129);
    for bad in [
        "",
        " web",
        "web ",
        "a b",
        "a/b",
        "..",
        "../escape",
        "-flag",
        ".hidden",
        "a\nb",
        too_long.as_str(),
    ] {
        rejected(check_id(bad), StatusCode::BAD_REQUEST, "docker_invalid_id");
    }

    // compose 项目名沿用同一路由参数白名单。
    for bad in ["", "my proj", "a/b", "..", "-x", too_long.as_str()] {
        rejected(check_id(bad), StatusCode::BAD_REQUEST, "docker_invalid_id");
    }

    assert!(super::resources::check_image_ref("sha256:abcdef0123456789").is_ok());
    assert!(super::resources::check_image_ref("nginx:latest").is_ok());
    rejected(
        super::resources::check_image_ref("--force"),
        StatusCode::BAD_REQUEST,
        "docker_invalid_id",
    );
    rejected(
        super::resources::check_image_ref("bad image"),
        StatusCode::BAD_REQUEST,
        "docker_invalid_id",
    );

    for scope in ["images", "containers", "volumes", "networks", "build_cache"] {
        assert!(super::resources::prune_args(scope).is_ok(), "{scope}");
    }
    for scope in ["", "all", "images;rm -rf /", "IMAGE", "build-cache"] {
        rejected(
            super::resources::prune_args(scope),
            StatusCode::BAD_REQUEST,
            "docker_invalid_scope",
        );
    }
    assert_eq!(
        super::resources::prune_command_args("images", true, Some("72h")).unwrap(),
        vec!["image", "prune", "-f", "--all", "--filter", "until=72h"]
    );
    assert_eq!(
        super::resources::prune_command_args("build_cache", true, None).unwrap(),
        vec!["builder", "prune", "-f", "--all"]
    );
    assert_eq!(
        super::resources::prune_command_args("networks", true, Some("24h")).unwrap(),
        vec!["network", "prune", "-f", "--filter", "until=24h"]
    );
    for bad_until in ["now", "1d", "24h;rm -rf /", ""] {
        assert!(super::resources::prune_filter(Some(bad_until)).is_err(), "{bad_until}");
    }
}

#[test]
fn parses_containers_and_compose_labels() {
    let full_id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let raw = [
        json!({
            "ID": full_id,
            "Names": "myproj-web-1",
            "Image": "nginx:latest",
            "Command": "nginx -g daemon off;",
            "State": "Running",
            "Status": "Up 3 hours",
            "CreatedAt": "2026-12-27 10:00:00 +0000 UTC",
            "Ports": "0.0.0.0:80->80/tcp",
            "Labels": "com.docker.compose.project=myproj,com.docker.compose.service=web,com.docker.compose.project.working_dir=/opt/myproj,com.docker.compose.project.config_files=/opt/myproj/docker-compose.yml"
        })
        .to_string(),
        json!({
            "ID": "feedfacecafe0000000000000000000000000000000000000000000000000000",
            "Names": "/plain",
            "Image": "<none>",
            "State": "Exited",
            "Labels": ""
        })
        .to_string(),
        "not-json".to_string(),
        "{broken".to_string(),
    ]
    .join("\n");
    let items = super::resources::parse_containers(&raw);
    assert_eq!(items.len(), 2);

    let web = &items[0];
    assert_eq!(web.id, full_id);
    assert_eq!(web.short_id, "0123456789ab");
    assert_eq!(web.name, "myproj-web-1");
    assert_eq!(web.image, "nginx:latest");
    assert_eq!(web.command, "nginx -g daemon off;");
    assert_eq!(web.state, "running");
    assert_eq!(web.status, "Up 3 hours");
    assert_eq!(web.created_at, "2026-12-27 10:00:00 +0000 UTC");
    assert_eq!(web.ports, "0.0.0.0:80->80/tcp");
    assert_eq!(web.project.as_deref(), Some("myproj"));
    assert_eq!(web.service.as_deref(), Some("web"));
    assert_eq!(web.workdir.as_deref(), Some("/opt/myproj"));
    assert_eq!(web.config_files, vec!["/opt/myproj/docker-compose.yml"]);
    assert!(web.image_id.is_none());

    let plain = &items[1];
    assert_eq!(plain.short_id, "feedfacecafe");
    assert_eq!(plain.name, "plain");
    assert_eq!(plain.image, "<none>");
    assert_eq!(plain.state, "exited");
    assert!(plain.project.is_none());
    assert!(plain.service.is_none());
    assert!(plain.workdir.is_none());
    assert!(plain.config_files.is_empty());
}

#[test]
fn parses_label_edge_cases() {
    let labels =
        super::resources::parse_labels("z=last,a=first,empty=,with_eq=x=y=z,tail-no-value,");
    assert_eq!(labels.len(), 4);
    assert_eq!(labels.get("a").map(String::as_str), Some("first"));
    assert_eq!(labels.get("z").map(String::as_str), Some("last"));
    assert_eq!(labels.get("empty").map(String::as_str), Some(""));
    assert_eq!(labels.get("with_eq").map(String::as_str), Some("x=y=z"));
    assert!(!labels.contains_key("tail-no-value"));

    // Labels 值里带 = 时按第一个 = 切分。
    let raw = json!({
        "ID": "abc",
        "Names": "holder",
        "State": "paused",
        "Labels": "com.docker.compose.service=web,extra=k=v,com.docker.compose.project=demo"
    })
    .to_string();
    let items = super::resources::parse_containers(&raw);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].project.as_deref(), Some("demo"));
    assert_eq!(items[0].service.as_deref(), Some("web"));
    assert_eq!(items[0].state, "paused");
    assert_eq!(super::resources::normalize_state("  Created "), "created");
    assert_eq!(super::resources::normalize_state(""), "unknown");
}

#[test]
fn parses_images_by_id_and_marks_dangling() {
    let raw = [
        json!({
            "ID": "sha256:aaaaaaaaaaaa1111",
            "Repository": "nginx",
            "Tag": "latest",
            "Size": "142MB",
            "CreatedSince": "2 weeks ago",
            "CreatedAt": "2026-01-01 00:00:00 +0000 UTC"
        })
        .to_string(),
        json!({
            "ID": "sha256:aaaaaaaaaaaa1111",
            "Repository": "nginx",
            "Tag": "1.27",
            "Size": "142MB",
            "CreatedSince": "2 weeks ago",
            "CreatedAt": "2026-01-01 00:00:00 +0000 UTC"
        })
        .to_string(),
        json!({
            "ID": "sha256:bbbbbbbbbbbb2222",
            "Repository": "<none>",
            "Tag": "<none>",
            "Size": "10MB",
            "CreatedSince": "3 weeks ago",
            "CreatedAt": "2025-12-01 00:00:00 +0000 UTC"
        })
        .to_string(),
        json!({
            "ID": "sha256:cccccccccccc3333",
            "Repository": "alpine",
            "Tag": "3",
            "Size": "7MB",
            "CreatedSince": "1 day ago",
            "CreatedAt": "2026-02-01 00:00:00 +0000 UTC"
        })
        .to_string(),
        "garbage".to_string(),
    ]
    .join("\n");

    let images = super::resources::parse_images(&raw);
    assert_eq!(images.len(), 3);
    assert_eq!(images[0].id, "sha256:cccccccccccc3333");
    assert_eq!(images[0].tags, vec!["alpine:3"]);
    assert!(!images[0].dangling);
    assert_eq!(images[0].created, "1 day ago");

    let nginx = images
        .iter()
        .find(|image| image.id == "sha256:aaaaaaaaaaaa1111")
        .expect("nginx image");
    assert_eq!(
        nginx.tags,
        vec!["nginx:1.27".to_string(), "nginx:latest".to_string()]
    );
    assert_eq!(nginx.short_id, "aaaaaaaaaaaa");
    assert!(!nginx.dangling);
    assert_eq!(nginx.size, "142MB");
    assert_eq!(nginx.created_at, "2026-01-01 00:00:00 +0000 UTC");

    let dangling = images.last().expect("dangling image");
    assert_eq!(dangling.id, "sha256:bbbbbbbbbbbb2222");
    assert!(dangling.dangling);
    assert!(dangling.tags.is_empty());
}

#[test]
fn parses_networks_volumes_and_disk_usage() {
    let networks_raw = [
        json!({
            "ID": "abcdef012345",
            "Name": "bridge",
            "Driver": "bridge",
            "Scope": "local",
            "Internal": "false",
            "IPv6": false
        })
        .to_string(),
        json!({
            "ID": "1234567890ab",
            "Name": "app-net",
            "Driver": "bridge",
            "Scope": "local",
            "Internal": true,
            "IPv6": "true"
        })
        .to_string(),
    ]
    .join("\n");
    let networks = super::resources::parse_networks(&networks_raw);
    assert_eq!(networks.len(), 2);
    assert_eq!(networks[0].name, "app-net");
    assert!(networks[0].internal);
    assert!(networks[0].ipv6);
    assert_eq!(networks[1].name, "bridge");
    assert!(!networks[1].internal);
    assert_eq!(networks[1].short_id, "abcdef012345");

    let dangling: HashSet<String> = ["unused".to_string()].into_iter().collect();
    let volumes_raw = [
        json!({
            "Name": "pgdata",
            "Driver": "local",
            "Mountpoint": "/var/lib/docker/volumes/pgdata/_data",
            "CreatedAt": "2026-01-02T03:04:05Z"
        })
        .to_string(),
        json!({"Name": "unused", "Driver": "local"}).to_string(),
    ]
    .join("\n");
    let volumes = super::resources::parse_volumes(&volumes_raw, &dangling);
    assert_eq!(volumes.len(), 2);
    assert_eq!(volumes[0].name, "pgdata");
    assert!(!volumes[0].dangling);
    assert_eq!(
        volumes[0].mountpoint,
        "/var/lib/docker/volumes/pgdata/_data"
    );
    assert_eq!(volumes[1].name, "unused");
    assert!(volumes[1].dangling);

    let df_raw = [
        json!({
            "Type": "Images",
            "TotalCount": "5",
            "Active": "2",
            "Size": "1.2GB",
            "Reclaimable": "500MB"
        })
        .to_string(),
        json!({
            "type": "Volumes",
            "TotalCount": 3,
            "Active": 1,
            "Size": "10MB",
            "Reclaimable": "5MB (50%)"
        })
        .to_string(),
        "bad".to_string(),
    ]
    .join("\n");
    let usage = super::resources::parse_disk_usage(&df_raw);
    assert_eq!(usage.len(), 2);
    assert_eq!(usage[0].kind, "Images");
    assert_eq!(usage[0].total_count, 5);
    assert_eq!(usage[0].active, 2);
    assert_eq!(usage[0].size, "1.2GB");
    assert_eq!(usage[0].reclaimable, "500MB");
    assert_eq!(usage[1].kind, "Volumes");
    assert_eq!(usage[1].total_count, 3);
    assert_eq!(usage[1].active, 1);
}

#[test]
fn skips_malformed_json_lines_for_every_resource() {
    let raw = "{not json}\n[]\n\"text\"\n{\"ID\":123}\n\n";
    assert!(super::resources::parse_containers(raw).is_empty());
    assert!(super::resources::parse_images(raw).is_empty());
    assert!(super::resources::parse_networks(raw).is_empty());
    assert!(super::resources::parse_volumes(raw, &HashSet::new()).is_empty());
    assert!(super::resources::parse_disk_usage(raw).is_empty());

    let mixed = format!(
        "not-json\n{}\n",
        json!({"ID": "abc", "State": "RUNNING", "Names": "web"})
    );
    let containers = super::resources::parse_containers(&mixed);
    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0].state, "running");
}

#[test]
fn validates_compose_paths_within_allowed_roots() {
    let root = TempDir::new("compose-root");
    let other = TempDir::new("compose-other");
    let root = root.canonical();
    let other = other.canonical();
    let roots = vec![root.clone()];

    for name in [
        "compose.yml",
        "compose.yaml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ] {
        let path = root.join(name);
        fs::write(&path, "services: {}\n").unwrap();
        let (resolved, meta) =
            super::compose::resolve_compose_path(path.to_str().unwrap(), &roots).unwrap();
        assert_eq!(resolved, path);
        assert!(meta.is_file());
    }

    // 相对路径、包含 ..、非 compose 文件名、大小写不匹配均拒绝。
    rejected(
        super::compose::lexical_compose_path("docker-compose.yml"),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let traversal = format!("{}/../docker-compose.yml", root.display());
    rejected(
        super::compose::lexical_compose_path(&traversal),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let wrong_name = root.join("docker-compose.txt");
    fs::write(&wrong_name, "x: 1\n").unwrap();
    rejected(
        super::compose::resolve_compose_path(wrong_name.to_str().unwrap(), &roots),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let wrong_case = root.join("Docker-Compose.yml");
    fs::write(&wrong_case, "x: 1\n").unwrap();
    rejected(
        super::compose::resolve_compose_path(wrong_case.to_str().unwrap(), &roots),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let missing = root.join("missing-compose.yml");
    rejected(
        super::compose::resolve_compose_path(missing.to_str().unwrap(), &roots),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );

    // 根外文件与指向根外的符号链接都拒绝。
    let outside = other.join("docker-compose.yml");
    fs::write(&outside, "services: {}\n").unwrap();
    rejected(
        super::compose::resolve_compose_path(outside.to_str().unwrap(), &roots),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let link = root.join("escape-compose.yml");
    symlink(&outside, &link).unwrap();
    rejected(
        super::compose::resolve_compose_path(link.to_str().unwrap(), &roots),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );

    // 超过 512 KiB 返回 413。
    let large = root.join("compose.yml");
    fs::write(&large, vec![b'a'; 512 * 1024 + 1]).unwrap();
    rejected(
        super::compose::resolve_compose_path(large.to_str().unwrap(), &roots),
        StatusCode::PAYLOAD_TOO_LARGE,
        "compose_file_too_large",
    );
}

#[test]
fn diff_reports_no_change_add_delete_and_modify() {
    let unchanged = super::compose::line_diff("a\nb\n", "a\nb\n");
    assert!(!unchanged.changed);
    assert_eq!((unchanged.added, unchanged.removed), (0, 0));
    assert!(unchanged.lines.is_empty());

    let added = super::compose::line_diff("a\nb\n", "a\nb\nc\n");
    assert!(added.changed);
    assert_eq!((added.added, added.removed), (1, 0));
    let add_line = added.lines.iter().find(|line| line.kind == "add").unwrap();
    assert_eq!(add_line.text, "c");
    assert_eq!(add_line.old_line, None);
    assert_eq!(add_line.new_line, Some(3));

    let deleted = super::compose::line_diff("a\nb\nc\n", "a\nc\n");
    assert!(deleted.changed);
    assert_eq!((deleted.added, deleted.removed), (0, 1));
    let del_line = deleted
        .lines
        .iter()
        .find(|line| line.kind == "del")
        .unwrap();
    assert_eq!(del_line.text, "b");
    assert_eq!(del_line.old_line, Some(2));
    assert_eq!(del_line.new_line, None);

    let modified = super::compose::line_diff("a\nb\nc\n", "a\nB\nc\n");
    assert!(modified.changed);
    assert_eq!((modified.added, modified.removed), (1, 1));
    let kinds: Vec<&str> = modified.lines.iter().map(|line| line.kind).collect();
    assert_eq!(kinds, vec!["ctx", "del", "add", "ctx"]);
    assert_eq!(modified.lines[0].old_line, Some(1));
    assert_eq!(modified.lines[0].new_line, Some(1));
    assert_eq!(modified.lines[1].text, "b");
    assert_eq!(modified.lines[1].old_line, Some(2));
    assert_eq!(modified.lines[2].text, "B");
    assert_eq!(modified.lines[2].new_line, Some(2));
    assert_eq!(modified.lines[3].old_line, Some(3));
    assert_eq!(modified.lines[3].new_line, Some(3));
}

#[test]
fn diff_keeps_three_context_lines_and_one_based_numbers() {
    let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let new: String = (1..=20)
        .map(|n| {
            if n == 10 {
                "changed\n".to_string()
            } else {
                format!("line {n}\n")
            }
        })
        .collect();
    let diff = super::compose::line_diff(&old, &new);
    assert!(diff.changed);
    assert_eq!((diff.added, diff.removed), (1, 1));
    assert_eq!(diff.lines.first().unwrap().text, "line 7");
    assert_eq!(diff.lines.last().unwrap().text, "line 13");
    // 3 行上下文 + 1 del + 1 add + 3 行上下文 = 8
    assert_eq!(diff.lines.len(), 8);
    assert_eq!(diff.lines.first().unwrap().old_line, Some(7));
    assert_eq!(diff.lines.first().unwrap().new_line, Some(7));
    assert_eq!(diff.lines.last().unwrap().old_line, Some(13));
    assert_eq!(diff.lines.last().unwrap().new_line, Some(13));
    let del = diff.lines.iter().find(|line| line.kind == "del").unwrap();
    assert_eq!(del.text, "line 10");
    assert_eq!(del.old_line, Some(10));
    assert_eq!(del.new_line, None);
    let add = diff.lines.iter().find(|line| line.kind == "add").unwrap();
    assert_eq!(add.text, "changed");
    assert_eq!(add.old_line, None);
    assert_eq!(add.new_line, Some(10));
    assert!(!diff.lines.iter().any(|line| line.text == "line 6"));
    assert!(!diff.lines.iter().any(|line| line.text == "line 14"));
}

#[test]
fn diff_handles_over_limit_inputs_without_line_output() {
    let old: String = (1..=4001).map(|n| format!("{n}\n")).collect();
    let new = format!("{old}extra\n");
    let diff = super::compose::line_diff(&old, &new);
    assert!(diff.changed);
    assert!(diff.lines.is_empty());
}

#[test]
fn names_backups_with_collision_suffix_and_matches_target() {
    let path = std::path::Path::new("/srv/appA/docker-compose.yml");
    let key = super::compose::backup_key(path);
    assert_eq!(
        super::compose::backup_file_name("1700", "docker-compose.yml", 0),
        "1700-docker-compose.yml"
    );
    assert_eq!(
        super::compose::backup_file_name("1700", "docker-compose.yml", 1),
        "1700-docker-compose.yml-1"
    );
    assert_eq!(
        super::compose::backup_file_name("1700-pre-rollback", "docker-compose.yml", 0),
        "1700-pre-rollback-docker-compose.yml"
    );
    assert!(super::compose::backup_matches(
        &format!("1700-{key}-docker-compose.yml"),
        "docker-compose.yml",
        &key
    ));
    assert!(super::compose::backup_matches(
        &format!("1700-pre-rollback-{key}-docker-compose.yml"),
        "docker-compose.yml",
        &key
    ));
    assert!(super::compose::backup_matches(
        &format!("1700-{key}-docker-compose.yml-1"),
        "docker-compose.yml",
        &key
    ));
    assert!(!super::compose::backup_matches(
        "1700-other.yml",
        "docker-compose.yml",
        &key
    ));
    assert!(!super::compose::backup_matches(
        "1700-docker-compose.yml",
        "docker-compose.yml",
        &key
    ));
    assert!(!super::compose::backup_matches(
        "1700-docker-compose.yml",
        "docker-compose.yml",
        ""
    ));

    let tmp = TempDir::new("backups");
    let dir = tmp.canonical().join("backups/docker");
    let prefix = format!("1700-{key}");
    let pre_prefix = format!("1700-pre-rollback-{key}");
    let first = super::compose::create_backup(&dir, &prefix, "docker-compose.yml", b"one").unwrap();
    let second =
        super::compose::create_backup(&dir, &prefix, "docker-compose.yml", b"two").unwrap();
    let pre =
        super::compose::create_backup(&dir, &pre_prefix, "docker-compose.yml", b"pre").unwrap();
    assert_eq!(
        first.file_name().unwrap().to_str().unwrap(),
        format!("1700-{key}-docker-compose.yml")
    );
    assert_eq!(
        second.file_name().unwrap().to_str().unwrap(),
        format!("1700-{key}-docker-compose.yml-1")
    );
    assert_eq!(
        pre.file_name().unwrap().to_str().unwrap(),
        format!("1700-pre-rollback-{key}-docker-compose.yml")
    );
    assert_eq!(fs::read(&first).unwrap(), b"one");
    assert_eq!(fs::read(&second).unwrap(), b"two");
    assert_eq!(
        fs::metadata(&first).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );

    fs::write(dir.join("1800-other.yml"), b"x").unwrap();
    let listed = super::compose::list_backups(&dir, path);
    let mut names: Vec<String> = listed.into_iter().map(|item| item.name).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            format!("1700-{key}-docker-compose.yml"),
            format!("1700-{key}-docker-compose.yml-1"),
            format!("1700-pre-rollback-{key}-docker-compose.yml"),
        ]
    );
}

#[test]
fn compose_backups_are_isolated_between_projects_with_same_filename() {
    let tmp = TempDir::new("project-isolation");
    let dir = tmp.canonical().join("backups/docker");
    let a = std::path::Path::new("/srv/appA/docker-compose.yml");
    let b = std::path::Path::new("/srv/appB/docker-compose.yml");
    let key_a = super::compose::backup_key(a);
    let key_b = super::compose::backup_key(b);
    assert_ne!(key_a, key_b);

    let backup_a = super::compose::create_backup(
        &dir,
        &format!("1700-{key_a}"),
        "docker-compose.yml",
        b"project-a",
    )
    .unwrap();
    let backup_b = super::compose::create_backup(
        &dir,
        &format!("1701-{key_b}"),
        "docker-compose.yml",
        b"project-b",
    )
    .unwrap();

    let listed_a = super::compose::list_backups(&dir, a);
    assert_eq!(listed_a.len(), 1);
    assert_eq!(
        listed_a[0].name,
        backup_a.file_name().unwrap().to_str().unwrap()
    );
    let listed_b = super::compose::list_backups(&dir, b);
    assert_eq!(listed_b.len(), 1);
    assert_eq!(
        listed_b[0].name,
        backup_b.file_name().unwrap().to_str().unwrap()
    );

    let (resolved, _) =
        super::compose::validate_backup_file(listed_a[0].name.as_str(), &dir, a).unwrap();
    assert_eq!(resolved, backup_a);
    rejected(
        super::compose::validate_backup_file(listed_b[0].name.as_str(), &dir, a),
        StatusCode::NOT_FOUND,
        "compose_backup_not_found",
    );
    rejected(
        super::compose::validate_backup_file(backup_b.to_str().unwrap(), &dir, a),
        StatusCode::NOT_FOUND,
        "compose_backup_not_found",
    );
}

#[test]
fn validates_backup_files_under_backup_dir() {
    let tmp = TempDir::new("rollback");
    let dir = tmp.canonical().join("backups/docker");
    let path = std::path::Path::new("/srv/appA/docker-compose.yml");
    let prefix = format!("1700-{}", super::compose::backup_key(path));
    let backup = super::compose::create_backup(&dir, &prefix, "docker-compose.yml", b"x").unwrap();
    let (resolved, meta) =
        super::compose::validate_backup_file(backup.to_str().unwrap(), &dir, path).unwrap();
    assert_eq!(resolved, backup);
    assert_eq!(meta.len(), 1);

    // Frontend passes the bare name returned by list_backups.
    let (by_name, meta) = super::compose::validate_backup_file(
        backup.file_name().unwrap().to_str().unwrap(),
        &dir,
        path,
    )
    .unwrap();
    assert_eq!(by_name, backup);
    assert_eq!(meta.len(), 1);
    rejected(
        super::compose::validate_backup_file("..", &dir, path),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );

    let evil = format!("{}/../evil.txt", dir.display());
    rejected(
        super::compose::validate_backup_file(&evil, &dir, path),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let outside = tmp.canonical().join("evil.txt");
    fs::write(&outside, b"x").unwrap();
    rejected(
        super::compose::validate_backup_file(outside.to_str().unwrap(), &dir, path),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
    let missing = dir.join("missing-docker-compose.yml");
    rejected(
        super::compose::validate_backup_file(missing.to_str().unwrap(), &dir, path),
        StatusCode::NOT_FOUND,
        "compose_backup_not_found",
    );
    let too_big = dir.join("huge.txt");
    fs::write(&too_big, vec![b'a'; 512 * 1024 + 1]).unwrap();
    rejected(
        super::compose::validate_backup_file(too_big.to_str().unwrap(), &dir, path),
        StatusCode::BAD_REQUEST,
        "compose_invalid_path",
    );
}

#[test]
fn processes_log_lines_with_crlf_empty_lines_and_truncation() {
    let text = "first\r\n\r\nsecond\nthird\r\n";
    let lines = super::logs::process_log_lines(text, 10);
    assert_eq!(lines, vec!["first", "", "second", "third"]);

    let lines = super::logs::process_log_lines("1\n2\n3\n4\n", 2);
    assert_eq!(lines, vec!["3", "4"]);

    let long = "a".repeat(super::logs::MAX_LOG_LINE_BYTES + 100);
    let lines = super::logs::process_log_lines(&format!("{long}\n"), 5);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].ends_with('…'));
    assert_eq!(
        lines[0].trim_end_matches('…').len(),
        super::logs::MAX_LOG_LINE_BYTES
    );

    // 多字节字符边界处截断时不能切坏 UTF-8。
    let multibyte = format!("a{}", "é".repeat(5000));
    let truncated = super::logs::truncate_log_line(&multibyte);
    assert!(truncated.ends_with('…'));
    let prefix = truncated.trim_end_matches('…');
    assert!(multibyte.starts_with(prefix));
    assert!(prefix.len() <= super::logs::MAX_LOG_LINE_BYTES);

    assert_eq!(super::logs::parse_tail(None, 200, 1), 200);
    assert_eq!(super::logs::parse_tail(Some("0"), 200, 1), 1);
    assert_eq!(super::logs::parse_tail(Some("0"), 100, 0), 0);
    assert_eq!(super::logs::parse_tail(Some("5000"), 100, 0), 2000);
    assert_eq!(super::logs::parse_tail(Some("abc"), 100, 0), 100);
    assert_eq!(super::logs::parse_tail(Some("42"), 100, 0), 42);
}

#[test]
fn scans_compose_files_with_depth_and_skip_rules() {
    let tmp = TempDir::new("scan");
    let root = tmp.canonical();
    fs::write(root.join("compose.yml"), "services: {}\n").unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/docker-compose.yml"), "services: {}\n").unwrap();
    fs::create_dir_all(root.join("app/.hidden")).unwrap();
    fs::write(root.join("app/.hidden/compose.yml"), "services: {}\n").unwrap();
    fs::create_dir_all(root.join("app/node_modules")).unwrap();
    fs::write(root.join("app/node_modules/compose.yml"), "services: {}\n").unwrap();
    fs::create_dir_all(root.join("app/b/c")).unwrap();
    fs::write(root.join("app/b/c/compose.yaml"), "services: {}\n").unwrap();
    fs::create_dir_all(root.join("d1/d2/d3/d4")).unwrap();
    fs::write(root.join("d1/d2/d3/d4/compose.yml"), "services: {}\n").unwrap();
    fs::write(root.join("app/not-compose.yml"), "x: 1\n").unwrap();

    let files = super::compose::scan_compose_files(std::slice::from_ref(&root));
    assert!(files.contains(&root.join("compose.yml")));
    assert!(files.contains(&root.join("app/docker-compose.yml")));
    assert!(files.contains(&root.join("app/b/c/compose.yaml")));
    assert!(
        !files
            .iter()
            .any(|path| path.to_string_lossy().contains(".hidden"))
    );
    assert!(
        !files
            .iter()
            .any(|path| path.to_string_lossy().contains("node_modules"))
    );
    assert!(!files.iter().any(|path| path.starts_with(root.join("d1"))));
    assert!(
        !files
            .iter()
            .any(|path| path.to_string_lossy().ends_with("not-compose.yml"))
    );
    assert_eq!(files.len(), 3);
    assert_eq!(
        super::compose::normalize_project_name("My App.v2"),
        "my-app-v2"
    );
    assert_eq!(super::compose::normalize_project_name("..."), "compose");
}

fn container_view(
    id_tail: &str,
    name: &str,
    state: &str,
    project: Option<&str>,
    service: Option<&str>,
    workdir: Option<&str>,
    config_files: &[&str],
) -> super::resources::ContainerView {
    let id = format!("sha256:{id_tail}{}", "0".repeat(64 - id_tail.len()));
    super::resources::ContainerView {
        short_id: super::short_id(&id),
        id,
        name: name.to_string(),
        image: "nginx:latest".to_string(),
        image_id: None,
        command: "nginx".to_string(),
        state: state.to_string(),
        status: String::new(),
        created_at: String::new(),
        ports: String::new(),
        project: project.map(str::to_string),
        service: service.map(str::to_string),
        workdir: workdir.map(str::to_string),
        config_files: config_files.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn groups_compose_projects_from_containers_and_disk_scan() {
    let containers = vec![
        container_view(
            "aaaaaaaaaaaa",
            "myproj-web-1",
            "running",
            Some("myproj"),
            Some("web"),
            Some("/opt/myproj"),
            &["/opt/myproj/docker-compose.yml"],
        ),
        container_view(
            "bbbbbbbbbbbb",
            "myproj-db-1",
            "exited",
            Some("myproj"),
            Some("db"),
            Some("/opt/myproj"),
            &["/opt/myproj/docker-compose.yml"],
        ),
        container_view(
            "cccccccccccc",
            "other-1",
            "running",
            Some("other"),
            Some("api"),
            Some("/srv/other"),
            &[],
        ),
        container_view("dddddddddddd", "loose", "running", None, None, None, &[]),
    ];
    let scanned = vec![
        PathBuf::from("/opt/myproj/docker-compose.yml"),
        PathBuf::from("/srv/newapp/docker-compose.yml"),
        PathBuf::from("/srv/My App/compose.yml"),
    ];
    let projects = super::compose::build_projects(&containers, &scanned);

    let myproj = projects
        .iter()
        .find(|project| project.name == "myproj")
        .expect("myproj");
    assert_eq!(myproj.status, "partial");
    assert_eq!(myproj.services, vec!["db", "web"]);
    assert_eq!(myproj.containers.len(), 2);
    assert_eq!(myproj.containers[0].name, "myproj-db-1");
    assert_eq!(myproj.containers[0].id, "bbbbbbbbbbbb");
    assert_eq!(myproj.containers[0].service, "db");
    assert_eq!(myproj.config_files, vec!["/opt/myproj/docker-compose.yml"]);

    let other = projects
        .iter()
        .find(|project| project.name == "other")
        .expect("other");
    assert_eq!(other.status, "running");

    let newapp = projects
        .iter()
        .find(|project| project.name == "newapp")
        .expect("newapp");
    assert_eq!(newapp.status, "stopped");
    assert_eq!(newapp.working_dir, "/srv/newapp");
    assert_eq!(newapp.config_files, vec!["/srv/newapp/docker-compose.yml"]);
    assert!(newapp.containers.is_empty());
    assert!(projects.iter().any(|project| project.name == "my-app"));
    // 已有项目工作目录不会因磁盘扫描重复添加。
    assert_eq!(
        projects
            .iter()
            .filter(|project| project.working_dir == "/opt/myproj")
            .count(),
        1
    );
    // 排序：running → partial → stopped，再按名称。
    let statuses: Vec<&str> = projects
        .iter()
        .map(|project| project.status.as_str())
        .collect();
    assert_eq!(statuses[0], "running");
    assert_eq!(statuses[1], "partial");
    assert!(statuses[2..].iter().all(|status| *status == "stopped"));
    let stopped: Vec<&str> = projects[2..]
        .iter()
        .map(|project| project.name.as_str())
        .collect();
    let mut sorted = stopped.clone();
    sorted.sort_unstable();
    assert_eq!(stopped, sorted);
}

fn fake_docker(tmp: &TempDir) -> PathBuf {
    let script = tmp.path.join("docker");
    let body = r#"#!/bin/sh
case "$1" in
  version)
    if [ "$2" = "--format" ] && [ "$3" = "{{.Server.Version}}" ]; then
      echo "27.3.1"
    else
      echo '{"Server":{"Version":"27.3.1","ApiVersion":"1.47","Os":"linux","Arch":"amd64"},"Client":{"Version":"27.3.1","ApiVersion":"1.47"}}'
    fi
    ;;
  ps)
    echo '{"ID":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Names":"web","Image":"nginx:latest","State":"running","Labels":"com.docker.compose.project=demo"}'
    ;;
  compose)
    if [ "$2" = version ]; then exit 0; fi
    [ "$#" = 7 ] && [ "$2" = -f ] && [ "$4" = --project-directory ] &&
      [ -d "$5" ] && [ "$6" = config ] && [ "$7" = -q ] || exit 2
    case "$3" in
      "$5"/.zaook-compose-create-*.tmp) ;;
      *) exit 2 ;;
    esac
    case "$(cat "$3")" in
      'services: {}') ;;
      'services: {} # race') echo other > "$5/compose.yaml" ;;
      *) echo "YAML 语法错误" >&2; exit 1 ;;
    esac
    ;;
  pull)
    [ "$#" = 2 ] || exit 2
    case "$2" in
      nginx:latest) echo "下载完成"; echo "校验完成" >&2 ;;
      verbose) printf '%02100d' 0 ;;
      *) echo "拉取失败" >&2; exit 1 ;;
    esac
    ;;
  logs)
    [ "$#" = 4 ] && [ "$2" = --tail ] || exit 2
    case "$4" in
      web) printf 'tail=%s\r\n\r\nlast' "$3"; printf 'err\n' >&2 ;;
      gone) echo "容器不存在" >&2; exit 1 ;;
      *) printf '%08200d\n' 0 ;;
    esac
    ;;
  inspect)
    [ "$2" = -f ] && [ "$3" = '{{.Name}}' ] && [ "$4" = web ] || exit 1
    printf '/my_"web-1.\r\n'
    ;;
  broken)
    echo "boom" >&2
    exit 3
    ;;
  *)
    exit 1
    ;;
esac
"#;
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn validates_new_compose_name_dir_and_content() {
    for good in ["a", "0", "1_test-2_", &"a".repeat(63)] {
        compose::check_project_name(good).unwrap();
    }
    for invalid in [
        "",
        "_a",
        "-a",
        "A",
        "aB",
        "a.b",
        "a/b",
        "a b",
        "项目",
        "a\n",
        &"x".repeat(64),
    ] {
        rejected(
            compose::check_project_name(invalid),
            StatusCode::BAD_REQUEST,
            "docker_invalid_name",
        );
    }
    compose::lexical_absolute_path("/opt/a..b/my app/").unwrap();
    for invalid in [
        "",
        "relative",
        "/",
        "//./",
        "/foo\0bar",
        "/opt/../etc",
        "/opt/..",
    ] {
        rejected(
            compose::lexical_absolute_path(invalid),
            StatusCode::BAD_REQUEST,
            "compose_invalid_path",
        );
    }
    for invalid in ["", " \r\n", "a\0b"] {
        rejected(
            compose::check_create_content(invalid),
            StatusCode::BAD_REQUEST,
            "compose_validate_failed",
        );
    }
    let limit = "é".repeat(256 * 1024);
    compose::check_create_content(&limit).unwrap();
    rejected(
        compose::check_create_content(&(limit + "x")),
        StatusCode::PAYLOAD_TOO_LARGE,
        "compose_file_too_large",
    );
}

#[tokio::test]
async fn compose_create_rejects_escapes_files_and_nonempty_directories() {
    let tmp = TempDir::new("create-path");
    let cli = fake_docker(&tmp);
    let bin = cli.as_os_str();
    let root = tmp.canonical().join("allowed");
    let outside = tmp.canonical().join("allowed-other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    let roots = std::slice::from_ref(&root);
    symlink(&outside, root.join("link")).unwrap();
    symlink(outside.join("missing"), root.join("dangling")).unwrap();
    fs::write(root.join("file"), "test").unwrap();
    for dir in [
        outside.clone(),
        outside.join("not-created"),
        root.join("link/new/child"),
        root.join("dangling"),
        root.join("file"),
        root.join("file/child"),
    ] {
        rejected(
            compose::create_project(bin, &dir, roots, "services: {}").await,
            StatusCode::BAD_REQUEST,
            "compose_invalid_path",
        );
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    let dir = root.join("app");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(".env"), "test").unwrap();
    rejected(
        compose::create_project(bin, &dir, roots, "services: {}").await,
        StatusCode::BAD_REQUEST,
        "dir_not_empty",
    );
    let path = dir.join("compose.yaml");
    fs::write(&path, "original").unwrap();
    rejected(
        compose::create_project(bin, &dir, roots, "services: {}").await,
        StatusCode::CONFLICT,
        "compose_exists",
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "original");
}

#[tokio::test]
async fn compose_create_validates_cleans_up_and_never_overwrites() {
    let tmp = TempDir::new("create");
    let cli = fake_docker(&tmp);
    let bin = cli.as_os_str();
    let root = tmp.canonical();
    let roots = std::slice::from_ref(&root);
    let dir = root.join("nested/my app");
    let err = rejected(
        compose::create_project(bin, &dir, roots, "services: [").await,
        StatusCode::BAD_REQUEST,
        "compose_validate_failed",
    );
    assert!(error_message(&err).contains("YAML 语法错误"));
    assert!(!root.join("nested").exists());

    let content = "services: {}\n";
    compose::create_project(bin, &dir, roots, content)
        .await
        .unwrap();
    let path = dir.join("compose.yaml");
    assert_eq!(fs::read_to_string(&path).unwrap(), content);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o644
    );

    let empty = root.join("empty");
    fs::create_dir(&empty).unwrap();
    rejected(
        compose::create_project(bin, &empty, roots, "invalid").await,
        StatusCode::BAD_REQUEST,
        "compose_validate_failed",
    );
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
    compose::create_project(bin, &empty, roots, content)
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(empty.join("compose.yaml")).unwrap(),
        content
    );

    let race = root.join("race");
    rejected(
        compose::create_project(bin, &race, roots, "services: {} # race").await,
        StatusCode::CONFLICT,
        "compose_exists",
    );
    assert_eq!(
        fs::read_to_string(race.join("compose.yaml")).unwrap(),
        "other\n"
    );
    assert_eq!(fs::read_dir(race).unwrap().count(), 1);
}

#[test]
fn validates_pull_image_references() {
    for image in [
        "a",
        "nginx:latest",
        "registry.example:5000/My_Org/web-1:v2.0",
        "alpine@sha256:abcdef",
        &"1".repeat(200),
    ] {
        resources::check_pull_image(image).unwrap();
    }
    for image in [
        "",
        "-flag",
        ".a",
        "_a",
        "/a",
        " x",
        "a ",
        "a b",
        "a\tb",
        "a;b",
        "a'b",
        "a\"b",
        "a$b",
        "a\x60b",
        "a|b",
        "a&b",
        "a\n",
        "a\rb",
        "a\0b",
        "镜像",
        &"a".repeat(201),
    ] {
        rejected(
            resources::check_pull_image(image),
            StatusCode::BAD_REQUEST,
            "docker_invalid_image",
        );
    }
}

#[tokio::test]
async fn pull_combines_and_limits_output_and_reports_stderr() {
    let tmp = TempDir::new("pull");
    let cli = fake_docker(&tmp);
    let bin = cli.as_os_str();
    let data = resources::pull(bin, "nginx:latest").await.unwrap();
    assert_eq!(
        data,
        json!({"image":"nginx:latest","message":"下载完成\n校验完成"})
    );
    let data = resources::pull(bin, "verbose").await.unwrap();
    assert_eq!(data["message"], "0".repeat(2000));
    let err = rejected(
        resources::pull(bin, "missing").await,
        StatusCode::CONFLICT,
        "docker_command_failed",
    );
    assert!(error_message(&err).contains("拉取失败"));
}

#[test]
fn sanitizes_log_download_names_and_clamps_tail() {
    let id = "0123456789abcdef";
    assert_eq!(logs::log_filename("/a.B_1-2", id), "a.B_1-2-logs.txt");
    assert_eq!(logs::log_filename("a\"\r\n/b:中", id), "ab-logs.txt");
    for name in ["", "/\"\r\n中文"] {
        assert_eq!(logs::log_filename(name, id), "0123456789ab-logs.txt");
    }
    assert_eq!(logs::download_tail(None), 2000);
    for (raw, expected) in [
        ("bad", 2000),
        ("-1", 1),
        ("0", 1),
        ("1", 1),
        (" 42 ", 42),
        ("4999", 4999),
        ("5000", 5000),
        ("5001", 5000),
        ("4294967296", 5000),
    ] {
        assert_eq!(logs::download_tail(Some(raw)), expected);
    }
}

#[tokio::test]
async fn downloads_joined_plain_text_only_after_successful_logs() {
    use axum::body::to_bytes;
    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    use axum::response::IntoResponse;

    let tmp = TempDir::new("download");
    let cli = fake_docker(&tmp);
    let bin = cli.as_os_str();
    let response = logs::download_logs(bin, "web", 5000).await.unwrap();
    assert_eq!(
        response.headers()[CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        response.headers()[CONTENT_DISPOSITION],
        "attachment; filename=\"my_web-1.-logs.txt\""
    );
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(body, "tail=5000\n\nlast\nerr");

    let response = logs::download_logs(bin, "0123456789abcdef", 1)
        .await
        .unwrap();
    assert_eq!(
        response.headers()[CONTENT_DISPOSITION],
        "attachment; filename=\"0123456789ab-logs.txt\""
    );
    let body = to_bytes(response.into_body(), 9000).await.unwrap();
    assert_eq!(body, format!("{}…", "0".repeat(8192)));

    rejected(
        logs::download_logs(bin, "-bad", 1).await,
        StatusCode::BAD_REQUEST,
        "docker_invalid_id",
    );
    let err = rejected(
        logs::download_logs(bin, "gone", 2000).await,
        StatusCode::CONFLICT,
        "docker_command_failed",
    );
    assert!(error_message(&err).contains("容器不存在"));
    let response = err.into_response();
    assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
    assert!(!response.headers().contains_key(CONTENT_DISPOSITION));
}

#[tokio::test]
async fn runs_fake_docker_cli_script() {
    let tmp = TempDir::new("fake-cli");
    let script = fake_docker(&tmp);
    let bin = script.as_os_str();

    let version = super::run(
        super::command_with(bin, &["version", "--format", "{{.Server.Version}}"]),
        super::QUERY,
        super::Failure::Command,
    )
    .await
    .unwrap();
    assert_eq!(version.stdout.trim(), "27.3.1");

    let ps = super::run(
        super::command_with(bin, &["ps", "-a", "--no-trunc", "--format", "{{json .}}"]),
        super::QUERY,
        super::Failure::Command,
    )
    .await
    .unwrap();
    let containers = super::resources::parse_containers(&ps.stdout);
    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0].project.as_deref(), Some("demo"));
    assert_eq!(containers[0].state, "running");

    let err = super::run(
        super::command_with(bin, &["broken"]),
        super::QUERY,
        super::Failure::Command,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), "docker_command_failed");
    assert_eq!(err.status(), StatusCode::CONFLICT);
    if let AppError::Api { message, .. } = &err {
        assert!(message.contains("boom"), "message={message}");
    }
}
