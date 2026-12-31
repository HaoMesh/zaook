//! 合并日志页：系统日志与审计日志通过页签切换。
use nsh_base::theme;
use nsh_core::prelude::*;

use crate::{
    modules_ui::ModulesState,
    pages::{AuditPageState, audit_logs_page},
    syslog_ui,
    ui::{button_secondary_state, filter_chip},
    ui_layout::{chip_group, empty_state},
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
}

pub fn logs_page(
    audit: AuditPageState,
    wide: Memo<bool>,
    modules: ModulesState,
    can_audit: Memo<bool>,
) -> impl IntoElement {
    let requested = signal(LogTab::System);
    let syslog_enabled = modules.module_enabled("syslog");
    let tab = computed(move || {
        requested
            .get()
            .available(syslog_enabled.get(), can_audit.get())
    });
    let body = view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(dynamic(move || match tab.get() {
            Some(LogTab::System) => syslog_ui::syslog_page(wide).into_element(),
            Some(LogTab::Audit) => {
                if !audit.loading.get_untracked() {
                    (audit.on_load)(
                        audit.action.get_untracked(),
                        audit.page.get_untracked().max(1),
                    );
                }
                audit_logs_page(audit.clone()).into_element()
            }
            None => empty_state(
                nsh_core::t!("core5_logs_unavailable"),
                Some(nsh_core::t!("core5_logs_unavailable_desc")),
                Some(
                    button_secondary_state(
                        nsh_core::t!("nav.apps"),
                        || false,
                        || crate::navigate("apps"),
                    )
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
            view().w_full().px(px(16.0)).pt(px(12.0)).child(
                chip_group()
                    .child(when(
                        move || syslog_enabled.get(),
                        move || {
                            filter_chip(
                                nsh_core::t!("nav.syslog"),
                                move || tab.get() == Some(LogTab::System),
                                move || requested.set(LogTab::System),
                            )
                        },
                    ))
                    .child(when(
                        move || can_audit.get(),
                        move || {
                            filter_chip(
                                nsh_core::t!("nav.audit_logs"),
                                move || tab.get() == Some(LogTab::Audit),
                                move || requested.set(LogTab::Audit),
                            )
                        },
                    )),
            ),
        )
        .child(body)
}

#[cfg(test)]
mod tests {
    use super::LogTab::{Audit, System};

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
}
