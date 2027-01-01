//! 合并日志页：系统日志与审计日志通过有语义的标签切换。
use nsh_base::{tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*, t};

use crate::{
    modules_ui::ModulesState,
    pages::{AuditPageState, audit_logs_page},
    syslog_ui,
    ui::{Tone, button_secondary_state, status_badge},
    ui_layout::{PAGE_PAD_X, PAGE_PAD_Y, action_group, empty_state},
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum LogTab {
    System,
    Audit,
}

impl LogTab {
    fn available(self, syslog: bool, can_audit: bool) -> Option<Self> {
        if can_audit && (self == Self::Audit || !syslog) {
            Some(Self::Audit)
        } else if syslog {
            Some(Self::System)
        } else {
            None
        }
    }

    fn label(self) -> String {
        match self {
            Self::System => t!("nav.syslog"),
            Self::Audit => t!("nav.audit_logs"),
        }
    }
}

pub fn logs_page(
    audit: AuditPageState,
    wide: Memo<bool>,
    modules: ModulesState,
    can_audit: Memo<bool>,
) -> impl IntoElement {
    logs_view(audit, wide, modules.module_enabled("syslog"), can_audit)
}

fn log_tab(
    target: LogTab,
    selected: impl Fn() -> bool + Copy + 'static,
    panel: ElementRef,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    tab()
        .h(px(28.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().border
            }
        })
        .bg(move || {
            if selected() {
                theme().primary
            } else {
                theme().background
            }
        })
        .hover(|s| s.opacity(0.9))
        .accessibility_controls(Some(panel))
        .on_press(move |_: &()| on_press())
        .child(
            text(target.label())
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if selected() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                }),
        )
}

fn logs_view(
    audit: AuditPageState,
    wide: Memo<bool>,
    syslog_enabled: Memo<bool>,
    can_audit: Memo<bool>,
) -> View {
    let requested = signal(LogTab::System);
    let current = computed(move || {
        requested
            .get()
            .available(syslog_enabled.get(), can_audit.get())
    });
    // 模块开关或权限收回当前视图时，把请求连同键盘焦点回退到仍可用的标签。
    effect(move || {
        let syslog = syslog_enabled.get();
        let allowed = can_audit.get();
        if requested
            .get_untracked()
            .available(syslog, allowed)
            .is_none()
            && let Some(fallback) = LogTab::System.available(syslog, allowed)
        {
            requested.set(fallback);
        }
    });
    // 审计请求只由标签激活驱动：无权限时 current 永远不是 Audit，不会发请求。
    let load_audit = {
        let audit = audit.clone();
        move || {
            if !audit.loading.get_untracked() {
                (audit.on_load)(
                    audit.action.get_untracked(),
                    audit.page.get_untracked().max(1),
                );
            }
        }
    };
    effect(move || {
        if current.get() == Some(LogTab::Audit) {
            load_audit();
        }
    });

    let panel = element_ref();
    let body = view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .role(AccessibilityRole::TabPanel)
        .label(t!("syslog.results_label"))
        .element_ref(&panel)
        .child(dynamic(move || match current.get() {
            Some(LogTab::System) => syslog_ui::syslog_page(wide).into_element(),
            Some(LogTab::Audit) => audit_logs_page(audit.clone()).into_element(),
            None => empty_state(
                t!("core5_logs_unavailable"),
                Some(t!("core5_logs_unavailable_desc")),
                Some(
                    button_secondary_state(t!("nav.apps"), || false, || crate::navigate("apps"))
                        .into_element(),
                ),
            )
            .into_element(),
        }));

    view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .bg(move || theme().background)
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .px(px(PAGE_PAD_X))
                .pt(px(PAGE_PAD_Y))
                .child(
                    action_group()
                        .max_w_full()
                        .child(when(
                            move || current.get().is_some(),
                            move || {
                                tabs()
                                    .orientation(Axis::Horizontal)
                                    .flex_row()
                                    .accessibility_label(t!("syslog.views_label"))
                                    .child(when(
                                        move || syslog_enabled.get(),
                                        move || {
                                            log_tab(
                                                LogTab::System,
                                                move || current.get() == Some(LogTab::System),
                                                panel,
                                                move || requested.set(LogTab::System),
                                            )
                                        },
                                    ))
                                    .child(when(
                                        move || can_audit.get(),
                                        move || {
                                            log_tab(
                                                LogTab::Audit,
                                                move || current.get() == Some(LogTab::Audit),
                                                panel,
                                                move || requested.set(LogTab::Audit),
                                            )
                                        },
                                    ))
                            },
                        ))
                        .child(status_badge(
                            move || {
                                t!(
                                    "core6_log_views",
                                    count =
                                        u8::from(syslog_enabled.get()) + u8::from(can_audit.get())
                                )
                            },
                            move || {
                                if current.get().is_some() {
                                    Tone::Info
                                } else {
                                    Tone::Muted
                                }
                            },
                        )),
                ),
        )
        .child(body)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::LogTab::{Audit, System};
    use super::*;
    use nsh_core::{ApproxTextEngine, Core, MountItem, element::Root, platform::Os};

    thread_local! {
        static FLAGS: RefCell<Option<(Signal<bool>, Signal<bool>, Signal<usize>)>> =
            const { RefCell::new(None) };
        static DRIVE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    #[test]
    fn disabling_syslog_redirects_only_the_system_tab() {
        assert_eq!(System.available(false, true), Some(Audit));
        assert_eq!(System.available(true, true), Some(System));
        assert_eq!(Audit.available(false, true), Some(Audit));
        assert_eq!(Audit.available(true, true), Some(Audit));
    }

    #[test]
    fn audit_tab_hidden_without_permission() {
        assert_eq!(System.available(false, false), None);
        assert_eq!(Audit.available(false, false), None);
        assert_eq!(Audit.available(true, false), Some(System));
    }

    #[component]
    fn LogsSurface() -> impl IntoElement {
        let syslog = signal(true);
        let can_audit = signal(true);
        let loads = signal(0usize);
        FLAGS.with(|slot| *slot.borrow_mut() = Some((syslog, can_audit, loads)));
        let audit = AuditPageState {
            items: signal(Vec::new()),
            total: signal(0),
            page: signal(1),
            page_size: signal(20),
            action: signal(0),
            loading: signal(false),
            error: signal(None),
            on_load: Rc::new(move |_, _| loads.update(|n| *n += 1)),
        };
        view()
            .child(logs_view(
                audit,
                computed(|| true),
                computed(move || syslog.get()),
                computed(move || can_audit.get()),
            ))
            .child(text("drive").on_press(move || {
                if let Some(action) = DRIVE.with(|slot| slot.borrow_mut().take()) {
                    action();
                }
            }))
    }

    fn surface() -> Core<ApproxTextEngine> {
        let size = Size::new(Points(1280.0), Points(800.0));
        let mut core = Core::new(ApproxTextEngine, size);
        core.set_environment(Environment {
            os: Os::Web,
            window: size,
            ..Default::default()
        });
        core.mount_root(&Root::new::<LogsSurface>(|| ()));
        core
    }

    /// 统计当前仍挂载的标签：按每个视图最新的可访问属性，且只算仍在树中的视图。
    fn active_tabs(core: &Core<ApproxTextEngine>, history: &[MountItem]) -> usize {
        use std::collections::HashMap;

        let mut is_tab = HashMap::new();
        for item in history {
            if let MountItem::ViewProps { id, props } = item {
                is_tab.insert(*id, props.accessibility.role == AccessibilityRole::Tab);
            }
        }
        is_tab
            .iter()
            .filter(|(id, tab)| **tab && core.measure(**id).is_some())
            .count()
    }

    fn press_node(
        core: &Core<ApproxTextEngine>,
        items: &[MountItem],
        label: &str,
    ) -> nsh_core::NodeId {
        let text_id = items.iter().rev().find_map(|item| match item {
            MountItem::Text { id, text, .. } if text.text.ends_with(label) => Some(*id),
            _ => None,
        });
        let mut node = text_id.unwrap_or_else(|| panic!("missing text {label}"));
        while !core.listens(node, EventKind::Press) {
            node = items
                .iter()
                .rev()
                .find_map(|item| match item {
                    MountItem::Insert { parent, child, .. } if *child == node => Some(*parent),
                    _ => None,
                })
                .unwrap();
        }
        node
    }

    /// 在页面自己的响应式 owner 中运行断言与信号写入，避免跨 Core 的 owner 释放。
    fn drive(
        core: &mut Core<ApproxTextEngine>,
        driver: nsh_core::NodeId,
        action: impl FnOnce() + 'static,
    ) {
        DRIVE.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
        assert!(core.component_event(driver, EventKind::Press, &EventPayload::None));
    }

    fn press(core: &mut Core<ApproxTextEngine>, items: &[MountItem], label: &str) {
        let node = press_node(core, items, label);
        core.component_event(node, EventKind::Press, &EventPayload::None);
    }

    #[test]
    fn tabs_follow_module_and_permission_and_load_audit_only_when_active() {
        let mut core = surface();
        let mut history = core.commit().unwrap().items;
        let driver = press_node(&core, &history, "drive");
        assert_eq!(active_tabs(&core, &history), 2);
        assert!(
            history
                .iter()
                .any(|item| matches!(item, MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::TabPanel))
        );
        assert!(
            history
                .iter()
                .any(|item| matches!(item, MountItem::ViewProps { props, .. }
                if props.accessibility.role == AccessibilityRole::Tab
                    && !props.accessibility.controls.is_empty()))
        );
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 0);
        });

        // 激活审计标签触发一次加载。
        press(&mut core, &history, "nav.audit_logs");
        history.extend(core.commit().map(|b| b.items).unwrap_or_default());
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 1);
        });

        // 关闭 syslog 模块后再开：只剩审计标签，焦点回退后仍不重复请求。
        drive(&mut core, driver, || {
            FLAGS.with(|s| s.borrow().unwrap().0.set(false))
        });
        history.extend(core.commit().map(|b| b.items).unwrap_or_default());
        assert_eq!(active_tabs(&core, &history), 1);
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 1);
        });
        drive(&mut core, driver, || {
            FLAGS.with(|s| s.borrow().unwrap().0.set(true))
        });
        history.extend(core.commit().map(|b| b.items).unwrap_or_default());
        assert_eq!(active_tabs(&core, &history), 2);
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 1);
        });

        // 收回审计权限：只剩系统标签，无新加载。
        drive(&mut core, driver, || {
            FLAGS.with(|s| s.borrow().unwrap().1.set(false))
        });
        history.extend(core.commit().map(|b| b.items).unwrap_or_default());
        assert_eq!(active_tabs(&core, &history), 1);
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 1);
        });
        // 两者都关闭时没有标签，也没有面板内容。
        drive(&mut core, driver, || {
            FLAGS.with(|s| s.borrow().unwrap().0.set(false))
        });
        history.extend(core.commit().map(|b| b.items).unwrap_or_default());
        assert_eq!(active_tabs(&core, &history), 0);
        drive(&mut core, driver, || {
            assert_eq!(FLAGS.with(|s| s.borrow().unwrap().2.get_untracked()), 1);
        });
    }
}
