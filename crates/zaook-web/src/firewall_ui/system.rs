//! 防火墙系统防护页：同步、导入导出、端口防扫描与禁 Ping 的设置状态。
//! 复用现有防火墙与安全接口；后端尚未提供的开关明确标注，不伪造执行结果。

use super::*;
use crate::ui_layout::section;

pub(super) fn system_view(state: State) -> View {
    let ports = state
        .status
        .with(|status| status.as_ref().map(|s| rule_ports(s)).unwrap_or_default());
    let reload_disabled = move || state.disabled() || state.nftables() || !active(state);
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(section(
            t!("firewall.system_sync_title"),
            Some(t!("firewall.system_sync_desc")),
            view()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(
                    action_group()
                        .child(button_secondary_state(
                            t!("firewall.sync_rules"),
                            move || state.loading.get() || state.busy.get(),
                            move || state.sync_rules(),
                        ))
                        .child(button_secondary_state(
                            t!("firewall.bulk_import"),
                            move || state.write_disabled(),
                            move || state.open(Dialog::Bulk(BulkEditor::new())),
                        ))
                        .child(button_secondary_state(
                            t!("firewall.export_rules"),
                            move || state.disabled(),
                            move || state.export_rules(),
                        )),
                )
                .child(inline_alert(t!("firewall.docker_iptables_hint"), || {
                    Tone::Warning
                })),
        ))
        .child(section(
            t!("firewall.system_protect_title"),
            Some(t!("firewall.system_protect_desc")),
            view()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(
                    action_group()
                        .child(status_badge(t!("firewall.system_antiscan"), || Tone::Info))
                        .child(status_badge(t!("firewall.system_need_backend"), || {
                            Tone::Warning
                        })),
                )
                .child(inline_alert(t!("firewall.system_antiscan_hint"), || {
                    Tone::Info
                }))
                .child(
                    action_group()
                        .child(status_badge(t!("firewall.system_no_ping"), || Tone::Info))
                        .child(status_badge(t!("firewall.system_need_backend"), || {
                            Tone::Warning
                        })),
                )
                .child(inline_alert(t!("firewall.system_no_ping_hint"), || {
                    Tone::Info
                }))
                .child(
                    action_group()
                        .child(button_secondary_state(
                            t!("firewall.tab_fail2ban"),
                            || false,
                            move || state.tab.set(Tab::Fail2ban),
                        ))
                        .child(button_secondary_state(
                            t!("firewall.tab_guard"),
                            || false,
                            move || state.tab.set(Tab::Guard),
                        ))
                        .child(button_secondary_state(
                            t!("firewall.tab_geoip"),
                            || false,
                            move || state.tab.set(Tab::GeoIp),
                        ))
                        .child(button_secondary_state(
                            t!("firewall.tab_security"),
                            || false,
                            move || state.tab.set(Tab::Security),
                        )),
                ),
        ))
        .child(section(
            t!("firewall.system_reload_title"),
            Some(t!("firewall.system_reload_desc")),
            view()
                .w_full()
                .flex_col()
                .gap(px(10.0))
                .child(td_muted(format!(
                    "{}\n{}",
                    t!("firewall.reload_ports_label"),
                    ports
                )))
                .child(action_group().child(button_danger_outline(
                    t!("firewall.reload"),
                    reload_disabled,
                    move || state.confirm_reload(),
                )))
                .child(when(
                    move || state.nftables(),
                    || inline_alert(t!("firewall.nft_hint"), || Tone::Info),
                )),
        ))
}
