//! 多 Agent 协作工作台页面。

use nsh_core::prelude::*;

pub fn agents_page() -> impl IntoElement {
    view().flex_col().gap(px(12.0)).child(text("多 Agent 协作"))
}
