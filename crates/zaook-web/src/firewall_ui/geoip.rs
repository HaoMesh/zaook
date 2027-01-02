use super::*;

const GEOIP_API: &str = "/api/v1/firewall/geoip";

#[derive(Clone, Deserialize, PartialEq)]
struct CustomCidr {
    country: String,
    cidr: String,
    #[serde(default)]
    comment: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct GeoStatus {
    available: bool,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    countries: Vec<String>,
    #[serde(default)]
    custom_cidrs: Vec<CustomCidr>,
    #[serde(default)]
    loaded_zones: Vec<String>,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    updated_at: Option<i64>,
}

fn parse_countries(value: &str) -> Result<Vec<String>, String> {
    let value = value.trim();
    let mut out: Vec<String> = Vec::new();
    if value.is_empty() {
        return Ok(out);
    }
    for part in value.split(',') {
        let c = part.trim().to_ascii_uppercase();
        if c.len() != 2 || !c.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(t!("firewall.geoip_invalid_countries"));
        }
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

fn valid_cidr(value: &str) -> bool {
    value.contains('/') && valid_source(value)
}

/// 条目格式 `CN:1.2.3.0/24`，逗号分隔。
fn parse_custom(value: &str) -> Result<Vec<Value>, String> {
    let value = value.trim();
    let mut out = Vec::new();
    if value.is_empty() {
        return Ok(out);
    }
    for part in value.split(',') {
        let (country, cidr) = part
            .trim()
            .split_once(':')
            .ok_or_else(|| t!("firewall.geoip_invalid_cidrs"))?;
        let country = parse_countries(country)
            .ok()
            .and_then(|mut v| (v.len() == 1).then(|| v.remove(0)))
            .ok_or_else(|| t!("firewall.geoip_invalid_cidrs"))?;
        let cidr = cidr.trim();
        if !valid_cidr(cidr) {
            return Err(t!("firewall.geoip_invalid_cidrs"));
        }
        out.push(json!({"country": country, "cidr": cidr, "comment": ""}));
    }
    Ok(out)
}

fn custom_text(items: &[CustomCidr]) -> String {
    items
        .iter()
        .map(|c| format!("{}:{}", c.country, c.cidr))
        .collect::<Vec<_>>()
        .join(", ")
}

fn update_payload(
    enabled: bool,
    mode: &str,
    countries: &str,
    custom: &str,
    confirm: bool,
) -> Result<Value, String> {
    if !confirm {
        return Err(t!("firewall.geoip_confirm_required"));
    }
    if !matches!(mode, "deny" | "allow") {
        return Err(t!("firewall.geoip_invalid_mode"));
    }
    let countries = parse_countries(countries)?;
    let custom = parse_custom(custom)?;
    if enabled && mode == "allow" && countries.is_empty() && custom.is_empty() {
        return Err(t!("firewall.geoip_allow_empty"));
    }
    Ok(json!({
        "enabled": enabled, "mode": mode, "countries": countries,
        "custom_cidrs": custom, "confirm": true
    }))
}

fn import_payload(country: &str, cidrs: &str) -> Result<Value, String> {
    let countries = parse_countries(country)?;
    if countries.len() != 1 {
        return Err(t!("firewall.geoip_invalid_countries"));
    }
    let list: Vec<&str> = cidrs
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if list.is_empty() || list.iter().any(|c| !valid_cidr(c)) {
        return Err(t!("firewall.geoip_invalid_cidrs"));
    }
    Ok(json!({"country": countries[0], "cidrs": list}))
}

#[derive(Clone, Copy)]
struct Geo {
    status: Signal<Option<Result<Rc<GeoStatus>, SharedString>>>,
    busy: Signal<bool>,
    notice: Signal<Option<SharedString>>,
    error: Signal<Option<SharedString>>,
    enabled: Signal<bool>,
    mode: Signal<String>,
    countries: Signal<String>,
    custom: Signal<String>,
    confirm: Signal<bool>,
    imp_country: Signal<String>,
    imp_cidrs: Signal<String>,
}

impl Geo {
    fn fill(self, s: &GeoStatus) {
        self.enabled.set(s.enabled);
        self.mode
            .set(if s.mode == "allow" { "allow" } else { "deny" }.into());
        self.countries.set(s.countries.join(", "));
        self.custom.set(custom_text(&s.custom_cidrs));
        self.confirm.set(false);
    }

    fn load(self) {
        self.status.set(None);
        spawn(async move {
            let result = crate::api_get_authed::<GeoStatus>(GEOIP_API).await;
            if let Ok(s) = &result {
                self.fill(s);
            }
            self.status
                .set(Some(result.map(Rc::new).map_err(Into::into)));
        });
    }

    fn save(self) {
        if self.busy.get_untracked() {
            return;
        }
        let body = match update_payload(
            self.enabled.get_untracked(),
            &self.mode.get_untracked(),
            &self.countries.get_untracked(),
            &self.custom.get_untracked(),
            self.confirm.get_untracked(),
        ) {
            Ok(b) => b,
            Err(e) => {
                self.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let result = crate::api_put_authed::<GeoStatus>(GEOIP_API, &body).await;
            self.busy.set(false);
            match result {
                Ok(s) => {
                    self.fill(&s);
                    self.status.set(Some(Ok(Rc::new(s))));
                    self.notice.set(Some(t!("firewall.geoip_saved").into()));
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }

    fn import(self) {
        if self.busy.get_untracked() {
            return;
        }
        let body = match import_payload(
            &self.imp_country.get_untracked(),
            &self.imp_cidrs.get_untracked(),
        ) {
            Ok(b) => b,
            Err(e) => {
                self.error.set(Some(e.into()));
                return;
            }
        };
        self.busy.set(true);
        self.error.set(None);
        self.notice.set(None);
        spawn(async move {
            let url = format!("{GEOIP_API}/import");
            let result = crate::api_post_ok_authed(&url, &body).await;
            self.busy.set(false);
            match result {
                Ok(()) => {
                    self.imp_cidrs.set(String::new());
                    self.notice.set(Some(t!("firewall.geoip_imported").into()));
                    self.load();
                }
                Err(e) => self.error.set(Some(e.into())),
            }
        });
    }
}

/// 屏蔽模式的一选一：拒绝或放行。
fn mode_radio(
    st: Geo,
    value: &'static str,
    label: String,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let selected = move || st.mode.get() == value;
    radio()
        .checked(selected)
        .disabled(disabled)
        .on_change(move |checked: &bool| {
            if *checked {
                st.mode.set(value.to_string());
            }
        })
        .h(px(28.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(move || {
            if selected() {
                theme().primary.opacity(0.12)
            } else {
                theme().background
            }
        })
        .hover(|s| s.bg(move || theme().accent))
        .child(text(label).text_size(px(12.0)).text_color(move || {
            if selected() {
                theme().primary
            } else {
                theme().foreground
            }
        }))
}

pub(super) fn geoip_tab(can_manage: impl Fn() -> bool + Copy + 'static) -> View {
    let st = Geo {
        status: signal(None),
        busy: signal(false),
        notice: signal(None),
        error: signal(None),
        enabled: signal(false),
        mode: signal("deny".into()),
        countries: signal(String::new()),
        custom: signal(String::new()),
        confirm: signal(false),
        imp_country: signal(String::new()),
        imp_cidrs: signal(String::new()),
    };
    crate::command_ui::bridge_plain(st.notice, crate::ui::Tone::Success);
    st.load();
    let disabled = move || st.busy.get() || !can_manage() || read_only();
    view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(dynamic(move || {
            let data = match st.status.get() {
                None => return loading_state(t!("firewall.loading")),
                Some(Err(e)) => return retry_error(e, move || st.load()),
                Some(Ok(d)) => d,
            };
            geo_body(st, data, disabled)
        }))
}

fn geo_body(st: Geo, data: Rc<GeoStatus>, disabled: impl Fn() -> bool + Copy + 'static) -> View {
    let (label, tone) = if !data.available {
        (t!("firewall.unavailable"), Tone::Warning)
    } else if data.active {
        (t!("firewall.active"), Tone::Success)
    } else {
        (t!("firewall.inactive"), Tone::Danger)
    };
    let mut head = action_group()
        .child(status_badge(t!("firewall.geoip_title"), || Tone::Info))
        .child(status_badge(label, move || tone));
    if data.enabled {
        let (label, tone) = match data.mode.as_str() {
            "allow" => (t!("firewall.geoip_mode_allow"), Tone::Success),
            "deny" => (t!("firewall.geoip_mode_deny"), Tone::Danger),
            _ => (t!("common.unknown"), Tone::Muted),
        };
        head = head.child(status_badge(label, move || tone));
    }
    if let Some(at) = data.updated_at.filter(|&a| a > 0) {
        head = head.child(status_badge(
            t!("firewall.geoip_updated", time = format_time(at)),
            || Tone::Muted,
        ));
    }
    let mut panel = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(toolbar(
            head,
            action_group().child(button_secondary_state(
                move || {
                    if st.busy.get() {
                        t!("infra4_processing")
                    } else {
                        t!("common.refresh")
                    }
                },
                move || st.busy.get(),
                move || st.load(),
            )),
        ))
        .child(inline_alert(t!("firewall.geoip_hint"), || Tone::Info));
    if !data.detail.is_empty() {
        panel = panel.child(inline_alert(data.detail.clone(), move || tone));
    }
    panel = panel
        .child(dynamic(move || match st.error.get() {
            Some(e) => inline_alert(e.to_string(), || Tone::Danger),
            None => view(),
        }))
        .child(dynamic(move || match st.notice.get() {
            Some(n) => inline_alert(n.to_string(), || Tone::Success),
            None => view(),
        }));
    if !data.available {
        return panel;
    }
    if !data.loaded_zones.is_empty() {
        panel = panel.child(section(
            t!("firewall.geoip_loaded_zones"),
            None,
            chip_group().children(
                data.loaded_zones
                    .iter()
                    .map(|z| status_badge(z.clone(), || Tone::Info)),
            ),
        ));
    }
    let field = move |hint: String, value: Signal<String>| {
        text_field(hint, value, move |v| value.set(v)).readonly(move || st.busy.get())
    };
    let enabled_label = t!("firewall.geoip_enabled");
    let chips = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(8.0))
        .child(
            nsh_base::switch()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .checked(move || st.enabled.get())
                .disabled(disabled)
                .accessibility_label(enabled_label.clone())
                .track_class("w-10 h-6 rounded-full bg-input checked:bg-primary transition-colors")
                .thumb_class(
                    "w-5 h-5 rounded-full bg-background checked:translate-x-4 transition-transform",
                )
                .on_change(move |checked: &bool| st.enabled.set(*checked))
                .child(
                    text(enabled_label)
                        .text_size(px(12.0))
                        .text_color(move || theme().foreground),
                ),
        )
        .child(
            radio_group()
                .accessibility_label(t!("firewall.geoip_mode_label"))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(mode_radio(
                    st,
                    "deny",
                    t!("firewall.geoip_mode_deny"),
                    disabled,
                ))
                .child(mode_radio(
                    st,
                    "allow",
                    t!("firewall.geoip_mode_allow"),
                    disabled,
                )),
        );
    let confirm = checkbox()
        .accessibility_label(t!("firewall.geoip_confirm"))
        .disabled(disabled)
        .checked(move || st.confirm.get())
        .on_change(move |c: &bool| st.confirm.set(*c))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            text(t!("firewall.geoip_confirm"))
                .text_size(px(12.0))
                .text_color(move || theme().foreground),
        );
    let editor = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(chips)
        .child(field_group(
            t!("firewall.geoip_countries"),
            field(t!("firewall.geoip_countries_example"), st.countries),
            Some(t!("firewall.geoip_countries_hint")),
        ))
        .child(field_group(
            t!("firewall.geoip_custom"),
            field(t!("firewall.geoip_custom_example"), st.custom),
            Some(t!("firewall.geoip_custom_hint")),
        ))
        .child(inline_alert(t!("firewall.geoip_warning"), || Tone::Warning))
        .child(confirm)
        .child(action_group().child(danger_confirm(
            move || {
                if st.busy.get() {
                    t!("common.saving")
                } else {
                    t!("firewall.geoip_save")
                }
            },
            move || disabled() || !st.confirm.get(),
            move || st.save(),
        )));
    let import = view()
        .w_full()
        .min_w(px(0.0))
        .flex_col()
        .gap(px(SECTION_GAP))
        .child(form_grid().child(form_cell(field_group(
            t!("firewall.geoip_import_country"),
            field(t!("firewall.geoip_import_country_example"), st.imp_country),
            None,
        ))))
        .child(field_group(
            t!("firewall.geoip_import_cidrs"),
            field(t!("firewall.geoip_import_cidrs_example"), st.imp_cidrs),
            Some(t!("firewall.geoip_import_hint")),
        ))
        .child(action_group().child(button_secondary_state(
            move || {
                if st.busy.get() {
                    t!("infra4_processing")
                } else {
                    t!("firewall.geoip_import")
                }
            },
            disabled,
            move || st.import(),
        )));
    panel
        .child(section(t!("firewall.geoip_settings"), None, editor))
        .child(section(t!("firewall.geoip_import_title"), None, import))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countries_are_normalized_and_validated() {
        crate::with_page_owner(|| {
            assert_eq!(parse_countries(" cn, RU ,cn").unwrap(), vec!["CN", "RU"]);
            assert!(parse_countries("").unwrap().is_empty());
            for bad in ["CHN", "C", "1A", "CN,,RU", "CN,"] {
                assert!(parse_countries(bad).is_err(), "{bad}");
            }
        });
    }

    #[test]
    fn update_payload_requires_confirm_and_valid_fields() {
        crate::with_page_owner(|| {
            assert!(update_payload(true, "deny", "CN", "", false).is_err());
            assert!(update_payload(true, "bogus", "CN", "", true).is_err());
            assert!(update_payload(true, "allow", "", "", true).is_err());
            assert_eq!(
                update_payload(true, "deny", "cn", "CN:192.0.2.0/24", true).unwrap(),
                json!({
                    "enabled":true,"mode":"deny","countries":["CN"],
                    "custom_cidrs":[{"country":"CN","cidr":"192.0.2.0/24","comment":""}],
                    "confirm":true
                })
            );
            assert!(update_payload(false, "deny", "", "192.0.2.0/24", true).is_err());
            assert!(update_payload(false, "deny", "", "CN:192.0.2.1", true).is_err());
        });
    }

    #[test]
    fn import_payload_validates() {
        crate::with_page_owner(|| {
            assert_eq!(
                import_payload("cn", "192.0.2.0/24, 2001:db8::/32").unwrap(),
                json!({"country":"CN","cidrs":["192.0.2.0/24","2001:db8::/32"]})
            );
            assert!(import_payload("CN,RU", "192.0.2.0/24").is_err());
            assert!(import_payload("CN", "").is_err());
            assert!(import_payload("CN", "192.0.2.0/33").is_err());
        });
    }
}
