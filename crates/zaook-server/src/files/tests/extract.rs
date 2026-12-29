use super::*;

fn checksum(header: &mut [u8]) {
    header[148..156].fill(b' ');
    let sum = header[..512].iter().map(|&b| b as usize).sum::<usize>();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

fn header(name: &str, flag: u8, mode: u32, size: u64) -> [u8; 512] {
    let mut block = [0; 512];
    block[..name.len()].copy_from_slice(name.as_bytes());
    block[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
    block[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    block[156] = flag;
    block[257..265].copy_from_slice(b"ustar\x0000");
    checksum(&mut block);
    block
}

fn tar(entries: &[(&str, u8, u32, &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    for &(name, flag, mode, bytes) in entries {
        data.extend(header(name, flag, mode, bytes.len() as u64));
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(512), 0);
    }
    data.extend([0; 1024]);
    data
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn body(dir: &Temp) -> ExtractBody {
    ExtractBody {
        path: dir.path("a.tar"),
        dest: Some(dir.path("out")),
        confirm: true,
    }
}

#[test]
fn tar_and_gzip_extract_nested_files_with_safe_permissions() {
    let contents = tar(&[
        ("folder/", b'5', 0o700, b""),
        ("folder/run", b'0', 0o7751, b"abc"),
        ("folder/nested/file", 0, 0, &[0xab; 513]),
    ]);
    for ext in ["tar", "TAR.GZ", "tgz"] {
        let dir = Temp::new();
        let path = dir.path(&format!("archive.{ext}"));
        let dest = if ext == "tar" {
            fs::write(&path, &contents).unwrap();
            None
        } else {
            fs::write(&path, gzip(&contents)).unwrap();
            Some(dir.path("custom/out"))
        };
        let root = dest.as_deref().map(Path::new).unwrap_or(&dir.0).to_owned();
        let result = extract(ExtractBody {
            path,
            dest,
            confirm: true,
        })
        .unwrap();
        assert_eq!(result.dest, root);
        assert_eq!((result.files, result.dirs, result.bytes), (2, 1, 516));
        let run = root.join("folder/run");
        let nested = root.join("folder/nested/file");
        assert_eq!(result.paths, [run.clone(), nested.clone()]);
        assert_eq!(fs::read(&run).unwrap(), b"abc");
        assert_eq!(fs::read(&nested).unwrap(), [0xab; 513]);
        let mode = |p: &Path| fs::metadata(p).unwrap().mode() & 0o7777;
        assert_eq!(mode(&run), 0o751);
        assert_eq!(mode(&nested), 0o644);
        assert_eq!(mode(&root.join("folder")), 0o755);
        assert_eq!(mode(&root.join("folder/nested")), 0o755);
        if ext != "tar" {
            assert_eq!(mode(&root), 0o750);
            assert_eq!(mode(root.parent().unwrap()), 0o750);
        }
    }
}

#[test]
fn overwrite_is_atomic_and_symlinks_are_rejected_before_any_replacement() {
    let dir = Temp::new();
    let keep = dir.path("out/keep");
    fs::create_dir(dir.path("out")).unwrap();
    fs::write(&keep, b"old").unwrap();
    let inode = fs::metadata(&keep).unwrap().ino();
    let path = dir.path("a.tar");
    fs::write(&path, tar(&[("keep", b'0', 0o600, b"new")])).unwrap();
    extract(body(&dir)).unwrap();
    assert_eq!(fs::read(&keep).unwrap(), b"new");
    assert_ne!(fs::metadata(&keep).unwrap().ino(), inode);

    symlink(&dir.0, dir.path("out/link")).unwrap();
    symlink("missing", dir.path("out/dangling")).unwrap();
    for name in ["link", "link/outside", "dangling"] {
        fs::write(
            &path,
            tar(&[
                ("keep", b'0', 0o600, b"changed"),
                (name, b'0', 0o600, b"bad"),
            ]),
        )
        .unwrap();
        rejected(
            extract(body(&dir)),
            StatusCode::BAD_REQUEST,
            "unsupported_archive_entry",
        );
        assert_eq!(fs::read(&keep).unwrap(), b"new");
        assert!(!dir.0.join("outside").exists());
        assert!(dir.0.join("out/link").is_symlink());
        assert!(dir.0.join("out/dangling").is_symlink());
    }
}

#[test]
fn late_unsafe_entries_and_tree_conflicts_leave_no_output() {
    let dir = Temp::new();
    let absolute = dir.path("abs.txt");
    for (name, kind) in [
        ("../evil.txt", b'0'),
        ("/abs.txt", b'0'),
        (&absolute, b'0'),
        ("a/../../b", b'0'),
        ("", b'0'),
        ("nul\0suffix", b'0'),
        ("./C:/escape", b'0'),
        ("a\\b", b'0'),
        ("link", b'2'),
        ("hard", b'1'),
        ("dev", b'3'),
        ("block", b'4'),
        ("pipe", b'6'),
        ("long", b'L'),
        ("first/nested", b'0'),
        ("./first", b'0'),
    ] {
        let data = tar(&[("first", b'0', 0o600, b"ok"), (name, kind, 0o600, b"")]);
        fs::write(dir.path("a.tar"), data).unwrap();
        rejected(
            extract(body(&dir)),
            StatusCode::BAD_REQUEST,
            "unsupported_archive_entry",
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1, "{name}");
        assert!(!dir.0.join("out").exists());
    }
}

fn pax_path(path: &str) -> String {
    let record = format!(" path={path}\n");
    let mut len = record.len();
    while len != record.len() + len.to_string().len() {
        len = record.len() + len.to_string().len();
    }
    format!("{len}{record}")
}

#[test]
fn ustar_prefix_and_pax_paths_are_both_validated() {
    let dir = Temp::new();
    let long = "x".repeat(160);
    for name in [&long[..], "../outside", &"a".repeat(4097)] {
        let mut data = tar(&[
            ("file", b'0', 0o600, b"prefix"),
            ("PaxHeader", b'x', 0o600, pax_path(name).as_bytes()),
            ("short", b'0', 0o600, b"extended"),
        ]);
        data[345..348].copy_from_slice(b"sub");
        checksum(&mut data);
        fs::write(dir.path("a.tar"), data).unwrap();
        if name == long {
            let result = extract(body(&dir)).unwrap();
            assert_eq!(result.files, 2);
            assert_eq!(fs::read(dir.path("out/sub/file")).unwrap(), b"prefix");
            assert_eq!(fs::read(result.dest.join(name)).unwrap(), b"extended");
            fs::remove_dir_all(result.dest).unwrap();
        } else {
            rejected(
                extract(body(&dir)),
                StatusCode::BAD_REQUEST,
                "unsupported_archive_entry",
            );
            assert!(!dir.0.join("out").exists());
            assert!(!dir.0.join("outside").exists());
        }
    }
}

#[test]
fn extract_requires_confirmation_valid_format_and_directory() {
    let dir = Temp::new();
    let mut req = body(&dir);
    req.confirm = false;
    rejected(extract(req), StatusCode::BAD_REQUEST, "confirm_required");
    for ext in ["zip", "gz"] {
        let mut req = body(&dir);
        req.path = dir.path(&format!("a.{ext}"));
        rejected(extract(req), StatusCode::BAD_REQUEST, "unsupported_archive");
    }
    rejected(extract(body(&dir)), StatusCode::NOT_FOUND, "file_not_found");
    let mut req = body(&dir);
    req.dest = Some("relative".into());
    rejected(extract(req), StatusCode::BAD_REQUEST, "invalid_path");
    fs::create_dir(dir.path("a.tar")).unwrap();
    rejected(extract(body(&dir)), StatusCode::BAD_REQUEST, "is_directory");
    fs::remove_dir(dir.path("a.tar")).unwrap();
    fs::write(dir.path("a.tar"), [0; 1024]).unwrap();
    fs::write(dir.path("out"), b"old").unwrap();
    rejected(
        extract(body(&dir)),
        StatusCode::BAD_REQUEST,
        "not_directory",
    );
    fs::remove_file(dir.path("out")).unwrap();
    let empty = extract(body(&dir)).unwrap();
    assert_eq!((empty.files, empty.dirs, empty.bytes), (0, 0, 0));
    assert!(empty.paths.is_empty() && empty.dest.is_dir());
}

#[test]
fn corrupt_headers_truncated_data_and_gzip_trailers_fail_before_writes() {
    let dir = Temp::new();
    let data = tar(&[("file", b'0', 0o644, b"abc")]);
    let mut checksum_error = data.clone();
    checksum_error[0] ^= 1;
    let mut gzip_crc = gzip(&data);
    let crc = gzip_crc.len() - 8;
    gzip_crc[crc] ^= 1;
    let mut partial = gzip(&data);
    partial.pop();
    for (ext, bytes) in [
        ("tar", checksum_error),
        ("tar", data[..513].to_vec()),
        ("tar", data[..1536].to_vec()),
        ("tgz", b"bad gzip".to_vec()),
        ("tgz", gzip_crc),
        ("tgz", partial),
    ] {
        let mut req = body(&dir);
        req.path = dir.path(&format!("bad.{ext}"));
        fs::write(&req.path, bytes).unwrap();
        rejected(extract(req), StatusCode::BAD_REQUEST, "archive_corrupt");
        assert!(!dir.0.join("out").exists());
    }
}

#[test]
fn extract_limits_input_expansion_entry_count_and_response_paths() {
    let dir = Temp::new();
    let path = dir.path("a.tar");
    File::create(&path)
        .unwrap()
        .set_len(512 * 1024 * 1024 + 1)
        .unwrap();
    let too_large = || {
        rejected(
            extract(body(&dir)),
            StatusCode::PAYLOAD_TOO_LARGE,
            "archive_too_large",
        );
        assert!(!dir.0.join("out").exists());
    };
    too_large();
    fs::write(
        &path,
        header("big", b'0', 0o644, 2 * 1024 * 1024 * 1024 + 1),
    )
    .unwrap();
    too_large();
    let mut many = Vec::new();
    for i in 0..10_001 {
        many.extend(header(&format!("file{i}"), b'0', 0o600, 0));
    }
    fs::write(&path, &many).unwrap();
    too_large();
    many.truncate(101 * 512);
    many.extend([0; 1024]);
    fs::write(path, many).unwrap();
    let result = extract(body(&dir)).unwrap();
    assert_eq!((result.files, result.paths.len()), (101, 100));
    assert_eq!(result.paths[99], result.dest.join("file99"));
    assert!(result.dest.join("file100").is_file());
}

#[tokio::test]
async fn extract_route_returns_paths_and_audits_only_the_summary() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let path = dir.path("a.tar");
    fs::write(&path, tar(&[("inside", b'0', 0o644, b"abc")])).unwrap();
    let addr = serve(&state).await;
    let payload = json!({"path": path, "dest": null, "confirm": true}).to_string();
    let response = send(
        addr,
        "POST",
        "/files/extract",
        COOKIE_CSRF,
        payload.as_bytes(),
        200,
    )
    .await;
    let detail = json!({"dest": dir.0, "files": 1, "dirs": 0, "bytes": 3});
    let mut expected = detail.clone();
    expected["paths"] = json!([dir.path("inside")]);
    assert_eq!(response["data"], expected);
    let (logs, total) = state
        .db
        .list_audit(1, 10, Some("files.extract".into()))
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(logs[0].target, path);
    assert_eq!(
        serde_json::from_str::<Value>(&logs[0].detail).unwrap(),
        detail
    );
}
