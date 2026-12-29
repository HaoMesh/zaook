#[cfg(not(target_arch = "wasm32"))]
use super::TerminalPrefs;
use super::commands::Snippet;

#[cfg(target_arch = "wasm32")]
pub(super) use web::{
    copy, download, find_history, keywords, prefs, snippets, store, store_find_history,
    store_keywords, store_prefs,
};

#[cfg(target_arch = "wasm32")]
mod web {
    use super::Snippet;
    use crate::terminal_ui::TerminalPrefs;
    use wasm_bindgen::{JsCast, prelude::*};

    const KEY: &str = "zaook.terminal.snippets";

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = Window)]
        type Browser;
        #[wasm_bindgen(method, getter = localStorage, catch)]
        fn local_storage(this: &Browser) -> Result<Storage, JsValue>;
        type Storage;
        #[wasm_bindgen(method, js_name = getItem, catch)]
        fn get_item(this: &Storage, key: &str) -> Result<Option<String>, JsValue>;
        #[wasm_bindgen(method, js_name = setItem, catch)]
        fn set_item(this: &Storage, key: &str, value: &str) -> Result<(), JsValue>;

        type Blob;
        #[wasm_bindgen(constructor, catch)]
        fn new(parts: &js_sys::Array) -> Result<Blob, JsValue>;
        #[wasm_bindgen(js_name = HTMLAnchorElement)]
        type Anchor;
        #[wasm_bindgen(js_namespace = document, js_name = createElement, catch)]
        fn create_element(tag: &str) -> Result<Anchor, JsValue>;
        #[wasm_bindgen(method, setter = href)]
        fn set_href(this: &Anchor, value: &str);
        #[wasm_bindgen(method, setter = download)]
        fn set_download(this: &Anchor, value: &str);
        #[wasm_bindgen(method, catch)]
        fn click(this: &Anchor) -> Result<(), JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = createObjectURL, catch)]
        fn object_url(blob: &Blob) -> Result<String, JsValue>;
        #[wasm_bindgen(js_namespace = URL, js_name = revokeObjectURL)]
        fn revoke(url: &str);
    }

    fn storage() -> Option<Storage> {
        web_sys::window()?
            .unchecked_into::<Browser>()
            .local_storage()
            .ok()
    }

    pub(in crate::terminal_ui) fn snippets() -> Vec<Snippet> {
        storage()
            .and_then(|s| s.get_item(KEY).ok().flatten())
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub(in crate::terminal_ui) fn store(items: &[Snippet]) -> bool {
        if let (Some(s), Ok(raw)) = (storage(), serde_json::to_string(items)) {
            return s.set_item(KEY, &raw).is_ok();
        }
        false
    }

    const FIND_KEY: &str = "zaook.terminal.find_history";
    const KEYWORDS_KEY: &str = "zaook.terminal.keywords";

    pub(in crate::terminal_ui) fn find_history() -> Vec<String> {
        storage()
            .and_then(|s| s.get_item(FIND_KEY).ok().flatten())
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .map(|mut list| {
                list.truncate(crate::terminal_ui::text::FIND_HISTORY_LIMIT);
                list
            })
            .unwrap_or_default()
    }

    pub(in crate::terminal_ui) fn store_find_history(list: &[String]) -> bool {
        if let (Some(s), Ok(raw)) = (storage(), serde_json::to_string(list)) {
            return s.set_item(FIND_KEY, &raw).is_ok();
        }
        false
    }

    pub(in crate::terminal_ui) fn keywords() -> Vec<String> {
        storage()
            .and_then(|s| s.get_item(KEYWORDS_KEY).ok().flatten())
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .map(|mut list| {
                list.truncate(crate::terminal_ui::text::MAX_CUSTOM_KEYWORDS);
                list
            })
            .unwrap_or_default()
    }

    pub(in crate::terminal_ui) fn store_keywords(list: &[String]) -> bool {
        if let (Some(s), Ok(raw)) = (storage(), serde_json::to_string(list)) {
            return s.set_item(KEYWORDS_KEY, &raw).is_ok();
        }
        false
    }

    pub(in crate::terminal_ui) fn copy(text: &str) -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let Ok(navigator) = js_sys::Reflect::get(&window, &"navigator".into()) else {
            return false;
        };
        let Ok(clipboard) = js_sys::Reflect::get(&navigator, &"clipboard".into()) else {
            return false;
        };
        let Ok(write) = js_sys::Reflect::get(&clipboard, &"writeText".into()) else {
            return false;
        };
        let Ok(function) = write.dyn_into::<js_sys::Function>() else {
            return false;
        };
        function.call1(&clipboard, &JsValue::from_str(text)).is_ok()
    }

    pub(in crate::terminal_ui) fn prefs() -> Option<TerminalPrefs> {
        storage()
            .and_then(|s| s.get_item(crate::terminal_ui::PREFS_KEY).ok().flatten())
            .and_then(|raw| crate::terminal_ui::parse_prefs(&raw))
    }

    pub(in crate::terminal_ui) fn store_prefs(prefs: &TerminalPrefs) -> bool {
        if let (Some(s), Ok(raw)) = (storage(), serde_json::to_string(prefs)) {
            return s.set_item(crate::terminal_ui::PREFS_KEY, &raw).is_ok();
        }
        false
    }

    pub(in crate::terminal_ui) fn download(name: &str, text: &str) -> Result<(), String> {
        let save = || -> Result<(), JsValue> {
            let parts = js_sys::Array::of1(&JsValue::from_str(text));
            let link = create_element("a")?;
            let url = object_url(&Blob::new(&parts)?)?;
            link.set_href(&url);
            link.set_download(name);
            let result = link.click();
            nsh_core::prelude::set_timeout(std::time::Duration::from_secs(1), move || revoke(&url));
            result
        };
        save().map_err(|_| nsh_core::t!("terminal_ui.download_failed"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn find_history() -> Vec<String> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn store_find_history(_: &[String]) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn keywords() -> Vec<String> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn store_keywords(_: &[String]) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn copy(_: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn prefs() -> Option<TerminalPrefs> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn store_prefs(_: &TerminalPrefs) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn snippets() -> Vec<Snippet> {
    Vec::new()
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn store(_: &[Snippet]) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn download(_: &str, _: &str) -> Result<(), String> {
    Err(nsh_core::t!("terminal_ui.browser_only"))
}
