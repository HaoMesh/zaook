//! 合并日志页：系统日志与审计日志通过页签切换。
use nsh_base::theme;
use nsh_core::prelude::*;

use crate::{
    modules_ui::ModulesState,
    pages::{AuditPageState, audit_logs_page},
    syslog_ui,
    ui::filter_chip,
    ui_layout::chip_group,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum LogTab {
    System,
    Audit,
}

impl LogTab {
    fn available(self, syslog: bool, can_audit: bool) -> Self {
        if syslog {
            self
        } else if can_audit {
            Self::Audit
        } else {
            Self::System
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
    let audit_loader = audit.on_load.clone();

    let body = view()
        .flex_1()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex_col()
        .child(dynamic(move || match tab.get() {
            LogTab::System => syslog_ui::syslog_page(wide).into_element(),
            LogTab::Audit => audit_logs_page(audit.clone()).into_element(),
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
                                move || tab.get() == LogTab::System,
                                move || requested.set(LogTab::System),
                            )
                        },
                    ))
                    .child(when(
                        move || can_audit.get(),
                        move || {
                            let loader = audit_loader.clone();
                            filter_chip(
                                nsh_core::t!("nav.audit_logs"),
                                move || tab.get() == LogTab::Audit,
                                move || {
                                    requested.set(LogTab::Audit);
                                    (loader)(0, 1);
                                },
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
        assert_eq!(System.available(false, true), Audit);
        assert_eq!(System.available(true, true), System);
        assert_eq!(Audit.available(false, true), Audit);
        assert_eq!(Audit.available(true, true), Audit);
    }

    #[test]
    fn audit_tab_hidden_without_permission() {
        assert_eq!(System.available(false, false), System);
        assert_eq!(Audit.available(false, false), System);
    }
}
