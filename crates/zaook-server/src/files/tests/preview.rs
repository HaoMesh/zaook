use super::*;

#[tokio::test]
async fn ranges_stream_exact_bytes_and_keep_security_headers_under_compression() {
    let dir = Temp::new();
    let state = state(&dir).await;
    let addr = serve(&state).await;
    let data = "0123456789".repeat(14000);
    fs::write(dir.path("a\"\\\r\n.SvG"), &data).unwrap();
    let uri = format!("/files/preview?path={}/a%22%5C%0D%0A.SvG", dir.0.display());
    send(addr, "GET", &uri, "", b"", 401).await;
    for (range, status, expected, content_range) in [
        ("", 200, &data[..], ""),
        ("bytes=65533-65538", 206, &data[65533..65539], "65533-65538"),
        ("bytes=3-", 206, &data[3..], "3-139999"),
        ("bytes=-4", 206, "6789", "139996-139999"),
        ("bytes=139999-200000", 206, "9", "139999-139999"),
        ("bytes=-300000", 206, &data[..], "0-139999"),
        ("bytes=0-0", 206, "0", "0-0"),
        ("bytes=140000-", 416, "", "*"),
        ("bytes=999999-1000000", 416, "", "*"),
        ("bytes=-0", 416, "", "*"),
        ("bytes=1-2,4-5", 200, &data[..], ""),
        ("bytes=1-2\r\nRange: bytes=4-5", 200, &data[..], ""),
        ("bytes=8-2", 200, &data[..], ""),
        ("bytes=x-3", 200, &data[..], ""),
        ("bytes=-", 200, &data[..], ""),
        ("bytes=+1-3", 200, &data[..], ""),
        ("items=1-3", 200, &data[..], ""),
    ] {
        let mut headers = format!("{COOKIE_CSRF}Accept-Encoding: gzip\r\n");
        if !range.is_empty() {
            headers.push_str(&format!("Range: {range}\r\n"));
        }
        let response = send_raw(addr, "GET", &uri, &headers, b"", status).await;
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, expected, "{range}");
        for field in [
            "accept-ranges: bytes",
            "content-type: text/plain; charset=utf-8",
            "content-disposition: inline; filename=\"a.SvG\"",
            "x-content-type-options: nosniff",
            "content-security-policy: sandbox",
            "cache-control: private, no-store",
            &format!("content-length: {}", expected.len()),
        ] {
            assert!(head.lines().any(|line| line == field), "{head}");
        }
        if content_range.is_empty() {
            assert!(!head.contains("content-range:"));
        } else {
            assert!(head.contains(&format!("content-range: bytes {content_range}/140000")));
        }
    }
}

#[tokio::test]
async fn empty_preview_and_validation_errors() {
    let dir = Temp::new();
    let state = state(&dir).await;
    fs::write(dir.path("文.mp4"), []).unwrap();
    symlink("文.mp4", dir.path("link")).unwrap();
    let uri = format!("/?path={}/%E6%96%87.mp4", dir.0.display());
    for range in [None, Some("bytes=0-"), Some("bytes=-1")] {
        let mut req = request("GET", &uri, Value::Null);
        if let Some(value) = range {
            req.headers_mut()
                .insert(header::RANGE, value.parse().unwrap());
        }
        let resp = Handler::call(api::preview_file, req, state.clone()).await;
        assert_eq!(resp.headers()[header::CONTENT_DISPOSITION], "inline");
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "0");
        if range.is_some() {
            assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes */0");
        } else {
            assert_eq!(resp.status(), StatusCode::OK);
        }
        assert!(to_bytes(resp.into_body(), 0).await.unwrap().is_empty());
    }
    for (path, status, code) in [
        (dir.path(""), StatusCode::BAD_REQUEST, "is_directory"),
        (dir.path("missing"), StatusCode::NOT_FOUND, "file_not_found"),
        (
            dir.path("link"),
            StatusCode::BAD_REQUEST,
            "not_regular_file",
        ),
        ("relative".into(), StatusCode::BAD_REQUEST, "invalid_path"),
        ("/a%00b".into(), StatusCode::BAD_REQUEST, "invalid_path"),
    ] {
        let req = request("GET", &format!("/?path={path}"), Value::Null);
        let resp = Handler::call(api::preview_file, req, state.clone()).await;
        assert_eq!(json_response(resp, status).await["error"]["code"], code);
    }
}

#[test]
fn media_allowlist_and_plain_text_only_for_active_content() {
    let dir = Temp::new();
    for (exts, mime) in [
        ("png", "image/png"),
        ("jpg JPEG", "image/jpeg"),
        ("gif", "image/gif"),
        ("webp", "image/webp"),
        ("bmp", "image/bmp"),
        ("ico", "image/x-icon"),
        ("avif", "image/avif"),
        ("mp4", "video/mp4"),
        ("webm", "video/webm"),
        ("ogv", "video/ogg"),
        ("mov", "video/quicktime"),
        ("mp3", "audio/mpeg"),
        ("ogg", "audio/ogg"),
        ("wav", "audio/wav"),
        ("flac", "audio/flac"),
        ("m4a", "audio/mp4"),
        ("aac", "audio/aac"),
        ("pdf", "application/pdf"),
        (
            "txt md markdown json toml yaml yml log csv tsv xml HTML htm css js mjs ts tsx jsx rs sh bash zsh py go c cc cpp h hpp java sql ini conf env service gitignore lock svg",
            "text/plain; charset=utf-8",
        ),
        ("bin exe wasm", "application/octet-stream"),
    ] {
        for ext in exts.split_whitespace() {
            let path = dir.path(&format!("file.{ext}"));
            fs::write(&path, []).unwrap();
            assert_eq!(
                crate::files::preview(&path, None).unwrap().mime,
                mime,
                "{ext}"
            );
        }
    }
}
