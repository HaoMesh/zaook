//! Personal channels; only the final approval button can send a notification.
use std::rc::Rc;

use nsh_base::{SelectItem, theme};
use nsh_core::{prelude::*, t};
use serde::Deserialize;
use serde_json::json;

use crate::{
    api_delete_ok_authed, api_get_authed, api_post_authed, api_post_ok_authed, api_put_authed,
    hub_ui::{
        clip, copyable_value, danger_confirmation, muted_text, paragraph, pre_text, stamp,
        working_label,
    },
    icons::Icon,
    ui::{
        ModalFrame, Tone, button_danger_outline, button_primary_state, button_secondary_state,
        choice_field, field_group, icon_button, inline_alert, modal_frame, password_field,
        status_badge, text_field,
    },
    ui_layout::{
        PAGE_GAP, SECTION_GAP, action_group, empty_state, error_state, loading_state, page_shell,
        table_panel, table_row, td_muted, text_tooltip, toolbar,
    },
};

const API: &str = "/api/v1/connections/channels";
const PROVIDERS: [(&str, &str); 5] = [
    ("telegram", "Telegram"),
    ("feishu", "飞书"),
    ("slack", "Slack"),
    ("github", "GitHub"),
    ("mcp", "MCP 离线清单"),
];

#[derive(Deserialize, PartialEq)]
struct Data {
    items: Vec<Channel>,
    can_manage: bool,
    can_read_events: bool,
}

#[derive(Deserialize, PartialEq)]
struct Channel {
    id: i64,
    kind: String,
    name: String,
    updated_at: i64,
}

impl Channel {
    fn label(&self) -> String {
        let provider = PROVIDERS
            .iter()
            .find(|(k, _)| *k == self.kind)
            .map_or("未知", |(_, v)| *v);
        format!("{} · {provider} · #{}", self.name, self.id)
    }
}

#[derive(Deserialize, PartialEq)]
struct Events {
    items: Vec<Event>,
}
#[derive(Deserialize, PartialEq)]
struct Event {
    id: i64,
    title: String,
    created_at: i64,
}

#[derive(Deserialize, PartialEq)]
struct Preview {
    ticket: String,
    expires_at: i64,
    event_id: i64,
    target: String,
    name: String,
    text: String,
}

#[derive(Deserialize, PartialEq)]
struct Summary {
    login: String,
    public_repos: u64,
    followers: u64,
    repos: Vec<Repo>,
}
#[derive(Deserialize, PartialEq)]
struct Repo {
    full_name: String,
    private: bool,
    stargazers_count: u64,
    forks_count: u64,
    archived: bool,
}
#[derive(Deserialize, PartialEq)]
struct Catalog {
    tools: Vec<Tool>,
    partial: bool,
}
#[derive(Deserialize, PartialEq)]
struct Tool {
    name: String,
    description: String,
    parameters: Vec<String>,
}

#[derive(Clone, PartialEq)]
enum Dialog {
    Edit(Option<i64>),
    Delete(i64),
    Choose(i64, Rc<Events>),
    Approve(i64, Rc<Preview>),
    Github(i64, Rc<Summary>),
    Mcp(i64, Rc<Catalog>),
}

#[derive(Clone, Copy)]
struct State {
    owner: Owner,
    data: Signal<Option<Rc<Data>>>,
    dialog: Signal<Option<Dialog>>,
    busy: Signal<bool>,
    error: Signal<String>,
    notice: Signal<String>,
}

impl State {
    fn start(self) -> bool {
        if self.busy.get_untracked() {
            return false;
        }
        self.busy.set(true);
        self.error.set(String::new());
        self.notice.set(String::new());
        true
    }

    fn open(self, dialog: Option<Dialog>) {
        if !self.busy.get_untracked() {
            self.error.set(String::new());
            self.notice.set(String::new());
            self.dialog.set(dialog);
        }
    }

    fn refresh(self) {
        if !self.start() {
            return;
        }
        crate::spawn_root(self.owner, async move {
            match api_get_authed::<Data>(API).await {
                Ok(data) => self.data.set(Some(Rc::new(data))),
                Err(e) => {
                    self.error.set(e);
                    self.data.set(None);
                }
            }
            self.busy.set(false);
        });
    }

    fn changed(self, result: Result<(), String>, notice: String) {
        self.busy.set(false);
        match result {
            Ok(()) => {
                self.open(None);
                self.refresh();
                self.notice.set(notice);
            }
            Err(e) => self.error.set(e),
        }
    }

    fn show(self, task: impl Future<Output = Result<Dialog, String>> + 'static) {
        if !self.start() {
            return;
        }
        crate::spawn_root(self.owner, async move {
            let result = task.await;
            self.busy.set(false);
            match result {
                Ok(dialog) => self.open(Some(dialog)),
                Err(e) => self.error.set(e),
            }
        });
    }

    fn remove(self, id: i64) {
        if !self.start() {
            return;
        }
        crate::spawn_root(self.owner, async move {
            self.changed(
                api_delete_ok_authed(&format!("{API}/{id}")).await,
                t!("platform5_channel_deleted"),
            );
        });
    }

    fn send(self, id: i64, preview: &Preview) {
        if !self.start() {
            return;
        }
        let body = json!({"ticket":preview.ticket,"event_id":preview.event_id,"approved":true});
        crate::spawn_root(self.owner, async move {
            let result = api_post_ok_authed(&format!("{API}/{id}/send"), &body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.open(None);
                    self.notice
                        .set("通知已获平台确认。再次发送须重新选择并批准。".into());
                }
                Err(e) => self.error.set(e),
            }
        });
    }
}

fn stack() -> View {
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
}

fn provider_label(kind: &str) -> &'static str {
    PROVIDERS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("未知", |(_, label)| *label)
}

fn provider_tone(kind: &str) -> Tone {
    if matches!(kind, "telegram" | "feishu" | "slack" | "github") {
        Tone::Info
    } else {
        Tone::Muted
    }
}

fn summary_badges(state: State) -> AnyElement {
    dynamic(move || {
        let Some(data) = state.data.get() else {
            return view().child(td_muted("个人渠道与只读目录"));
        };
        let total = data.items.len();
        let notify = data
            .items
            .iter()
            .filter(|item| matches!(item.kind.as_str(), "telegram" | "feishu" | "slack"))
            .count();
        let readonly = total.saturating_sub(notify);
        let mut row = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(status_badge(format!("渠道 {total}"), || Tone::Info));
        if notify > 0 {
            row = row.child(status_badge(format!("通知渠道 {notify}"), || {
                Tone::Info
            }));
        }
        if readonly > 0 {
            row = row.child(status_badge(format!("只读目录 {readonly}"), || {
                Tone::Info
            }));
        }
        if !data.can_manage {
            row = row.child(status_badge("只读权限", || Tone::Info));
        }
        row
    })
}

pub(crate) fn page(wide: Memo<bool>) -> impl IntoElement {
    let state = State {
        owner: Owner::current(),
        data: signal(None),
        dialog: signal(None),
        busy: signal(false),
        error: signal(String::new()),
        notice: signal(String::new()),
    };
    state.refresh();
    let actions = action_group()
        .child(
            icon_button(
                Icon::Refresh,
                "刷新本地列表".into(),
                || false,
                move || state.busy.get(),
                move || state.refresh(),
            )
            .disabled(move || state.busy.get())
            .tooltip(text_tooltip("刷新本地列表")),
        )
        .child(button_primary_state(
            "添加渠道",
            move || {
                state.busy.get()
                    || !state
                        .data
                        .with(|data| data.as_ref().is_some_and(|d| d.can_manage))
            },
            move || state.open(Some(Dialog::Edit(None))),
        ));
    let content = stack().gap(px(PAGE_GAP))
        .child(toolbar(summary_badges(state), actions))
        .child(muted_text("消息渠道仅发送逐次批准的事件摘要。可按需读取 GitHub 摘要和只读 MCP 目录，或导入离线清单。保存和刷新列表均不联网。"))
        .child(when(move || state.dialog.get().is_none() && !state.error.with(String::is_empty),move || error_state(move || state.error.get())))
        .child(when(move || !state.notice.with(String::is_empty),move || inline_alert(move || state.notice.get(),||Tone::Success)))
        .child(when(move || state.busy.get() && state.dialog.get().is_none(),|| loading_state("正在读取个人渠道…")))
        .child(dynamic(move || {
            let data = state.data.get()?;
            let wide = wide.get();
            let panel = if data.items.is_empty() {
                let action = data.can_manage.then(|| {
                    button_primary_state(
                        "添加渠道",
                        move || state.busy.get(),
                        move || state.open(Some(Dialog::Edit(None))),
                    )
                    .into_element()
                });
                table_panel().child(empty_state(
                    "暂无个人渠道",
                    Some(if data.can_manage {
                        "可添加通知机器人、GitHub 账号或导入 MCP 工具清单。".into()
                    } else {
                        "当前账号只有查看权限，请联系管理员开启渠道管理权限。".into()
                    }),
                    action,
                ))
            } else {
                table_panel().children(data.items.iter().map(|item| row(state,&data,item,wide)))
            };
            Some(panel.into_element())
        }));
    view()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .overflow_hidden()
        .child(page_shell(content))
        .child(dynamic(move || {
            let dialog = state.dialog.get()?;
            let data = state.data.get_untracked()?;
            let find = |id| data.items.iter().find(|c| c.id == id);
            Some(match dialog {
                Dialog::Edit(id) => editor(state, id.and_then(find)),
                Dialog::Delete(id) => {
                    let channel = find(id)?;
                    let provider = provider_label(&channel.kind);
                    let tone = provider_tone(&channel.kind);
                    frame(
                        state,
                        "删除渠道",
                        Some("删除后不可恢复，请核对渠道名称与类型。".into()),
                        stack()
                            .child(
                                view()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(paragraph(channel.label()))
                                    .child(status_badge(provider, move || tone)),
                            )
                            .child(inline_alert(
                                "删除本地配置与凭据，未使用的预览也会失效。不会撤销远端授权。",
                                || Tone::Danger,
                            )),
                        Some(
                            danger_confirmation(
                                "确认删除",
                                move || state.busy.get(),
                                move || state.remove(id),
                            )
                            .into_element(),
                        ),
                    )
                }
                Dialog::Choose(id, events) => choose(state, find(id)?, &events),
                Dialog::Approve(id, preview) => approve(state, id, preview),
                Dialog::Github(id, summary) => frame(
                    state,
                    "GitHub · 只读摘要",
                    Some("只读摘要 · 不读取仓库内容，也不会执行工具。".into()),
                    github(find(id)?, &summary),
                    None,
                ),
                Dialog::Mcp(id, catalog) => frame(
                    state,
                    "MCP · 只读工具清单",
                    Some("只读工具清单 · 仅展示元数据，不会连接服务或执行工具。".into()),
                    tools(find(id)?, &catalog),
                    None,
                ),
            })
        }))
}

fn row(state: State, data: &Data, item: &Channel, wide: bool) -> View {
    let can_manage = data.can_manage;
    let id = item.id;
    let busy = move || state.busy.get();
    let provider = provider_label(&item.kind);
    let provider_tone_value = provider_tone(&item.kind);
    let identity = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(4.0))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(item.name.clone())
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground)
                        .tooltip(text(item.name.clone())),
                )
                .child(status_badge(provider, move || provider_tone_value))
                .child(copyable_value(id.to_string(), &t!("platform5_id"))),
        )
        .child(td_muted(format!("配置于 {}", stamp(item.updated_at))));
    let fallback_label = if data.can_manage {
        "无事件读取权限"
    } else {
        "只读"
    };
    let fallback_tone = if data.can_manage {
        Tone::Warning
    } else {
        Tone::Info
    };
    let mut actions = match item.kind.as_str() {
        "github" => {
            // GitHub MCP discovery is a POST, so rbac_guard requires
            // connections.manage in addition to the handler's connections.read.
            let mut buttons = action_group().child(button_secondary_state(
                "读取 GitHub 摘要",
                busy,
                move || {
                    state.show(async move {
                        let summary = api_get_authed(&format!("{API}/{id}/github")).await?;
                        Ok(Dialog::Github(id, Rc::new(summary)))
                    })
                },
            ));
            if can_manage {
                buttons = buttons.child(button_secondary_state(
                    "读取 GitHub MCP 目录",
                    busy,
                    move || {
                        state.show(async move {
                            let catalog =
                                api_post_authed(&format!("{API}/{id}/github-tools"), &json!({}))
                                    .await?;
                            Ok(Dialog::Mcp(id, Rc::new(catalog)))
                        })
                    },
                ));
            }
            buttons
        }
        "mcp" => action_group().child(button_secondary_state(
            "查看工具描述",
            busy,
            move || {
                state.show(async move {
                    let catalog = api_get_authed(&format!("{API}/{id}/tools")).await?;
                    Ok(Dialog::Mcp(id, Rc::new(catalog)))
                })
            },
        )),
        _ if data.can_manage && data.can_read_events => action_group().child(
            button_secondary_state("选择站内事件", busy, move || {
                state.show(async move {
                    let events = api_get_authed("/api/v1/events?limit=200").await?;
                    Ok(Dialog::Choose(id, Rc::new(events)))
                })
            }),
        ),
        _ => action_group().child(status_badge(fallback_label, move || fallback_tone)),
    };
    if data.can_manage {
        actions = actions
            .child(button_secondary_state("重新配置", busy, move || {
                state.open(Some(Dialog::Edit(Some(id))))
            }))
            .child(button_danger_outline("删除", busy, move || {
                state.open(Some(Dialog::Delete(id)))
            }));
    }
    if wide {
        table_row().child(identity).child(actions)
    } else {
        table_row().child(stack().child(identity).child(actions))
    }
}

fn frame(
    state: State,
    title: &'static str,
    subtitle: Option<String>,
    body: View,
    action: Option<AnyElement>,
) -> AnyElement {
    let body = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(when(
            move || !state.error.with(String::is_empty),
            move || error_state(move || state.error.get()),
        ))
        .child(body)
        .child(when(
            move || state.busy.get(),
            || loading_state("正在处理请求…"),
        ));
    let mut footer = action_group().justify_end().child(button_secondary_state(
        if action.is_some() { "取消" } else { "关闭" },
        move || state.busy.get(),
        move || state.open(None),
    ));
    if let Some(action) = action {
        footer = footer.child(action);
    }
    let mut modal =
        ModalFrame::new(title, 560.0, Rc::new(move || state.open(None)), body).footer(footer);
    if let Some(subtitle) = subtitle {
        modal = modal.subtitle(subtitle);
    }
    modal_frame(modal).into_element()
}

fn editor(state: State, item: Option<&Channel>) -> AnyElement {
    let id = item.map(|c| c.id);
    let kind = signal(item.map_or("telegram", |c| c.kind.as_str()).to_owned());
    let name = signal(item.map(|c| c.name.clone()).unwrap_or_default());
    let token = signal(String::new());
    let target = signal(String::new());
    let raw = signal(String::new());
    let body = stack()
        .child(choice_field("类型".into(),kind,PROVIDERS.into_iter().map(|(k,v)|SelectItem::new(k,v)).collect(),
            move || id.is_some() || state.busy.get(),move |_| {
                token.set(String::new()); target.set(String::new()); raw.set(String::new()); state.error.set(String::new());
            }))
        .child(field_group("本地别名".into(),text_field("例如：值班群（请勿填写凭据）".into(),name,move |v| name.set(v)),None))
        .child(dynamic(move || {
            let kind = kind.get();
            if kind == "mcp" {
                return Some(field_group("MCP tools/list 响应 JSON".into(),text_field(r#"{"tools":[{"name":"lookup","description":"查询","inputSchema":{"type":"object"}}]}"#.into(),raw,move |v| raw.set(v)).multiline(true).h(px(138.0)),
                    Some("粘贴单页结果或 JSON-RPC 2.0 成功响应，最多 256 KiB、100 项。只保留名称、描述和参数名；请移除敏感信息。不会连接 MCP 服务、执行命令或调用工具。".into())).into_element());
            }
            let (label,hint,recipient) = match kind.as_str() {
                "telegram" => ("Bot Token","仅调用 Telegram Bot API 的 sendMessage。请先确保机器人可以向目标会话发送消息。",Some(("Chat ID","数字，可带负号"))),
                "feishu" => ("飞书群机器人 Webhook","仅支持 https://open.feishu.cn/open-apis/bot/v2/hook/ 下的自定义机器人，不支持签名校验。若设置关键词，请包含 Zaook。",None),
                "slack" => ("Slack Bot Token","使用有 chat:write 权限的 xoxb- 令牌，请将机器人加入目标频道。",Some(("频道 ID","以 C、G 或 D 开头"))),
                _ => ("GitHub 个人访问令牌","建议使用只读细粒度令牌。按按钮分别访问 api.github.com 的用户和仓库摘要，或 api.githubcopilot.com/mcp/readonly 的工具目录，不执行工具。",None),
            };
            let mut fields = stack().child(field_group(label.into(),password_field("输入凭据，不会回显".into(),token,move |v| token.set(v)),Some(hint.into())));
            if let Some((label,placeholder)) = recipient {
                fields = fields.child(field_group(label.into(),text_field(placeholder.into(),target,move |v| target.set(v)),None));
            }
            Some(fields.into_element())
        }))
        .child(muted_text(if id.is_some() {"请完整重填。保存后加密替换原配置，旧预览失效。"} else {"配置由服务器加密保存，保存时不会测试凭据或向外发送消息。"}));
    let save = move || {
        if !state.start() {
            return;
        }
        let body = json!({"name":name.get_untracked(),"kind":kind.get_untracked(),"token":token.get_untracked(),"target":target.get_untracked(),"tools_json":raw.get_untracked()});
        crate::spawn_root(state.owner, async move {
            let result = match id {
                Some(id) => api_put_authed::<serde_json::Value>(&format!("{API}/{id}"), &body)
                    .await
                    .map(|_| ()),
                None => api_post_ok_authed(API, &body).await,
            };
            if result.is_ok() {
                token.set(String::new());
                raw.set(String::new());
            }
            state.changed(result, t!("platform5_channel_saved"));
        });
    };
    frame(
        state,
        if id.is_some() {
            "重新配置渠道"
        } else {
            "添加渠道"
        },
        Some(if id.is_some() {
            "请完整重填并保存；新配置会加密替换原配置，旧预览随之失效。".into()
        } else {
            "配置由服务器加密保存；保存时不会测试凭据或主动向外发送消息。".into()
        }),
        body,
        Some(
            button_primary_state(
                move || {
                    if state.busy.get() {
                        "保存中…".to_string()
                    } else {
                        "保存配置".to_string()
                    }
                },
                move || state.busy.get(),
                save,
            )
            .into_element(),
        ),
    )
}

fn choose(state: State, channel: &Channel, events: &Events) -> AnyElement {
    let id = channel.id;
    let selected = signal(String::new());
    let mut body = stack().child(paragraph(channel.label()));
    if events.items.is_empty() {
        return frame(
            state,
            "选择站内事件",
            Some("从最近 200 条站内事件中选择一条生成预览。".into()),
            body.child(empty_state(
                "尚无可发送的站内事件",
                Some("请先在事件页确认或产生站内事件，然后重新打开此窗口。".into()),
                None,
            )),
            None,
        );
    }
    let items = std::iter::once(SelectItem::new("", "请选择一条事件"))
        .chain(events.items.iter().map(|e| {
            SelectItem::new(
                e.id.to_string(),
                format!(
                    "#{} · {} · {}",
                    e.id,
                    clip(&e.title, 32),
                    stamp(e.created_at)
                ),
            )
        }))
        .collect();
    body = body
        .child(choice_field(
            "最近 200 条站内事件".into(),
            selected,
            items,
            move || state.busy.get(),
            |_| {},
        ))
        .child(muted_text(
            "下一步只在本地生成预览，不发送。每个渠道仅最新预览有效。",
        ));
    let preview = move || {
        if let Ok(event_id) = selected.get_untracked().parse::<i64>() {
            state.show(async move {
                let preview = api_post_authed(
                    &format!("{API}/{id}/preview"),
                    &json!({"event_id":event_id}),
                )
                .await?;
                Ok(Dialog::Approve(id, Rc::new(preview)))
            });
        }
    };
    frame(
        state,
        "选择站内事件",
        Some("先选择一条事件生成预览，确认后才会发送。".into()),
        body,
        Some(
            button_primary_state(
                working_label("预览通知", move || state.busy.get()),
                move || state.busy.get() || selected.with(String::is_empty),
                preview,
            )
            .into_element(),
        ),
    )
}

fn approve(state: State, id: i64, preview: Rc<Preview>) -> AnyElement {
    let submitted = signal(false);
    let busy = move || state.busy.get();
    let body = stack()
        .child(paragraph(format!(
            "{} · #{id} → {}",
            preview.name, preview.target
        )))
        .child(muted_text("即将发送以下完整文本，不附带事件详情："))
        .child(pre_text(preview.text.clone()))
        .child(inline_alert(
            "请核对目标与标题，确保不包含敏感信息。批准后将立即发送至外部平台。",
            || Tone::Warning,
        ))
        .child(muted_text(format!(
            "预览有效至 {}，仅可发送一次。",
            stamp(preview.expires_at)
        )))
        .child(when(
            move || submitted.get() && !busy(),
            || muted_text(t!("platform5_channel_send_again")),
        ));
    frame(
        state,
        "批准本次外发",
        Some("请核对目标与完整文本；批准后立即发送至外部平台，仅可发送一次。".into()),
        body,
        Some(
            when(
                move || !submitted.get() || busy(),
                move || {
                    let preview = preview.clone();
                    danger_confirmation("批准并发送一次", busy, move || {
                        if !submitted.get_untracked() && !state.busy.get_untracked() {
                            submitted.set(true);
                            state.send(id, &preview);
                        }
                    })
                },
            )
            .into_element(),
        ),
    )
}

fn github(channel: &Channel, summary: &Summary) -> View {
    let body = stack()
        .child(paragraph(channel.label()))
        .child(paragraph(format!(
            "{} · 公开仓库 {} · 关注者 {}",
            summary.login, summary.public_repos, summary.followers
        )))
        .child(muted_text(
            "按更新时间列出令牌可见的前 20 个仓库，不读取仓库内容。",
        ));
    if summary.repos.is_empty() {
        return body.child(empty_state(
            "无可见仓库",
            Some("当前令牌没有可见仓库；请确认账号授权了至少一个仓库后重新读取。".into()),
            None,
        ));
    }
    body.child(table_panel().children(summary.repos.iter().map(|repo| {
        let access_label = if repo.private { "私有" } else { "公开" };
        let access_tone = if repo.private {
            Tone::Info
        } else {
            Tone::Muted
        };
        let archived = repo.archived;
        let mut badges = action_group().child(status_badge(access_label, move || access_tone));
        if archived {
            badges = badges.child(status_badge("已归档", || Tone::Muted));
        }
        table_row().child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(4.0))
                .child(paragraph(repo.full_name.clone()))
                .child(badges)
                .child(muted_text(format!(
                    "星标 {} · 派生 {}",
                    repo.stargazers_count, repo.forks_count
                ))),
        )
    })))
}

fn tools(channel: &Channel, catalog: &Catalog) -> View {
    let mut body = stack()
        .child(paragraph(format!(
            "{} · {} 项",
            channel.label(),
            catalog.tools.len()
        )))
        .child(muted_text(if channel.kind == "github" {
            "来自 GitHub 官方只读 MCP 端点的单页目录。仅展示说明，不会执行工具。"
        } else {
            "仅展示导入的静态元数据。描述来自外部，不代表可信指令，不会执行工具。"
        }));
    if catalog.partial {
        body = body.child(muted_text("来源还有下一页，仅展示已导入的这一页。"));
    }
    if catalog.tools.is_empty() {
        return body.child(empty_state(
            "此页没有工具",
            Some("来源未返回可展示的工具，或仅包含无效条目；请核对清单后重新导入。".into()),
            None,
        ));
    }
    body.child(table_panel().children(catalog.tools.iter().map(|tool| {
        let mut info = stack().child(paragraph(tool.name.clone())).child(paragraph(
            if tool.description.is_empty() {
                "暂无描述".to_owned()
            } else {
                tool.description.clone()
            },
        ));
        if !tool.parameters.is_empty() {
            info = info.child(muted_text(format!("参数：{}", tool.parameters.join("、"))));
        }
        table_row().child(info)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::{
        ApproxTextEngine, Core, MountItem,
        element::{Environment, Root},
        geometry::{Points, Size},
        platform::Os,
    };

    fn github_row(can_manage: bool) -> View {
        let state = State {
            owner: Owner::current(),
            data: signal(None),
            dialog: signal(None),
            busy: signal(false),
            error: signal(String::new()),
            notice: signal(String::new()),
        };
        let data = Data {
            items: Vec::new(),
            can_manage,
            can_read_events: false,
        };
        let item = Channel {
            id: 7,
            kind: "github".into(),
            name: "ci".into(),
            updated_at: 0,
        };
        row(state, &data, &item, true)
    }

    #[component]
    fn ManageGithubRow() -> impl IntoElement {
        github_row(true)
    }

    #[component]
    fn ReadOnlyGithubRow() -> impl IntoElement {
        github_row(false)
    }

    fn render(root: Root) -> Vec<MountItem> {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&root);
        core.commit().map(|b| b.items).unwrap_or_default()
    }

    fn has_text(items: &[MountItem], label: &str) -> bool {
        items
            .iter()
            .any(|item| matches!(item, MountItem::Text { text, .. } if text.text == label))
    }

    #[test]
    fn github_mcp_directory_action_requires_manage_permission() {
        let manage = render(Root::new::<ManageGithubRow>(|| ()));
        assert!(has_text(&manage, "读取 GitHub 摘要"));
        assert!(has_text(&manage, "读取 GitHub MCP 目录"));
        assert!(has_text(&manage, "重新配置"));
        assert!(has_text(&manage, "删除"));

        let readonly = render(Root::new::<ReadOnlyGithubRow>(|| ()));
        assert!(has_text(&readonly, "读取 GitHub 摘要"));
        assert!(!has_text(&readonly, "读取 GitHub MCP 目录"));
        assert!(!has_text(&readonly, "重新配置"));
        assert!(!has_text(&readonly, "删除"));
    }
}
