//! 浏览器文件选择器：读取本地文件字节供写信附件上传（仅 wasm32）。

#[cfg(target_arch = "wasm32")]
use std::{cell::RefCell, rc::Rc};

#[cfg(target_arch = "wasm32")]
use futures_channel::oneshot;
#[cfg(target_arch = "wasm32")]
use js_sys::{Promise, Reflect};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::{JsCast, closure::Closure, prelude::*};

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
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
    #[wasm_bindgen(method, getter = type)]
    fn mime(this: &File) -> String;
    #[wasm_bindgen(method, js_name = arrayBuffer)]
    fn array_buffer(this: &File) -> Promise;

    type Document;
    #[wasm_bindgen(method, getter = body, catch)]
    fn body(this: &Document) -> Result<Option<Node>, JsValue>;

    type Node;
    #[wasm_bindgen(method, js_name = appendChild, catch)]
    fn append_child(this: &Node, child: &Input) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = document, js_name = createElement, catch)]
    fn create_element(tag: &str) -> Result<JsValue, JsValue>;
}

#[derive(Clone, Debug)]
pub struct PickedAttachment {
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[cfg(target_arch = "wasm32")]
fn document_body() -> Result<Node, String> {
    let doc = Reflect::get(&js_sys::global(), &"document".into())
        .map_err(|_| nsh_core::t!("platform6_attachment_document_body"))?;
    let doc: Document = doc.unchecked_into();
    doc.body()
        .map_err(|_| nsh_core::t!("platform6_attachment_document_body"))?
        .ok_or_else(|| nsh_core::t!("platform6_attachment_document_body"))
}

#[cfg(target_arch = "wasm32")]
async fn read_file(file: File) -> Result<PickedAttachment, String> {
    let buffer: JsValue = file
        .array_buffer()
        .await
        .map_err(|_| nsh_core::t!("platform6_attachment_read_file"))?;
    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
    Ok(PickedAttachment {
        filename: file.name(),
        mime: file.mime(),
        bytes,
    })
}

/// 打开浏览器文件选择框并读取所选文件（最多 10 个，单个 ≤ 20 MiB）。
pub async fn pick_attachments() -> Result<Vec<PickedAttachment>, String> {
    #[cfg(target_arch = "wasm32")]
    {
        const MAX_BYTES: usize = 20 * 1024 * 1024;
        let input: Input = create_element("input")
            .map_err(|_| nsh_core::t!("platform6_attachment_pick_attachments"))?
            .unchecked_into();
        input.set_type("file");
        input.set_multiple(true);
        input.set_hidden(true);
        document_body()?
            .append_child(&input)
            .map_err(|_| nsh_core::t!("platform6_attachment_pick_attachments_2"))?;

        let (tx, rx) = oneshot::channel::<Vec<File>>();
        let tx = Rc::new(RefCell::new(Some(tx)));
        let change_tx = Rc::clone(&tx);
        let input_value: JsValue = AsRef::<JsValue>::as_ref(&input).clone();
        let on_change = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            let el: Input = input_value.clone().unchecked_into();
            let files = el
                .files()
                .map(|list| {
                    (0..list.length())
                        .filter_map(|i| list.item(i))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if let Some(tx) = change_tx.borrow_mut().take() {
                let _ = tx.send(files);
            }
        });
        let cancel_tx = Rc::clone(&tx);
        let on_cancel = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            if let Some(tx) = cancel_tx.borrow_mut().take() {
                let _ = tx.send(Vec::new());
            }
        });
        input.add_event_listener("change", on_change.as_ref());
        input.add_event_listener("cancel", on_cancel.as_ref());
        input.click();
        let files = rx
            .await
            .map_err(|_| nsh_core::t!("platform6_attachment_pick_attachments_3"))?;
        input.remove_event_listener("change", on_change.as_ref());
        input.remove();
        if files.len() > 10 {
            return Err(nsh_core::t!("platform6_attachment_pick_attachments_4"));
        }
        let mut out = Vec::with_capacity(files.len());
        for file in files {
            if file.size() as usize > MAX_BYTES {
                return Err(nsh_core::t!(
                    "platform6_attachment_pick_attachments_5",
                    value = file.name()
                ));
            }
            out.push(read_file(file).await?);
        }
        Ok(out)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Err(nsh_core::t!("platform6_attachment_pick_attachments_6"))
    }
}

/// 将字节编码为标准 base64（无额外依赖）。
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_standard_encoding() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"%PDF-1.4\n"), "JVBERi0xLjQK");
    }
}
