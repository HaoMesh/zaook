use std::rc::Rc;

use nsh_core::{prelude::*, t};

use crate::{
    icons::Icon,
    ui::{
        Tone, button_danger, button_danger_outline, icon_button, inline_alert, kv_row, status_badge,
    },
    ui_layout::text_tooltip,
};

pub(crate) fn busy_label(
    idle: String,
    pending: String,
    busy: impl Fn() -> bool + 'static,
) -> impl Fn() -> SharedString {
    let idle = SharedString::from(idle);
    let pending = SharedString::from(pending);
    move || {
        if busy() {
            pending.clone()
        } else {
            idle.clone()
        }
    }
}

pub(crate) fn danger_confirm_button(
    label: String,
    pending: String,
    busy: impl Fn() -> bool + Copy + 'static,
    submit: impl Fn() + 'static,
) -> impl IntoElement {
    let submit = Rc::new(submit);
    dynamic(move || {
        let submit = submit.clone();
        if busy() {
            button_danger_outline(pending.clone(), || true, move || submit()).into_element()
        } else {
            button_danger(label.clone(), move || {
                if !busy() {
                    submit();
                }
            })
            .into_element()
        }
    })
}

pub(crate) fn labeled_icon_button(
    icon: Icon,
    label: String,
    active: impl Fn() -> bool + Copy + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    icon_button(icon, label.clone(), active, disabled, press)
        .tooltip(text_tooltip(label))
        .disabled(disabled)
}

pub(crate) fn with_text_tooltip(
    content: impl IntoElement,
    value: impl IntoReactive<SharedString> + 'static,
) -> View {
    view()
        .min_w(px(0.0))
        .max_w_full()
        .child(content)
        .tooltip(text_tooltip(value))
}

pub(crate) fn copyable_row(label: String, value: impl Fn() -> String + Copy + 'static) -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            with_text_tooltip(
                kv_row(label.clone(), move || {
                    let raw = value();
                    if raw.is_empty() {
                        t!("common.unknown")
                    } else {
                        raw
                    }
                }),
                value,
            )
            .flex_1(),
        )
        .child(when(
            move || !value().is_empty(),
            move || copy_button(label.clone(), move || value().into()),
        ))
}

pub(crate) fn copy_button(label: String, value: impl Fn() -> SharedString + 'static) -> View {
    let owner = Owner::current();
    let busy = signal(false);
    let result = signal(None::<Result<(), String>>);
    view()
        .min_w(px(0.0))
        .max_w_full()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .child(labeled_icon_button(
            Icon::Copy,
            t!("core5_copy_value", value = label),
            || false,
            move || busy.get(),
            move || {
                let raw = value();
                if raw.is_empty() || busy.get_untracked() {
                    return;
                }
                busy.set(true);
                result.set(None);
                // Start the write during the click to preserve browser user activation.
                let write = write_clipboard(&raw);
                crate::spawn_root(owner, async move {
                    result.set(Some(write.await));
                    busy.set(false);
                });
            },
        ))
        .child(dynamic(move || {
            if busy.get() {
                return Some(status_badge(t!("core5_copying"), || Tone::Info));
            }
            match result.get()? {
                Ok(()) => Some(status_badge(t!("core5_copied"), || Tone::Success)),
                Err(error) => Some(inline_alert(t!("core5_copy_error", error = error), || {
                    Tone::Danger
                })),
            }
        }))
}

#[cfg(not(target_arch = "wasm32"))]
fn write_clipboard(value: &str) -> std::future::Ready<Result<(), String>> {
    let _ = value;
    std::future::ready(Err(t!("core5_clipboard_unavailable")))
}

#[cfg(target_arch = "wasm32")]
fn write_clipboard(value: &str) -> impl Future<Output = Result<(), String>> + use<> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};

    // The file browser helper discards writeText's Promise. Keep it here so a browser
    // permission rejection reaches the feedback next to the copy button.
    let write = (|| -> Result<Promise, JsValue> {
        let window = web_sys::window()
            .ok_or_else(|| JsValue::from_str(&t!("core5_clipboard_unavailable")))?;
        let navigator = Reflect::get(window.as_ref(), &"navigator".into())?;
        let clipboard = Reflect::get(&navigator, &"clipboard".into())?;
        if clipboard.is_undefined() || clipboard.is_null() {
            return Err(JsValue::from_str(&t!("core5_clipboard_unavailable")));
        }
        let method: Function = Reflect::get(&clipboard, &"writeText".into())?.dyn_into()?;
        method
            .call1(&clipboard, &JsValue::from_str(value))?
            .dyn_into()
    })();
    async move {
        let result = match write {
            Ok(promise) => promise.await.map(|_| ()),
            Err(error) => Err(error),
        };
        result.map_err(|error| {
            error
                .as_string()
                .or_else(|| Reflect::get(&error, &"message".into()).ok()?.as_string())
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| t!("core5_clipboard_unavailable"))
        })
    }
}
