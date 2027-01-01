//! Cargo 只启用了 web-sys 的 Window 等基础特性。用同一窗口的类型化
//! wasm-bindgen 绑定访问 Storage、Fetch 和下载链接，不使用脚本注入。
use std::cell::RefCell;
use std::rc::Rc;

use super::actions::UploadHandle;
use futures_channel::oneshot;
use js_sys::{Object, Promise, Reflect};
use serde_json::Value;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, prelude::*};

const KEY: &str = "zaook.files.bookmarks";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = Window)]
    type Browser;
    #[wasm_bindgen(method, getter = localStorage, catch)]
    fn local_storage(this: &Browser) -> Result<Storage, JsValue>;
    #[wasm_bindgen(method, js_name = fetch, catch)]
    fn fetch_url(this: &Browser, url: &str, init: &Object) -> Result<Promise, JsValue>;

    type Storage;
    #[wasm_bindgen(method, js_name = getItem, catch)]
    fn get_item(this: &Storage, key: &str) -> Result<Option<String>, JsValue>;
    #[wasm_bindgen(method, js_name = setItem, catch)]
    fn set_item(this: &Storage, key: &str, value: &str) -> Result<(), JsValue>;

    type Document;
    #[wasm_bindgen(method, getter = body, catch)]
    fn body(this: &Document) -> Result<Option<Node>, JsValue>;

    type Node;
    #[wasm_bindgen(method, js_name = appendChild, catch)]
    fn append_child(this: &Node, child: &Input) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_name = HTMLInputElement)]
    type Input;
    #[wasm_bindgen(method, setter = type)]
    fn set_type(this: &Input, value: &str);
    #[wasm_bindgen(method, setter = multiple)]
    fn set_multiple(this: &Input, value: bool);
    #[wasm_bindgen(method, setter = hidden)]
    fn set_hidden(this: &Input, value: bool);
    #[wasm_bindgen(method, getter = files)]
    fn files(this: &Input) -> Option<FileList>;
    #[wasm_bindgen(method)]
    fn click(this: &Input);
    #[wasm_bindgen(method)]
    fn remove(this: &Input);
    #[wasm_bindgen(method, js_name = addEventListener)]
    fn add_event_listener(this: &Input, event: &str, callback: &JsValue);
    #[wasm_bindgen(method, js_name = removeEventListener)]
    fn remove_event_listener(this: &Input, event: &str, callback: &JsValue);

    type FileList;
    #[wasm_bindgen(method, getter = length)]
    fn length(this: &FileList) -> u32;
    #[wasm_bindgen(method)]
    fn item(this: &FileList, index: u32) -> Option<File>;

    #[wasm_bindgen(js_name = File)]
    type File;
    #[wasm_bindgen(method, getter = name)]
    fn name(this: &File) -> String;
    #[wasm_bindgen(method, getter = size)]
    fn size(this: &File) -> f64;

    type Response;
    #[wasm_bindgen(method, getter)]
    fn status(this: &Response) -> u16;
    #[wasm_bindgen(method)]
    fn blob(this: &Response) -> Promise;
    #[wasm_bindgen(method, js_name = text)]
    fn body_text(this: &Response) -> Promise;

    #[wasm_bindgen(js_name = XMLHttpRequest)]
    type Xhr;
    #[wasm_bindgen(constructor)]
    fn new() -> Xhr;
    #[wasm_bindgen(method, js_name = open, catch)]
    fn open(this: &Xhr, method: &str, url: &str, async_: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(method, js_name = setRequestHeader, catch)]
    fn set_request_header(this: &Xhr, name: &str, value: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, js_name = addEventListener)]
    fn add_event_listener(this: &Xhr, event: &str, callback: &JsValue);
    #[wasm_bindgen(method, js_name = send, catch)]
    fn send(this: &Xhr, body: &JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(method, js_name = abort, catch)]
    fn abort(this: &Xhr) -> Result<(), JsValue>;
    #[wasm_bindgen(method, getter)]
    fn status(this: &Xhr) -> u16;
    #[wasm_bindgen(method, getter = responseText, catch)]
    fn response_text(this: &Xhr) -> Result<String, JsValue>;
    #[wasm_bindgen(method, getter = upload)]
    fn upload(this: &Xhr) -> XhrUpload;

    #[wasm_bindgen(js_name = XMLHttpRequestUpload)]
    type XhrUpload;
    #[wasm_bindgen(method, js_name = addEventListener)]
    fn add_upload_listener(this: &XhrUpload, event: &str, callback: &JsValue);

    #[wasm_bindgen(js_name = ProgressEvent)]
    type ProgressEvent;
    #[wasm_bindgen(method, getter = loaded)]
    fn loaded(this: &ProgressEvent) -> f64;
    #[wasm_bindgen(method, getter = total)]
    fn total(this: &ProgressEvent) -> f64;

    #[wasm_bindgen(js_name = HTMLAnchorElement)]
    type Anchor;
    #[wasm_bindgen(js_namespace = document, js_name = createElement, catch)]
    fn create_element(tag: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, setter = href)]
    fn set_href(this: &Anchor, value: &str);
    #[wasm_bindgen(method, setter = download)]
    fn set_download(this: &Anchor, value: &str);
    #[wasm_bindgen(method, catch)]
    fn click(this: &Anchor) -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = URL, js_name = createObjectURL, catch)]
    fn object_url(blob: &JsValue) -> Result<String, JsValue>;
    #[wasm_bindgen(js_namespace = URL, js_name = revokeObjectURL)]
    fn revoke(url: &str);
}

fn window() -> Option<Browser> {
    web_sys::window().map(JsCast::unchecked_into)
}

fn js_error(error: JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| nsh_core::t!("files_ui.upload_browser_only"))
}

fn document_body() -> Result<Node, String> {
    let document = Reflect::get(&js_sys::global(), &"document".into()).map_err(js_error)?;
    let document: Document = document.unchecked_into();
    document
        .body()
        .map_err(js_error)?
        .ok_or_else(|| nsh_core::t!("files_ui.upload_browser_only"))
}

pub(super) struct PickedFile {
    file: File,
}

impl PickedFile {
    pub(super) fn name(&self) -> String {
        self.file.name()
    }

    pub(super) fn size(&self) -> u64 {
        self.file.size() as u64
    }

    fn as_js(&self) -> &JsValue {
        AsRef::<JsValue>::as_ref(&self.file)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TargetState {
    pub(super) size: u64,
    pub(super) mtime_ms: i64,
}

#[derive(Debug, Clone)]
pub(super) struct UploadError {
    pub(super) cancelled: bool,
    pub(super) message: String,
}

impl UploadError {
    fn cancelled() -> Self {
        Self {
            cancelled: true,
            message: "已取消上传".into(),
        }
    }

    fn failed(message: String) -> Self {
        Self {
            cancelled: false,
            message,
        }
    }
}

pub(super) async fn pick_files() -> Result<Vec<PickedFile>, String> {
    let input: Input = create_element("input").map_err(js_error)?.unchecked_into();
    input.set_type("file");
    input.set_multiple(true);
    input.set_hidden(true);

    let body = document_body()?;
    body.append_child(&input).map_err(js_error)?;

    let (tx, rx) = oneshot::channel::<Vec<PickedFile>>();
    let tx = Rc::new(RefCell::new(Some(tx)));

    let change_tx = Rc::clone(&tx);
    let input_value: JsValue = AsRef::<JsValue>::as_ref(&input).clone();
    let on_change = Closure::<dyn FnMut(JsValue)>::new(move |_event| {
        let input_ref: Input = input_value.clone().unchecked_into();
        let picked = input_ref
            .files()
            .map(|files| {
                let mut picked = Vec::with_capacity(files.length() as usize);
                for index in 0..files.length() {
                    if let Some(file) = files.item(index) {
                        picked.push(PickedFile { file });
                    }
                }
                picked
            })
            .unwrap_or_default();
        if let Some(tx) = change_tx.borrow_mut().take() {
            let _ = tx.send(picked);
        }
    });

    let cancel_tx = Rc::clone(&tx);
    let on_cancel = Closure::<dyn FnMut(JsValue)>::new(move |_event| {
        if let Some(tx) = cancel_tx.borrow_mut().take() {
            let _ = tx.send(Vec::new());
        }
    });

    input.add_event_listener("change", on_change.as_ref());
    input.add_event_listener("cancel", on_cancel.as_ref());
    input.click();

    let result = rx
        .await
        .map_err(|_| nsh_core::t!("files_ui.upload_browser_only"));
    input.remove_event_listener("change", on_change.as_ref());
    input.remove_event_listener("cancel", on_cancel.as_ref());
    input.remove();
    drop(on_change);
    drop(on_cancel);
    result
}

// 复用现有 /files/stat 检查同名目标；确认前后都核对快照，避免误覆盖。
pub(super) async fn stat_target(dest_path: &str) -> Result<Option<TargetState>, String> {
    let win = window().ok_or_else(|| nsh_core::t!("files_ui.upload_browser_only"))?;
    let headers = Object::new();
    let init = Object::new();
    if let Some(token) = crate::session_token() {
        Reflect::set(
            &headers,
            &"Authorization".into(),
            &format!("Bearer {token}").into(),
        )
        .map_err(js_error)?;
    }
    Reflect::set(&init, &"headers".into(), &headers).map_err(js_error)?;
    let url = format!(
        "{}/api/v1/files/stat?path={}",
        crate::api_base(),
        super::encode(dest_path)
    );
    let response: Response = win
        .fetch_url(&url, &init)
        .map_err(js_error)?
        .await
        .map_err(js_error)?
        .unchecked_into();
    let status = response.status();
    if status == 404 {
        return Ok(None);
    }
    if status == 401 {
        crate::handle_unauthorized();
    }
    let raw = response
        .body_text()
        .await
        .map_err(js_error)?
        .as_string()
        .unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(crate::decode_api_error(status, &raw));
    }
    let data: Value = serde_json::from_str(&raw).map_err(|_| "无法读取目标文件信息".to_string())?;
    Ok(Some(TargetState {
        size: data["data"]["size"].as_u64().unwrap_or(0),
        mtime_ms: data["data"]["mtime_ms"].as_i64().unwrap_or(0),
    }))
}

// XHR streams the File directly (no full-file arrayBuffer allocation) and
// reports real upload progress / abort, which fetch cannot provide.
pub(super) fn start_upload_bytes(
    dest_path: &str,
    file: &PickedFile,
    confirm_overwrite: bool,
    on_progress: impl Fn(u64, u64) + 'static,
) -> Result<(UploadHandle, oneshot::Receiver<Result<(), UploadError>>), UploadError> {
    let limit = 1024 * 1024 * 1024;
    if file.size() > limit {
        return Err(UploadError::failed(nsh_core::t!(
            "files_ui.upload_too_large"
        )));
    }

    let xhr = Xhr::new();
    let url = format!(
        "{}/api/v1/files/upload?path={}&confirm={}",
        crate::api_base(),
        super::encode(dest_path),
        if confirm_overwrite { "true" } else { "false" }
    );
    xhr.open("PUT", &url, true)
        .map_err(|e| UploadError::failed(js_error(e)))?;
    if let Some(token) = crate::session_token() {
        xhr.set_request_header("Authorization", &format!("Bearer {token}"))
            .map_err(|e| UploadError::failed(js_error(e)))?;
    }
    if let Some(csrf) = crate::session_csrf() {
        xhr.set_request_header("X-CSRF-Token", &csrf)
            .map_err(|e| UploadError::failed(js_error(e)))?;
    }
    xhr.set_request_header("Content-Type", "application/octet-stream")
        .map_err(|e| UploadError::failed(js_error(e)))?;

    let (tx, rx) = oneshot::channel::<Result<(), UploadError>>();
    let tx = Rc::new(RefCell::new(Some(tx)));
    type JsClosure = Closure<dyn FnMut(JsValue)>;
    let closures: Rc<RefCell<Vec<JsClosure>>> = Rc::new(RefCell::new(Vec::new()));
    let progress_cb = Rc::new(on_progress);
    let xhr_js: JsValue = AsRef::<JsValue>::as_ref(&xhr).clone();
    let total = file.size();

    let finish = {
        let tx = Rc::clone(&tx);
        Rc::new(move |result: Result<(), UploadError>| {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(result);
            }
        })
    };
    let add = |event: &str, closure: Closure<dyn FnMut(JsValue)>| {
        xhr.add_event_listener(event, closure.as_ref());
        closures.borrow_mut().push(closure);
    };

    let on_bytes = Closure::<dyn FnMut(JsValue)>::new({
        let progress_cb = Rc::clone(&progress_cb);
        move |event: JsValue| {
            let event: ProgressEvent = event.unchecked_into();
            let loaded = event.loaded() as u64;
            let reported = event.total() as u64;
            (progress_cb)(loaded, if reported > 0 { reported } else { total });
        }
    });
    xhr.upload()
        .add_upload_listener("progress", on_bytes.as_ref());
    closures.borrow_mut().push(on_bytes);

    let done = Rc::clone(&finish);
    let current = xhr_js.clone();
    add(
        "load",
        Closure::<dyn FnMut(JsValue)>::new(move |_| {
            let xhr: Xhr = current.clone().unchecked_into();
            let status = xhr.status();
            let result = if (200..300).contains(&status) {
                Ok(())
            } else {
                if status == 401 {
                    crate::handle_unauthorized();
                }
                let raw = xhr.response_text().unwrap_or_default();
                let message = if status == 413 {
                    nsh_core::t!("files_ui.upload_too_large")
                } else {
                    crate::decode_api_error(status, &raw)
                };
                Err(UploadError::failed(message))
            };
            done(result);
        }),
    );

    let done = Rc::clone(&finish);
    add(
        "abort",
        Closure::<dyn FnMut(JsValue)>::new(move |_| done(Err(UploadError::cancelled()))),
    );
    let done = Rc::clone(&finish);
    for event in ["error", "timeout"] {
        let done = Rc::clone(&done);
        add(
            event,
            Closure::<dyn FnMut(JsValue)>::new(move |_| {
                done(Err(UploadError::failed("网络中断，原文件未改动".into())))
            }),
        );
    }

    let cancel_xhr = xhr_js.clone();
    let handle = UploadHandle::new(
        move || {
            let xhr: Xhr = cancel_xhr.clone().unchecked_into();
            let _ = xhr.abort();
        },
        closures,
    );
    xhr.send(file.as_js())
        .map_err(|e| UploadError::failed(js_error(e)))?;
    Ok((handle, rx))
}

pub(super) fn bookmarks() -> Option<Vec<String>> {
    let raw = window()?.local_storage().ok()?.get_item(KEY).ok()??;
    let paths: Vec<String> = serde_json::from_str(&raw).ok()?;
    let mut seen = std::collections::HashSet::new();
    Some(
        paths
            .into_iter()
            .filter(|p| p.starts_with('/') && seen.insert(p.clone()))
            .collect(),
    )
}

pub(super) fn store_bookmarks(paths: &[String]) {
    if let Some(store) = window().and_then(|w| w.local_storage().ok())
        && let Ok(data) = serde_json::to_string(paths)
    {
        let _ = store.set_item(KEY, &data);
    }
}

async fn fetch_file(path: &str, body: Option<String>, name: &str) -> Result<(), JsValue> {
    let win = window().ok_or(JsValue::NULL)?;
    let headers = Object::new();
    let init = Object::new();
    if let Some(token) = crate::session_token() {
        Reflect::set(
            &headers,
            &"Authorization".into(),
            &format!("Bearer {token}").into(),
        )?;
    }
    if let Some(body) = body {
        if let Some(csrf) = crate::session_csrf() {
            Reflect::set(&headers, &"X-CSRF-Token".into(), &csrf.into())?;
        }
        Reflect::set(&headers, &"Content-Type".into(), &"application/json".into())?;
        Reflect::set(&init, &"method".into(), &"POST".into())?;
        Reflect::set(&init, &"body".into(), &body.into())?;
    }
    Reflect::set(&init, &"headers".into(), &headers)?;
    let url = format!("{}/api/v1/files/{path}", crate::api_base());
    let response: Response = win.fetch_url(&url, &init)?.await?.unchecked_into();
    let status = response.status();
    if !(200..300).contains(&status) {
        if status == 401 {
            crate::handle_unauthorized();
        }
        let raw = response.body_text().await?.as_string().unwrap_or_default();
        return Err(crate::decode_api_error(status, &raw).into());
    }
    let blob = response.blob().await?;
    let anchor: Anchor = create_element("a")?.unchecked_into();
    let url = object_url(&blob)?;
    anchor.set_href(&url);
    anchor.set_download(name);
    let clicked = anchor.click();
    nsh_core::prelude::set_timeout(std::time::Duration::from_secs(1), move || revoke(&url));
    clicked
}

pub(super) async fn download(path: &str, body: Option<String>, name: &str) -> Result<(), String> {
    fetch_file(path, body, name).await.map_err(|e| {
        e.as_string()
            .unwrap_or_else(|| nsh_core::t!("files_ui.download_failed"))
    })
}

pub(super) fn clipboard_error(error: JsValue) -> String {
    error
        .as_string()
        .or_else(|| Reflect::get(&error, &"message".into()).ok()?.as_string())
        .unwrap_or_else(|| nsh_core::t!("system5_copy_unavailable"))
}

pub(super) fn copy_text(text: &str) -> Result<Promise, String> {
    let navigator =
        Reflect::get(&js_sys::global(), &"navigator".into()).map_err(clipboard_error)?;
    let clipboard = Reflect::get(&navigator, &"clipboard".into()).map_err(clipboard_error)?;
    let write = Reflect::get(&clipboard, &"writeText".into()).map_err(clipboard_error)?;
    let function: js_sys::Function = write.dyn_into().map_err(clipboard_error)?;
    function
        .call1(&clipboard, &JsValue::from_str(text))
        .map_err(clipboard_error)?
        .dyn_into()
        .map_err(clipboard_error)
}

const LAYOUT_KEY: &str = "zaook.files.layout";

pub(super) fn layout() -> Option<super::LayoutPrefs> {
    let raw = window()?
        .local_storage()
        .ok()?
        .get_item(LAYOUT_KEY)
        .ok()??;
    serde_json::from_str(&raw).ok()
}

pub(super) fn store_layout(prefs: &super::LayoutPrefs) {
    if let Some(store) = window().and_then(|w| w.local_storage().ok())
        && let Ok(data) = serde_json::to_string(prefs)
    {
        let _ = store.set_item(LAYOUT_KEY, &data);
    }
}

const FOLDERS_KEY: &str = "zaook.files.folders";

pub(super) fn folders() -> Option<std::collections::HashMap<String, super::FolderPrefs>> {
    let raw = window()?
        .local_storage()
        .ok()?
        .get_item(FOLDERS_KEY)
        .ok()??;
    serde_json::from_str(&raw).ok()
}

pub(super) fn store_folders(prefs: &std::collections::HashMap<String, super::FolderPrefs>) {
    if let Some(store) = window().and_then(|w| w.local_storage().ok())
        && let Ok(data) = serde_json::to_string(prefs)
    {
        let _ = store.set_item(FOLDERS_KEY, &data);
    }
}
