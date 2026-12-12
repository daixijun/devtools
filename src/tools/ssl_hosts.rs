//! 本机 hosts 绑定检测。
//!
//! 读取系统 hosts 文件，对比「系统解析」（getaddrinfo，受 hosts 影响）与
//! 「公共 DNS 直查」（绕过本机 hosts），为 SSL 检测结果页提供「本次实际
//! 连接到谁」的依据。只收集观测事实，结论（connected_via）由原始观测推导。

use crate::tools::dns_resolver::build_resolver;
use hickory_resolver::net::{DnsError, NetError};
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::TokioResolver;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

/// 本次检测实际连接的 IP 来源。
///
/// 无覆盖时连接走系统解析的首个地址（getaddrinfo 的 hosts 优先语义），
/// 因此「绑定生效」= 首个解析 IP 命中 hosts 绑定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectedVia {
    /// 用户指定 IP（curl --resolve 语义）
    Specified,
    /// 系统解析命中的首个 IP 来自本机 hosts 绑定
    Hosts,
    /// 系统解析（未命中 hosts）
    System,
    /// 系统解析无结果，无法判定
    Unknown,
}

/// hosts 绑定与解析观测（原始事实，不含推断）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsBindingInfo {
    /// 系统 hosts 文件路径
    pub hosts_path: String,
    /// hosts 文件是否可读
    pub hosts_readable: bool,
    /// hosts 文件中该域名绑定的 IP（文件顺序，去重）
    pub bound_ips: Vec<String>,
    /// 系统解析结果（getaddrinfo，受 hosts 影响的全部 IP）
    pub local_ips: Vec<String>,
    /// 公共 DNS 直查结果（绕过本机 hosts）；None = 所有服务器都未应答
    pub public_ips: Option<Vec<String>>,
    /// 给出 public_ips 的公共 DNS 服务器
    pub public_resolver: Option<String>,
    /// 本次检测实际连接的来源
    pub connected_via: ConnectedVia,
}

/// 公共 DNS 直查服务器（依次尝试，首个应答者胜出）：阿里 223.5.5.5 在前
/// （国内可达性最好），Google / Cloudflare 兜底。不含 114DNS——有
/// NXDOMAIN 劫持前科，不适合作为「公共真相」对比源。
const PUBLIC_DNS_SERVERS: [IpAddr; 3] = [
    IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5)),
    IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
    IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
];

/// 公共 DNS 直查总预算：单台完整重试周期约 10s（build_resolver 5s × 2 次，
/// A/AAAA 并发），预算允许第一台完整跑完、第二台拿到首轮。低于阶段 1 的
/// 最坏情况（TLS 主连接 10s TCP + 10s 握手 = 20s），不拖长 check_ssl_info
/// 的关键路径。
const PUBLIC_DNS_BUDGET: Duration = Duration::from_secs(12);

/// 系统 hosts 文件路径（Unix /etc/hosts；Windows %SystemRoot%\System32\
/// drivers\etc\hosts，环境变量缺失时回退 C:\Windows）。
pub fn hosts_file_path() -> PathBuf {
    if cfg!(target_os = "windows") {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        PathBuf::from(root)
            .join("System32")
            .join("drivers")
            .join("etc")
            .join("hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}

/// 在 hosts 文件内容中查找绑定 `domain` 的全部 IP。
///
/// 规则（hosts(5)）：`#` 起为注释（整行或行内尾注）；首列是 IP，其余是
/// 主机名；主机名精确匹配（无通配/子域），大小写不敏感，允许 FQDN 末尾点。
/// 结果按文件顺序去重。
pub fn hosts_lookup(content: &str, domain: &str) -> Vec<IpAddr> {
    let content = content.trim_start_matches('\u{feff}');
    let mut out = Vec::new();
    for raw in content.lines() {
        let line = raw.split('#').next().unwrap_or_default();
        let mut fields = line.split_whitespace();
        let Ok(ip) = fields.next().unwrap_or_default().parse::<IpAddr>() else {
            continue; // 空行 / 无效 IP 行跳过
        };
        for host in fields {
            let host = host.strip_suffix('.').unwrap_or(host);
            if host.eq_ignore_ascii_case(domain) && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// 推导本次检测实际连接的来源（原始观测 → 结论的唯一推导点）。
pub fn classify_connected_via(
    ip_override: Option<IpAddr>,
    bound_ips: &[IpAddr],
    local_ips: &[IpAddr],
) -> ConnectedVia {
    if ip_override.is_some() {
        return ConnectedVia::Specified;
    }
    // 无覆盖时连接走系统解析的首个 IP：命中 hosts 绑定即视为绑定生效
    if !bound_ips.is_empty() && local_ips.first().is_some_and(|ip| bound_ips.contains(ip)) {
        return ConnectedVia::Hosts;
    }
    if !local_ips.is_empty() {
        return ConnectedVia::System;
    }
    ConnectedVia::Unknown
}

impl HostsBindingInfo {
    /// 本机解析与公共 DNS 是否有交集；公共 DNS 未应答或本机无结果时无法判定。
    pub fn consistency(&self) -> Option<bool> {
        let public = self.public_ips.as_ref()?;
        if self.local_ips.is_empty() {
            return None;
        }
        Some(self.local_ips.iter().any(|ip| public.contains(ip)))
    }
}

/// 单类记录的查询结论：「应答」含权威的「无记录」（服务器的明确结论），
/// 与「失败」（未拿到应答，换下一台）分开。
#[derive(Debug, PartialEq, Eq)]
enum PublicAnswer {
    Answered(Vec<IpAddr>),
    Failed,
}

/// 向一台服务器查单类记录并提取 IP。
async fn query_public_ips(
    resolver: &TokioResolver,
    domain: &str,
    rtype: RecordType,
) -> PublicAnswer {
    match resolver.lookup(domain.to_string(), rtype).await {
        Ok(lookup) => {
            let ips = lookup
                .answers()
                .iter()
                .filter(|record| record.data.record_type() == rtype)
                .filter_map(|record| match &record.data {
                    RData::A(a) => Some(IpAddr::V4(a.0)),
                    RData::AAAA(aaaa) => Some(IpAddr::V6(aaaa.0)),
                    _ => None,
                })
                .collect();
            PublicAnswer::Answered(ips)
        }
        // 服务器明确应答（无该类记录 / NXDOMAIN 等响应码）也是结论
        Err(NetError::Dns(DnsError::NoRecordsFound(_)))
        | Err(NetError::Dns(DnsError::ResponseCode(_))) => PublicAnswer::Answered(Vec::new()),
        Err(_) => PublicAnswer::Failed,
    }
}

/// 公共 DNS 直查：依次尝试服务器，首个应答者胜出（A 先、AAAA 后，去重）。
async fn query_public_dns(domain: &str) -> Option<(Vec<IpAddr>, String)> {
    tokio::time::timeout(PUBLIC_DNS_BUDGET, async {
        for server in PUBLIC_DNS_SERVERS {
            let Ok(resolver) = build_resolver(server) else {
                continue;
            };
            let (a, aaaa) = tokio::join!(
                query_public_ips(&resolver, domain, RecordType::A),
                query_public_ips(&resolver, domain, RecordType::AAAA),
            );
            if a == PublicAnswer::Failed && aaaa == PublicAnswer::Failed {
                continue; // 该服务器完全未应答 → 下一台
            }
            let mut ips = match a {
                PublicAnswer::Answered(ips) => ips,
                PublicAnswer::Failed => Vec::new(),
            };
            if let PublicAnswer::Answered(more) = aaaa {
                for ip in more {
                    if !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
            return Some((ips, server.to_string()));
        }
        None
    })
    .await
    .unwrap_or(None)
}

/// 采集域名的 hosts 绑定与解析观测。
///
/// 在 check_ssl_info 的阶段 1 与 TLS 主连接并发执行：hosts 读取是本地文件、
/// getaddrinfo 放阻塞线程池（解析器异常时可能阻塞数秒）、公共 DNS 直查有
/// 12s 总预算——三者都不在关键路径上。
pub async fn probe_hosts_binding(domain: &str, ip_override: Option<IpAddr>) -> HostsBindingInfo {
    let hosts_path = hosts_file_path();
    let content = tokio::fs::read_to_string(&hosts_path).await.ok();
    let hosts_readable = content.is_some();
    let bound_ips = hosts_lookup(content.as_deref().unwrap_or(""), domain);

    let domain_owned = domain.to_string();
    let local_ips = tokio::task::spawn_blocking(move || {
        // dns-lookup 4.0 起 lookup_host 返回迭代器，先收集为 Vec
        dns_lookup::lookup_host(&domain_owned)
            .map(|addrs| addrs.collect::<Vec<_>>())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    let (public_ips, public_resolver) = match query_public_dns(domain).await {
        Some((ips, server)) => (
            Some(ips.iter().map(|ip| ip.to_string()).collect()),
            Some(server),
        ),
        None => (None, None),
    };

    let connected_via = classify_connected_via(ip_override, &bound_ips, &local_ips);

    HostsBindingInfo {
        hosts_path: hosts_path.to_string_lossy().into_owned(),
        hosts_readable,
        bound_ips: bound_ips.iter().map(|ip| ip.to_string()).collect(),
        local_ips: local_ips.iter().map(|ip| ip.to_string()).collect(),
        public_ips,
        public_resolver,
        connected_via,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTS: &str = "\
# 本机映射
127.0.0.1 localhost
10.0.0.1 example.com # 内网调试
10.0.0.2 Example.COM api.example.com
::1 ip6.example.com
999.1.1.1 bad.example.com
not-an-ip also-bad.example.com
10.0.0.3 FQDN.example.com.
";

    #[test]
    fn hosts_lookup_matches_exact_hostname_and_skips_comments() {
        // 普通行命中；整行注释与行内 # 尾注不参与
        assert_eq!(
            hosts_lookup(HOSTS, "example.com"),
            vec![IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2])]
        );
        assert_eq!(
            hosts_lookup("# 10.0.0.9 example.com", "example.com"),
            Vec::<IpAddr>::new()
        );
    }

    #[test]
    fn hosts_lookup_is_case_insensitive() {
        // hosts 条目大写 ↔ 域名小写（hosts_lookup 输入域名即小写）
        assert_eq!(
            hosts_lookup(HOSTS, "example.com"),
            vec![IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2])]
        );
        assert_eq!(
            hosts_lookup("1.2.3.4 APP.EXAMPLE.COM", "app.example.com"),
            vec![IpAddr::from([1, 2, 3, 4])]
        );
    }

    #[test]
    fn hosts_lookup_handles_multiple_hostnames_per_line() {
        // api.example.com 在同一行但不匹配 example.com（精确匹配无子域）
        assert_eq!(
            hosts_lookup(HOSTS, "api.example.com"),
            vec![IpAddr::from([10, 0, 0, 2])]
        );
        assert_eq!(
            hosts_lookup("10.0.0.1 example.com.org", "example.com"),
            Vec::<IpAddr>::new()
        );
    }

    #[test]
    fn hosts_lookup_returns_ipv6_and_skips_invalid_ip_lines() {
        assert_eq!(
            hosts_lookup(HOSTS, "ip6.example.com"),
            vec![IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1])]
        );
        // 无效 IP 行整行跳过
        assert_eq!(hosts_lookup(HOSTS, "bad.example.com"), Vec::<IpAddr>::new());
        assert_eq!(
            hosts_lookup(HOSTS, "also-bad.example.com"),
            Vec::<IpAddr>::new()
        );
    }

    #[test]
    fn hosts_lookup_allows_fqdn_trailing_dot() {
        assert_eq!(
            hosts_lookup(HOSTS, "fqdn.example.com"),
            vec![IpAddr::from([10, 0, 0, 3])]
        );
    }

    #[test]
    fn hosts_lookup_dedups_in_file_order() {
        let content = "1.1.1.1 a.com\n2.2.2.2 a.com\n1.1.1.1 a.com\n";
        assert_eq!(
            hosts_lookup(content, "a.com"),
            vec![IpAddr::from([1, 1, 1, 1]), IpAddr::from([2, 2, 2, 2]),]
        );
    }

    #[test]
    fn hosts_lookup_skips_bom_and_no_match_is_empty() {
        let content = "\u{feff}10.0.0.4 bom.com\n10.0.0.5 other.com\n";
        assert_eq!(
            hosts_lookup(content, "bom.com"),
            vec![IpAddr::from([10, 0, 0, 4])]
        );
        assert_eq!(hosts_lookup(content, "missing.com"), Vec::<IpAddr>::new());
    }

    #[test]
    fn classify_connected_via_covers_all_sources() {
        let bound = [IpAddr::from([10, 0, 0, 1])];
        let local = [IpAddr::from([10, 0, 0, 1]), IpAddr::from([1, 2, 3, 4])];
        let dns = [IpAddr::from([1, 2, 3, 4])];
        // 指定 IP 优先于一切（即使 hosts 已绑定）
        assert_eq!(
            classify_connected_via(Some(IpAddr::from([9, 9, 9, 9])), &bound, &local),
            ConnectedVia::Specified
        );
        // 首个解析 IP 命中绑定 → Hosts
        assert_eq!(
            classify_connected_via(None, &bound, &local),
            ConnectedVia::Hosts
        );
        // 绑定存在但首个解析 IP 未命中（理论上 hosts 优先不会发生）→ System
        assert_eq!(
            classify_connected_via(None, &bound, &dns),
            ConnectedVia::System
        );
        // 未绑定 → System
        assert_eq!(
            classify_connected_via(None, &[], &dns),
            ConnectedVia::System
        );
        // 解析无结果 → Unknown
        assert_eq!(
            classify_connected_via(None, &[], &[]),
            ConnectedVia::Unknown
        );
    }

    #[test]
    fn consistency_compares_local_against_public() {
        let info = |local: Vec<&str>, public: Option<Vec<&str>>| HostsBindingInfo {
            hosts_path: "/etc/hosts".to_string(),
            hosts_readable: true,
            bound_ips: vec![],
            local_ips: local.into_iter().map(String::from).collect(),
            public_ips: public.map(|ips| ips.into_iter().map(String::from).collect()),
            public_resolver: None,
            connected_via: ConnectedVia::System,
        };
        // 有交集 → 一致
        assert_eq!(
            info(vec!["1.1.1.1", "2.2.2.2"], Some(vec!["2.2.2.2", "9.9.9.9"])).consistency(),
            Some(true)
        );
        // 不相交 → 不一致
        assert_eq!(
            info(vec!["1.1.1.1"], Some(vec!["9.9.9.9"])).consistency(),
            Some(false)
        );
        // 公共 DNS 未应答 / 本机无结果 → 无法判定
        assert_eq!(info(vec!["1.1.1.1"], None).consistency(), None);
        assert_eq!(info(vec![], Some(vec!["1.1.1.1"])).consistency(), None);
    }

    #[test]
    fn hosts_file_path_is_absolute() {
        // 平台相关的具体路径不做断言，只要求绝对路径（read_to_string 可直接使用）
        assert!(hosts_file_path().is_absolute());
    }
}
