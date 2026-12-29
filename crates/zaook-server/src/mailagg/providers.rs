//! 常见邮箱服务商的 IMAP / SMTP / POP3 配置预设（不含凭据）。

use super::model::ProviderPreset;

pub const PROVIDERS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "qq",
        label: "QQ 邮箱",
        imap_host: "imap.qq.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.qq.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.qq.com",
        pop3_port: 995,
        note: "需开启 IMAP/SMTP 服务并使用授权码登录",
    },
    ProviderPreset {
        id: "163",
        label: "网易 163",
        imap_host: "imap.163.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.163.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.163.com",
        pop3_port: 995,
        note: "需使用客户端授权密码",
    },
    ProviderPreset {
        id: "126",
        label: "网易 126",
        imap_host: "imap.126.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.126.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.126.com",
        pop3_port: 995,
        note: "需使用客户端授权密码",
    },
    ProviderPreset {
        id: "yeah",
        label: "网易 Yeah",
        imap_host: "imap.yeah.net",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.yeah.net",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.yeah.net",
        pop3_port: 995,
        note: "需使用客户端授权密码",
    },
    ProviderPreset {
        id: "139",
        label: "中国移动 139",
        imap_host: "imap.139.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.139.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.139.com",
        pop3_port: 995,
        note: "需使用客户端授权码",
    },
    ProviderPreset {
        id: "189",
        label: "中国电信 189",
        imap_host: "imap.189.cn",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.189.cn",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.189.cn",
        pop3_port: 995,
        note: "需使用客户端授权码",
    },
    ProviderPreset {
        id: "sina",
        label: "新浪邮箱",
        imap_host: "imap.sina.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.sina.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.sina.com",
        pop3_port: 995,
        note: "需开启 IMAP/SMTP 服务",
    },
    ProviderPreset {
        id: "gmail",
        label: "Gmail",
        imap_host: "imap.gmail.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.gmail.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.gmail.com",
        pop3_port: 995,
        note: "需开启两步验证并使用应用专用密码；OAuth 暂未支持",
    },
    ProviderPreset {
        id: "icloud",
        label: "iCloud Mail",
        imap_host: "imap.mail.me.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.mail.me.com",
        smtp_port: 587,
        smtp_tls: "starttls",
        pop3_host: "",
        pop3_port: 995,
        note: "需使用应用专用密码",
    },
    ProviderPreset {
        id: "outlook",
        label: "Outlook / Hotmail",
        imap_host: "imap-mail.outlook.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp-mail.outlook.com",
        smtp_port: 587,
        smtp_tls: "starttls",
        pop3_host: "",
        pop3_port: 995,
        note: "OAuth 暂未支持，可使用应用密码",
    },
    ProviderPreset {
        id: "yahoo",
        label: "Yahoo Mail",
        imap_host: "imap.mail.yahoo.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.mail.yahoo.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.mail.yahoo.com",
        pop3_port: 995,
        note: "需使用应用专用密码",
    },
    ProviderPreset {
        id: "yandex",
        label: "Yandex Mail",
        imap_host: "imap.yandex.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.yandex.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.yandex.com",
        pop3_port: 995,
        note: "需使用应用专用密码",
    },
    ProviderPreset {
        id: "feishu",
        label: "飞书邮箱",
        imap_host: "imap.feishu.cn",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.feishu.cn",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "",
        pop3_port: 995,
        note: "需使用邮箱授权码",
    },
    ProviderPreset {
        id: "lark",
        label: "Lark Mail",
        imap_host: "imap.lark-mail.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.lark-mail.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "",
        pop3_port: 995,
        note: "需使用邮箱授权码",
    },
    ProviderPreset {
        id: "alimail",
        label: "阿里企业邮箱",
        imap_host: "imap.qiye.aliyun.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.qiye.aliyun.com",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "pop.qiye.aliyun.com",
        pop3_port: 995,
        note: "需使用客户端授权码",
    },
    ProviderPreset {
        id: "linuxdo",
        label: "LINUX DO Mail",
        imap_host: "imap.linux.do",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.linux.do",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "",
        pop3_port: 995,
        note: "需使用应用专用密码",
    },
    ProviderPreset {
        id: "exchange",
        label: "Exchange / M365（密码模式）",
        imap_host: "outlook.office365.com",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "smtp.office365.com",
        smtp_port: 587,
        smtp_tls: "starttls",
        pop3_host: "",
        pop3_port: 995,
        note: "仅支持基本认证；OAuth 暂未支持，建议启用应用密码",
    },
    ProviderPreset {
        id: "custom",
        label: "自定义服务器",
        imap_host: "",
        imap_port: 993,
        imap_tls: "tls",
        smtp_host: "",
        smtp_port: 465,
        smtp_tls: "tls",
        pop3_host: "",
        pop3_port: 995,
        note: "手动填写主机、端口与加密方式；TLS 默认开启",
    },
];

pub fn find_provider(id: &str) -> Option<&'static ProviderPreset> {
    PROVIDERS.iter().find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_unique_ids_and_valid_configuration() {
        assert!(PROVIDERS.len() >= 15);
        let mut ids = std::collections::HashSet::new();
        for p in PROVIDERS {
            assert!(ids.insert(p.id), "duplicate provider {}", p.id);
            assert!(!p.label.is_empty());
            assert!((1..=65535).contains(&p.imap_port));
            assert!((1..=65535).contains(&p.smtp_port));
            for tls in [&p.imap_tls, &p.smtp_tls] {
                assert!(matches!(*tls, "tls" | "starttls" | "none"));
            }
            if p.id != "custom" {
                assert!(!p.imap_host.is_empty() && !p.smtp_host.is_empty());
            }
            assert!(!p.note.is_empty());
        }
        assert_eq!(find_provider("qq").unwrap().imap_port, 993);
        assert_eq!(find_provider("icloud").unwrap().smtp_tls, "starttls");
        assert!(find_provider("unknown-provider").is_none());
    }
}
