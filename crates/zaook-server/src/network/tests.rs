use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use rust_i18n::t;

use super::{
    collect::{Address, parse_routes},
    connections::{Filter, Protocol, State, parse_connection, scan},
    firewall::{Firewall, FirewallError, execute, iptables_rules},
    firewalld::parse_firewalld,
    nft::parse_nft,
    rules::{RuleError, RuleRequest, valid_service, valid_zone},
    ufw::parse_ufw,
};
use crate::error::AppError;

#[test]
fn routes_decode_little_endian_and_select_lowest_metric_default() {
    let v4 = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT
eth0 0001A8C0 00000000 0001 2 5 100 00FFFFFF 0 0 0
wlan0 00000000 0101A8C0 0003 0 0 50 00000000 0 0 0
eth0 00000000 0100000A 0003 0 0 100 00000000 0 0 0
bad 00000000 not-an-ip";
    let table = parse_routes(v4, "");
    assert_eq!(table.items.len(), 3);
    assert!(table.items[0].is_default);
    assert_eq!(table.items[0].interface, "eth0");
    assert_eq!(table.items[1].gateway.to_string(), "192.168.1.1");
    assert_eq!(table.default_gateway.unwrap().to_string(), "192.168.1.1");
    assert_eq!(table.default_interface.as_deref(), Some("wlan0"));
    let subnet = &table.items[2];
    assert!(!subnet.is_default);
    assert_eq!(subnet.destination.to_string(), "192.168.1.0");
    assert_eq!(subnet.netmask.to_string(), "255.255.255.0");
    assert_eq!(subnet.flags, "0001");
    assert_eq!(
        (subnet.refcnt, subnet.use_count, subnet.metric),
        (2, 5, 100)
    );
}

#[test]
fn ipv6_routes_use_network_order_and_ignore_reject_default() {
    let zero = "00000000000000000000000000000000";
    let v6 = format!(
        "{zero} 00 {zero} 00 {zero} ffffffff 0 0 00200200 lo\n\
         20010db8000000000000000000000000 40 {zero} 00 {zero} 100 0 0 00000001 eth0\n\
         {zero} 00 {zero} 00 fe800000000000000000000000000001 400 0 0 00000003 eth0"
    );
    let table = parse_routes("", &v6);
    assert_eq!(table.default_gateway.unwrap().to_string(), "fe80::1");
    assert_eq!(table.items[0].metric, 1024);
    assert_eq!(table.items[1].destination.to_string(), "2001:db8::");
    assert_eq!(table.items[1].netmask.to_string(), "ffff:ffff:ffff:ffff::");
    assert!(!table.items[2].is_default);
    assert!(parse_routes("", "").default_interface.is_none());
}

#[test]
fn addresses_preserve_prefix_and_interface_scope() {
    let v4 = Address::ipv4(
        u32::from_ne_bytes([192, 0, 2, 1]),
        u32::from_ne_bytes([255, 255, 255, 0]),
    );
    assert_eq!(
        (v4.family, v4.address.as_str(), v4.prefix_len),
        ("ipv4", "192.0.2.1", 24)
    );
    let ip = "fe80::1".parse::<std::net::Ipv6Addr>().unwrap();
    let v6 = Address::ipv6("eth0", ip.octets(), (u128::MAX << 64).to_be_bytes(), 3);
    assert_eq!(
        (v6.family, v6.address.as_str(), v6.prefix_len),
        ("ipv6", "fe80::1%eth0", 64)
    );
    let lo = Address::ipv6("lo", std::net::Ipv6Addr::LOCALHOST.octets(), [255; 16], 0);
    assert_eq!((lo.address.as_str(), lo.prefix_len), ("::1", 128));
}

const LISTEN: &str =
    "0: 0100007F:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000 1000 0 9876543210 1";
const ESTABLISHED: &str = "1: 0200000A:01BB 010200C0:C000 01 0:0 00:0 0 1000 0 456 1";
const TCP6: &str = "2: B80D0120000000000000000001000000:0050 \
     00000000000000000000000001000000:1234 01 0:0 00:0 0 0 0 42 1";
const UDP: &str = "3: 00000000:0035 00000000:0000 07 0:0 00:0 0 0 0 0";

#[test]
fn sockets_decode_both_endpoints_state_and_inode() {
    let listener = parse_connection("tcp", LISTEN).unwrap();
    assert_eq!(listener.state, "LISTEN");
    assert_eq!(listener.local_address.to_string(), "127.0.0.1");
    assert_eq!(listener.local_port, 22);
    assert_eq!(listener.inode, 9876543210);
    let tcp = parse_connection("tcp", ESTABLISHED).unwrap();
    assert_eq!(tcp.state, "ESTABLISHED");
    assert_eq!(tcp.remote_address.to_string(), "192.0.2.1");
    assert_eq!((tcp.local_port, tcp.remote_port), (443, 49152));
    let v6 = parse_connection("tcp6", TCP6).unwrap();
    assert_eq!(v6.local_address.to_string(), "2001:db8::1");
    assert_eq!(v6.remote_address.to_string(), "::1");
    assert_eq!(v6.inode, 42);
    let udp = parse_connection("udp", UDP).unwrap();
    assert_eq!(udp.state, "UNCONN");
    assert_eq!((udp.inode, udp.pid, udp.process), (0, None, None));
    assert!(parse_connection("tcp6", LISTEN).is_none());
    assert!(parse_connection("tcp", "sl local_address rem_address st").is_none());
}

#[test]
fn tcp_state_codes_are_not_collapsed_into_listening() {
    for (code, state) in [
        ("02", "SYN_SENT"),
        ("03", "SYN_RECV"),
        ("04", "FIN_WAIT1"),
        ("05", "FIN_WAIT2"),
        ("06", "TIME_WAIT"),
        ("07", "CLOSE"),
        ("08", "CLOSE_WAIT"),
        ("09", "LAST_ACK"),
        ("0B", "CLOSING"),
        ("0C", "NEW_SYN_RECV"),
    ] {
        let line = LISTEN.replace(" 0A ", &format!(" {code} "));
        assert_eq!(parse_connection("tcp", &line).unwrap().state, state);
    }
}

#[test]
fn connection_filters_order_and_counts_cover_both_families() {
    let tables = |name: &str| {
        Ok(match name {
            "tcp" => format!(
                "{ESTABLISHED}\n{LISTEN}\n{}",
                LISTEN.replace(" 0A ", " 06 ")
            ),
            "tcp6" | "udp6" => TCP6.to_owned(),
            "udp" => UDP.to_owned(),
            _ => unreachable!(),
        })
    };
    let all = scan(Filter::default(), tables, true).unwrap();
    assert_eq!(all.summary.total, 6);
    assert_eq!(all.summary.listen, 3);
    assert_eq!(all.summary.established, 2);
    assert_eq!(all.summary.other, 1);
    assert_eq!(all.items[0].local_port, 22);
    assert_eq!(all.items[1].protocol, "udp");
    assert_eq!(all.items[2].protocol, "udp6");
    let filtered = |state, protocol| scan(Filter { state, protocol }, tables, true).unwrap();
    let listeners = filtered(State::Listen, Protocol::Udp);
    assert_eq!(listeners.summary.total, 2);
    assert!(listeners.items.iter().all(|c| c.state == "UNCONN"));
    let established = filtered(State::Established, Protocol::Tcp);
    assert_eq!(established.summary.total, 2);
    assert_eq!(established.items[1].protocol, "tcp6");
    assert_eq!(filtered(State::Listen, Protocol::Tcp).summary.total, 1);
    assert_eq!(filtered(State::Established, Protocol::Udp).summary.total, 0);
    let counts = scan(Filter::default(), tables, false).unwrap();
    assert!(counts.items.is_empty());
    assert_eq!(counts.summary.total, all.summary.total);
}

#[test]
fn firewall_probe_prefers_supported_tools_in_order() {
    let tools = ["ufw", "firewall-cmd", "nft", "iptables"];
    for (i, expected) in ["ufw", "firewalld", "nftables", "iptables", "none"]
        .into_iter()
        .enumerate()
    {
        let tool = Firewall::probe(|name| tools[i..].contains(&name).then(|| PathBuf::from(name)));
        assert_eq!(tool.name(), expected);
    }
}

#[test]
fn ufw_status_preserves_real_numbers_and_falls_back_to_verbose() {
    let verbose = "Status: active\nLogging: on (low)\nTo Action From\n-- ------ ----\n\
                   22/tcp ALLOW IN Anywhere\n80,443/tcp ALLOW Anywhere\n\
                   22/tcp (v6) ALLOW IN Anywhere (v6)";
    let numbered = "Status: active\n[ 1] 22/tcp ALLOW IN Anywhere\n\
                    [ 2] 80,443/tcp ALLOW Anywhere\n[10] 22/tcp (v6) ALLOW IN Anywhere (v6)\n\
                    [11] 53/udp DENY OUT 192.0.2.0/24";
    let (active, rules) = parse_ufw(verbose, numbered).unwrap();
    assert!(active);
    assert_eq!(rules.len(), 4);
    assert_eq!(rules[0].id, "1");
    assert_eq!(rules[0].action, "ALLOW");
    assert_eq!(rules[0].direction.as_deref(), Some("IN"));
    assert_eq!(rules[1].port.as_deref(), Some("80,443"));
    assert_eq!(rules[1].direction, None);
    assert_eq!(rules[2].id, "10");
    assert_eq!(rules[2].protocol.as_deref(), Some("tcp"));
    assert!(rules[2].raw.contains("(v6)"));
    assert_eq!(rules[3].source.as_deref(), Some("192.0.2.0/24"));
    assert_eq!(rules[3].direction.as_deref(), Some("OUT"));
    let (_, fallback) = parse_ufw(verbose, "").unwrap();
    assert_eq!(fallback.len(), 3);
    assert!(fallback.iter().all(|rule| rule.id.is_empty()));
    let (active, rules) = parse_ufw("Status: inactive\n", "").unwrap();
    assert!(!active && rules.is_empty());
    assert!(parse_ufw("permission denied", "").is_none());
}

#[test]
fn iptables_preserves_policy_and_rule_lines() {
    let rules = iptables_rules("-P INPUT ACCEPT\n\n-A INPUT -p tcp -j DROP\n");
    assert_eq!(rules[0].action, "ACCEPT");
    assert_eq!(rules[1].action, "DROP");
    assert_eq!(rules[1].raw, "-A INPUT -p tcp -j DROP");
}

fn rule(action: &str, port: Option<&str>) -> RuleRequest {
    RuleRequest {
        action: action.to_owned(),
        port: port.map(str::to_owned),
        confirm: Some(true),
        ..Default::default()
    }
}

fn args(body: &RuleRequest) -> Result<Vec<String>, RuleError> {
    let tool = Firewall::Ufw("/usr/sbin/ufw".into());
    let mut commands = body.commands(&tool)?;
    assert_eq!(commands.len(), 1);
    let (bin, args) = commands.pop().unwrap();
    assert_eq!(bin, Path::new("/usr/sbin/ufw"));
    Ok(args)
}

#[test]
fn ufw_builds_separate_arguments_for_ports_protocols_and_sources() {
    assert_eq!(
        args(&rule("allow", Some("22"))).unwrap(),
        ["allow", "22/tcp"]
    );
    let mut body = rule("deny", Some("8000:8100"));
    body.protocol = Some("udp".into());
    assert_eq!(args(&body).unwrap(), ["deny", "8000:8100/udp"]);
    body.source = Some("2001:db8::/64".into());
    assert_eq!(
        args(&body).unwrap(),
        [
            "deny",
            "from",
            "2001:db8::/64",
            "to",
            "any",
            "port",
            "8000:8100",
            "proto",
            "udp"
        ]
    );
    let mut reject = rule("reject", Some("80,443"));
    reject.source = Some("192.0.2.0/24".into());
    assert_eq!(
        args(&reject).unwrap(),
        [
            "reject",
            "from",
            "192.0.2.0/24",
            "to",
            "any",
            "port",
            "80,443",
            "proto",
            "tcp"
        ]
    );
    let mut any = rule("allow", Some("65535"));
    any.protocol = Some("any".into());
    assert_eq!(args(&any).unwrap(), ["allow", "65535"]);
    any.source = Some("::1".into());
    assert_eq!(
        args(&any).unwrap(),
        ["allow", "from", "::1", "to", "any", "port", "65535"]
    );
}

#[test]
fn ufw_rejects_invalid_operands_and_non_numeric_deletion() {
    assert_eq!(args(&rule("allow", None)), Err(RuleError::Invalid));
    assert_eq!(args(&rule("reset", None)), Err(RuleError::Invalid));
    for port in [
        "", "0", "65536", "+22", "80;", "-1", "1:0", "22:", "2:1", "1:2:3", "80,,443", "80,65536",
    ] {
        assert_eq!(
            args(&rule("allow", Some(port))),
            Err(RuleError::Invalid),
            "{port}"
        );
    }
    let mut body = rule("allow", Some("1"));
    for source in [
        "any",
        "face",
        "1.2.3.4/33",
        "::/129",
        "1.2.3.4/",
        "1.2.3.4/1/2",
        "256.0.0.1",
        "::1%eth0",
        "127.0.0.1;id",
        "10.0.0.1 to any",
        "--force",
        "2001:::1",
    ] {
        body.source = Some(source.into());
        assert_eq!(args(&body), Err(RuleError::Invalid), "{source}");
    }
    body.source = Some(format!("::1/{}1", "0".repeat(64)));
    assert_eq!(args(&body), Err(RuleError::Invalid));
    body.source = None;
    body.protocol = Some("icmp".into());
    assert_eq!(args(&body), Err(RuleError::Invalid));
    let mut delete = rule("delete", None);
    assert_eq!(args(&delete), Err(RuleError::Invalid));
    for id in ["", "0", "-1", "+2", "2 3", "4;id"] {
        delete.id = Some(id.into());
        assert_eq!(args(&delete), Err(RuleError::Invalid));
    }
    delete.id = Some("12".into());
    assert_eq!(args(&delete).unwrap(), ["--force", "delete", "12"]);
}

#[test]
fn confirmation_precedes_backend_and_action_checks() {
    for action in ["enable", "disable"] {
        let mut body = rule(action, None);
        assert_eq!(args(&body).unwrap(), ["--force", action]);
        for tool in [
            Firewall::Nftables("nft".into()),
            Firewall::Iptables("iptables".into()),
            Firewall::None,
        ] {
            assert_eq!(body.commands(&tool).unwrap_err(), RuleError::Unsupported);
        }
        for confirm in [None, Some(false)] {
            body.confirm = confirm;
            assert_eq!(args(&body), Err(RuleError::Confirmation));
            assert_eq!(
                body.commands(&Firewall::None).unwrap_err(),
                RuleError::Confirmation
            );
        }
    }
}

#[test]
fn nft_tracks_tables_chains_and_handles_but_not_policies_or_sets() {
    let rules = parse_nft(
        r#"table inet Filter { # handle 1
        set clients {
            type ipv4_addr
            elements = { 192.0.2.1, 192.0.2.2 }
        }
        chain input { # handle 2
            type filter hook input priority filter; policy drop;
            iifname "eth0" ip saddr 192.0.2.0/24 tcp dport 22 accept # handle 19
            oif 2 udp dport { 53, 123 } counter drop # handle 21
        }
        chain forward {
            policy accept;
            oifname "eth1" iif 3 tcp dport 8000-8100 jump MyChain
        }
    }
    table ip foo {
        chain output {
            oifname "lo" tcp dport 80-90 reject with tcp reset # handle 7
        }
    }"#,
    );
    assert_eq!(rules.len(), 4);
    let first = &rules[0];
    assert_eq!(first.table.as_deref(), Some("Filter"));
    assert_eq!(first.chain.as_deref(), Some("input"));
    assert_eq!(first.id, "19");
    assert_eq!(first.action, "accept");
    assert_eq!(first.direction.as_deref(), Some("in"));
    assert_eq!(first.source.as_deref(), Some("192.0.2.0/24"));
    assert_eq!(first.protocol.as_deref(), Some("tcp"));
    assert_eq!(first.port.as_deref(), Some("22"));
    assert_eq!(
        first.raw,
        r#"iifname "eth0" ip saddr 192.0.2.0/24 tcp dport 22 accept"#
    );
    assert_eq!(rules[1].action, "drop");
    assert_eq!(rules[1].direction.as_deref(), Some("out"));
    assert_eq!(rules[1].protocol.as_deref(), Some("udp"));
    assert_eq!(rules[1].port.as_deref(), Some("53,123"));
    assert_eq!(rules[2].chain.as_deref(), Some("forward"));
    assert_eq!(rules[2].table.as_deref(), Some("Filter"));
    assert_eq!(rules[2].action, "jump mychain");
    assert_eq!(rules[2].direction.as_deref(), Some("in"));
    assert_eq!(rules[2].port.as_deref(), Some("8000-8100"));
    assert!(rules[2].id.is_empty());
    assert_eq!(rules[3].table.as_deref(), Some("foo"));
    assert_eq!(rules[3].chain.as_deref(), Some("output"));
    assert_eq!(rules[3].action, "reject");
    assert_eq!(rules[3].port.as_deref(), Some("80-90"));
    assert_eq!(rules[3].id, "7");
}

#[test]
fn nft_distinguishes_source_ports_and_protocol_matches() {
    let rules = parse_nft(
        r#"table inet f {
        chain c {
            ip6 saddr 2001:db8::/64 meta l4proto icmpv6 goto V6
            tcp sport 443 return
            saddr 10.0.0.1 ip protocol icmp continue
            udp dport {80,443} queue num 1
        }
    }"#,
    );
    assert_eq!(rules[0].action, "goto v6");
    assert_eq!(rules[0].source.as_deref(), Some("2001:db8::/64"));
    assert_eq!(rules[0].protocol.as_deref(), Some("icmpv6"));
    assert_eq!(rules[1].action, "return");
    assert_eq!(rules[1].protocol.as_deref(), Some("tcp"));
    assert_eq!(rules[1].port, None);
    assert_eq!(rules[2].source.as_deref(), Some("10.0.0.1"));
    assert_eq!(rules[2].protocol.as_deref(), Some("icmp"));
    assert_eq!(rules[2].action, "continue");
    assert_eq!(rules[3].port.as_deref(), Some("80,443"));
    assert_eq!(rules[3].action, "queue");
}

#[test]
fn nft_ignores_keywords_in_quoted_text_and_preserves_unknown_rules() {
    let rules = parse_nft(
        r#"table inet f {
        chain c {
            # ignore this
            counter log prefix "test drop iif tcp dport 123 " accept # handle 42
            counter packets 1 bytes 80 comment "foo # handle 123"
        }
    }"#,
    );
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].action, "accept");
    assert_eq!(rules[0].id, "42");
    assert_eq!(rules[0].direction, None);
    assert_eq!(rules[0].port, None);
    assert_eq!(rules[0].protocol, None);
    assert_eq!(rules[1].action, "rule");
    assert!(rules[1].id.is_empty());
    assert!(rules[1].raw.ends_with(r#""foo # handle 123""#));
}

#[tokio::test]
async fn nft_status_preserves_raw_with_and_without_handle_support() {
    let tool = Firewall::Nftables("/usr/sbin/nft".into());
    for handles in [true, false] {
        let suffix = if handles { " # handle 123" } else { "" };
        let raw = format!("table ip f {{\nchain c {{\ntcp dport 22 accept{suffix}\n}}\n}}\n");
        let mut calls = 0;
        let status = tool
            .status_with(async |bin, args| {
                assert_eq!(bin, Path::new("/usr/sbin/nft"));
                calls += 1;
                if calls == 1 {
                    assert_eq!(args, ["-a", "list", "ruleset"]);
                    if !handles {
                        return Err(FirewallError::Command("unknown option".into()));
                    }
                } else {
                    assert_eq!(args, ["list", "ruleset"]);
                }
                Ok(raw.clone())
            })
            .await;
        let status = serde_json::to_value(status).unwrap();
        assert_eq!(calls, if handles { 1 } else { 2 });
        assert_eq!(status["raw"], raw);
        assert_eq!(status["rules"][0]["id"], if handles { "123" } else { "" });
        assert_eq!(status["active"], true);
        assert_eq!(status["can_manage"], false);
    }
}

#[test]
fn firewalld_parses_ports_services_and_sources_in_listing_order() {
    let rules = parse_firewalld(
        "public (active)
  target: default
  interfaces: eth0
  sources: 1.2.3.0/24 2001:db8::/64
  services: ssh dhcpv6-client
  ports: 22/tcp 80/udp,443/udp,, 8000-8100/udp
  forward-ports: port=8080:proto=tcp:toport=80",
    );
    assert_eq!(rules.len(), 8);
    assert!(rules.iter().all(|rule| rule.action == "allow"));
    assert_eq!(rules[0].id, "source:1.2.3.0/24");
    assert_eq!(rules[0].raw, "source 1.2.3.0/24");
    assert_eq!(rules[1].source.as_deref(), Some("2001:db8::/64"));
    assert_eq!(rules[2].id, "service:ssh");
    assert_eq!(rules[2].raw, "service ssh");
    assert_eq!(rules[2].port, None);
    assert_eq!(rules[2].protocol, None);
    assert_eq!(rules[3].id, "service:dhcpv6-client");
    assert_eq!(rules[4].id, "port:22/tcp");
    assert_eq!(rules[4].raw, "22/tcp");
    assert_eq!(rules[4].port.as_deref(), Some("22"));
    assert_eq!(rules[4].protocol.as_deref(), Some("tcp"));
    assert_eq!(rules[5].id, "port:80/udp");
    assert_eq!(rules[6].id, "port:443/udp");
    assert_eq!(rules[7].port.as_deref(), Some("8000-8100"));
    assert_eq!(rules[7].protocol.as_deref(), Some("udp"));
}

#[test]
fn firewalld_rich_rules_preserve_delete_keys_and_stop_at_next_field() {
    let accept = r#"rule family="ipv6" source address="2001:db8::/64" port port="80-90" protocol="tcp" accept"#;
    let rules = parse_firewalld(&format!(
        r#"public
  rich rules:
    {accept}
    rule family="ipv4" source address="10.0.0.1" reject
    rule port port="53" protocol="udp" drop
    rule log prefix="test drop here"
  forward: yes
    rule reject
  ports: 443/tcp
  rich rules:
other
    rule drop"#
    ));
    assert_eq!(rules.len(), 5);
    assert_eq!(rules[0].id, format!("rich:{accept}"));
    assert_eq!(rules[0].raw, accept);
    assert_eq!(rules[0].action, "allow");
    assert_eq!(rules[0].source.as_deref(), Some("2001:db8::/64"));
    assert_eq!(rules[0].protocol.as_deref(), Some("tcp"));
    assert_eq!(rules[0].port.as_deref(), Some("80-90"));
    assert_eq!(rules[1].action, "reject");
    assert_eq!(rules[1].source.as_deref(), Some("10.0.0.1"));
    assert_eq!(rules[2].action, "deny");
    assert_eq!(rules[2].port.as_deref(), Some("53"));
    assert_eq!(rules[2].protocol.as_deref(), Some("udp"));
    assert_eq!(rules[3].action, "allow");
    assert_eq!(rules[4].id, "port:443/tcp");
}

const FIREWALL_CMD: &str = "/opt/tools/firewall-cmd";

fn firewalld() -> Firewall {
    Firewall::Firewalld(FIREWALL_CMD.into())
}

#[tokio::test]
async fn firewalld_status_lists_only_a_running_daemon() {
    for running in [true, false] {
        let mut calls = 0;
        let status = firewalld()
            .status_with(async |bin, args| {
                assert_eq!(bin, Path::new(FIREWALL_CMD));
                calls += 1;
                match args {
                    ["--state"] if running => Ok("running\n".into()),
                    ["--state"] => Err(FirewallError::Command("not running".into())),
                    ["--get-zones"] => Ok("public work".into()),
                    ["--get-default-zone"] => Ok("public\n".into()),
                    ["--zone=public", "--list-all"] if running => Ok("ports: 443/tcp\n".into()),
                    _ => panic!("unexpected command {args:?}"),
                }
            })
            .await;
        let status = serde_json::to_value(status).unwrap();
        assert_eq!(status["can_manage"], true);
        assert_eq!(status["active"], running);
        assert_eq!(status["zone"], "public");
        assert_eq!(status["zones"], serde_json::json!(["public", "work"]));
        if running {
            assert_eq!(calls, 4);
            assert_eq!(status["message"], t!("network.firewall_active").as_ref());
            assert_eq!(status["raw"], "ports: 443/tcp\n");
            assert_eq!(status["rules"][0]["id"], "port:443/tcp");
        } else {
            assert_eq!(calls, 3);
            assert!(status["raw"].is_null());
            assert_eq!(status["message"], t!("network.firewall_inactive").as_ref());
            assert_eq!(status["rules"], serde_json::json!([]));
        }
    }
}

#[tokio::test]
async fn firewalld_uses_requested_zone_and_filters_zone_list() {
    let raw = "work (active)\n  services: ssh\n";
    let status = firewalld()
        .status_in_zone_with(Some("work"), async |_, args| match args {
            ["--state"] => Ok("running".into()),
            ["--get-zones"] => Ok("public work\tpublic bad/name\n.. work dmz_2".into()),
            ["--zone=work", "--list-all"] => Ok(raw.into()),
            _ => panic!("unexpected command {args:?}"),
        })
        .await;
    let status = serde_json::to_value(status).unwrap();
    assert_eq!(status["zone"], "work");
    assert_eq!(
        status["zones"],
        serde_json::json!(["public", "work", "dmz_2"])
    );
    assert_eq!(status["raw"], raw);
    assert_eq!(status["rules"][0]["id"], "service:ssh");
}

#[tokio::test]
async fn firewalld_zone_lookup_failure_falls_back_to_listing_header() {
    for (header, expected) in [
        ("home (active)", Some("home")),
        ("bad/name", None),
        ("", None),
    ] {
        let status = firewalld()
            .status_with(async |_, args| match args {
                ["--state"] => Ok("running".into()),
                ["--get-zones" | "--get-default-zone"] => {
                    Err(FirewallError::Command("failed".into()))
                }
                ["--list-all"] => Ok(format!("{header}\n  ports: 22/tcp")),
                _ => panic!("unexpected command {args:?}"),
            })
            .await;
        let status = serde_json::to_value(status).unwrap();
        assert_eq!(status["zone"].as_str(), expected);
        assert_eq!(status["zones"], serde_json::json!([]));
        assert_eq!(status["rules"][0]["id"], "port:22/tcp");
        assert_eq!(status["message"], t!("network.firewall_active").as_ref());
    }
}

#[tokio::test]
async fn firewall_zone_query_is_only_validated_for_firewalld() {
    use axum::extract::Query;
    let Query(query) =
        Query::<super::FirewallQuery>::try_from_uri(&"/?zone=bad%2Fzone".parse().unwrap()).unwrap();
    let zone = query.zone.as_deref();
    assert_eq!(zone, Some("bad/zone"));
    assert!(matches!(
        firewalld().status_in_zone(zone).await,
        Err(RuleError::Invalid)
    ));
    let status = serde_json::to_value(Firewall::None.status_in_zone(zone).await.unwrap()).unwrap();
    assert_eq!(status.get("zone"), Some(&serde_json::Value::Null));
    assert_eq!(status["zones"], serde_json::json!([]));
    assert!(
        Query::<super::FirewallQuery>::try_from_uri(&"/?zone=a&zone=b".parse().unwrap()).is_err()
    );
}

#[tokio::test]
async fn firewalld_read_failure_keeps_management_available() {
    let status = firewalld()
        .status_with(async |_, args| match args {
            ["--state"] => Ok("running".into()),
            ["--get-zones"] => Ok("public".into()),
            ["--get-default-zone"] => Ok("../invalid".into()),
            ["--list-all"] => Err(FirewallError::Command("permission denied".into())),
            _ => panic!("unexpected command {args:?}"),
        })
        .await;
    let status = serde_json::to_value(status).unwrap();
    assert_eq!(status["can_manage"], true);
    assert_eq!(status["active"], true);
    assert!(
        status["message"]
            .as_str()
            .unwrap()
            .contains("permission denied")
    );
}

// 永久变更的每个操作数都必须是单个参数，最后且仅最后一次重载。
fn modifications(body: &RuleRequest) -> Result<Vec<String>, RuleError> {
    let tool = firewalld();
    let mut commands = body.commands(&tool)?;
    assert!(
        commands
            .iter()
            .all(|(bin, _)| *bin == Path::new(FIREWALL_CMD))
    );
    let (_, reload) = commands.pop().unwrap();
    assert_eq!(reload, ["--reload"]);
    Ok(commands
        .into_iter()
        .map(|(_, mut args)| {
            assert_eq!(args.len(), if body.zone.is_some() { 3 } else { 2 });
            assert_eq!(args[0], "--permanent");
            if let Some(zone) = &body.zone {
                assert_eq!(args[1], format!("--zone={zone}"));
            }
            args.pop().unwrap()
        })
        .collect())
}

#[test]
fn firewalld_names_are_bounded_ascii_identifiers() {
    for name in ["a", "Zone_1", "dhcpv6-client", &"x".repeat(32)] {
        assert!(valid_zone(name) && valid_service(name), "{name:?}");
    }
    for name in [
        "",
        &"x".repeat(33),
        "a b",
        "x/y",
        "..",
        "a.b",
        "中文",
        "ssh\n",
        "x=y",
    ] {
        assert!(!valid_zone(name) && !valid_service(name), "{name:?}");
        let mut body = rule("allow", Some("22"));
        body.zone = Some(name.into());
        assert_eq!(modifications(&body), Err(RuleError::Invalid));
        let mut body = rule("add-service", None);
        body.service = Some(name.into());
        assert_eq!(modifications(&body), Err(RuleError::Invalid));
    }
}

#[test]
fn firewalld_adds_services_with_or_without_zone() {
    let mut body: RuleRequest =
        serde_json::from_str(r#"{"action":"add-service","service":"http","confirm":true}"#)
            .unwrap();
    assert_eq!(body.action(), "add-service");
    assert_eq!(modifications(&body).unwrap(), ["--add-service=http"]);
    assert_eq!(args(&body), Err(RuleError::Unsupported));
    body.zone = Some("work".into());
    assert_eq!(modifications(&body).unwrap(), ["--add-service=http"]);
    assert_eq!(args(&body), Err(RuleError::Invalid));
    body.confirm = None;
    assert_eq!(modifications(&body), Err(RuleError::Confirmation));
}

#[test]
fn firewalld_scopes_ports_rich_rules_and_deletions_but_not_reload() {
    let mut body = rule("allow", Some("443"));
    body.zone = Some("work".into());
    assert_eq!(modifications(&body).unwrap(), ["--add-port=443/tcp"]);
    assert_eq!(args(&body), Err(RuleError::Invalid));
    body.source = Some("192.0.2.1".into());
    body.port = Some("80,443".into());
    assert_eq!(
        modifications(&body).unwrap(),
        [
            r#"--add-rich-rule=rule family="ipv4" source address="192.0.2.1" port port="80" protocol="tcp" accept"#,
            r#"--add-rich-rule=rule family="ipv4" source address="192.0.2.1" port port="443" protocol="tcp" accept"#,
        ]
    );
    let mut delete = rule("delete", None);
    delete.zone = Some("work".into());
    delete.id = Some("service:ssh".into());
    assert_eq!(modifications(&delete).unwrap(), ["--remove-service=ssh"]);
    assert_eq!(args(&delete), Err(RuleError::Invalid));
}

#[test]
fn firewalld_rejects_mixed_service_and_rule_operands() {
    assert_eq!(
        modifications(&rule("add-service", None)),
        Err(RuleError::Invalid)
    );
    for field in ["port", "protocol", "source", "id"] {
        let mut request =
            serde_json::json!({"action":"add-service","service":"ssh","confirm":true});
        request[field] = serde_json::json!("22");
        let body = serde_json::from_value(request).unwrap();
        assert_eq!(modifications(&body), Err(RuleError::Invalid), "{field}");
    }
    for action in ["allow", "deny", "reject", "delete", "enable", "disable"] {
        let mut body = rule(
            action,
            match action {
                "allow" | "deny" | "reject" => Some("22"),
                _ => None,
            },
        );
        if action == "delete" {
            body.id = Some("service:ssh".into());
        }
        body.service = Some("ssh".into());
        assert_eq!(modifications(&body), Err(RuleError::Invalid), "{action}");
        if matches!(action, "enable" | "disable") {
            body.service = None;
            body.zone = Some("work".into());
            assert_eq!(modifications(&body), Err(RuleError::Invalid), "{action}");
        }
    }
}

#[test]
fn firewalld_allows_simple_ports_and_translates_ranges() {
    assert_eq!(
        modifications(&rule("allow", Some("22"))).unwrap(),
        ["--add-port=22/tcp"]
    );
    let mut body = rule("allow", Some("8000:8100"));
    body.protocol = Some("udp".into());
    assert_eq!(modifications(&body).unwrap(), ["--add-port=8000-8100/udp"]);
}

#[test]
fn firewalld_deny_and_reject_never_open_ports() {
    for (action, verdict) in [("deny", "drop"), ("reject", "reject")] {
        let body = rule(action, Some("80:90"));
        assert_eq!(
            modifications(&body).unwrap(),
            [format!(
                r#"--add-rich-rule=rule family="ipv4" port port="80-90" protocol="tcp" {verdict}"#
            )]
        );
    }
}

#[test]
fn firewalld_source_rules_select_family_and_verdict() {
    let mut allow = rule("allow", Some("443"));
    allow.source = Some("2001:db8::/64".into());
    assert_eq!(
        modifications(&allow).unwrap(),
        [
            r#"--add-rich-rule=rule family="ipv6" source address="2001:db8::/64" port port="443" protocol="tcp" accept"#
        ]
    );
    let mut deny = rule("deny", Some("53"));
    deny.source = Some("192.0.2.1".into());
    deny.protocol = Some("udp".into());
    assert_eq!(
        modifications(&deny).unwrap(),
        [
            r#"--add-rich-rule=rule family="ipv4" source address="192.0.2.1" port port="53" protocol="udp" drop"#
        ]
    );
}

#[test]
fn firewalld_splits_port_lists_and_omits_any_protocol() {
    let mut body = rule("allow", Some("80,443:444"));
    assert_eq!(
        modifications(&body).unwrap(),
        [
            r#"--add-rich-rule=rule family="ipv4" port port="80" protocol="tcp" accept"#,
            r#"--add-rich-rule=rule family="ipv4" port port="443-444" protocol="tcp" accept"#,
        ]
    );
    body.protocol = Some("any".into());
    body.source = Some("::1".into());
    assert_eq!(
        modifications(&body).unwrap(),
        [
            r#"--add-rich-rule=rule family="ipv6" source address="::1" port port="80" accept"#,
            r#"--add-rich-rule=rule family="ipv6" source address="::1" port port="443-444" accept"#,
        ]
    );
    let mut single = rule("allow", Some("80"));
    single.protocol = Some("any".into());
    assert_eq!(
        modifications(&single).unwrap(),
        [r#"--add-rich-rule=rule family="ipv4" port port="80" accept"#]
    );
}

#[test]
fn firewalld_deletes_by_exact_listed_id() {
    let rules = parse_firewalld(
        r#"ports: 22/tcp 8000-8100/udp
services: dhcpv6-client
sources: 2001:db8::/64
rich rules:
    rule family="ipv4" source address="192.0.2.1" log prefix="test a; b" drop"#,
    );
    let expected = [
        "--remove-port=22/tcp",
        "--remove-port=8000-8100/udp",
        "--remove-service=dhcpv6-client",
        "--remove-source=2001:db8::/64",
        r#"--remove-rich-rule=rule family="ipv4" source address="192.0.2.1" log prefix="test a; b" drop"#,
    ];
    assert_eq!(rules.len(), expected.len());
    for (listed, arg) in rules.into_iter().zip(expected) {
        let mut body = rule("delete", None);
        body.id = Some(listed.id);
        assert_eq!(modifications(&body).unwrap(), [arg]);
    }
}

#[test]
fn firewalld_rejects_invalid_deletion_keys() {
    let mut body = rule("delete", None);
    assert_eq!(modifications(&body), Err(RuleError::Invalid));
    for id in [
        "",
        "22",
        "unknown:22",
        "port:",
        "port:22",
        "port:0/tcp",
        "port:90-80/tcp",
        "port:22/TCP",
        "port:22/tcp;id",
        "port:22/tcp/udp",
        "port:22/",
        "port:22/t1",
        "service:",
        "service:../ssh",
        "service:ssh --reload",
        "service:a;b",
        "source:",
        "source:1.2.3.4/33",
        "source:--reload",
        "rich:",
        "rich:  ",
        "rich:rule\naccept",
        "rich:rule\rreject",
        "rich:rule\0drop",
    ] {
        body.id = Some(id.into());
        assert_eq!(modifications(&body), Err(RuleError::Invalid), "{id:?}");
    }
    for (prefix, limit) in [("port:1/", 62), ("rich:rule ", 507)] {
        body.id = Some(format!("{prefix}{}", "a".repeat(limit)));
        assert!(modifications(&body).is_ok());
        body.id.as_mut().unwrap().push('a');
        assert_eq!(modifications(&body), Err(RuleError::Invalid));
    }
}

#[test]
fn firewalld_service_changes_use_only_systemctl() {
    for action in ["enable", "disable"] {
        let tool = firewalld();
        let commands = rule(action, None).commands(&tool).unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].0, Path::new("/usr/bin/systemctl"));
        assert_eq!(commands[0].1, [action, "--now", "firewalld"]);
    }
}

#[test]
fn firewalld_validates_all_operands_before_building_commands() {
    for port in [
        "", "0", "80,65536", "90:80", "1-2", "22/udp", "80,,443", "1;id",
    ] {
        assert_eq!(
            modifications(&rule("allow", Some(port))),
            Err(RuleError::Invalid)
        );
    }
    let mut body = rule("deny", Some("80"));
    body.protocol = Some("icmp".into());
    assert_eq!(modifications(&body), Err(RuleError::Invalid));
    body.protocol = None;
    for source in [
        "::/129",
        "10.0.0.0/33",
        "1.2.3.4\" accept",
        &format!("::/{}1", "0".repeat(64)),
    ] {
        body.source = Some(source.into());
        assert_eq!(modifications(&body), Err(RuleError::Invalid));
    }
    body.source = None;
    body.id = Some("port:22/tcp".into());
    assert_eq!(modifications(&body), Err(RuleError::Invalid));
    for action in ["enable", "disable", "delete"] {
        body.action = action.into();
        assert_eq!(modifications(&body), Err(RuleError::Invalid));
    }
    assert!(
        serde_json::from_str::<RuleRequest>(
            r#"{"action":"enable","confirm":true,"path":"/tmp/other"}"#
        )
        .is_err()
    );
}

#[test]
fn firewall_api_errors_follow_confirmation_backend_then_validation() {
    let mut body = rule("invalid", None);
    let nft = Firewall::Nftables("/usr/sbin/nft".into());
    let error = |body: &RuleRequest, tool: &Firewall| {
        let error = AppError::from(body.commands(tool).unwrap_err());
        (error.status(), error.code())
    };
    for confirm in [None, Some(false)] {
        body.confirm = confirm;
        for tool in [&nft, &firewalld()] {
            assert_eq!(
                error(&body, tool),
                (StatusCode::CONFLICT, "confirm_required")
            );
        }
    }
    body.confirm = Some(true);
    assert_eq!(
        error(&body, &nft),
        (StatusCode::CONFLICT, "firewall_unsupported")
    );
    assert_eq!(
        error(&body, &firewalld()),
        (StatusCode::BAD_REQUEST, "firewall_invalid_rule")
    );
}

#[tokio::test]
async fn firewalld_stops_on_first_failure_including_reload() {
    let tool = firewalld();
    for fail_at in 1..=3 {
        let commands = rule("allow", Some("80,443")).commands(&tool).unwrap();
        let mut calls = 0;
        let error = execute(commands, async |_, args| {
            calls += 1;
            assert_eq!(
                args[0],
                if calls == 3 {
                    "--reload"
                } else {
                    "--permanent"
                }
            );
            if calls == fail_at {
                Err(FirewallError::Command("permission denied".into()))
            } else {
                Ok("success".into())
            }
        })
        .await
        .unwrap_err();
        assert_eq!(calls, fail_at);
        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(error.code(), "network_command_failed");
        let AppError::Api {
            detail: Some(detail),
            ..
        } = error
        else {
            panic!("missing command detail")
        };
        assert_eq!(detail["stderr"], "permission denied");
    }
}

#[test]
fn connection_query_rejects_invalid_values() {
    use axum::extract::Query;

    for uri in [
        "/",
        "/?state=listen",
        "/?protocol=tcp&state=established",
        "/?protocol=all&state=all",
    ] {
        assert!(Query::<Filter>::try_from_uri(&uri.parse().unwrap()).is_ok());
    }
    for uri in [
        "/?state=invalid",
        "/?protocol=icmp",
        "/?state=",
        "/?protocol=tcp&protocol=udp",
    ] {
        assert!(Query::<Filter>::try_from_uri(&uri.parse().unwrap()).is_err());
    }
}

#[tokio::test]
async fn capture_caps_output_and_drains_the_pipe() {
    let bytes = vec![b'x'; 70 * 1024];
    let mut pipe = bytes.as_slice();
    let output = super::firewall::capture(&mut pipe).await.unwrap();
    assert_eq!(output.len(), 64 * 1024);
    assert!(pipe.is_empty());
}
