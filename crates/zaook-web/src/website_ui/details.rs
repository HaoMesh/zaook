//! Per-site drafts live as long as the editor, not the selected tab.
use super::*;
use crate::ui::{button_danger_outline, choice_field, mono_font};
use nsh_base::{
    SelectItem, accordion, accordion_header, accordion_item, accordion_panel, accordion_trigger,
};
use nsh_core::t;
use std::{collections::BTreeMap, time::Duration};

fn auto_restart_default() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct AppCfg {
    #[serde(default)]
    pub(super) runtime: String,
    #[serde(default)]
    pub(super) command: String,
    #[serde(default)]
    pub(super) port: u16,
    #[serde(default)]
    pub(super) env: String,
    #[serde(default = "auto_restart_default")]
    pub(super) auto_restart: bool,
}

impl Default for AppCfg {
    fn default() -> Self {
        Self {
            runtime: String::new(),
            command: String::new(),
            port: 0,
            env: String::new(),
            auto_restart: true,
        }
    }
}

/// Server returns `enabled`, `username`, `password_hash`; the form never echoes hash or password.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct AuthCfg {
    #[serde(default)]
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) username: String,
    #[serde(default)]
    pub(super) password_hash: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct AccessCfg {
    #[serde(default)]
    pub(super) allow: Vec<String>,
    #[serde(default)]
    pub(super) deny: Vec<String>,
}

/// Built-in WAF baseline; the server normalizes values while disabled.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct WafCfg {
    pub(super) enabled: bool,
    pub(super) level: String,
    pub(super) block_scanners: bool,
    pub(super) block_ai_bots: bool,
    pub(super) max_query_len: u16,
    pub(super) max_header_kb: u16,
}

impl Default for WafCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            level: "normal".into(),
            block_scanners: false,
            block_ai_bots: false,
            max_query_len: 0,
            max_header_kb: 0,
        }
    }
}

/// Structured per-site request rate limiting; the server normalizes values while disabled.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct RateLimitCfg {
    pub(super) enabled: bool,
    pub(super) requests_per_sec: u16,
    pub(super) burst: u16,
}

impl Default for RateLimitCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            requests_per_sec: 10,
            burst: 20,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct SecHeadersCfg {
    pub(super) enabled: bool,
    pub(super) nosniff: bool,
    pub(super) frame: bool,
    pub(super) referrer: bool,
    pub(super) permissions: bool,
    pub(super) csp: bool,
}

impl Default for SecHeadersCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            nosniff: true,
            frame: true,
            referrer: true,
            permissions: true,
            csp: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Settings {
    #[serde(default)]
    pub(super) template: String,
    #[serde(default)]
    pub(super) rewrite: String,
    #[serde(default)]
    pub(super) php_fpm: String,
    #[serde(default)]
    pub(super) proxies: Vec<Proxy>,
    #[serde(default)]
    pub(super) redirects: Vec<Redirect>,
    #[serde(default)]
    pub(super) hotlink: Hotlink,
    #[serde(default)]
    pub(super) access_log: bool,
    #[serde(default)]
    pub(super) error_log: bool,
    #[serde(default)]
    pub(super) extra: String,
    #[serde(default)]
    pub(super) gzip: bool,
    #[serde(default)]
    pub(super) cache_days: u16,
    #[serde(default)]
    pub(super) client_max_body_mb: u32,
    #[serde(default)]
    pub(super) autoindex: bool,
    #[serde(default)]
    pub(super) index_files: String,
    #[serde(default)]
    pub(super) http2: bool,
    #[serde(default)]
    pub(super) force_https: bool,
    #[serde(default)]
    pub(super) hsts: bool,
    #[serde(default)]
    pub(super) app: AppCfg,
    #[serde(default)]
    pub(super) auth: AuthCfg,
    #[serde(default)]
    pub(super) access: AccessCfg,
    #[serde(default)]
    pub(super) waf: WafCfg,
    #[serde(default)]
    pub(super) security_headers: SecHeadersCfg,
    #[serde(default)]
    pub(super) rate_limit: RateLimitCfg,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Proxy {
    path: String,
    target: String,
    host: String,
    websocket: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Redirect {
    path: String,
    target: String,
    code: u16,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(crate) struct Hotlink {
    enabled: bool,
    suffixes: Vec<String>,
    referers: Vec<String>,
    allow_empty: bool,
    code: u16,
}

#[derive(Clone, Copy, PartialEq)]
struct ProxyDraft {
    path: Signal<String>,
    target: Signal<String>,
    host: Signal<String>,
    websocket: Signal<bool>,
}

impl From<Proxy> for ProxyDraft {
    fn from(p: Proxy) -> Self {
        Self {
            path: signal(p.path),
            target: signal(p.target),
            host: signal(p.host),
            websocket: signal(p.websocket),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RedirectDraft {
    path: Signal<String>,
    target: Signal<String>,
    code: Signal<u16>,
}

impl From<Redirect> for RedirectDraft {
    fn from(r: Redirect) -> Self {
        Self {
            path: signal(r.path),
            target: signal(r.target),
            code: signal(r.code),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Draft {
    owner: Owner,
    pub(super) template: Signal<String>,
    pub(super) rewrite: Signal<String>,
    pub(super) php_fpm: Signal<String>,
    proxies: Signal<Vec<ProxyDraft>>,
    redirects: Signal<Vec<RedirectDraft>>,
    protect: Signal<bool>,
    suffixes: Signal<String>,
    referers: Signal<String>,
    allow_empty: Signal<bool>,
    deny_code: Signal<u16>,
    access_log: Signal<bool>,
    error_log: Signal<bool>,
    extra: Signal<String>,
    gzip: Signal<bool>,
    cache_days: Signal<u16>,
    client_max_body_mb: Signal<u32>,
    autoindex: Signal<bool>,
    index_files: Signal<String>,
    pub(super) http2: Signal<bool>,
    pub(super) force_https: Signal<bool>,
    pub(super) hsts: Signal<bool>,
    pub(super) app_runtime: Signal<String>,
    pub(super) app_command: Signal<String>,
    pub(super) app_port: Signal<String>,
    pub(super) app_env: Signal<String>,
    pub(super) app_auto_restart: Signal<bool>,
    pub(super) auth_enabled: Signal<bool>,
    pub(super) auth_username: Signal<String>,
    pub(super) auth_password: Signal<String>,
    pub(super) auth_has_hash: Signal<bool>,
    pub(super) access_allow: Signal<String>,
    pub(super) access_deny: Signal<String>,
    pub(super) waf_enabled: Signal<bool>,
    pub(super) waf_level: Signal<String>,
    pub(super) waf_block_scanners: Signal<bool>,
    pub(super) waf_block_ai_bots: Signal<bool>,
    pub(super) waf_query_len: Signal<String>,
    pub(super) waf_header_kb: Signal<String>,
    pub(super) rate_limit_enabled: Signal<bool>,
    pub(super) rate_limit_rps: Signal<String>,
    pub(super) rate_limit_burst: Signal<String>,
    pub(super) headers_enabled: Signal<bool>,
    pub(super) headers_nosniff: Signal<bool>,
    pub(super) headers_frame: Signal<bool>,
    pub(super) headers_referrer: Signal<bool>,
    pub(super) headers_permissions: Signal<bool>,
    pub(super) headers_csp: Signal<bool>,
}

fn tokens(input: String) -> Vec<String> {
    input
        .split(|c: char| c.is_whitespace() || ",;|".contains(c))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Draft {
    pub(super) fn new(settings: Option<&Settings>) -> Self {
        let s = settings.cloned().unwrap_or_else(|| Settings {
            template: String::new(),
            rewrite: String::new(),
            php_fpm: String::new(),
            proxies: Vec::new(),
            redirects: Vec::new(),
            hotlink: Hotlink {
                enabled: false,
                suffixes: tokens("jpg jpeg png gif webp".into()),
                referers: Vec::new(),
                allow_empty: true,
                code: 403,
            },
            access_log: true,
            error_log: true,
            extra: String::new(),
            gzip: false,
            cache_days: 0,
            client_max_body_mb: 0,
            autoindex: false,
            index_files: String::new(),
            http2: false,
            force_https: false,
            hsts: false,
            app: AppCfg::default(),
            auth: AuthCfg::default(),
            access: AccessCfg::default(),
            waf: WafCfg::default(),
            security_headers: SecHeadersCfg::default(),
            rate_limit: RateLimitCfg::default(),
        });
        Self {
            owner: Owner::current(),
            template: signal(s.template),
            rewrite: signal(s.rewrite),
            php_fpm: signal(s.php_fpm),
            proxies: signal(s.proxies.into_iter().map(ProxyDraft::from).collect()),
            redirects: signal(s.redirects.into_iter().map(RedirectDraft::from).collect()),
            protect: signal(s.hotlink.enabled),
            suffixes: signal(s.hotlink.suffixes.join(", ")),
            referers: signal(s.hotlink.referers.join(", ")),
            allow_empty: signal(s.hotlink.allow_empty),
            deny_code: signal(s.hotlink.code),
            access_log: signal(s.access_log),
            error_log: signal(s.error_log),
            extra: signal(s.extra),
            gzip: signal(s.gzip),
            cache_days: signal(s.cache_days),
            client_max_body_mb: signal(s.client_max_body_mb),
            autoindex: signal(s.autoindex),
            index_files: signal(s.index_files),
            http2: signal(s.http2),
            force_https: signal(s.force_https),
            hsts: signal(s.hsts),
            app_runtime: signal(s.app.runtime),
            app_command: signal(s.app.command),
            app_port: signal(if s.app.port == 0 {
                String::new()
            } else {
                s.app.port.to_string()
            }),
            app_env: signal(s.app.env),
            app_auto_restart: signal(s.app.auto_restart),
            auth_enabled: signal(s.auth.enabled),
            auth_username: signal(s.auth.username.clone()),
            auth_password: signal(String::new()),
            auth_has_hash: signal(!s.auth.password_hash.is_empty()),
            access_allow: signal(s.access.allow.join(", ")),
            access_deny: signal(s.access.deny.join(", ")),
            waf_enabled: signal(s.waf.enabled),
            waf_level: signal(s.waf.level),
            waf_block_scanners: signal(s.waf.block_scanners),
            waf_block_ai_bots: signal(s.waf.block_ai_bots),
            waf_query_len: signal(s.waf.max_query_len.to_string()),
            waf_header_kb: signal(s.waf.max_header_kb.to_string()),
            rate_limit_enabled: signal(s.rate_limit.enabled),
            rate_limit_rps: signal(s.rate_limit.requests_per_sec.to_string()),
            rate_limit_burst: signal(s.rate_limit.burst.to_string()),
            headers_enabled: signal(s.security_headers.enabled),
            headers_nosniff: signal(s.security_headers.nosniff),
            headers_frame: signal(s.security_headers.frame),
            headers_referrer: signal(s.security_headers.referrer),
            headers_permissions: signal(s.security_headers.permissions),
            headers_csp: signal(s.security_headers.csp),
        }
    }

    pub(super) fn payload(self) -> Value {
        let proxies = self.proxies.with_untracked(|rows| {
            rows.iter().map(|r| json!({
            "path":r.path.get_untracked().trim(),"target":r.target.get_untracked().trim(),
            "host":r.host.get_untracked().trim(),"websocket":r.websocket.get_untracked(),
        })).collect::<Vec<_>>()
        });
        let redirects = self.redirects.with_untracked(|rows|rows.iter().map(|r| json!({
            "path":r.path.get_untracked().trim(),"target":r.target.get_untracked().trim(),"code":r.code.get_untracked(),
        })).collect::<Vec<_>>());
        json!({
            "template":self.template.get_untracked(),"rewrite":self.rewrite.get_untracked(),
            "php_fpm":self.php_fpm.get_untracked().trim(),
            "proxies":proxies,"redirects":redirects,
            "hotlink":{"enabled":self.protect.get_untracked(),"suffixes":tokens(self.suffixes.get_untracked()),
                "referers":tokens(self.referers.get_untracked()),"allow_empty":self.allow_empty.get_untracked(),
                "code":self.deny_code.get_untracked()},
            "access_log":self.access_log.get_untracked(),"error_log":self.error_log.get_untracked(),
            "extra":self.extra.get_untracked(),
            "gzip":self.gzip.get_untracked(),
            "cache_days":self.cache_days.get_untracked(),
            "client_max_body_mb":self.client_max_body_mb.get_untracked(),
            "autoindex":self.autoindex.get_untracked(),
            "index_files":self.index_files.get_untracked().trim(),
            "http2":self.http2.get_untracked(),
            "force_https":self.force_https.get_untracked(),
            "hsts":self.hsts.get_untracked(),
            "app":{
                "runtime":self.app_runtime.get_untracked().trim(),
                "command":self.app_command.get_untracked().trim().to_string(),
                "port":self.app_port.get_untracked().trim().parse::<u16>().unwrap_or(0),
                "env":self.app_env.get_untracked(),
                "auto_restart":self.app_auto_restart.get_untracked(),
            },
            "auth":{
                "enabled":self.auth_enabled.get_untracked(),
                "username":self.auth_username.get_untracked().trim(),
                "password":self.auth_password.get_untracked(),
            },
            "access":{
                "allow":tokens(self.access_allow.get_untracked()),
                "deny":tokens(self.access_deny.get_untracked()),
            },
            "waf":{
                "enabled":self.waf_enabled.get_untracked(),
                "level":self.waf_level.get_untracked(),
                "block_scanners":self.waf_block_scanners.get_untracked(),
                "block_ai_bots":self.waf_block_ai_bots.get_untracked(),
                "max_query_len":self.waf_query_len.get_untracked().trim().parse::<u16>().unwrap_or(0),
                "max_header_kb":self.waf_header_kb.get_untracked().trim().parse::<u16>().unwrap_or(0),
            },
            "rate_limit":{
                "enabled":self.rate_limit_enabled.get_untracked(),
                "requests_per_sec":self.rate_limit_rps.get_untracked().trim().parse::<u16>().unwrap_or(0),
                "burst":self.rate_limit_burst.get_untracked().trim().parse::<u16>().unwrap_or(0),
            },
            "security_headers":{
                "enabled":self.headers_enabled.get_untracked(),
                "nosniff":self.headers_nosniff.get_untracked(),
                "frame":self.headers_frame.get_untracked(),
                "referrer":self.headers_referrer.get_untracked(),
                "permissions":self.headers_permissions.get_untracked(),
                "csp":self.headers_csp.get_untracked(),
            },
        })
    }

    pub(super) fn php_fpm_value(self) -> String {
        self.php_fpm.get_untracked().trim().to_string()
    }

    /// Mirror the server's Basic Auth checks for a friendlier form error.
    pub(super) fn validate_auth(self) -> Result<(), String> {
        if !self.auth_enabled.get_untracked() {
            return Ok(());
        }
        let username = self.auth_username.get_untracked();
        let username = username.trim();
        let bytes = username.as_bytes();
        if !(1..=64).contains(&bytes.len())
            || bytes.starts_with(b"-")
            || bytes.ends_with(b"-")
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"_.".contains(b))
        {
            return Err(t!("website.err_auth_username"));
        }
        let password = self.auth_password.get_untracked();
        if !password.is_empty() {
            if !(8..=128).contains(&password.len()) || password.chars().any(char::is_control) {
                return Err(t!("website.err_auth_password"));
            }
        } else if !self.auth_has_hash.get_untracked() {
            return Err(t!("website.err_auth_password_required"));
        }
        Ok(())
    }

    /// Client-side validation for runtime project settings; the server repeats
    /// every check, this only keeps the form friendly.
    pub(super) fn validate_runtime(self, listen_port: u16) -> Result<(), String> {
        if self.app_command.get_untracked().trim().is_empty() {
            return Err(t!("website.err_app_command"));
        }
        let port = self
            .app_port
            .get_untracked()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| t!("website.err_app_port"))?;
        if port == listen_port {
            return Err(t!("website.err_app_port"));
        }
        for line in self
            .app_env
            .get_untracked()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let Some((key, _)) = line.split_once('=') else {
                return Err(t!("website.err_app_env"));
            };
            let mut chars = key.chars();
            let valid = chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(t!("website.err_app_env"));
            }
        }
        let runtime = self.app_runtime.get_untracked();
        if !runtime.trim().is_empty()
            && !runtime
                .trim()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./_+-".contains(&b))
        {
            return Err(t!("website.err_app_runtime"));
        }
        Ok(())
    }

    fn rewrite_tab(self) -> View {
        let templates = signal(Vec::<(String, String)>::new());
        let error = signal(None::<String>);
        spawn(async move {
            match crate::api_get_authed("/api/v1/website/templates").await {
                Ok(data) => templates.set(data),
                Err(e) => error.set(Some(e)),
            }
        });
        stack()
            .child(dynamic(move || {
                let mut items = vec![SelectItem::new("", t!("website.no_template"))];
                templates.with(|list| {
                    items.extend(
                        list.iter()
                            .map(|(key, _)| SelectItem::new(key.clone(), key.clone())),
                    )
                });
                items.push(SelectItem::new("custom", t!("website.custom")));
                choice_field(
                    t!("website.template"),
                    self.template,
                    items,
                    || false,
                    move |key| {
                        if key.is_empty() {
                            self.rewrite.set(String::new());
                        } else if let Some(rule) = templates.with_untracked(|list| {
                            list.iter().find(|(k, _)| k == &key).map(|(_, v)| v.clone())
                        }) {
                            self.rewrite.set(rule);
                        }
                    },
                )
            }))
            .child(dynamic(move || error.get().map(error_state)))
            .child(field_group(
                t!("website.rewrite_rule"),
                text_field(
                    "try_files $uri $uri/ /index.php?$args;".into(),
                    self.rewrite,
                    move |v| {
                        self.template.set(if v.is_empty() {
                            String::new()
                        } else {
                            "custom".into()
                        });
                        self.rewrite.set(v);
                    },
                )
                .multiline(true)
                .h(px(140.0)),
                Some(t!("website.rewrite_hint")),
            ))
    }

    fn proxy_tab(self) -> View {
        rules(
            self.owner,
            self.proxies,
            t!("website.proxy_add"),
            t!("website.proxy_hint"),
            || Proxy::default().into(),
            |p| {
                stack()
                    .child(
                        form_grid()
                            .child(form_cell(field(t!("website.path"), "/api/", p.path)))
                            .child(form_cell(field(
                                t!("website.target"),
                                "http://127.0.0.1:8080/",
                                p.target,
                            ))),
                    )
                    .child(field(t!("website.host"), "$host", p.host))
                    .child(chip_group().child(toggle("WebSocket".into(), p.websocket)))
            },
        )
    }

    fn redirect_tab(self) -> View {
        rules(
            self.owner,
            self.redirects,
            t!("website.redirect_add"),
            t!("website.redirect_hint"),
            || {
                Redirect {
                    path: String::new(),
                    target: String::new(),
                    code: 301,
                }
                .into()
            },
            |r| {
                stack()
                    .child(
                        form_grid()
                            .child(form_cell(field(t!("website.path"), "/old", r.path)))
                            .child(form_cell(field(
                                t!("website.target"),
                                "https://example.com/new",
                                r.target,
                            ))),
                    )
                    .child(codes(r.code, [301, 302]))
            },
        )
    }

    fn hotlink_tab(self) -> View {
        stack()
            .child(
                chip_group()
                    .child(toggle(t!("website.protect"), self.protect))
                    .child(toggle(t!("website.empty_referer"), self.allow_empty)),
            )
            .child(field(
                t!("website.suffixes"),
                "jpg, png, mp4",
                self.suffixes,
            ))
            .child(field(
                t!("website.referers"),
                "*.example.com, cdn.example.org",
                self.referers,
            ))
            .child(field_group(
                t!("website.deny_code"),
                codes(self.deny_code, [403, 404]),
                Some(t!("website.hotlink_hint")),
            ))
    }
}

fn stack() -> View {
    view().w_full().min_w(px(0.0)).flex_col().gap(px(12.0))
}

/// 原生 `Accordion` 分组：默认展开全部分组，避免关键状态藏在折叠层下。
fn sections(groups: Vec<AccordionGroup>) -> impl IntoElement {
    let open = signal(
        groups
            .iter()
            .map(|group| SharedString::from(group.id))
            .collect::<Vec<_>>(),
    );
    let toggle_open = open;
    accordion()
        .multiple(true)
        .value(open)
        .on_change(move |next: &Vec<SharedString>| toggle_open.set(next.clone()))
        .w_full()
        .flex_col()
        .gap(px(10.0))
        .children(groups.into_iter().map(|group| {
            let is_open = move || open.with(|list| list.iter().any(|v| v == group.id));
            let border = is_open;
            accordion_item()
                .value(group.id)
                .w_full()
                .rounded(px(8.0))
                .border_1()
                .border_color(move || {
                    if border() {
                        theme().primary.opacity(0.45)
                    } else {
                        theme().border
                    }
                })
                .bg(move || theme().background)
                .child(
                    accordion_header().child(
                        accordion_trigger()
                            .w_full()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(12.0))
                            .py(px(9.0))
                            .hover(|s| s.opacity(0.9))
                            .child(
                                text(group.title)
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(|| theme().foreground),
                            )
                            .child(group.badge)
                            .child(
                                text("▾")
                                    .text_size(px(11.0))
                                    .text_color(|| theme().muted_foreground)
                                    .opacity(move || if is_open() { 1.0_f32 } else { 0.45_f32 }),
                            ),
                    ),
                )
                .child(
                    accordion_panel().reveal(true).child(
                        view()
                            .w_full()
                            .px(px(12.0))
                            .pb(px(12.0))
                            .child(group.content),
                    ),
                )
        }))
}

struct AccordionGroup {
    id: &'static str,
    title: String,
    badge: View,
    content: View,
}

fn group(id: &'static str, title: String, badge: View, content: View) -> AccordionGroup {
    AccordionGroup {
        id,
        title,
        badge,
        content,
    }
}

fn field(label: String, hint: &str, value: Signal<String>) -> View {
    field_group(
        label,
        text_field(hint.into(), value, move |v| value.set(v)),
        None,
    )
}

fn toggle(label: String, flag: Signal<bool>) -> impl IntoElement {
    toggle_chip(label, move || flag.get(), move |on: bool| flag.set(on))
}

fn codes(value: Signal<u16>, options: [u16; 2]) -> impl IntoElement {
    chip_group().children(options.map(move |code| {
        pick_chip(
            code.to_string(),
            move || value.get() == code,
            move || value.set(code),
        )
    }))
}

fn hint(label: String) -> impl IntoElement {
    text(label)
        .w_full()
        .text_size(px(12.0))
        .text_color(|| theme().muted_foreground)
}

fn rules<T: Copy + PartialEq + 'static>(
    owner: Owner,
    rows: Signal<Vec<T>>,
    add: String,
    description: String,
    new: fn() -> T,
    fields: fn(T) -> View,
) -> View {
    stack()
        .child(hint(description))
        .child(dynamic(move || {
            stack().children(rows.get().into_iter().enumerate().map(move |(i, row)| {
                stack()
                    .border_1()
                    .border_color(|| theme().border)
                    .rounded(px(8.0))
                    .p(px(12.0))
                    .child(toolbar(
                        td(t!("website.rule", index = i + 1)),
                        button_danger_outline(
                            t!("website.btn_delete"),
                            || false,
                            move || {
                                rows.update(|list| {
                                    list.remove(i);
                                })
                            },
                        ),
                    ))
                    .child(fields(row))
            }))
        }))
        .child(action_group().child(button_secondary_state(
            add,
            move || rows.with(|list| list.len() >= 64),
            move || {
                let next = owner.run(new);
                rows.update(|list| list.push(next));
            },
        )))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tab {
    Basic,
    Ssl,
    Rewrite,
    Proxy,
    DirAuth,
    App,
    Logs,
    Security,
    Backup,
}

/// 编辑器的单个页签：选中态由 `tab` 持有，切换只影响下方面板内容。
fn editor_tab(
    label: String,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> TabElement {
    tab()
        .selected(selected)
        .accessibility_label(label.clone())
        .on_press(move |_: &()| on_press())
        .h(px(26.0))
        .px(px(10.0))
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
        .child(
            text(label)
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

pub(super) fn editor_tabs(state: WebsiteState, ed: WebsiteEditor, initial: Tab) -> View {
    use Tab::*;
    let tab = signal(initial);
    let draft = ed.draft;
    let fixed = [
        (Ssl, t!("website.tab_ssl")),
        (Rewrite, t!("website.rewrite")),
        (Proxy, t!("website.tab_proxy")),
        (DirAuth, t!("website.tab_dir_auth")),
        (Logs, t!("website.logs")),
        (Security, t!("website.tab_security")),
        (Backup, t!("website.tab_backup")),
    ];
    stack()
        .child(
            tabs()
                .orientation(Some(Axis::Horizontal))
                .accessibility_label(t!("website.editor_hint"))
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(editor_tab(
                    t!("website.basic"),
                    move || tab.get() == Basic,
                    move || tab.set(Basic),
                ))
                .child(when(
                    move || is_runtime_kind(&ed.kind.get()),
                    move || {
                        editor_tab(
                            t!("website.app_tab"),
                            move || tab.get() == App,
                            move || tab.set(App),
                        )
                    },
                ))
                .children(fixed.into_iter().map(move |(key, label)| {
                    editor_tab(label, move || tab.get() == key, move || tab.set(key))
                })),
        )
        .child(dynamic(move || match tab.get() {
            Basic => basic_tab(state, ed).into_element(),
            Ssl => ssl_tab(state, ed).into_element(),
            Rewrite => sections(vec![
                group(
                    "rewrite",
                    t!("website.sub_rewrite"),
                    view(),
                    draft.rewrite_tab(),
                ),
                group(
                    "hotlink",
                    t!("website.hotlink"),
                    view(),
                    draft.hotlink_tab(),
                ),
            ])
            .into_element(),
            Proxy => sections(vec![
                group("proxy", t!("website.sub_proxy"), view(), draft.proxy_tab()),
                group(
                    "redirect",
                    t!("website.redirect"),
                    view(),
                    draft.redirect_tab(),
                ),
            ])
            .into_element(),
            DirAuth => dir_auth_tab(state, ed).into_element(),
            App if is_runtime_kind(&ed.kind.get()) => app_tab(state, ed).into_element(),
            App => basic_tab(state, ed).into_element(),
            Logs => logs_tab(ed).into_element(),
            Security => config_tab(ed).into_element(),
            Backup => backup_tab(ed).into_element(),
        }))
}

fn ssl_tab(state: WebsiteState, ed: WebsiteEditor) -> View {
    let draft = ed.draft;
    let configured = !ed.ssl_cert.get_untracked().trim().is_empty()
        && !ed.ssl_key.get_untracked().trim().is_empty();
    stack()
        .child(
            action_group()
                .child(status_badge(
                    if configured {
                        t!("website.ssl_configured")
                    } else {
                        t!("website.ssl_not_configured")
                    },
                    move || {
                        if !ed.ssl_cert.get().trim().is_empty()
                            && !ed.ssl_key.get().trim().is_empty()
                        {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                ))
                .child(inline_alert(t!("website.ssl_hint"), || Tone::Info)),
        )
        .child(certificate_select(state, ed))
        .child(
            form_grid()
                .child(text_input(
                    t!("website.field_ssl_cert"),
                    "/etc/ssl/fullchain.pem".into(),
                    ed.ssl_cert,
                ))
                .child(text_input(
                    t!("website.field_ssl_key"),
                    "/etc/ssl/privkey.pem".into(),
                    ed.ssl_key,
                )),
        )
        .child(when(
            move || !ed.ssl_cert.get().trim().is_empty() && !ed.ssl_key.get().trim().is_empty(),
            move || {
                chip_group()
                    .child(toggle(t!("website.opt_http2"), draft.http2))
                    .child(toggle(t!("website.opt_force_https"), draft.force_https))
                    .child(toggle(t!("website.opt_hsts"), draft.hsts))
            },
        ))
}

fn dir_auth_tab(state: WebsiteState, ed: WebsiteEditor) -> impl IntoElement {
    let draft = ed.draft;
    let mut dir_fields = view().w_full().flex_col().gap(px(10.0));
    if ed.kind.get_untracked() != "proxy" {
        dir_fields = dir_fields.child(root_dir_field(state, ed, t!("website.field_root")));
    }
    dir_fields = dir_fields
        .child(field_group(
            t!("website.field_index_files"),
            text_field("index.html index.htm".into(), draft.index_files, move |v| {
                draft.index_files.set(v)
            }),
            Some(t!("website.field_index_files_hint")),
        ))
        .child(chip_group().child(toggle(t!("website.opt_autoindex"), draft.autoindex)));
    if ed.id.is_none() && is_traditional_kind(&ed.kind.get_untracked()) {
        dir_fields = dir_fields.child(chip_group().child(toggle_chip(
            t!("website.seed_index"),
            move || state.seed_index.get(),
            move |on: bool| state.seed_index.set(on),
        )));
    }
    let auth_fields = stack()
        .child(chip_group().child(toggle(t!("website.auth_enable"), draft.auth_enabled)))
        .child(hint(t!("website.auth_hint")))
        .child(when(
            move || draft.auth_enabled.get(),
            move || {
                view()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(10.0))
                    .child(text_input(
                        t!("website.auth_username"),
                        "admin".into(),
                        draft.auth_username,
                    ))
                    .child(field_group(
                        t!("website.auth_password"),
                        password_field(t!("website.auth_hint"), draft.auth_password, move |v| {
                            draft.auth_password.set(v)
                        }),
                        None,
                    ))
            },
        ));
    let access_fields = stack()
        .child(field_group(
            t!("website.access_allow"),
            text_field(
                "192.168.1.0/24, 2001:db8::/32".into(),
                draft.access_allow,
                move |v| draft.access_allow.set(v),
            )
            .multiline(true)
            .h(px(72.0)),
            None,
        ))
        .child(field_group(
            t!("website.access_deny"),
            text_field(
                "10.0.0.0/8\n2001:db8:1::/48".into(),
                draft.access_deny,
                move |v| draft.access_deny.set(v),
            )
            .multiline(true)
            .h(px(72.0)),
            None,
        ))
        .child(hint(t!("website.access_hint")));
    let auth_badge = status_badge(t!("website.auth_title"), move || {
        if draft.auth_enabled.get() {
            Tone::Success
        } else {
            Tone::Muted
        }
    });
    sections(vec![
        group("dir", t!("website.sub_dir"), view(), dir_fields),
        group("auth", t!("website.auth_title"), auth_badge, auth_fields),
        group("access", t!("website.access_title"), view(), access_fields),
    ])
}

fn backup_tab(ed: WebsiteEditor) -> View {
    let has_ssl = !ed.ssl_cert.get_untracked().trim().is_empty();
    stack()
        .child(
            action_group()
                .child(status_badge(
                    if ed.id.is_some() {
                        t!("website.sub_dir")
                    } else {
                        t!("dlginfra_badge_create")
                    },
                    || Tone::Info,
                ))
                .child(status_badge(
                    if has_ssl {
                        t!("website.ssl_configured")
                    } else {
                        t!("website.ssl_not_configured")
                    },
                    move || {
                        if !ed.ssl_cert.get().trim().is_empty() {
                            Tone::Success
                        } else {
                            Tone::Warning
                        }
                    },
                )),
        )
        .child(super::feedback::with_tip(
            crate::ui::kv_row(
                t!("website.field_root"),
                if ed.root_dir.get_untracked().trim().is_empty() {
                    t!("common.unknown").to_string()
                } else {
                    ed.root_dir.get_untracked()
                },
            ),
            ed.root_dir.get_untracked(),
        ))
        .child(inline_alert(t!("website.backup_hint"), || Tone::Info))
        .child(
            action_group().child(button_secondary(t!("website.btn_open_backups"), || {
                crate::request_page(crate::Page::Backups);
            })),
        )
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
struct AppLogs {
    #[serde(default)]
    unit: String,
    #[serde(default)]
    lines: Vec<String>,
}

fn app_tab(state: WebsiteState, ed: WebsiteEditor) -> View {
    let kind = ed.kind.get();
    let Some(id) = ed.id else {
        return stack().child(hint(t!("website.app_save_first")));
    };
    let target = Rc::new(SiteTarget {
        id,
        name: ed.name.get_untracked(),
    });
    let unit = format!("zaook-app-{}.service", target.name);
    let action_btn = |label: String, action: &'static str| {
        let target = target.clone();
        button_secondary_state(
            move || {
                if state.app_busy.get() == id {
                    t!("infra4_processing")
                } else {
                    label.clone()
                }
            },
            move || state.app_busy.get() != 0 || state.busy_id.get() != 0 || ed.busy.get(),
            move || match action {
                "restart" => state.ask_confirm(ConfirmAction::Restart(target.clone())),
                "stop" => state.ask_confirm(ConfirmAction::Stop(target.clone())),
                _ => state.app_action(id, action),
            },
        )
    };
    let logs = signal(AppLogs::default());
    let owner = Owner::current();
    let live = signal(true);
    let loading = signal(false);
    let failure = signal(None::<String>);
    let fetch = move || {
        if loading.get_untracked() {
            return;
        }
        loading.set(true);
        crate::spawn_root(owner, async move {
            match crate::api_get_authed::<AppLogs>(&format!("/api/v1/website/{id}/app/logs")).await
            {
                Ok(data) => {
                    logs.set(data);
                    failure.set(None);
                }
                Err(e) => failure.set(Some(e)),
            }
            loading.set(false);
        });
    };
    fetch();
    set_interval(Duration::from_secs(3), move || {
        if live.get_untracked() {
            fetch();
        }
    });
    stack()
        .child(hint(t!("website.app_hint", kind = kind_label(&kind))))
        .child(
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .flex_wrap()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(dynamic(move || {
                            state.apps.with(|map| {
                                let current = map.get(&id).map(String::as_str).unwrap_or("unknown");
                                let tone = app_state_tone(current);
                                status_badge(app_state_label(current), move || tone)
                            })
                        }))
                        .child(copyable(
                            td_muted(t!("website.app_unit", unit = unit)),
                            t!("infra5_service_unit"),
                            unit,
                        )),
                )
                .child(
                    action_group()
                        .child(action_btn(t!("website.app_restart"), "restart"))
                        .child(action_btn(t!("website.app_start"), "start"))
                        .child(action_btn(t!("website.app_stop"), "stop")),
                ),
        )
        .child(toolbar(
            th(t!("website.app_logs")),
            action_group()
                .child(toggle(t!("website.app_live"), live))
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("website.loading")
                        } else {
                            t!("common.refresh")
                        }
                    },
                    move || loading.get(),
                    fetch,
                )),
        ))
        .child(hint(t!("website.app_logs_hint")))
        .child(dynamic(move || failure.get().map(error_state)))
        .child(code_block(move || {
            logs.with(|data| {
                if data.lines.is_empty() {
                    t!("website.app_logs_empty")
                } else {
                    data.lines.join("\n")
                }
            })
        }))
}

fn code_block(content: impl IntoReactive<SharedString> + 'static) -> impl IntoElement {
    scroll().w_full().h(px(224.0)).min_w(px(0.0)).child(
        view()
            .w_full()
            .min_w(px(0.0))
            .p(px(10.0))
            .bg(|| theme().muted)
            .child(
                text(content)
                    .w_full()
                    .font_family(mono_font)
                    .text_size(px(12.0))
                    .text_color(|| theme().foreground),
            ),
    )
}

fn config_tab(ed: WebsiteEditor) -> impl IntoElement {
    let draft = ed.draft;
    let extra = draft.extra;
    let preview = signal(String::new());
    let loading = signal(false);
    let owner = Owner::current();
    let refresh = move || {
        let body = match ed.payload() {
            Ok(body) => body,
            Err(e) => {
                preview.set(e);
                return;
            }
        };
        loading.set(true);
        crate::spawn_root(owner, async move {
            let result = crate::api_post_authed::<String>("/api/v1/website/preview", &body).await;
            preview.set(result.unwrap_or_else(|err| err));
            loading.set(false);
        });
    };
    refresh();
    let perf = stack()
        .child(
            chip_group()
                .child(toggle(t!("website.opt_gzip"), draft.gzip))
                .child(toggle(t!("website.opt_autoindex"), draft.autoindex)),
        )
        .child(field_group(
            t!("website.opt_cache"),
            chip_group().children([0u16, 7, 30, 90].into_iter().map(move |days| {
                let label = if days == 0 {
                    nsh_core::t!("website.cache_off").to_string()
                } else {
                    nsh_core::t!("website.cache_days", days = days)
                };
                pick_chip(
                    label,
                    move || draft.cache_days.get() == days,
                    move || draft.cache_days.set(days),
                )
            })),
            None,
        ))
        .child(field_group(
            t!("website.opt_body_limit"),
            chip_group().children([0u32, 16, 64, 256, 1024].into_iter().map(move |mb| {
                let label = if mb == 0 {
                    nsh_core::t!("website.body_default").to_string()
                } else {
                    nsh_core::t!("website.body_mb", mb = mb)
                };
                pick_chip(
                    label,
                    move || draft.client_max_body_mb.get() == mb,
                    move || draft.client_max_body_mb.set(mb),
                )
            })),
            None,
        ))
        .child(hint(t!("website.optimize_hint")));
    let waf = stack()
        .child(
            chip_group()
                .child(toggle(
                    nsh_core::t!("website.waf_enable"),
                    draft.waf_enabled,
                ))
                .child(toggle(
                    nsh_core::t!("website.waf_block_scanners"),
                    draft.waf_block_scanners,
                ))
                .child(toggle(
                    nsh_core::t!("website.waf_block_ai_bots"),
                    draft.waf_block_ai_bots,
                )),
        )
        .child(field_group(
            t!("website.waf_level"),
            chip_group().children(["normal", "strict"].into_iter().map(move |level| {
                let label = if level == "normal" {
                    nsh_core::t!("website.waf_level_normal").to_string()
                } else {
                    nsh_core::t!("website.waf_level_strict").to_string()
                };
                pick_chip(
                    label,
                    move || draft.waf_level.get() == level,
                    move || draft.waf_level.set(level.into()),
                )
            })),
            None,
        ))
        .child(field_group(
            t!("website.waf_max_query_len"),
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(
                    chip_group().children([0u16, 1024, 4096, 8192].into_iter().map(move |n| {
                        let label = if n == 0 {
                            nsh_core::t!("website.waf_unlimited").to_string()
                        } else {
                            nsh_core::t!("website.waf_query_chars", n = n).to_string()
                        };
                        pick_chip(
                            label,
                            move || {
                                draft.waf_query_len.get().trim().parse::<u16>().unwrap_or(0) == n
                            },
                            move || draft.waf_query_len.set(n.to_string()),
                        )
                    })),
                )
                .child(text_field("0".into(), draft.waf_query_len, move |v| {
                    draft.waf_query_len.set(v)
                })),
            Some(t!("website.waf_max_query_hint")),
        ))
        .child(field_group(
            t!("website.waf_max_header_kb"),
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(
                    chip_group().children([0u16, 8, 16, 32, 64].into_iter().map(move |kb| {
                        let label = if kb == 0 {
                            nsh_core::t!("website.waf_header_default").to_string()
                        } else {
                            nsh_core::t!("website.waf_header_kb", kb = kb).to_string()
                        };
                        pick_chip(
                            label,
                            move || {
                                draft.waf_header_kb.get().trim().parse::<u16>().unwrap_or(0) == kb
                            },
                            move || draft.waf_header_kb.set(kb.to_string()),
                        )
                    })),
                )
                .child(text_field("0".into(), draft.waf_header_kb, move |v| {
                    draft.waf_header_kb.set(v)
                })),
            Some(t!("website.waf_max_header_hint")),
        ))
        .child(waf_test_card(draft))
        .child(hint(t!("website.waf_hint")));
    let rate_limit = stack()
        .child(chip_group().child(toggle(
            nsh_core::t!("website.rate_limit_enable"),
            draft.rate_limit_enabled,
        )))
        .child(field_group(
            t!("website.rate_limit_rps"),
            view()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .gap(px(8.0))
                .child(
                    chip_group().children([5u16, 10, 30, 60].into_iter().map(move |rps| {
                        pick_chip(
                            t!("website.rate_limit_rps_chip", rps = rps),
                            move || {
                                draft
                                    .rate_limit_rps
                                    .get()
                                    .trim()
                                    .parse::<u16>()
                                    .unwrap_or(0)
                                    == rps
                            },
                            move || draft.rate_limit_rps.set(rps.to_string()),
                        )
                    })),
                )
                .child(text_field("10".into(), draft.rate_limit_rps, move |v| {
                    draft.rate_limit_rps.set(v)
                })),
            None,
        ))
        .child(field_group(
            t!("website.rate_limit_burst"),
            text_field("20".into(), draft.rate_limit_burst, move |v| {
                draft.rate_limit_burst.set(v)
            }),
            Some(t!("website.rate_limit_hint")),
        ));
    let headers = stack().child(
        chip_group()
            .child(toggle(
                nsh_core::t!("website.headers_enable"),
                draft.headers_enabled,
            ))
            .child(toggle(
                nsh_core::t!("website.headers_nosniff"),
                draft.headers_nosniff,
            ))
            .child(toggle(
                nsh_core::t!("website.headers_frame"),
                draft.headers_frame,
            ))
            .child(toggle(
                nsh_core::t!("website.headers_referrer"),
                draft.headers_referrer,
            ))
            .child(toggle(
                nsh_core::t!("website.headers_permissions"),
                draft.headers_permissions,
            ))
            .child(toggle(
                nsh_core::t!("website.headers_csp"),
                draft.headers_csp,
            )),
    );
    let advanced = stack()
        .child(field_group(
            t!("website.extra"),
            text_field("client_max_body_size 64m;".into(), extra, move |v| {
                extra.set(v)
            })
            .multiline(true)
            .h(px(104.0)),
            Some(t!("website.extra_hint")),
        ))
        .child(toolbar(
            th(t!("website.preview")),
            button_secondary_state(t!("common.refresh"), move || loading.get(), refresh),
        ))
        .child(code_block(move || preview.get()));
    let waf_badge = status_badge(t!("website.waf_title"), move || {
        if draft.waf_enabled.get() {
            Tone::Success
        } else {
            Tone::Muted
        }
    });
    let rate_badge = status_badge(t!("website.rate_limit_title"), move || {
        if draft.rate_limit_enabled.get() {
            Tone::Success
        } else {
            Tone::Muted
        }
    });
    let headers_badge = status_badge(t!("website.headers_title"), move || {
        if draft.headers_enabled.get() {
            Tone::Success
        } else {
            Tone::Muted
        }
    });
    sections(vec![
        group("perf", t!("website.field_optimize"), view(), perf),
        group("waf", t!("website.waf_title"), waf_badge, waf),
        group(
            "rate",
            t!("website.rate_limit_title"),
            rate_badge,
            rate_limit,
        ),
        group(
            "headers",
            t!("website.headers_title"),
            headers_badge,
            headers,
        ),
        group("advanced", t!("website.sub_advanced"), view(), advanced),
    ])
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct WafTestResult {
    blocked: bool,
    status: u16,
    rule: String,
}

fn waf_rule_label(rule: &str) -> String {
    match rule {
        "path_traversal" => t!("website.waf_rule_path_traversal").to_string(),
        "injection" => t!("website.waf_rule_injection").to_string(),
        "virtual_patch" => t!("website.waf_rule_virtual_patch").to_string(),
        "method_not_allowed" => t!("website.waf_rule_method_not_allowed").to_string(),
        "scanner" => t!("website.waf_rule_scanner").to_string(),
        "ai_bot" => t!("website.waf_rule_ai_bot").to_string(),
        "query_too_long" => t!("website.waf_rule_query_too_long").to_string(),
        _ => t!("website.waf_rule_unknown").to_string(),
    }
}

fn waf_test_summary(result: &WafTestResult) -> String {
    if result.blocked {
        t!(
            "website.waf_test_blocked",
            status = result.status,
            rule = waf_rule_label(&result.rule)
        )
        .to_string()
    } else {
        t!("website.waf_test_pass").to_string()
    }
}

/// Local preview card below the WAF configuration; posts a snapshot of the
/// current draft's `waf` object plus the sample request fields.
fn waf_test_card(draft: Draft) -> View {
    let method = signal("GET".to_string());
    let uri = signal("/".to_string());
    let query = signal(String::new());
    let user_agent = signal(String::new());
    let busy = signal(false);
    let result = signal(None::<WafTestResult>);
    let failure = signal(None::<String>);
    let owner = Owner::current();
    let run = move || {
        if busy.get_untracked() {
            return;
        }
        let body = json!({
            "waf": draft.payload()["waf"],
            "method": method.get_untracked(),
            "uri": uri.get_untracked(),
            "query": query.get_untracked(),
            "user_agent": user_agent.get_untracked(),
        });
        busy.set(true);
        crate::spawn_root(owner, async move {
            match crate::api_post_authed::<WafTestResult>("/api/v1/website/waf/test", &body).await {
                Ok(data) => {
                    result.set(Some(data));
                    failure.set(None);
                }
                Err(e) => failure.set(Some(e)),
            }
            busy.set(false);
        });
    };
    stack()
        .child(
            text(nsh_core::t!("website.waf_test_title"))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM),
        )
        .child(hint(t!("website.waf_test_hint")))
        .child(
            form_grid()
                .child(form_cell(choice_field(
                    t!("website.waf_test_method"),
                    method,
                    [
                        "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "PROPFIND",
                    ]
                    .into_iter()
                    .map(|m| SelectItem::new(m.to_string(), m.to_string()))
                    .collect(),
                    || false,
                    move |value| method.set(value),
                )))
                .child(form_cell(field_group(
                    t!("website.waf_test_uri"),
                    text_field("/".into(), uri, move |v| uri.set(v)),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("website.waf_test_query"),
                    text_field("id=1&next=/admin".into(), query, move |v| query.set(v)),
                    None,
                )))
                .child(form_cell(field_group(
                    t!("website.waf_test_ua"),
                    text_field("curl/8.0".into(), user_agent, move |v| user_agent.set(v)),
                    None,
                ))),
        )
        .child(action_group().child(button_primary_state(
            move || {
                if busy.get() {
                    t!("infra4_processing")
                } else {
                    t!("website.waf_test_btn")
                }
            },
            move || busy.get(),
            run,
        )))
        .child(dynamic(move || failure.get().map(error_state)))
        .child(dynamic(move || {
            result.get().map(|data| {
                let tone = if data.blocked {
                    Tone::Danger
                } else {
                    Tone::Success
                };
                inline_alert(waf_test_summary(&data), move || tone)
            })
        }))
}

#[derive(Default, Deserialize, PartialEq)]
struct BlockedIp {
    #[serde(default)]
    ip: String,
    #[serde(default)]
    hits: u64,
    #[serde(default)]
    last_status: u16,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(default)]
struct Logs {
    access: Vec<String>,
    error: Vec<String>,
    traffic: BTreeMap<u16, Traffic>,
    blocked_ips: Vec<BlockedIp>,
}

fn read_only() -> bool {
    crate::auth_signals()
        .is_some_and(|auth| auth.role.with(|role| role.as_deref() == Some("viewer")))
}

fn status_code_tone(code: u16) -> Tone {
    match code {
        200..=299 => Tone::Success,
        100..=199 | 300..=399 => Tone::Info,
        400..=599 => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn status_code_badge(code: u16) -> View {
    let tone = status_code_tone(code);
    let label = if tone == Tone::Muted {
        t!("common.unknown")
    } else {
        code.to_string()
    };
    status_badge(label, move || tone)
}

fn blocked_ips_view(
    ips: &[BlockedIp],
    on_ban: impl Fn(String) + Copy + 'static,
    busy: bool,
    read_only: bool,
) -> View {
    if ips.is_empty() {
        return empty_state(
            t!("infra3_website_blocked_empty_title"),
            Some(t!("infra3_website_blocked_empty_desc")),
            None,
        );
    }
    let mut rows = Vec::new();
    for item in ips {
        let ip = item.ip.clone();
        rows.push(
            data_row()
                .child(table_cell().flex_1().min_w(px(0.0)).child(copyable(
                    td(item.ip.clone()),
                    t!("website.blocked_ip_col"),
                    item.ip.clone(),
                )))
                .child(
                    table_cell()
                        .flex_none()
                        .w(px(80.0))
                        .child(td(item.hits.to_string())),
                )
                .child(
                    table_cell()
                        .flex_none()
                        .w(px(80.0))
                        .child(status_code_badge(item.last_status)),
                )
                .child(
                    table_cell()
                        .flex_none()
                        .w(px(96.0))
                        .child(button_danger_outline(
                            t!("website.blocked_ban"),
                            move || read_only || busy,
                            {
                                let ip = ip.clone();
                                move || on_ban(ip.clone())
                            },
                        )),
                ),
        );
    }
    stack().child(hint(t!("website.blocked_ips_title"))).child(
        table_panel().child(
            table()
                .w_full()
                .min_w(px(0.0))
                .flex_col()
                .child(
                    table_header().child(
                        head_row()
                            .child(
                                table_head()
                                    .flex_1()
                                    .child(th(t!("website.blocked_ip_col"))),
                            )
                            .child(
                                table_head()
                                    .flex_none()
                                    .w(px(80.0))
                                    .child(th(t!("website.blocked_hits_col"))),
                            )
                            .child(
                                table_head()
                                    .flex_none()
                                    .w(px(80.0))
                                    .child(th(t!("website.blocked_status_col"))),
                            )
                            .child(
                                table_head()
                                    .flex_none()
                                    .w(px(96.0))
                                    .child(th(t!("website.col_actions"))),
                            ),
                    ),
                )
                .child(table_body().children(rows)),
        ),
    )
}

#[derive(Deserialize, PartialEq)]
struct Traffic {
    requests: u64,
    bytes: u64,
}

impl Logs {
    /// WAF fixed rules return 403 (signatures/scanners) and 405 (strict method).
    fn blocked_hits(&self) -> u64 {
        self.traffic
            .get(&403)
            .map_or(0, |t| t.requests)
            .saturating_add(self.traffic.get(&405).map_or(0, |t| t.requests))
    }

    fn filtered(&self, errors: bool, keyword: &str) -> String {
        let lines = if errors { &self.error } else { &self.access };
        let key = keyword.trim().to_lowercase();
        let mut out = String::new();
        for line in lines
            .iter()
            .rev()
            .filter(|s| key.is_empty() || s.to_lowercase().contains(&key))
        {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
        if out.is_empty() {
            t!("website.no_lines")
        } else {
            out
        }
    }

    fn match_count(&self, errors: bool, keyword: &str) -> usize {
        let lines = if errors { &self.error } else { &self.access };
        let key = keyword.trim().to_lowercase();
        lines
            .iter()
            .filter(|s| key.is_empty() || s.to_lowercase().contains(&key))
            .count()
    }
}

fn traffic_table(data: &Logs) -> View {
    if data.traffic.is_empty() {
        return empty_state(
            t!("infra3_website_traffic_empty_title"),
            Some(t!("infra3_website_traffic_empty_desc")),
            None,
        );
    }
    let row = |code: View, hits: String, bytes: String| {
        data_row()
            .child(table_cell().flex_1().child(code))
            .child(table_cell().flex_1().child(td(hits)))
            .child(table_cell().flex_1().child(td(bytes)))
    };
    let mut rows = Vec::new();
    let mut total = 0;
    let mut size = 0_u64;
    for (code, group) in &data.traffic {
        total += group.requests;
        size = size.saturating_add(group.bytes);
        rows.push(row(
            status_code_badge(*code),
            group.requests.to_string(),
            crate::backup_ui::format_size(group.bytes),
        ));
    }
    rows.push(row(
        view().child(td(t!("website.total"))),
        total.to_string(),
        crate::backup_ui::format_size(size),
    ));
    table_panel().child(
        table()
            .w_full()
            .min_w(px(0.0))
            .flex_col()
            .child(
                table_header().child(
                    head_row()
                        .child(table_head().flex_1().child(th(t!("website.status_code"))))
                        .child(table_head().flex_1().child(th(t!("website.requests"))))
                        .child(table_head().flex_1().child(th(t!("website.bytes")))),
                ),
            )
            .child(table_body().children(rows)),
    )
}

fn logs_tab(ed: WebsiteEditor) -> View {
    let controls = stack().child(
        chip_group()
            .child(toggle(t!("website.access_switch"), ed.draft.access_log))
            .child(toggle(t!("website.error_switch"), ed.draft.error_log)),
    );
    let Some(id) = ed.id else {
        return controls.child(hint(t!("website.create_logs")));
    };
    let logs = signal(Logs::default());
    let owner = Owner::current();
    let live = signal(true);
    let loading = signal(false);
    let failure = signal(None::<String>);
    let loaded = signal(false);
    let errors = signal(false);
    let query = signal(String::new());
    let ban_busy = signal(false);
    let ban_error = signal(None::<String>);
    let ban_notice = signal(None::<SharedString>);
    crate::command_ui::bridge_plain(ban_notice, crate::ui::Tone::Success);
    let ban_preview = signal(None::<(String, String)>);
    let clear_busy = signal(false);
    let clear_error = signal(None::<String>);
    let clear_notice = signal(None::<SharedString>);
    crate::command_ui::bridge_plain(clear_notice, crate::ui::Tone::Success);
    let clear_confirm = signal(false);
    let request_ban = move |ip: String, confirm: bool| {
        if ban_busy.get_untracked() {
            return;
        }
        ban_busy.set(true);
        ban_error.set(None);
        ban_notice.set(None);
        crate::spawn_root(owner, async move {
            let payload = json!({
                "ip": ip,
                "reason": t!("infra6_website_waf_ban_reason"),
                "source": "firewall",
                "confirm": confirm,
            });
            let result: Result<Value, String> =
                crate::api_post_authed("/api/v1/firewall/ip-bans", &payload).await;
            ban_busy.set(false);
            match result {
                Ok(reply) if !confirm => {
                    let plan = reply["plan"].as_str().unwrap_or_default().to_string();
                    ban_preview.set(Some((ip, plan)));
                }
                Ok(reply) => {
                    ban_preview.set(None);
                    let applied = reply["applied"].as_bool().unwrap_or(false);
                    let message = if applied {
                        t!("website.blocked_ban_ok").to_string()
                    } else {
                        t!("website.blocked_ban_pending").to_string()
                    };
                    ban_notice.set(Some(SharedString::from(message)));
                }
                Err(err) => {
                    if !confirm {
                        ban_preview.set(None);
                    }
                    ban_error.set(Some(err));
                }
            }
        });
    };
    let fetch = move || {
        if loading.get_untracked() {
            return;
        }
        loading.set(true);
        crate::spawn_root(owner, async move {
            match crate::api_get_authed(&format!("/api/v1/website/{id}/logs")).await {
                Ok(data) => {
                    logs.set(data);
                    loaded.set(true);
                    failure.set(None);
                }
                Err(e) => failure.set(Some(e)),
            }
            loading.set(false);
        });
    };
    let request_clear = move || {
        if clear_busy.get_untracked() || read_only() {
            return;
        }
        clear_busy.set(true);
        clear_error.set(None);
        clear_notice.set(None);
        crate::spawn_root(owner, async move {
            let result: Result<(), String> =
                crate::api_delete_ok_authed(&format!("/api/v1/website/{id}/logs")).await;
            clear_busy.set(false);
            match result {
                Ok(()) => {
                    clear_confirm.set(false);
                    clear_notice.set(Some(SharedString::from(
                        t!("website.logs_cleared").to_string(),
                    )));
                    fetch();
                }
                Err(err) => clear_error.set(Some(err)),
            }
        });
    };
    fetch();
    set_interval(Duration::from_secs(3), move || {
        if live.get_untracked() {
            fetch();
        }
    });
    controls
        .child(hint(t!("website.log_hint")))
        .child(dynamic(move || failure.get().map(error_state)))
        .child(dynamic(move || {
            let hits = logs.with(Logs::blocked_hits);
            status_badge(t!("website.waf_blocked_hits", n = hits), move || {
                if hits > 0 { Tone::Danger } else { Tone::Muted }
            })
        }))
        .child(dynamic(move || ban_error.get().map(error_state)))
        .child(dynamic(move || clear_error.get().map(error_state)))
        .child(dynamic(move || {
            loaded.get().then(|| {
                logs.with(|data| {
                    blocked_ips_view(
                        &data.blocked_ips,
                        move |ip: String| request_ban(ip, false),
                        ban_busy.get(),
                        read_only(),
                    )
                })
            })
        }))
        .child(when(
            move || ban_preview.get().is_some(),
            move || {
                let st_confirm = request_ban;
                let on_close: Rc<dyn Fn()> = Rc::new(move || {
                    if !ban_busy.get_untracked() {
                        ban_preview.set(None);
                        ban_error.set(None);
                    }
                });
                let cancel = on_close.clone();
                let body = stack()
                    .child(dynamic(move || {
                        let (ip, plan) = ban_preview.get().unwrap_or_default();
                        view()
                            .w_full()
                            .flex_col()
                            .gap(px(8.0))
                            .child(text(nsh_core::t!(
                                "website.blocked_ban_confirm_desc",
                                ip = ip
                            )))
                            .child(
                                text(nsh_core::t!("website.blocked_ban_plan", plan = plan))
                                    .text_size(px(12.0))
                                    .text_color(|| theme().muted_foreground),
                            )
                    }))
                    .child(dynamic(move || ban_error.get().map(error_state)));
                let footer = view()
                    .w_full()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || ban_busy.get(),
                        move || cancel(),
                    ))
                    .child(danger_confirm(
                        move || {
                            if ban_busy.get() {
                                t!("infra4_website_banning")
                            } else {
                                t!("website.blocked_ban_confirm_btn")
                            }
                        },
                        move || ban_busy.get() || read_only(),
                        move || {
                            if let Some((ip, _)) = ban_preview.get_untracked() {
                                st_confirm(ip, true);
                            }
                        },
                    ));
                modal_frame(
                    ModalFrame::new(
                        t!("website.blocked_ban_confirm_title"),
                        460.0,
                        on_close,
                        body,
                    )
                    .badge(t!("dlginfra_badge_danger"), Tone::Danger)
                    .footer(footer),
                )
            },
        ))
        .child(when(
            move || clear_confirm.get(),
            move || {
                let on_close: Rc<dyn Fn()> = Rc::new(move || {
                    if !clear_busy.get_untracked() {
                        clear_confirm.set(false);
                        clear_error.set(None);
                    }
                });
                let cancel = on_close.clone();
                let body = stack()
                    .child(text(t!("website.logs_clear_desc")))
                    .child(inline_alert(t!("website.logs_clear_confirm"), || {
                        Tone::Warning
                    }))
                    .child(dynamic(move || clear_error.get().map(error_state)));
                let footer = view()
                    .w_full()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(button_secondary_state(
                        t!("common.cancel"),
                        move || clear_busy.get(),
                        move || cancel(),
                    ))
                    .child(danger_confirm(
                        move || {
                            if clear_busy.get() {
                                t!("infra4_website_logs_clearing")
                            } else {
                                t!("website.logs_clear_confirm_btn")
                            }
                        },
                        move || clear_busy.get() || read_only(),
                        request_clear,
                    ));
                modal_frame(
                    ModalFrame::new(t!("website.logs_clear_title"), 460.0, on_close, body)
                        .badge(t!("dlginfra_badge_danger"), Tone::Danger)
                        .footer(footer),
                )
            },
        ))
        .child(dynamic(move || {
            loaded.get().then(|| logs.with(traffic_table))
        }))
        .child(toolbar(
            chip_group()
                .child(dynamic(move || {
                    let count = logs.with(|data| data.access.len());
                    pick_chip(
                        format!("{} ({count})", t!("website.access")),
                        move || !errors.get(),
                        move || errors.set(false),
                    )
                }))
                .child(dynamic(move || {
                    let count = logs.with(|data| data.error.len());
                    pick_chip(
                        format!("{} ({count})", t!("website.error")),
                        move || errors.get(),
                        move || errors.set(true),
                    )
                })),
            action_group()
                .child(toggle(t!("website.live"), live))
                .child(button_secondary_state(
                    move || {
                        if loading.get() {
                            t!("website.loading")
                        } else {
                            t!("common.refresh")
                        }
                    },
                    move || loading.get(),
                    fetch,
                ))
                .child(button_secondary_state(
                    t!("website.logs_clear"),
                    move || read_only() || clear_busy.get(),
                    move || clear_confirm.set(true),
                )),
        ))
        .child(text_field(t!("website.filter"), query, move |v| {
            query.set(v)
        }))
        .child(dynamic(move || {
            if !loaded.get() {
                return if loading.get() {
                    loading_state(t!("website.loading"))
                } else {
                    view()
                }
                .into_element();
            }
            let has_match = logs.with(|data| data.match_count(errors.get(), &query.get()) > 0);
            if has_match {
                code_block(move || logs.with(|data| data.filtered(errors.get(), &query.get())))
                    .into_element()
            } else {
                empty_state(
                    t!("infra4_website_logs_empty_title"),
                    Some(t!("infra4_website_logs_empty_desc")),
                    Some(
                        button_secondary_state(
                            t!("infra3_website_clear_search"),
                            move || query.get().trim().is_empty(),
                            move || query.set(String::new()),
                        )
                        .into_element(),
                    ),
                )
                .into_element()
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_draft_validation_matches_server_rules() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            assert!(draft.validate_runtime(80).is_err(), "empty command");
            draft.app_command.set("npm start".into());
            assert!(draft.validate_runtime(80).is_err(), "missing port");
            draft.app_port.set("80".into());
            assert!(draft.validate_runtime(80).is_err(), "port equals listen");
            draft.app_port.set("3000".into());
            assert!(draft.validate_runtime(80).is_ok());
            draft.app_env.set("NODE_ENV=production\nBROKEN".into());
            assert!(draft.validate_runtime(80).is_err(), "bad env line");
            draft
                .app_env
                .set("NODE_ENV=production\nDATABASE_URL=postgres://x?a=b".into());
            assert!(draft.validate_runtime(80).is_ok());
            draft.app_runtime.set("node 20".into());
            assert!(draft.validate_runtime(80).is_err(), "space in runtime");
            draft.app_runtime.set("/usr/local/bin/node".into());
            assert!(draft.validate_runtime(80).is_ok());
            let payload = draft.payload();
            assert_eq!(payload["app"]["command"], "npm start");
            assert_eq!(payload["app"]["port"], 3000);
            assert_eq!(payload["app"]["auto_restart"], true);
        });
    }

    #[test]
    fn blocked_ips_are_parsed_from_site_logs() {
        let logs: Logs = serde_json::from_value(json!({
            "access":[],"error":[],"traffic":{},
            "blocked_ips":[{"ip":"203.0.113.10","hits":3,"last_status":403}]
        }))
        .unwrap();
        assert_eq!(logs.blocked_ips.len(), 1);
        assert_eq!(logs.blocked_ips[0].ip, "203.0.113.10");
        assert_eq!(logs.blocked_ips[0].hits, 3);
        assert_eq!(logs.blocked_ips[0].last_status, 403);
    }

    #[test]
    fn log_filter_switches_streams_without_changing_statistics() {
        let logs: Logs = serde_json::from_value(json!({
            "access":["GET /blog","POST /form","GET /docs"],"error":["timeout"],
            "traffic":{"200":{"requests":2,"bytes":170},"404":{"requests":1,"bytes":10}}
        }))
        .unwrap();
        assert_eq!(logs.filtered(false, "get"), "GET /docs\nGET /blog");
        assert_eq!(logs.filtered(true, "TIME"), "timeout");
        assert_eq!(logs.traffic[&200].bytes, 170);
        assert_eq!(logs.blocked_hits(), 0);
        let blocked: Logs = serde_json::from_value(json!({
            "traffic":{"200":{"requests":98,"bytes":900},"403":{"requests":9,"bytes":10},"405":{"requests":3,"bytes":5}}
        }))
        .unwrap();
        assert_eq!(blocked.blocked_hits(), 12);
    }

    #[test]
    fn waf_test_summary_covers_allow_and_all_rule_keys() {
        crate::with_page_owner(|| {
            assert_eq!(
                waf_test_summary(&WafTestResult {
                    blocked: false,
                    status: 200,
                    rule: String::new(),
                }),
                t!("website.waf_test_pass").to_string()
            );
            for rule in [
                "path_traversal",
                "injection",
                "virtual_patch",
                "method_not_allowed",
                "scanner",
                "ai_bot",
                "query_too_long",
                "unknown",
            ] {
                let summary = waf_test_summary(&WafTestResult {
                    blocked: true,
                    status: 403,
                    rule: rule.into(),
                });
                let label = waf_rule_label(rule);
                assert_eq!(
                    summary,
                    t!("website.waf_test_blocked", status = 403, rule = label).to_string()
                );
            }
            assert_eq!(
                waf_test_summary(&WafTestResult {
                    blocked: true,
                    status: 405,
                    rule: "method_not_allowed".into(),
                }),
                t!(
                    "website.waf_test_blocked",
                    status = 405,
                    rule = waf_rule_label("method_not_allowed")
                )
                .to_string()
            );
        });
    }

    #[test]
    fn editing_preserves_nested_settings_and_normalizes_lists() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            draft.suffixes.set("jpg, png | mp4".into());
            draft.referers.set("cdn.test\n*.test".into());
            draft.proxies.set(vec![
                Proxy {
                    path: "/chat".into(),
                    target: "http://127.0.0.1:8080".into(),
                    websocket: true,
                    ..Default::default()
                }
                .into(),
            ]);
            draft.redirects.set(vec![
                Redirect {
                    path: "/old".into(),
                    target: "/new".into(),
                    code: 302,
                }
                .into(),
            ]);
            draft.error_log.set(false);
            draft.auth_enabled.set(true);
            draft.auth_username.set("webmaster".into());
            let payload = draft.payload();
            assert_eq!(payload["hotlink"]["suffixes"], json!(["jpg", "png", "mp4"]));
            assert_eq!(
                payload["hotlink"]["referers"],
                json!(["cdn.test", "*.test"])
            );
            assert_eq!(payload["proxies"][0]["websocket"], true);
            assert_eq!(payload["redirects"][0]["code"], 302);
            assert_eq!(payload["error_log"], false);
            assert_eq!(payload["app"]["port"], 0);
            assert_eq!(payload["app"]["auto_restart"], true);
            assert_eq!(payload["auth"]["enabled"], true);
            assert_eq!(payload["auth"]["username"], "webmaster");
            assert_eq!(payload["auth"]["password"], "");
            assert!(payload["auth"].get("password_hash").is_none());
            let settings = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(Draft::new(Some(&settings)).payload(), payload);
        });
    }

    #[test]
    fn auth_draft_payload_is_write_only_and_keeps_existing_password() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            draft.auth_enabled.set(true);
            draft.auth_username.set("-bad".into());
            draft.auth_password.set("short".into());
            assert!(draft.validate_auth().is_err(), "bad username");
            draft.auth_username.set("webmaster".into());
            assert_eq!(
                draft.validate_auth().unwrap_err().to_string(),
                t!("website.err_auth_password").to_string()
            );
            draft.auth_password.set(String::new());
            assert_eq!(
                draft.validate_auth().unwrap_err().to_string(),
                t!("website.err_auth_password_required").to_string()
            );
            draft.auth_password.set("long-enough-pass".into());
            assert!(draft.validate_auth().is_ok());
            let payload = draft.payload();
            assert_eq!(payload["auth"]["password"], "long-enough-pass");
            let mut server_response = payload.clone();
            server_response["auth"]["password_hash"] =
                json!("$apr1$abcdefgh$7baUNtevkba5QtA8nxLi2/");
            let settings: Settings = serde_json::from_value(server_response).unwrap();
            let reopened = Draft::new(Some(&settings));
            assert_eq!(reopened.auth_password.get_untracked(), "");
            assert!(reopened.auth_has_hash.get_untracked());
            assert!(
                reopened.validate_auth().is_ok(),
                "blank password keeps hash"
            );
            assert_eq!(reopened.payload()["auth"]["password"], "");
            assert!(reopened.payload()["auth"].get("password_hash").is_none());
        });
    }

    #[test]
    fn access_draft_splits_and_round_trips_rules() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            assert_eq!(draft.payload()["access"], json!({"allow": [], "deny": []}));
            draft
                .access_allow
                .set("192.168.1.0/24, 2001:db8::/32\n10.0.0.1;::1".into());
            draft
                .access_deny
                .set("172.16.0.0/12\n10.0.0.0/8, 2001:db8:1::/48".into());
            let payload = draft.payload();
            assert_eq!(
                payload["access"]["allow"],
                json!(["192.168.1.0/24", "2001:db8::/32", "10.0.0.1", "::1"])
            );
            assert_eq!(
                payload["access"]["deny"],
                json!(["172.16.0.0/12", "10.0.0.0/8", "2001:db8:1::/48"])
            );
            let settings: Settings = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(Draft::new(Some(&settings)).payload(), payload);
        });
    }

    #[test]
    fn waf_and_headers_draft_payload_and_roundtrip() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            let payload = draft.payload();
            assert_eq!(
                payload["waf"],
                json!({
                    "enabled": false,
                    "level": "normal",
                    "block_scanners": false,
                    "block_ai_bots": false,
                    "max_query_len": 0,
                    "max_header_kb": 0,
                })
            );
            assert_eq!(
                payload["rate_limit"],
                json!({
                    "enabled": false,
                    "requests_per_sec": 10,
                    "burst": 20,
                })
            );
            assert_eq!(
                payload["security_headers"],
                json!({
                    "enabled": false,
                    "nosniff": true,
                    "frame": true,
                    "referrer": true,
                    "permissions": true,
                    "csp": false,
                })
            );
            draft.waf_enabled.set(true);
            draft.waf_level.set("strict".into());
            draft.waf_block_scanners.set(true);
            draft.waf_block_ai_bots.set(true);
            draft.waf_query_len.set("2048".into());
            draft.waf_header_kb.set("16".into());
            draft.headers_enabled.set(true);
            draft.headers_nosniff.set(false);
            draft.headers_csp.set(true);
            let payload = draft.payload();
            assert_eq!(payload["waf"]["enabled"], true);
            assert_eq!(payload["waf"]["level"], "strict");
            assert_eq!(payload["waf"]["block_scanners"], true);
            assert_eq!(payload["waf"]["block_ai_bots"], true);
            assert_eq!(payload["waf"]["max_query_len"], 2048);
            assert_eq!(payload["waf"]["max_header_kb"], 16);
            assert_eq!(payload["security_headers"]["enabled"], true);
            assert_eq!(payload["security_headers"]["nosniff"], false);
            assert_eq!(payload["security_headers"]["csp"], true);
            let settings: Settings = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(Draft::new(Some(&settings)).payload(), payload);

            // Older server responses without these blocks fall back to defaults.
            let legacy: Settings =
                serde_json::from_value(json!({"template": "", "access_log": true})).unwrap();
            let reopened = Draft::new(Some(&legacy)).payload();
            assert_eq!(reopened["waf"]["level"], "normal");
            assert_eq!(reopened["waf"]["max_query_len"], 0);
            assert_eq!(
                reopened["rate_limit"],
                json!({
                    "enabled": false,
                    "requests_per_sec": 10,
                    "burst": 20,
                })
            );
            assert_eq!(reopened["security_headers"]["nosniff"], true);
            assert_eq!(reopened["security_headers"]["csp"], false);
        });
    }

    #[test]
    fn rate_limit_draft_payload_and_roundtrip() {
        crate::with_page_owner(|| {
            let draft = Draft::new(None);
            assert_eq!(
                draft.payload()["rate_limit"],
                json!({
                    "enabled": false,
                    "requests_per_sec": 10,
                    "burst": 20,
                })
            );
            draft.rate_limit_enabled.set(true);
            draft.rate_limit_rps.set(" 60 ".into());
            draft.rate_limit_burst.set("0".into());
            let payload = draft.payload();
            assert_eq!(
                payload["rate_limit"],
                json!({
                    "enabled": true,
                    "requests_per_sec": 60,
                    "burst": 0,
                })
            );
            let settings: Settings = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(Draft::new(Some(&settings)).payload(), payload);

            // Invalid numeric input falls back to 0 so the server returns its error code.
            draft.rate_limit_rps.set("bad".into());
            assert_eq!(draft.payload()["rate_limit"]["requests_per_sec"], 0);
        });
    }
}
