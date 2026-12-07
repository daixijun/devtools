//! Web 服务披露版本的已知 CVE 匹配。
//!
//! Server / X-Powered-By 头披露的软件与版本（如 `nginx/1.18.0`、
//! `Apache/2.4.49 OpenSSL/1.1.1k`、`PHP/7.4.3`）与已知 CVE 的受影响
//! 版本区间做匹配，产出「潜在风险」类发现项。与握手确认类发现（协议 /
//! 套件 / Heartbleed 回显等）不同：版本披露只说明披露版本落在受影响
//! 区间，发行版可能已回移植修复（Debian/CentOS 补丁不改版本号），
//! 因此 grade_cap 留空——不参与评分封顶，仅进发现列表与修复建议。
//!
//! 数据源：**在线 NVD**（按产品拉取全量 CVE 区间表，本地评估版本是否
//! 落在每个 cpeMatch 的 versionStartIncluding / versionEndExcluding 等
//! 区间内——「新披露的 CVE 覆盖老版本」也能命中；进程内缓存 30 分钟）。
//! 在线不可用（网络失败 / 超时 / 限速）时按产品回退到内置快照表
//! `SERVICE_CVES`——快照只收区间确凿的知名 CVE，作为离线兜底而非全量。
//! Heartbleed 不参与版本匹配（已有心跳回显主动探测覆盖）。IIS 不参与
//! 匹配：其头只披露主版本（`Microsoft-IIS/10.0`），无法映射补丁状态。
//!
//! 隐私：请求只携带产品 CPE（如 `cpe:2.3:a:f5:nginx`），不携带目标域名。

use crate::i18n::{t, tf};
use crate::tools::ssl_checker::SecurityVulnerability;
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// 单条已知 CVE：产品 + 受影响版本区间（按分支成对给出，min 包含、max 包含；
/// min 为空表示该分支不限下限）+ 展示文案（中文原文即 i18n key）。
struct ServiceCve {
    /// 发现项标识（稳定 id，非 UI 文案）
    id: &'static str,
    /// 服务器头中的产品名（小写匹配）
    product: &'static str,
    cve_ids: &'static [&'static str],
    name: &'static str,
    description: &'static str,
    severity: &'static str,
    /// (min_inclusive, max_inclusive) 逐分支区间
    affected: &'static [(&'static str, &'static str)],
    remediation: &'static str,
    references: &'static [&'static str],
}

/// 已知 Web 服务 CVE 表（区间取官方公告；从紧原则——宁可漏报不可误报）。
const SERVICE_CVES: &[ServiceCve] = &[
    // ---- nginx ----
    ServiceCve {
        id: "NGINX-DNS-RESOLVER",
        product: "nginx",
        cve_ids: &["CVE-2021-23017"],
        name: "Nginx DNS 解析器缓冲区越界写入",
        description: "nginx resolver 指令使用的 DNS 解析器存在 1 字节越界写入，可能导致内存破坏甚至远程代码执行。仅当配置了 resolver 指令（正向代理 / 动态解析场景）时受影响。",
        severity: "HIGH",
        affected: &[("0.6.18", "1.20.0")],
        remediation: "升级 nginx 至 1.20.1（稳定分支）或 1.21.0（主线）及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["http://nginx.org/en/security_advisories.html"],
    },
    ServiceCve {
        id: "NGINX-H2-DOS",
        product: "nginx",
        cve_ids: &["CVE-2019-9511", "CVE-2019-9513", "CVE-2019-9516", "CVE-2019-9517"],
        name: "Nginx HTTP/2 拒绝服务漏洞族",
        description: "HTTP/2 协议实现存在多种资源耗尽类缺陷（Data Dribble、Resource Loop 等），恶意客户端可用少量连接耗尽服务器内存或 CPU。",
        severity: "MEDIUM",
        affected: &[("1.9.5", "1.16.0"), ("1.17.0", "1.17.2")],
        remediation: "升级 nginx 至 1.16.1 或 1.17.3 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["http://nginx.org/en/security_advisories.html"],
    },
    ServiceCve {
        id: "NGINX-RANGE-OVERFLOW",
        product: "nginx",
        cve_ids: &["CVE-2017-7529"],
        name: "Nginx Range 过滤模块整数溢出",
        description: "Range 过滤模块存在整数溢出，特制请求可读取响应缓冲区附近的内存内容（最多约 4KB），可能泄露敏感信息。",
        severity: "MEDIUM",
        affected: &[("0.8.18", "1.12.0"), ("1.13.0", "1.13.2")],
        remediation: "升级 nginx 至 1.12.1 或 1.13.3 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["http://nginx.org/en/security_advisories.html"],
    },
    // ---- Apache httpd ----
    ServiceCve {
        id: "APACHE-PATH-TRAVERSAL",
        product: "apache",
        cve_ids: &["CVE-2021-41773", "CVE-2021-42013"],
        name: "Apache HTTP Server 路径遍历与潜在远程代码执行",
        description: "路径规范化缺陷可被用于映射到文档根目录之外的文件；启用 mod_cgi / mod_cgid 时可进一步导致远程代码执行。该漏洞曾被在野利用。",
        severity: "CRITICAL",
        affected: &[("2.4.49", "2.4.50")],
        remediation: "升级 Apache HTTP Server 至 2.4.51 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://httpd.apache.org/security/vulnerabilities_24.html"],
    },
    ServiceCve {
        id: "APACHE-OPTIONSBLEED",
        product: "apache",
        cve_ids: &["CVE-2017-9798"],
        name: "Apache HTTP Server 内存泄露（Optionsbleed）",
        description: "受损的 .htaccess（Options / LimitRequestBody 配置于 <If> 段）可触发内存泄露，响应头中泄露服务器内存内容。",
        severity: "MEDIUM",
        affected: &[("2.2.0", "2.2.34"), ("2.4.0", "2.4.27")],
        remediation: "升级 Apache HTTP Server 至 2.4.28（或 2.2.35）及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://httpd.apache.org/security/vulnerabilities_24.html"],
    },
    ServiceCve {
        id: "APACHE-PROXY-SMUGGLING",
        product: "apache",
        cve_ids: &["CVE-2023-25690"],
        name: "Apache HTTP Server mod_proxy HTTP 请求走私",
        description: "启用 mod_proxy 并配合 RewriteRule / ProxyPassMatch 的特定配置下，特制请求可造成 HTTP 请求走私，可能导致访问控制绕过或缓存投毒。",
        severity: "HIGH",
        affected: &[("2.4.0", "2.4.55")],
        remediation: "升级 Apache HTTP Server 至 2.4.56 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://httpd.apache.org/security/vulnerabilities_24.html"],
    },
    // ---- PHP ----
    ServiceCve {
        id: "PHP-FPM-RCE",
        product: "php",
        cve_ids: &["CVE-2019-11043"],
        name: "PHP-FPM 远程代码执行",
        description: "PHP-FPM 在特定 nginx 配置（fastcgi_split_path_info 未防御空字节）下存在缓冲区下溢，特制请求可直接远程代码执行。该漏洞曾被批量在野利用。",
        severity: "CRITICAL",
        affected: &[("7.1.0", "7.1.32"), ("7.2.0", "7.2.23"), ("7.3.0", "7.3.10")],
        remediation: "升级 PHP 至 7.1.33 / 7.2.24 / 7.3.11 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://www.php.net/ChangeLog-7.php"],
    },
    ServiceCve {
        id: "PHP-CGI-INJECTION",
        product: "php",
        cve_ids: &["CVE-2024-4577"],
        name: "PHP CGI 参数注入远程代码执行",
        description: "Windows 下以 CGI 模式运行 PHP 时，字符编码 best-fit 转换可把参数注入到 php-cgi 命令行，导致远程代码执行。该漏洞曾被批量在野利用。",
        severity: "CRITICAL",
        affected: &[("8.1.0", "8.1.28"), ("8.2.0", "8.2.19"), ("8.3.0", "8.3.7")],
        remediation: "升级 PHP 至 8.1.29 / 8.2.20 / 8.3.8 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://www.php.net/ChangeLog-8.php"],
    },
    // ---- OpenSSL（Server 头常与 Apache 一同披露）----
    ServiceCve {
        id: "OPENSSL-CCS",
        product: "openssl",
        cve_ids: &["CVE-2014-0224"],
        name: "OpenSSL ChangeCipherSpec 中间人漏洞",
        description: "处理 ChangeCipherSpec 消息的逻辑缺陷允许中间人降级连接并解密 / 篡改客户端与服务器之间的流量。",
        severity: "HIGH",
        affected: &[("", "0.9.8z"), ("1.0.0", "1.0.0l"), ("1.0.1", "1.0.1h")],
        remediation: "升级 OpenSSL 至 0.9.8za / 1.0.0m / 1.0.1i 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://www.openssl.org/news/vulnerabilities.html"],
    },
    ServiceCve {
        id: "OPENSSL-BN-DOS",
        product: "openssl",
        cve_ids: &["CVE-2022-0778"],
        name: "OpenSSL 大数运算无限循环拒绝服务",
        description: "解析特制证书 / 密钥时 BN_mod 系列函数可能进入无限循环，恶意输入可挂死服务器进程（TLS 握手、证书校验路径均受影响）。",
        severity: "MEDIUM",
        affected: &[("1.0.2", "1.0.2zc"), ("1.1.1", "1.1.1m"), ("3.0.0", "3.0.1")],
        remediation: "升级 OpenSSL 至 1.0.2zd / 1.1.1n / 3.0.2 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        references: &["https://www.openssl.org/news/vulnerabilities.html"],
    },
];

/// 版本组件：数字 + 字母后缀（OpenSSL 的 `1.1.1k`、`1.0.2za`）。
/// 缺失组件按 (0, "") 处理；字母后缀按字典序（"" < "a" < … < "z" < "za" < …），
/// 与 OpenSSL 版本序列一致。
fn parse_version(version: &str) -> Vec<(u32, &str)> {
    version
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            let num = digits.parse::<u32>().unwrap_or(0);
            let letter = &part[digits.len()..];
            (num, letter)
        })
        .collect()
}

/// 逐组件比较版本；短版本以 (0, "") 补齐（"3.0" == "3.0.0"）。
fn cmp_versions(a: &str, b: &str) -> Ordering {
    let (mut va, mut vb) = (parse_version(a), parse_version(b));
    let len = va.len().max(vb.len());
    va.resize(len, (0, ""));
    vb.resize(len, (0, ""));
    for (pa, pb) in va.iter().zip(vb.iter()) {
        match pa.cmp(pb) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// 版本是否落在任一分支区间 [min, max]（min 空表示不限下限）。
fn affected_version(version: &str, ranges: &[(&str, &str)]) -> bool {
    ranges.iter().any(|(min, max)| {
        (min.is_empty() || cmp_versions(version, min) != Ordering::Less)
            && cmp_versions(version, max) != Ordering::Greater
    })
}

// ---------------------------------------------------------------------------
// 在线数据源：NVD（按产品拉取全量区间表，本地评估版本）
// ---------------------------------------------------------------------------

/// 产品 → NVD CPE 命名空间。nginx 归 F5 后新 CVE 归在 `f5:nginx`，
/// 旧 CVE 仍在 `nginx:nginx`——两个命名空间都查，按 CVE id 去重。
const PRODUCT_NAMESPACES: &[(&str, &[&str])] = &[
    ("nginx", &["f5:nginx", "nginx:nginx"]),
    ("apache", &["apache:http_server"]),
    ("php", &["php:php"]),
    ("openssl", &["openssl:openssl"]),
];

/// 在线查询总预算：与阶段 2 协议扫描并发执行；网络异常时整体回退快照，
/// 不允许把检测拖成分钟级。
const NVD_BUDGET: Duration = Duration::from_secs(30);
/// 单命名空间请求超时（响应可达数 MB）。
const NVD_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
/// 产品级缓存有效期：CVE 数据变化慢；NVD 无 API key 限速 5 次/30 秒，
/// 缓存让短时间内重复检测（如最近记录）不再发请求。
const NVD_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
/// 缓存条目上限（一轮检测最多 5 个命名空间，留余量后整体清空重来）。
const NVD_CACHE_MAX: usize = 8;

/// NVD 命名空间级区间表缓存。语言中立：只存原始条目，展示文案在生成
/// 发现项时才翻译（切换语言不命中旧语言文案）。
type NvdCache = Mutex<HashMap<&'static str, (Instant, Arc<Vec<NvdProductCve>>)>>;
static NVD_CACHE: LazyLock<NvdCache> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// NVD 单条 CVE 的本地摘要（该产品下的全部受影响区间）
#[derive(Debug, Clone)]
struct NvdProductCve {
    id: String,
    /// 英文原文描述（NVD 数据，截断展示）
    description: String,
    severity: String,
    references: Vec<String>,
    /// 该 CVE 中属于本产品的全部 vulnerable cpeMatch 区间
    ranges: Vec<CpeRange>,
}

/// 一条 CPE 匹配区间：version 为 `*` 时按起止界评估，为具体版本时精确比较。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CpeRange {
    version: String,
    start_incl: Option<String>,
    start_excl: Option<String>,
    end_excl: Option<String>,
    end_incl: Option<String>,
}

/// NVD 2.0 API 响应（只声明用到的字段）
#[derive(Deserialize)]
struct NvdResponse {
    #[serde(default)]
    vulnerabilities: Vec<NvdEntry>,
}

#[derive(Deserialize)]
struct NvdEntry {
    cve: NvdCve,
}

#[derive(Deserialize)]
struct NvdCve {
    id: String,
    #[serde(default)]
    descriptions: Vec<NvdDescription>,
    #[serde(default)]
    metrics: Option<NvdMetrics>,
    #[serde(default)]
    references: Option<Vec<NvdReference>>,
    #[serde(default)]
    configurations: Vec<NvdConfiguration>,
}

#[derive(Deserialize)]
struct NvdDescription {
    lang: String,
    value: String,
}

#[derive(Deserialize)]
struct NvdReference {
    url: String,
}

#[derive(Deserialize)]
struct NvdMetrics {
    #[serde(rename = "cvssMetricV31", default)]
    v31: Option<Vec<NvdMetric>>,
    #[serde(rename = "cvssMetricV30", default)]
    v30: Option<Vec<NvdMetric>>,
    #[serde(rename = "cvssMetricV2", default)]
    v2: Option<Vec<NvdMetric>>,
}

#[derive(Deserialize)]
struct NvdMetric {
    #[serde(rename = "cvssData", default)]
    cvss_data: Option<NvdCvssData>,
    #[serde(rename = "baseSeverity", default)]
    base_severity: Option<String>,
}

#[derive(Deserialize)]
struct NvdCvssData {
    #[serde(rename = "baseScore", default)]
    base_score: Option<f64>,
    #[serde(rename = "baseSeverity", default)]
    base_severity: Option<String>,
}

#[derive(Deserialize)]
struct NvdConfiguration {
    #[serde(default)]
    nodes: Vec<NvdNode>,
}

#[derive(Deserialize)]
struct NvdNode {
    #[serde(rename = "cpeMatch", default)]
    cpe_match: Vec<NvdCpeMatch>,
    #[serde(default)]
    children: Vec<NvdNode>,
}

#[derive(Deserialize)]
struct NvdCpeMatch {
    criteria: String,
    #[serde(default)]
    vulnerable: bool,
    #[serde(rename = "versionStartIncluding", default)]
    version_start_including: Option<String>,
    #[serde(rename = "versionStartExcluding", default)]
    version_start_excluding: Option<String>,
    #[serde(rename = "versionEndExcluding", default)]
    version_end_excluding: Option<String>,
    #[serde(rename = "versionEndIncluding", default)]
    version_end_including: Option<String>,
}

/// 拆分 CPE 2.3 字符串的前四个字段（part / vendor / product / version），
/// 按 CPE 规范处理反斜杠转义。
fn cpe_fields(criteria: &str) -> Option<(String, String, String, String)> {
    let rest = criteria.strip_prefix("cpe:2.3:")?;
    let mut fields: Vec<String> = Vec::with_capacity(4);
    let mut current = String::new();
    let mut escaped = false;
    for c in rest.chars() {
        if escaped {
            current.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            // 只切前三个冒号（part/vendor/product），其余归版本字段
            ':' if fields.len() < 3 => fields.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if fields.len() != 3 {
        return None;
    }
    // 版本字段只需第一段（其后是 update / edition 等属性）
    let version = current.split(':').next().unwrap_or_default().to_string();
    let product = fields.pop()?;
    let vendor = fields.pop()?;
    let part = fields.pop()?;
    Some((part, vendor, product, version))
}

/// 递归收集节点树中属于指定命名空间的 vulnerable cpeMatch 区间。
/// `vulnerable: false` 的匹配是平台条件（如"运行于 Windows"），不参与版本评估
fn collect_ranges(nodes: &[NvdNode], namespace: &str, out: &mut Vec<CpeRange>) {
    for node in nodes {
        for m in &node.cpe_match {
            if !m.vulnerable {
                continue;
            }
            let Some((part, vendor, product, version)) = cpe_fields(&m.criteria) else {
                continue;
            };
            if part != "a" || format!("{vendor}:{product}") != namespace {
                continue;
            }
            out.push(CpeRange {
                version,
                start_incl: m.version_start_including.clone(),
                start_excl: m.version_start_excluding.clone(),
                end_excl: m.version_end_excluding.clone(),
                end_incl: m.version_end_including.clone(),
            });
        }
        collect_ranges(&node.children, namespace, out);
    }
}

/// CVSS 分数 → 严重等级（NVD 未给出 baseSeverity 时的回退映射）
fn severity_from_score(score: Option<f64>) -> String {
    match score {
        Some(s) if s >= 9.0 => "CRITICAL",
        Some(s) if s >= 7.0 => "HIGH",
        Some(s) if s >= 4.0 => "MEDIUM",
        Some(_) => "LOW",
        // 无评分不等于无风险：保守取中危，不往低报
        None => "MEDIUM",
    }
    .to_string()
}

/// 取 CVE 的严重等级：CVSS v3.1 → v3.0 → v2 依次取 baseSeverity，
/// 缺失时按 baseScore 映射
fn severity_of(cve: &NvdCve) -> String {
    let metric_severity =
        |metrics: &Option<Vec<NvdMetric>>| -> Option<(Option<String>, Option<f64>)> {
            let first = metrics.as_ref()?.first()?;
            Some((
                first
                    .cvss_data
                    .as_ref()
                    .and_then(|data| data.base_severity.clone())
                    .or_else(|| first.base_severity.clone()),
                first.cvss_data.as_ref().and_then(|data| data.base_score),
            ))
        };
    if let Some(metrics) = &cve.metrics {
        for list in [&metrics.v31, &metrics.v30, &metrics.v2] {
            if let Some((severity, score)) = metric_severity(list) {
                return severity.unwrap_or_else(|| severity_from_score(score));
            }
        }
    }
    severity_from_score(None)
}

/// 取英文描述并截断到 320 字符（NVD 描述可长达上千字符）
fn description_of(cve: &NvdCve) -> String {
    let text = cve
        .descriptions
        .iter()
        .find(|d| d.lang == "en")
        .map(|d| d.value.as_str())
        .unwrap_or("");
    let mut out: String = text.chars().take(320).collect();
    if text.chars().count() > 320 {
        out.push('…');
    }
    out
}

/// 解析 NVD 产品级响应：抽出该命名空间下每条 CVE 的描述/评分/参考与区间。
/// 配置不涉及本产品的条目直接丢弃（命名空间搜索的边界情况）
fn parse_nvd_product(body: &str, namespace: &str) -> Result<Vec<NvdProductCve>, String> {
    let response: NvdResponse =
        serde_json::from_str(body).map_err(|e| format!("NVD 响应解析失败: {}", e))?;
    let mut out = Vec::new();
    for entry in response.vulnerabilities {
        let mut ranges = Vec::new();
        for config in &entry.cve.configurations {
            collect_ranges(&config.nodes, namespace, &mut ranges);
        }
        if ranges.is_empty() {
            continue;
        }
        // 先取描述/评分再移动 id（字段按书写顺序求值，避免部分移动）
        let description = description_of(&entry.cve);
        let severity = severity_of(&entry.cve);
        let mut references = vec![format!("https://nvd.nist.gov/vuln/detail/{}", entry.cve.id)];
        if let Some(refs) = &entry.cve.references {
            for reference in refs.iter().take(2) {
                if !references.contains(&reference.url) {
                    references.push(reference.url.clone());
                }
            }
        }
        out.push(NvdProductCve {
            id: entry.cve.id,
            description,
            severity,
            references,
            ranges,
        });
    }
    Ok(out)
}

/// 版本是否命中一条 CPE 区间：具体版本精确比较（`-` 表示无版本，不匹配）；
/// `*` 按 NVD cpeMatch 语义评估起止界（start 含/不含、end 不含/含）。
fn range_hits(range: &CpeRange, version: &str) -> bool {
    if range.version != "*" {
        return range.version != "-" && cmp_versions(version, &range.version) == Ordering::Equal;
    }
    let start_ok = match (&range.start_incl, &range.start_excl) {
        (Some(start), _) => cmp_versions(version, start) != Ordering::Less,
        (None, Some(start)) => cmp_versions(version, start) == Ordering::Greater,
        (None, None) => true,
    };
    let end_ok = match (&range.end_excl, &range.end_incl) {
        (Some(end), _) => cmp_versions(version, end) == Ordering::Less,
        (None, Some(end)) => cmp_versions(version, end) != Ordering::Greater,
        (None, None) => true,
    };
    start_ok && end_ok
}

/// 版本命中的 NVD 条目 → 发现项（与快照表同构；证据注明 NVD 数据源）
fn nvd_findings_for(
    entries: &[NvdProductCve],
    disclosed: &str,
    version: &str,
) -> Vec<SecurityVulnerability> {
    entries
        .iter()
        .filter(|entry| entry.ranges.iter().any(|range| range_hits(range, version)))
        .map(|entry| SecurityVulnerability {
            id: entry.id.clone(),
            name: entry.id.clone(),
            description: entry.description.clone(),
            severity: entry.severity.clone(),
            category: "web-service".to_string(),
            evidence: tf(
                "服务器头披露 {}，该版本命中 NVD 中此 CVE 的受影响区间",
                &[disclosed],
            ),
            cve_ids: vec![entry.id.clone()],
            affected_components: vec![disclosed.to_string()],
            remediation: t(
                "升级至对应产品的最新稳定版本；可参考 NVD 详情中的厂商公告确认修复版本与发行版安全公告。",
            )
            .to_string(),
            references: entry.references.clone(),
            grade_cap: String::new(),
        })
        .collect()
}

/// 缓存命中（未过期）则返回命名空间数据
fn cache_get(namespace: &str) -> Option<Arc<Vec<NvdProductCve>>> {
    let cache = NVD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (stored_at, entries) = cache.get(namespace)?;
    (stored_at.elapsed() < NVD_CACHE_TTL).then(|| entries.clone())
}

fn cache_put(namespace: &'static str, entries: Arc<Vec<NvdProductCve>>) {
    let mut cache = NVD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= NVD_CACHE_MAX && !cache.contains_key(namespace) {
        cache.clear();
    }
    cache.insert(namespace, (Instant::now(), entries));
}

/// 取单个命名空间的产品级 CVE 表（缓存优先；请求只携带 CPE，不携带目标域名）
async fn load_namespace(namespace: &'static str) -> Result<Arc<Vec<NvdProductCve>>, String> {
    if let Some(hit) = cache_get(namespace) {
        return Ok(hit);
    }
    let client = reqwest::Client::builder()
        .timeout(NVD_REQUEST_TIMEOUT)
        .user_agent("devtools-sslchecker")
        .build()
        .map_err(|e| format!("NVD 客户端初始化失败: {}", e))?;
    let response = client
        .get("https://services.nvd.nist.gov/rest/json/cves/2.0")
        .query(&[("virtualMatchString", format!("cpe:2.3:a:{namespace}"))])
        .send()
        .await
        .map_err(|e| format!("NVD 请求失败: {}", e))?;
    if !response.status().is_success() {
        return Err(format!("NVD 返回 HTTP {}", response.status()));
    }
    let body = response
        .text()
        .await
        .map_err(|e| format!("NVD 响应读取失败: {}", e))?;
    let entries = Arc::new(parse_nvd_product(&body, namespace)?);
    cache_put(namespace, entries.clone());
    Ok(entries)
}

/// 取某产品的全部命名空间数据并合并去重：至少一个命名空间成功即视为在线可用
async fn load_product(product: &str) -> Result<Vec<NvdProductCve>, String> {
    let Some((_, namespaces)) = PRODUCT_NAMESPACES
        .iter()
        .find(|(known, _)| *known == product)
    else {
        return Err(format!("未配置 NVD 命名空间: {}", product));
    };
    let mut merged: Vec<NvdProductCve> = Vec::new();
    let mut any_ok = false;
    let mut last_error = String::new();
    // 顺序请求：一次检测最多 5 个命名空间，控制在 NVD 无 API key 的限速内
    for namespace in namespaces.iter().copied() {
        match load_namespace(namespace).await {
            Ok(entries) => {
                any_ok = true;
                for entry in entries.iter() {
                    if !merged.iter().any(|existing| existing.id == entry.id) {
                        merged.push(entry.clone());
                    }
                }
            }
            Err(e) => last_error = e,
        }
    }
    if any_ok {
        Ok(merged)
    } else {
        Err(last_error)
    }
}

/// 在线采集 Web 服务披露版本的 CVE 发现项（NVD 全量区间表 + 本地版本评估）。
/// 在线不可用时按产品回退内置快照；总预算 NVD_BUDGET 内完不成则整体回退快照。
/// 与阶段 2 协议扫描并发执行。
pub async fn service_cve_findings_online(server_info: Option<&str>) -> Vec<SecurityVulnerability> {
    let Some(info) = server_info else {
        return Vec::new();
    };
    let products = disclosed_products(info);
    if products.is_empty() {
        return Vec::new();
    }
    let collected = tokio::time::timeout(NVD_BUDGET, async {
        let mut findings = Vec::new();
        for (product, version) in &products {
            let disclosed = format!("{product}/{version}");
            match load_product(product).await {
                Ok(entries) => findings.extend(nvd_findings_for(&entries, &disclosed, version)),
                Err(_) => findings.extend(static_product_findings(product, version)),
            }
        }
        findings
    })
    .await;
    match collected {
        Ok(mut findings) => {
            // nginx 双命名空间合并可能带来同 id 条目
            let mut seen: Vec<String> = Vec::new();
            findings.retain(|finding| {
                if seen.contains(&finding.id) {
                    return false;
                }
                seen.push(finding.id.clone());
                true
            });
            findings
        }
        // 预算耗尽：整体回退快照——网络问题不能拖垮检测，也不能装作在线成功
        Err(_) => products
            .iter()
            .flat_map(|(product, version)| static_product_findings(product, version))
            .collect(),
    }
}

/// 从服务器头组合串中提取 (产品小写名, 版本)——每产品取首次披露。
/// 容忍头值被括号包裹（X-Powered-By 以 `(PHP/7.4.3)` 形式并入）、
/// 发行版后缀（`1.1.1k-fips` 取 `1.1.1k`）；无版本的纯产品名不入结果
/// （无版本即无区间可比）。
fn disclosed_products(server_info: &str) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    for token in server_info.split_whitespace() {
        let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let Some((product, version)) = token.split_once('/') else {
            continue;
        };
        let product = product.to_ascii_lowercase();
        let Some(entry_product) = SERVICE_CVES
            .iter()
            .map(|entry| entry.product)
            .find(|known| *known == product)
        else {
            continue;
        };
        // 版本截到发行版后缀（1.1.1k-fips → 1.1.1k）；须以数字开头
        let version = version.split(['-', '+']).next().unwrap_or("");
        if !version.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if !out.iter().any(|(p, _)| *p == entry_product) {
            out.push((entry_product, version.to_string()));
        }
    }
    out
}

/// 内置快照表中某产品在当前版本下的发现项（在线不可用时的降级路径）。
/// 只收区间确凿的知名 CVE，属离线兜底而非全量——证据文案与在线条目区分。
fn static_product_findings(product: &str, version: &str) -> Vec<SecurityVulnerability> {
    let disclosed = format!("{product}/{version}");
    SERVICE_CVES
        .iter()
        .filter(|entry| entry.product == product && affected_version(version, entry.affected))
        .map(|entry| SecurityVulnerability {
            id: entry.id.to_string(),
            name: t(entry.name).to_string(),
            description: t(entry.description).to_string(),
            severity: entry.severity.to_string(),
            // 版本披露只代表潜在风险，不参与评分封顶（grade_cap 留空）
            category: "web-service".to_string(),
            evidence: tf(
                "服务器头披露 {}，披露版本落在该漏洞的已知受影响区间（发行版可能已回移植修复）",
                &[&disclosed],
            ),
            cve_ids: entry.cve_ids.iter().map(|s| s.to_string()).collect(),
            affected_components: vec![disclosed.clone()],
            remediation: t(entry.remediation).to_string(),
            references: entry.references.iter().map(|s| s.to_string()).collect(),
            grade_cap: String::new(),
        })
        .collect()
}

/// 由服务器头披露生成 Web 服务「潜在风险」发现项（内置快照表版本，供
/// 离线评估与单测使用；检测主路径走 `service_cve_findings_online`）。
/// 无版本披露 / 版本不在任何受影响区间时返回空。
pub fn service_cve_findings(server_info: Option<&str>) -> Vec<SecurityVulnerability> {
    let Some(info) = server_info else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for (product, version) in disclosed_products(info) {
        findings.extend(static_product_findings(product, &version));
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmp_versions_orders_numbers_and_letter_suffixes() {
        assert_eq!(cmp_versions("1.18.0", "1.18.0"), Ordering::Equal);
        assert_eq!(cmp_versions("2.4.49", "2.4.50"), Ordering::Less);
        assert_eq!(cmp_versions("1.16.1", "1.16.0"), Ordering::Greater);
        // OpenSSL 字母后缀：a < … < z < za < … < zf
        assert_eq!(cmp_versions("1.1.1k", "1.1.1m"), Ordering::Less);
        assert_eq!(cmp_versions("1.1.1", "1.1.1m"), Ordering::Less);
        assert_eq!(cmp_versions("1.0.2u", "1.0.2za"), Ordering::Less);
        assert_eq!(cmp_versions("1.0.2ze", "1.0.2zf"), Ordering::Less);
        // 短版本按 (0, "") 补齐
        assert_eq!(cmp_versions("3.0", "3.0.0"), Ordering::Equal);
        assert_eq!(cmp_versions("3.0", "3.0.1"), Ordering::Less);
        assert_eq!(cmp_versions("1.18", "1.18.0"), Ordering::Equal);
    }

    #[test]
    fn affected_version_matches_branch_ranges() {
        // PHP CVE-2019-11043 分支区间
        let fpm = [
            ("7.1.0", "7.1.32"),
            ("7.2.0", "7.2.23"),
            ("7.3.0", "7.3.10"),
        ];
        assert!(affected_version("7.1.32", &fpm));
        assert!(!affected_version("7.1.33", &fpm));
        assert!(affected_version("7.3.10", &fpm));
        assert!(!affected_version("7.3.11", &fpm));
        // 7.4 分支不在区间内
        assert!(!affected_version("7.4.3", &fpm));
        // 空 min：不限下限
        let ccs = [("", "0.9.8z"), ("1.0.0", "1.0.0l"), ("1.0.1", "1.0.1h")];
        assert!(affected_version("0.9.8y", &ccs));
        assert!(affected_version("0.9.8", &ccs));
        assert!(!affected_version("0.9.8za", &ccs));
        assert!(affected_version("1.0.1h", &ccs));
        assert!(!affected_version("1.0.1i", &ccs));
        // 1.1.1 / 3.0 分支不在 CCS 区间
        assert!(!affected_version("1.1.1k", &ccs));
        assert!(!affected_version("3.0.1", &ccs));
    }

    #[test]
    fn disclosed_products_extracts_versions() {
        // 单产品带发行版注释
        assert_eq!(
            disclosed_products("nginx/1.18.0 (Ubuntu)"),
            vec![("nginx", "1.18.0".to_string())]
        );
        // 多产品同头（Server 常见组合）；大小写不敏感
        assert_eq!(
            disclosed_products("Apache/2.4.49 (Unix) OpenSSL/1.1.1k"),
            vec![
                ("apache", "2.4.49".to_string()),
                ("openssl", "1.1.1k".to_string())
            ]
        );
        // X-Powered-By 括号包裹形式
        assert_eq!(
            disclosed_products("nginx (PHP/7.4.3)"),
            vec![("php", "7.4.3".to_string())]
        );
        // 发行版后缀截断 + 大写头
        assert_eq!(
            disclosed_products("OpenSSL/1.1.1k-fips"),
            vec![("openssl", "1.1.1k".to_string())]
        );
        // 无版本披露 / 未知产品 / 非数字版本 → 空
        assert!(disclosed_products("Apache").is_empty());
        assert!(disclosed_products("cloudflare").is_empty());
        assert!(disclosed_products("nginx/LiteSpeed").is_empty());
        // 同产品多次披露取首次
        assert_eq!(
            disclosed_products("nginx/1.18.0 nginx/2.0.0"),
            vec![("nginx", "1.18.0".to_string())]
        );
    }

    #[test]
    fn service_cve_findings_match_known_versions() {
        // Apache 2.4.49 → 路径遍历（CRITICAL）+ 请求走私（区间重叠），表序为先
        let findings = service_cve_findings(Some("Apache/2.4.49 (Unix)"));
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].id, "APACHE-PATH-TRAVERSAL");
        assert_eq!(findings[0].severity, "CRITICAL");
        assert_eq!(findings[0].category, "web-service");
        assert_eq!(findings[0].grade_cap, "");
        assert_eq!(
            findings[0].cve_ids,
            vec!["CVE-2021-41773", "CVE-2021-42013"]
        );
        assert!(findings[0].evidence.contains("apache/2.4.49"));
        assert_eq!(findings[1].id, "APACHE-PROXY-SMUGGLING");

        // Apache 2.4.25 + OpenSSL 1.1.1m → Optionsbleed + 走私 + BN DoS
        // （CCS 只影响 0.9.8 / 1.0.0 / 1.0.1 分支，1.1.1 不受影响）
        let findings = service_cve_findings(Some("Apache/2.4.25 OpenSSL/1.1.1m"));
        assert_eq!(findings.len(), 3);
        let ids: Vec<&str> = findings.iter().map(|f| f.id.as_str()).collect();
        assert!(ids.contains(&"APACHE-OPTIONSBLEED"));
        assert!(ids.contains(&"APACHE-PROXY-SMUGGLING"));
        assert!(ids.contains(&"OPENSSL-BN-DOS"));
        assert!(!ids.contains(&"OPENSSL-CCS"));

        // 多发现：nginx 1.12.0 同时落在 resolver / HTTP-2 DoS / range 溢出区间
        let findings = service_cve_findings(Some("nginx/1.12.0"));
        assert_eq!(findings.len(), 3);
    }

    #[test]
    fn service_cve_findings_skip_safe_or_unversioned() {
        // 已修复版本 → 空
        assert!(service_cve_findings(Some("nginx/1.20.1")).is_empty());
        assert!(service_cve_findings(Some("Apache/2.4.56")).is_empty());
        assert!(service_cve_findings(Some("nginx (PHP/8.3.8)")).is_empty());
        // 无版本披露 → 空
        assert!(service_cve_findings(Some("cloudflare")).is_empty());
        assert!(service_cve_findings(Some("Apache")).is_empty());
        // None（未取到响应头）→ 空
        assert!(service_cve_findings(None).is_empty());
    }

    // ---- NVD 在线层 ----

    fn range(
        version: &str,
        start_incl: Option<&str>,
        start_excl: Option<&str>,
        end_excl: Option<&str>,
        end_incl: Option<&str>,
    ) -> CpeRange {
        CpeRange {
            version: version.to_string(),
            start_incl: start_incl.map(String::from),
            start_excl: start_excl.map(String::from),
            end_excl: end_excl.map(String::from),
            end_incl: end_incl.map(String::from),
        }
    }

    #[test]
    fn range_hits_follows_cpe_range_semantics() {
        // 用户场景：1.14.0 ∈ [0.6.18, 1.20.1)
        let ranged = range("*", Some("0.6.18"), None, Some("1.20.1"), None);
        assert!(range_hits(&ranged, "1.14.0"));
        assert!(range_hits(&ranged, "0.6.18")); // start 包含
        assert!(!range_hits(&ranged, "1.20.1")); // end 排除
        assert!(!range_hits(&ranged, "0.6.17"));
        // start 排除 / end 包含
        let excluded = range("*", None, Some("1.0.0"), None, Some("1.99.0"));
        assert!(!range_hits(&excluded, "1.0.0"));
        assert!(range_hits(&excluded, "1.0.1"));
        assert!(range_hits(&excluded, "1.99.0")); // end 包含
        assert!(!range_hits(&excluded, "1.99.1"));
        // 具体版本精确匹配（补零等价）
        let exact = range("1.14.0", None, None, None, None);
        assert!(range_hits(&exact, "1.14"));
        assert!(!range_hits(&exact, "1.14.1"));
        // "-" 表示无版本，不匹配任何版本
        assert!(!range_hits(&range("-", None, None, None, None), "1.0.0"));
    }

    /// NVD 响应夹具：区间式 CVE + 非 vulnerable 平台节点 + 其他产品条目 +
    /// 嵌套 children 中的精确版本条目（无 metrics）
    const NVD_FIXTURE: &str = r#"{
      "vulnerabilities": [
        {"cve": {
          "id": "CVE-2021-23017",
          "descriptions": [{"lang": "en", "value": "A security issue in nginx resolver..."}],
          "metrics": {"cvssMetricV31": [{"cvssData": {"baseScore": 7.7, "baseSeverity": "HIGH"}}]},
          "references": [{"url": "http://nginx.org/en/security_advisories.html"}, {"url": "https://example.com/extra"}],
          "configurations": [{"nodes": [{"cpeMatch": [
            {"vulnerable": true, "criteria": "cpe:2.3:a:f5:nginx:*:*:*:*:*:*:*:*:*", "versionStartIncluding": "0.6.18", "versionEndExcluding": "1.20.1"},
            {"vulnerable": false, "criteria": "cpe:2.3:o:fedoraproject:fedora:33:*:*:*:*:*:*:*"}
          ]}]}]
        }},
        {"cve": {
          "id": "CVE-2099-0001",
          "descriptions": [{"lang": "en", "value": "Other product only."}],
          "configurations": [{"nodes": [{"cpeMatch": [
            {"vulnerable": true, "criteria": "cpe:2.3:a:other:product:*:*:*:*:*:*:*:*:*", "versionEndExcluding": "9.9"}
          ]}]}]
        }},
        {"cve": {
          "id": "CVE-2099-0002",
          "descriptions": [{"lang": "en", "value": "Exact version in nested children."}],
          "configurations": [{"nodes": [{"children": [{"cpeMatch": [
            {"vulnerable": true, "criteria": "cpe:2.3:a:f5:nginx:1.14.0:*:*:*:*:*:*:*"}
          ]}]}]}]
        }}
      ]
    }"#;

    #[test]
    fn parse_nvd_product_extracts_ranges_and_filters_namespace() {
        let entries = parse_nvd_product(NVD_FIXTURE, "f5:nginx").unwrap();
        assert_eq!(entries.len(), 2); // 其他产品条目被过滤
        let entry = entries.iter().find(|e| e.id == "CVE-2021-23017").unwrap();
        assert_eq!(entry.severity, "HIGH");
        assert!(entry.references[0].contains("nvd.nist.gov/vuln/detail/CVE-2021-23017"));
        assert_eq!(entry.ranges.len(), 1); // 非 vulnerable 的 fedora 平台节点不计入
                                           // 无 metrics 的条目回退 MEDIUM；嵌套 children 里的区间也被收集
        let nested = entries.iter().find(|e| e.id == "CVE-2099-0002").unwrap();
        assert_eq!(nested.severity, "MEDIUM");
        assert_eq!(nested.ranges.len(), 1);
    }

    #[test]
    fn nvd_findings_match_old_version_against_newer_ranges() {
        // 用户场景：nginx 1.14.0（2018 年版本）命中 2021 年披露、区间覆盖它的 CVE
        let entries = parse_nvd_product(NVD_FIXTURE, "f5:nginx").unwrap();
        let findings = nvd_findings_for(&entries, "nginx/1.14.0", "1.14.0");
        let ids: Vec<&str> = findings.iter().map(|f| f.id.as_str()).collect();
        assert!(ids.contains(&"CVE-2021-23017"));
        assert!(ids.contains(&"CVE-2099-0002"));
        let finding = findings.iter().find(|f| f.id == "CVE-2021-23017").unwrap();
        assert_eq!(finding.category, "web-service");
        assert_eq!(finding.grade_cap, "");
        assert!(finding.evidence.contains("NVD"));
        assert_eq!(finding.cve_ids, vec!["CVE-2021-23017"]);
        // 1.20.1 已修复 → 不命中（精确版本 1.14.0 也不命中）
        assert!(nvd_findings_for(&entries, "nginx/1.20.1", "1.20.1").is_empty());
    }

    #[tokio::test]
    #[ignore = "依赖实网 NVD API"]
    async fn smoke_online_cves_hit_old_version() {
        // 用户场景：老版本 nginx 应命中「年份更晚披露、区间覆盖它」的 CVE
        let findings = service_cve_findings_online(Some("nginx/1.14.0")).await;
        eprintln!(
            "nginx/1.14.0 在线发现 {} 条: {:?}",
            findings.len(),
            findings.iter().map(|f| f.id.as_str()).collect::<Vec<_>>()
        );
        assert!(
            findings.iter().any(|f| f.id == "CVE-2021-23017"),
            "1.14.0 应命中 2021 年披露的 CVE-2021-23017"
        );
        assert!(
            findings.iter().any(|f| f.evidence.contains("NVD")),
            "证据应标注 NVD 在线数据源"
        );
    }
}
