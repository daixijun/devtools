use crate::i18n::{t, tf};
use crate::tools::cert_chain_utils::{
    build_chain, ca_and_path_len, determine_chain_level, find_trust_anchor, is_self_signed,
    PathInput, PathTerminal,
};
use crate::tools::ssl_hosts::probe_hosts_binding;
pub use crate::tools::ssl_hosts::{ConnectedVia, HostsBindingInfo};
use crate::tools::ssl_service_cves::service_cve_findings_online;
use chrono_tz::Asia::Shanghai;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::{rustls, TlsConnector};
use x509_parser::oid_registry::Oid;
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CipherSuite {
    pub name: String,
    /// 接受该套件的协议版本（真实探测结果，可能跨多个版本）
    pub versions: Vec<String>,
    pub strength: String,
    pub server_order: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProtocolSupport {
    pub version: String,
    pub supported: bool,
    pub cipher_suites: Vec<CipherSuite>,
    pub alpn_protocols: Option<Vec<String>>,
    pub http2_support: Option<bool>,
    pub spdy_support: Option<bool>,
    pub http3_support: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SecurityVulnerability {
    /// 发现项标识（如 "SSL-2.0"、"RC4-CIPHER"），非 CVE 发现也有稳定 id
    pub id: String,
    pub name: String,
    pub description: String,
    pub severity: String, // "CRITICAL", "HIGH", "MEDIUM", "LOW"
    /// 发现类别："protocol" / "cipher" / "certificate" / "key-exchange" /
    /// "handshake"（握手层实现与扩展）/ "policy"（安全策略基线）
    pub category: String,
    /// 实际观测到的证据（探测结果），每条发现都有可复现的判定依据
    pub evidence: String,
    /// 关联的 CVE 编号列表
    pub cve_ids: Vec<String>,
    pub affected_components: Vec<String>,
    pub remediation: String,
    pub references: Vec<String>,
    /// 等级封顶（"F"/"C"/"B"/"A-"）；空字符串表示不封顶
    pub grade_cap: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SslCertificate {
    pub subject: String,
    pub issuer: String,
    pub valid_from: String,
    pub valid_to: String,
    pub fingerprint: String,
    pub serial_number: String,
    pub signature_algorithm: String,
    pub public_key_algorithm: String,
    pub key_size: Option<u32>,
    pub san_domains: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CertificateChainNode {
    pub certificate: SslCertificate,
    pub is_root: bool,
    pub is_leaf: bool,
    /// 链级别：0 = 终端证书，1 = 中间 CA，2 = 根 CA（与 CertificateViewer 共用同一套判定）
    pub chain_level: u32,
    pub trust_status: String, // "end-entity", "intermediate", "root-ca", "self-signed"
    pub validation_errors: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CertificateChain {
    pub certificates: Vec<CertificateChainNode>,
    pub chain_length: u32,
    pub is_complete: bool,
    /// 服务器是否发送了根（或交叉签名根）证书
    pub root_in_chain: bool,
    /// 链最终锚定到的受信任根 CA 名称（匹配自客户端信任库）
    pub trust_anchor_info: Option<String>,
    pub root_ca_info: Option<String>,
    pub chain_validation_status: String,
    pub chain_errors: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SslInfo {
    pub domain: String,
    pub server_ip: Option<String>,
    pub server_info: Option<String>,
    pub certificate: Option<SslCertificate>,
    pub certificate_chain: Option<CertificateChain>,
    pub ssl_versions: Option<Vec<String>>,
    pub cipher_suites: Option<Vec<CipherSuite>>,
    pub protocol_support: Option<Vec<ProtocolSupport>>,
    pub server_cipher_order: Option<bool>,
    pub security_score: Option<u32>,
    pub ssl_labs_rating: Option<SslLabsRating>,
    pub vulnerabilities: Option<Vec<String>>,
    pub recommendations: Option<Vec<String>>,
    pub cve_vulnerabilities: Option<Vec<SecurityVulnerability>>,
    pub http2_support: Option<bool>,
    pub spdy_support: Option<bool>,
    pub http3_support: Option<bool>,
    pub alpn_protocols: Option<Vec<String>>,
    /// 标准证书验证在握手期间发现的问题（证书过期/自签名/域名不匹配等）。
    /// 诊断工具放行握手以拿到完整信息，验证失败原因必须随结果带给用户
    pub handshake_validation_errors: Option<Vec<String>>,
    /// HSTS（Strict-Transport-Security）响应头观测；未取到 HTTPS 响应时为 None
    pub hsts: Option<HstsInfo>,
    /// OCSP Stapling 观测：服务器是否在握手中装订了 OCSP 响应
    pub ocsp_stapling: Option<bool>,
    /// 安全策略检查清单（逐项 通过/未通过/未能判定/不适用）
    pub security_checks: Option<Vec<SecurityCheck>>,
    /// 本机 hosts 绑定与解析观测（成功检测时恒为 Some）
    pub hosts_binding: Option<HostsBindingInfo>,
    /// 模拟低版本客户端（老系统/老浏览器）的握手兼容性矩阵
    pub client_compatibility: Option<Vec<ClientCompatibility>>,
}

/// HSTS（Strict-Transport-Security）响应头解析结果
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct HstsInfo {
    /// HTTPS 响应是否携带 Strict-Transport-Security 头
    pub present: bool,
    /// max-age 指令值（秒）；头存在但缺失或无法解析时为 None（无效配置）
    pub max_age: Option<u64>,
    pub include_sub_domains: bool,
    pub preload: bool,
}

/// A+ 评级要求的 HSTS max-age 下限：6 个月（SSL Labs 评级指南 2009e）
pub const HSTS_A_PLUS_MAX_AGE: u64 = 15552000;

impl HstsInfo {
    /// 未启用 HSTS 的响应（已取到响应但没有该头）
    pub fn absent() -> Self {
        Self {
            present: false,
            max_age: None,
            include_sub_domains: false,
            preload: false,
        }
    }

    /// 头存在且 max-age 可解析才是有效策略
    pub fn is_valid(&self) -> bool {
        self.present && self.max_age.is_some()
    }

    /// 是否达到 A+ 评级要求（有效且 max-age ≥ 6 个月）
    pub fn qualifies_for_a_plus(&self) -> bool {
        matches!(self.max_age, Some(age) if age >= HSTS_A_PLUS_MAX_AGE)
    }
}

/// 安全策略检查项：通过 / 未通过 / 未能判定 / 不适用
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SecurityCheck {
    /// 检查项标识（如 "HEARTBLEED"），非 UI 文案
    pub id: String,
    pub name: String,
    /// "pass" / "fail" / "unknown" / "na"
    pub status: String,
    pub detail: String,
}

/// 一次检测收集到的远程证据：发现项、评级与策略检查的唯一判定依据。
/// 每个字段都是实际观测结果或明确的"未判定"，不含由协议支持情况推断的结论
#[derive(Debug, Clone, Default)]
pub struct ScanEvidence {
    pub supported_versions: Vec<String>,
    pub cipher_suites: Vec<CipherSuite>,
    /// 服务器在 ≤TLS 1.2 探测的 ServerHello 中选择了 zlib 压缩
    pub compression_supported: bool,
    pub heartbleed: HeartbleedStatus,
    pub renegotiation: RenegotiationStatus,
    /// DHE 握手中观测到的最小 DH 素数位长
    pub dh_param_bits: Option<u32>,
    /// 与最小位长对应的套件名（证据文本用）
    pub dh_suite: Option<String>,
    pub hsts: Option<HstsInfo>,
}

/// Heartbleed（CVE-2014-0160）心跳回显探测结果
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HeartbleedStatus {
    /// 服务器按声明长度回显了内存数据（回显记录的字节数）
    Vulnerable(usize),
    /// 已完成探测，服务器未回显
    NotVulnerable,
    /// 未能完成 TLS 握手探测，无法判定
    #[default]
    Unknown,
}

/// RFC 5746 安全重协商支持情况
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenegotiationStatus {
    /// ServerHello 回应了空的 renegotiation_info 扩展
    Secure,
    /// 客户端声明支持后 ServerHello 未回应 renegotiation_info
    NotSupported,
    /// 未能获取 ServerHello，无法判定
    #[default]
    Unknown,
}

/// 检测目标：域名 + 可选直连 IP（curl --resolve 语义）。
/// SNI / ClientHello / 证书校验 / URL 主机名始终用域名；`ip` 只改变 TCP 连接目标
#[derive(Debug, Clone)]
struct ScanTarget {
    /// 已规范化的检测域名
    domain: String,
    /// 指定直连 IP；None = 交由系统解析（hosts 绑定经由这条路径生效）
    ip: Option<IpAddr>,
}

impl ScanTarget {
    /// 仅域名、系统解析
    fn new(domain: &str) -> Self {
        Self {
            domain: domain.to_string(),
            ip: None,
        }
    }
}

/// 所有 TCP 连接目标的唯一入口：指定 IP 时直连 SocketAddr（IPv6 安全，不做
/// 字符串拼接），否则「域名:端口」交由系统解析（hosts 绑定经这条路径生效）
async fn tcp_connect(target: &ScanTarget, port: u16) -> std::io::Result<tokio::net::TcpStream> {
    match target.ip {
        Some(ip) => tokio::net::TcpStream::connect(SocketAddr::new(ip, port)).await,
        None => tokio::net::TcpStream::connect(format!("{}:{}", target.domain, port)).await,
    }
}

/// HTTP 探测用 reqwest 构建器（三处探测共用）。指定 IP 时把域名解析固定到该 IP
/// （URL 主机名/SNI/证书校验不变），并关闭代理：代理会自行解析目标域名，
/// 指定 IP 的语义被架空，响应头证据会与 TLS 证据来自不同服务器
fn probe_client_builder(target: &ScanTarget) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .danger_accept_invalid_certs(true);
    if let Some(ip) = target.ip {
        builder = builder
            .resolve(&target.domain, SocketAddr::new(ip, 0))
            .no_proxy();
    }
    builder
}

fn resolve_domain_ip(domain: &str) -> Result<IpAddr, String> {
    match dns_lookup::lookup_host(domain) {
        Ok(ips) => {
            let ip_vec: Vec<IpAddr> = ips.into_iter().collect();
            if let Some(ip) = ip_vec.first() {
                Ok(*ip)
            } else {
                Err("No IP address found for domain".to_string())
            }
        }
        Err(e) => Err(format!("DNS resolution failed: {}", e)),
    }
}

/// 平明文 HTTP 头采集服务器标识（仅 IP 字面量目标可达；域名目标在 SocketAddr
/// 解析处即返回 None，指定 IP 检测时服务器标识由 fetch_https_headers 提供）
fn get_server_info(domain: &str, port: u16) -> Option<String> {
    let addr = match format!("{}:{}", domain, port).parse::<SocketAddr>() {
        Ok(addr) => addr,
        Err(_) => return None,
    };

    match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
        Ok(mut stream) => {
            // Try HTTPS request first for port 443, then HTTP for others
            let request = if port == 443 {
                // For HTTPS, we can't easily do a plain HTTP request over TLS here
                // We'll get this info from the TLS connection
                return None;
            } else {
                format!(
                    "HEAD / HTTP/1.1\r\nHost: {}\r\nUser-Agent: SSL-Checker/1.0\r\nConnection: close\r\n\r\n",
                    domain
                )
            };

            if std::io::Write::write_all(&mut stream, request.as_bytes()).is_err() {
                return None;
            }

            let mut reader = BufReader::new(&stream);
            let mut server_header = String::new();
            let mut powered_by = String::new();

            // Read response headers
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        if line.trim().is_empty() {
                            break; // End of headers
                        }

                        let line_lower = line.to_lowercase();
                        if line_lower.starts_with("server:") {
                            server_header =
                                line.trim().replace("Server: ", "").replace("server: ", "");
                        } else if line_lower.starts_with("x-powered-by:") {
                            powered_by = line
                                .trim()
                                .replace("X-Powered-By: ", "")
                                .replace("x-powered-by: ", "");
                        }
                    }
                    Err(_) => break,
                }
            }

            // Combine server info
            match (server_header.is_empty(), powered_by.is_empty()) {
                (false, false) => Some(format!("{} ({})", server_header, powered_by)),
                (false, true) => Some(server_header),
                (true, false) => Some(format!("Unknown ({})", powered_by)),
                (true, true) => None,
            }
        }
        Err(_) => None,
    }
}

/// HTTPS 根路径的响应头观测（服务器标识 + HSTS 策略）
#[derive(Debug, Default)]
struct HttpsHeaders {
    /// Server / X-Powered-By / Via 头拼成的服务器标识
    server_info: Option<String>,
    /// Strict-Transport-Security 解析结果；None = 未取到响应，无法判定
    hsts: Option<HstsInfo>,
}

async fn fetch_https_headers(target: &ScanTarget) -> Option<HttpsHeaders> {
    // Make an HTTPS request to get server headers
    let url = format!("https://{}/", target.domain);
    let client = probe_client_builder(target).build().ok()?;
    let response = client.head(&url).send().await.ok()?;
    let header_str = |name: &str| -> Option<&str> { response.headers().get(name)?.to_str().ok() };

    let mut parts = Vec::new();
    if let Some(server) = header_str("server") {
        parts.push(server.to_string());
    }
    if let Some(powered_by) = header_str("x-powered-by") {
        parts.push(format!("({powered_by})"));
    }
    if let Some(via) = header_str("via") {
        parts.push(format!("via {via}"));
    }
    let server_info = (!parts.is_empty()).then(|| parts.join(" "));

    let hsts = Some(match header_str("strict-transport-security") {
        Some(value) => parse_hsts_header(value),
        // 响应已拿到却没有该头：明确未启用
        None => HstsInfo::absent(),
    });

    Some(HttpsHeaders { server_info, hsts })
}

/// 解析 Strict-Transport-Security 响应头（RFC 6797 §6.1）。
/// 未知指令忽略；max-age 缺失或无法解析视为无效策略
fn parse_hsts_header(value: &str) -> HstsInfo {
    let mut info = HstsInfo {
        present: true,
        max_age: None,
        include_sub_domains: false,
        preload: false,
    };
    for directive in value.split(';') {
        let directive = directive.trim();
        let (name, param) = match directive.split_once('=') {
            Some((name, param)) => (name.trim(), param.trim().trim_matches('"')),
            None => (directive, ""),
        };
        match name.to_ascii_lowercase().as_str() {
            "max-age" => info.max_age = param.parse::<u64>().ok(),
            "includesubdomains" => info.include_sub_domains = true,
            "preload" => info.preload = true,
            _ => {}
        }
    }
    info
}

/// 证书签名算法 OID → 展示名。未收录的 OID 展示为 Unknown 并在评分中按
/// 未知算法计——MD2/MD4/MD5 等已破解的摘要必须映射出来，否则弱签名规则永不触发
fn get_signature_algorithm_name(oid: &Oid) -> String {
    let oid_str = oid.to_string();
    match oid_str.as_str() {
        "1.2.840.113549.1.1.2" => "MD2withRSA".to_string(),
        "1.2.840.113549.1.1.3" => "MD4withRSA".to_string(),
        "1.2.840.113549.1.1.4" => "MD5withRSA".to_string(),
        "1.2.840.113549.1.1.5" => "SHA1withRSA".to_string(),
        "1.2.840.113549.1.1.11" => "SHA256withRSA".to_string(),
        "1.2.840.113549.1.1.12" => "SHA384withRSA".to_string(),
        "1.2.840.113549.1.1.13" => "SHA512withRSA".to_string(),
        "1.2.840.113549.1.1.10" => "RSASSA-PSS".to_string(),
        "1.2.840.113549.1.1.14" => "SHA224withRSA".to_string(),
        "1.2.840.10045.4.1" => "ECDSA-with-SHA1".to_string(),
        "1.2.840.10045.4.3.1" => "ECDSA-with-SHA224".to_string(),
        "1.2.840.10045.4.3.2" => "ECDSA-with-SHA256".to_string(),
        "1.2.840.10045.4.3.3" => "ECDSA-with-SHA384".to_string(),
        "1.2.840.10045.4.3.4" => "ECDSA-with-SHA512".to_string(),
        "1.2.840.10040.4.3" => "DSA-with-SHA1".to_string(),
        "2.16.840.1.101.3.4.3.2" => "DSA-with-SHA256".to_string(),
        "1.3.101.112" => "Ed25519".to_string(),
        "1.3.101.113" => "Ed448".to_string(),
        "1.2.840.113549.1.1.1" => "RSA".to_string(),
        "1.2.840.10040.4.1" => "DSA".to_string(),
        _ => format!("Unknown ({})", oid_str),
    }
}

/// 已被破解、可伪造签名的摘要算法（MD2/MD4/MD5）
fn uses_broken_signature_hash(signature_algorithm: &str) -> bool {
    let lower = signature_algorithm.to_lowercase();
    ["md2", "md4", "md5"]
        .iter()
        .any(|hash| lower.contains(hash))
}

fn uses_sha1_signature(signature_algorithm: &str) -> bool {
    signature_algorithm.to_lowercase().contains("sha1")
}

fn classify_cipher_suite_strength(cipher_name: &str) -> String {
    let cipher_lower = cipher_name.to_lowercase();

    // Weak ciphers
    if cipher_lower.contains("null")
        || cipher_lower.contains("anon")
        || cipher_lower.contains("export")
        || (cipher_lower.contains("des") && !cipher_lower.contains("3des"))
        || cipher_lower.contains("rc4")
        || cipher_lower.contains("md5")
        || cipher_lower.contains("idea")
    {
        return "WEAK".to_string();
    }

    // High strength - modern AEAD ciphers（需在 AES-CBC 判定之前检查，
    // 避免 AES_128_GCM 命中 "aes128" 被降级）
    if cipher_lower.contains("gcm")
        || cipher_lower.contains("chacha20")
        || cipher_lower.contains("poly1305")
        || cipher_lower.contains("ccm")
    {
        return "HIGH".to_string();
    }

    // Medium strength
    if cipher_lower.contains("3des")
        || cipher_lower.contains("aes")
        || cipher_lower.contains("camellia")
    {
        return "MEDIUM".to_string();
    }

    "MEDIUM".to_string() // Default
}

/// 需要探测的协议版本（顺序即展示顺序）
const PROBED_VERSIONS: &[&str] = &[
    "SSL 2.0", "SSL 3.0", "TLS 1.0", "TLS 1.1", "TLS 1.2", "TLS 1.3",
];

/// 原始握手探测用的协议版本参数
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProbeVersion {
    name: &'static str,
    major: u8,
    minor: u8,
}

/// 默认探测 TLS 1.2：绝大多数遗留探测的基准版本
impl Default for ProbeVersion {
    fn default() -> Self {
        PROBE_TLS12
    }
}

const PROBE_SSL30: ProbeVersion = ProbeVersion {
    name: "SSL 3.0",
    major: 3,
    minor: 0,
};
const PROBE_TLS10: ProbeVersion = ProbeVersion {
    name: "TLS 1.0",
    major: 3,
    minor: 1,
};
const PROBE_TLS11: ProbeVersion = ProbeVersion {
    name: "TLS 1.1",
    major: 3,
    minor: 2,
};
const PROBE_TLS12: ProbeVersion = ProbeVersion {
    name: "TLS 1.2",
    major: 3,
    minor: 3,
};

fn probe_version_by_name(name: &str) -> Option<ProbeVersion> {
    match name {
        "SSL 3.0" => Some(PROBE_SSL30),
        "TLS 1.0" => Some(PROBE_TLS10),
        "TLS 1.1" => Some(PROBE_TLS11),
        "TLS 1.2" => Some(PROBE_TLS12),
        // TLS 1.3 由 rustls 做真实握手探测（见 probe_tls13_suites），不走原始 ClientHello
        _ => None,
    }
}

/// 单次检测允许的并发探测连接上限。各协议版本的套件枚举共享同一个限额：
/// 既缩短高延迟链路上的总耗时，又避免对目标瞬时打出过多连接
const SCAN_MAX_CONCURRENCY: usize = 32;

/// ALPN 与 HTTP/2、SPDY、HTTP/3 支持性：与具体协议版本无关，整个检测只探测一次
#[derive(Debug, Default)]
struct HttpFeatures {
    alpn_protocols: Option<Vec<String>>,
    http2_support: Option<bool>,
    spdy_support: Option<bool>,
    http3_support: Option<bool>,
}

/// ALPN / SPDY / HTTP3 探测相互独立，并发执行
async fn probe_http_features(target: &ScanTarget, port: u16) -> HttpFeatures {
    let (alpn, spdy, http3) = tokio::join!(
        check_alpn_support(target, port),
        check_spdy_support(target, port),
        check_http3_support(target, port),
    );
    let alpn_protocols = alpn.ok();
    // HTTP/2 以 ALPN 是否协商出 h2 为准（浏览器同样只经 ALPN 协商 HTTP/2），
    // 不另发 h2 请求——对不支持 HTTP/2 的服务器那次请求要等到超时才返回
    let http2_support = alpn_protocols
        .as_ref()
        .map(|protocols| protocols.iter().any(|protocol| protocol == "h2"));
    HttpFeatures {
        alpn_protocols,
        http2_support,
        spdy_support: spdy.ok(),
        http3_support: http3.ok(),
    }
}

/// 各协议版本是否受支持（保持 PROBED_VERSIONS 顺序）。各版本并发探测——
/// 服务器对 SSL 2.0 / TLS 1.3 探测不应答时要吃满超时，串行会把耗时逐项叠加
async fn probe_protocol_versions(target: &ScanTarget, port: u16) -> Vec<(&'static str, bool)> {
    futures::future::join_all(PROBED_VERSIONS.iter().map(|version| async move {
        (
            *version,
            check_tls_version_support(target, port, version).await,
        )
    }))
    .await
}

/// 协议与套件扫描结果
#[derive(Debug, Default)]
struct ProtocolScan {
    /// 各版本展示详情（保持 PROBED_VERSIONS 顺序）
    protocol_support: Vec<ProtocolSupport>,
    /// 受支持的版本及其真实枚举到的套件
    per_version: Vec<(String, Vec<CipherSuite>)>,
    /// 服务器是否在任一探测的 ServerHello 中选择了 zlib 压缩
    compression_supported: bool,
}

/// 把版本支持结果、各受支持版本的套件枚举结果与 HTTP 特性合成各版本的展示详情。
/// `enumerations` 与 `version_support` 中受支持的版本同序
fn assemble_protocol_support(
    version_support: &[(&'static str, bool)],
    enumerations: Vec<(Vec<CipherSuite>, bool)>,
    features: &HttpFeatures,
) -> ProtocolScan {
    let mut enumerations = enumerations.into_iter();
    let mut scan = ProtocolScan {
        protocol_support: Vec::with_capacity(version_support.len()),
        ..Default::default()
    };
    for (version, supported) in version_support {
        if !*supported {
            scan.protocol_support.push(ProtocolSupport {
                version: version.to_string(),
                supported: false,
                cipher_suites: Vec::new(),
                alpn_protocols: None,
                http2_support: None,
                spdy_support: None,
                http3_support: None,
            });
            continue;
        }
        let (cipher_suites, zlib) = enumerations.next().unwrap_or_default();
        scan.compression_supported |= zlib;
        scan.per_version
            .push((version.to_string(), cipher_suites.clone()));
        scan.protocol_support.push(ProtocolSupport {
            version: version.to_string(),
            supported: true,
            cipher_suites,
            alpn_protocols: features.alpn_protocols.clone(),
            http2_support: features.http2_support,
            spdy_support: features.spdy_support,
            http3_support: features.http3_support,
        });
    }
    scan
}

async fn check_tls_version_support(target: &ScanTarget, port: u16, version: &str) -> bool {
    match version {
        // SSL 2.0 使用 V2 格式握手探测
        "SSL 2.0" => probe_ssl_v2(target, port).await,
        // TLS 1.3：rustls 实现了全部三个标准 TLS 1.3 套件，真实握手即可判定
        "TLS 1.3" => tls_handshake_succeeds(target, port, &[&rustls::version::TLS13], None).await,
        // TLS 1.2：rustls 连不上不代表服务器不支持——只提供 rustls 没有的套件
        // （RC4/3DES/DHE/NULL 等）的服务器同样会说 TLS 1.2，用原始 ClientHello 兜底
        "TLS 1.2" => {
            tls_handshake_succeeds(target, port, &[&rustls::version::TLS12], None).await
                || raw_version_supported(target, port, PROBE_TLS12).await
        }
        // SSL 3.0 / TLS 1.0 / TLS 1.1 rustls 不支持，用原始 ClientHello 探测
        _ => match probe_version_by_name(version) {
            Some(probe) => raw_version_supported(target, port, probe).await,
            None => false,
        },
    }
}

/// 原始 ClientHello 版本探测：服务器以精确版本回应 ServerHello 即视为支持。
/// 服务器回应其他版本属协议违规，不能视为支持
async fn raw_version_supported(target: &ScanTarget, port: u16, probe: ProbeVersion) -> bool {
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: candidate_codes(probe.name),
        include_sni: probe != PROBE_SSL30,
        include_sig_algs: probe == PROBE_TLS12,
        ..Default::default()
    };
    let hello = build_client_hello(&target.domain, &opts);
    probe_tls_handshake(target, port, &hello)
        .await
        .and_then(|record| parse_server_hello(&record))
        .is_some_and(|info| info.legacy_version == Some((probe.major, probe.minor)))
}

/// ring provider：项目统一 TLS provider（避免 aws-lc-rs 拉入 NASM/Go 构建依赖）。
/// rustls 0.23.48 起因 ring 不支持后量子算法弃用 default_provider——
/// SSL 诊断只探测既有服务器的握手能力，与后量子密钥交换无关，显式保留
pub(crate) fn ring_provider() -> rustls::crypto::CryptoProvider {
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
}

/// 用 rustls 以指定的协议版本（可选：再限定单个套件）完成真实握手（单次尝试）。
/// 协议/套件支持与证书有效性无关（诊断场景正是证书有问题的服务器），
/// 使用放行型验证器，验证失败不影响探测结果
async fn tls_handshake_once(
    target: &ScanTarget,
    port: u16,
    versions: &[&'static rustls::SupportedProtocolVersion],
    only_suite: Option<rustls::SupportedCipherSuite>,
) -> ProbeOutcome<()> {
    let _ = ring_provider().install_default();

    let server_name = match ServerName::try_from(target.domain.to_string()) {
        Ok(name) => name,
        Err(_) => return ProbeOutcome::Rejected,
    };

    let (config, _) = diagnostics_client_config_with(versions, only_suite);
    let connector = TlsConnector::from(Arc::new(config));

    let stream = match tokio::time::timeout(Duration::from_secs(5), tcp_connect(target, port)).await
    {
        Ok(Ok(stream)) => stream,
        _ => return ProbeOutcome::Unreachable,
    };

    match tokio::time::timeout(
        Duration::from_secs(5),
        connector.connect(server_name, stream),
    )
    .await
    {
        Ok(Ok(_)) => ProbeOutcome::Completed(()),
        Err(_) => ProbeOutcome::Silent, // ClientHello 已发出但服务器未完成握手
        // 握手期间的 I/O 错误（连接被断开、重置）不是"服务器不支持"的证据
        Ok(Err(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::TimedOut
            ) =>
        {
            ProbeOutcome::Unreachable
        }
        // 服务器回 alert 或协议层报错（rustls 错误以 io::Error 包装）：明确拒绝
        Ok(Err(_)) => ProbeOutcome::Rejected,
    }
}

/// 用 rustls 以指定的协议版本（可选：再限定单个套件）完成真实握手是否成功。
/// 连不上与静默超时都会重试；服务器明确拒绝（或重试耗尽）时返回 false
async fn tls_handshake_succeeds(
    target: &ScanTarget,
    port: u16,
    versions: &[&'static rustls::SupportedProtocolVersion],
    only_suite: Option<rustls::SupportedCipherSuite>,
) -> bool {
    probe_until_concluded(
        |_| tls_handshake_once(target, port, versions, only_suite),
        PROBE_RETRY_DELAY,
    )
    .await
    .is_some()
}

/// 候选表中 rustls（ring provider）能实际用于握手的 TLS 1.3 套件：(IANA 代码, 套件名, rustls 套件)。
/// AES-CCM 等候选不在 ring provider 内，探测不到，直接排除
fn tls13_candidate_suites() -> Vec<(u16, &'static str, rustls::SupportedCipherSuite)> {
    let available = ring_provider().cipher_suites;
    CANDIDATE_SUITES
        .iter()
        .filter(|(_, _, versions)| versions.contains(&"TLS 1.3"))
        .filter_map(|(code, name, _)| {
            let suite = *available
                .iter()
                .find(|suite| u16::from(suite.suite()) == *code)?;
            Some((*code, *name, suite))
        })
        .collect()
}

/// 逐个 TLS 1.3 套件用 rustls 完成受限的真实握手。rustls 自带 x25519 与 P-256 两份
/// key share 并能响应 HelloRetryRequest——手工拼 TLS 1.3 ClientHello 只能携带 x25519
/// 占位公钥，服务器偏好其他曲线时拿不到结论
async fn probe_tls13_suites(target: &ScanTarget, port: u16) -> Vec<CipherSuite> {
    let mut accepted = Vec::new();
    for (code, name, suite) in tls13_candidate_suites() {
        let _ = code;
        if tls_handshake_succeeds(target, port, &[&rustls::version::TLS13], Some(suite)).await {
            accepted.push(CipherSuite {
                name: name.to_string(),
                versions: vec!["TLS 1.3".to_string()],
                strength: classify_cipher_suite_strength(name),
                server_order: false,
            });
        }
    }
    accepted
}

// ---------------------------------------------------------------------------
// 模拟低版本客户端握手兼容性
// ---------------------------------------------------------------------------

/// 一个模拟客户端的能力画像（近似画像：TLS 版本与加密套件取自该客户端发布时的
/// 默认配置，用于判断「老设备能否连上」）。versions 从新到旧。
struct ClientProfile {
    /// 展示名称（中文原文，经 t() 本地化）
    name: &'static str,
    /// 支持的 TLS 版本（新 → 旧）
    versions: &'static [&'static str],
    /// 客户端默认提供的加密套件（Wire 名称，与 CANDIDATE_SUITES 对应）
    suites: &'static [&'static str],
}

/// 客户端兼容性检测结果：按该客户端的真实握手画像发 ClientHello，
/// 服务器能否协商成功
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ClientCompatibility {
    /// 客户端展示名
    pub client: String,
    /// 服务器能否与该客户端完成握手
    pub supported: bool,
    /// 命中的协议版本
    pub protocol: Option<String>,
    /// 命中的加密套件
    pub cipher: Option<String>,
    /// 说明：支持时的协商结果；不支持时的拒绝原因
    pub reason: String,
}

/// 各客户端画像的 TLS 1.2 现代套件组（ECDHE + AEAD/CBC）
const MODERN_TLS12_SUITES: &[&str] = &[
    "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
    "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
    "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
    "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
    "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
    "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
    "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
    "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
    "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA",
    "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA",
];

/// 客户端画像表（老 → 新排序，便于阅读结果矩阵）。
/// 画像为近似值：以各系统/浏览器默认启用集合为准，不包含需要手动开启的套件
const CLIENT_PROFILES: &[ClientProfile] = &[
    ClientProfile {
        name: "Windows XP / IE 8",
        versions: &["TLS 1.0"],
        suites: &[
            "TLS_RSA_WITH_RC4_128_MD5",
            "TLS_RSA_WITH_RC4_128_SHA",
            "TLS_RSA_WITH_3DES_EDE_CBC_SHA",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
            "TLS_DHE_RSA_WITH_3DES_EDE_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_128_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "Windows 7 / IE 11",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: &[
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_3DES_EDE_CBC_SHA",
            "TLS_RSA_WITH_RC4_128_SHA",
        ],
    },
    ClientProfile {
        name: "Android 4.4",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: &[
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_3DES_EDE_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "Android 5.0–6.0",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: &[
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "Android 7.0–9.0",
        versions: &["TLS 1.2"],
        suites: MODERN_TLS12_SUITES,
    },
    ClientProfile {
        name: "Android 10+",
        versions: &["TLS 1.3", "TLS 1.2"],
        suites: &[
            "TLS_AES_128_GCM_SHA256",
            "TLS_AES_256_GCM_SHA384",
            "TLS_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "iOS 9 / iOS 10",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: &[
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "Java 8",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: &[
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
            "TLS_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            "TLS_RSA_WITH_AES_256_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_DHE_RSA_WITH_AES_256_CBC_SHA",
        ],
    },
    ClientProfile {
        name: "Chrome 49",
        versions: &["TLS 1.2", "TLS 1.1", "TLS 1.0"],
        suites: MODERN_TLS12_SUITES,
    },
    ClientProfile {
        name: "现代浏览器（Chrome / Firefox / Safari 最新）",
        versions: &["TLS 1.3", "TLS 1.2"],
        suites: &[
            "TLS_AES_128_GCM_SHA256",
            "TLS_AES_256_GCM_SHA384",
            "TLS_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
        ],
    },
];

/// 单次握手尝试：指定版本下提供该客户端声明的套件（按候选表强弱序）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientAttempt {
    version: &'static str,
    codes: Vec<u16>,
}

/// 客户端在各版本下的握手尝试序列（新版本在前；套件按候选表顺序；
/// 无交集版本跳过）。纯计算，便于单测
fn client_attempts(profile: &ClientProfile) -> Vec<ClientAttempt> {
    let mut attempts = Vec::new();
    for &version in profile.versions {
        let codes: Vec<u16> = CANDIDATE_SUITES
            .iter()
            .filter(|(_, name, versions)| {
                versions.contains(&version) && profile.suites.contains(name)
            })
            .map(|(code, _, _)| *code)
            .collect();
        if !codes.is_empty() {
            attempts.push(ClientAttempt { version, codes });
        }
    }
    attempts
}

/// 组装兼容性结果（命中结果注入，便于单测）
fn client_compatibility_from(
    profile: &ClientProfile,
    hit: Option<(String, String)>,
    attempts: &[ClientAttempt],
) -> ClientCompatibility {
    match hit {
        Some((version, cipher)) => ClientCompatibility {
            client: t(profile.name).to_string(),
            supported: true,
            reason: tf("握手成功：协商 {} / {}", &[&version, &cipher]),
            protocol: Some(version),
            cipher: Some(cipher),
        },
        None => ClientCompatibility {
            client: t(profile.name).to_string(),
            supported: false,
            protocol: None,
            cipher: None,
            reason: match attempts.first() {
                Some(first) => tf(
                    "握手失败：服务器拒绝了该客户端的 {} 种协议/套件组合（最高尝试 {}）",
                    &[&attempts.len().to_string(), first.version],
                ),
                None => t("该客户端声明的套件均不在探测候选表内").to_string(),
            },
        },
    }
}

/// 按客户端画像做一次真实握手尝试，返回 (协议版本, 套件名)
async fn attempt_client_handshake(
    target: &ScanTarget,
    port: u16,
    attempt: &ClientAttempt,
) -> Option<(String, String)> {
    if attempt.version == "TLS 1.3" {
        // TLS 1.3 用 rustls 逐套件握手（原始 ClientHello 只能带 x25519 占位公钥）
        for (code, name, suite) in tls13_candidate_suites() {
            if !attempt.codes.contains(&code) {
                continue;
            }
            if tls_handshake_succeeds(target, port, &[&rustls::version::TLS13], Some(suite)).await {
                return Some((attempt.version.to_string(), name.to_string()));
            }
        }
        return None;
    }

    // TLS ≤ 1.2：原始 ClientHello 携带该客户端的套件列表
    let probe = probe_version_by_name(attempt.version)?;
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: attempt.codes.clone(),
        offer_zlib: probe != PROBE_SSL30,
        include_sni: true,
        include_sig_algs: probe == PROBE_TLS12,
        ..Default::default()
    };
    let hello = build_client_hello(&target.domain, &opts);
    let record = probe_tls_handshake(target, port, &hello).await?;
    let info = parse_server_hello(&record)?;
    // 必须精确匹配响应版本，且选中套件在客户端提供列表内
    if info.legacy_version != Some((probe.major, probe.minor)) {
        return None;
    }
    let picked = info.cipher_suite?;
    if !attempt.codes.contains(&picked) {
        return None;
    }
    let name = CANDIDATE_SUITES
        .iter()
        .find(|(code, _, _)| *code == picked)?
        .1;
    Some((attempt.version.to_string(), name.to_string()))
}

/// 按客户端画像逐版本尝试握手（新版本在前，命中即止）
async fn probe_client_profile(
    target: &ScanTarget,
    port: u16,
    profile: &ClientProfile,
) -> ClientCompatibility {
    let attempts = client_attempts(profile);
    let mut hit = None;
    for attempt in &attempts {
        if let Some(found) = attempt_client_handshake(target, port, attempt).await {
            hit = Some(found);
            break;
        }
    }
    client_compatibility_from(profile, hit, &attempts)
}

/// 全部客户端画像并发探测（共享并发限额，结果保持画像表顺序）
async fn probe_client_compatibility(
    target: &ScanTarget,
    port: u16,
    limiter: Arc<tokio::sync::Semaphore>,
) -> Vec<ClientCompatibility> {
    futures::future::join_all(CLIENT_PROFILES.iter().map(|profile| {
        let target = target.clone();
        let limiter = limiter.clone();
        async move {
            let _permit = limiter.acquire().await;
            probe_client_profile(&target, port, profile).await
        }
    }))
    .await
}

/// TLS 记录类型（RFC 5246 §6.2.1）与握手消息类型（RFC 5246 §7.4）
const REC_ALERT: u8 = 0x15;
const REC_HANDSHAKE: u8 = 0x16;
const REC_HEARTBEAT: u8 = 0x18;
const HS_SERVER_HELLO: u8 = 0x02;
const HS_CERTIFICATE: u8 = 0x0B;
const HS_SERVER_KEY_EXCHANGE: u8 = 0x0C;
const HS_SERVER_HELLO_DONE: u8 = 0x0E;

/// DH 参数强度阈值（RFC 7919）：低于 1024 位可被直接破解，低于 2048 位为弱参数
const DH_INSECURE_BITS: u32 = 1024;
const DH_MIN_BITS: u32 = 2048;

/// 单条 TLS 记录的长度上限（密文记录 2^14 + 2048）
const MAX_RECORD_LEN: usize = 16384 + 2048;
/// ServerHelloDone 之前握手数据的重组上限：证书消息通常数 KB，
/// 1 MiB 既够用又能兜住恶意服务器的无限数据流
const MAX_HANDSHAKE_BYTES: usize = 1 << 20;

/// 候选表里复用的版本组
const V_TLS12: &[&str] = &["TLS 1.2"];
const V_TLS10_12: &[&str] = &["TLS 1.0", "TLS 1.1", "TLS 1.2"];
const V_TLS11: &[&str] = &["TLS 1.0", "TLS 1.1"];
const V_SSL3_TLS11: &[&str] = &["SSL 3.0", "TLS 1.0", "TLS 1.1"];
const V_SSL3_TLS12: &[&str] = &["SSL 3.0", "TLS 1.0", "TLS 1.1", "TLS 1.2"];

/// 套件候选表：(IANA 代码, 名称, 适用探测版本)。
/// 自上而下由强到弱。覆盖 rustls 无法探测的 CBC/RC4/3DES/DES/EXPORT/NULL/aNULL/
/// 静态 DH·ECDH/IDEA 等套件——不在表里的弱套件永远不会被发现，弱套件的覆盖必须完整。
/// 编号与名称以 IANA TLS Cipher Suites 注册表为准（0x0060、0x0062、0x0064 为历史上
/// OpenSSL 等实现识别的 EXPORT1024 草案套件，IANA 未注册，名称沿用草案）。
/// 需要 DSA 证书的 DSS 套件不在表内：现代客户端不信任 DSA 证书，TLS 部署中已绝迹，
/// 而每个候选都是一次对目标的探测连接。
const CANDIDATE_SUITES: &[(u16, &str, &[&str])] = &[
    // ---- TLS 1.3 ----
    (0x1301, "TLS_AES_128_GCM_SHA256", &["TLS 1.3"]),
    (0x1302, "TLS_AES_256_GCM_SHA384", &["TLS 1.3"]),
    (0x1303, "TLS_CHACHA20_POLY1305_SHA256", &["TLS 1.3"]),
    (0x1304, "TLS_AES_128_CCM_SHA256", &["TLS 1.3"]),
    (0x1305, "TLS_AES_128_CCM_8_SHA256", &["TLS 1.3"]),
    // ---- TLS 1.2 AEAD：临时密钥交换（具备前向保密）----
    (0xC02F, "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0xC030, "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    (0xC02B, "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0xC02C, "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    (
        0xCCA8,
        "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
        V_TLS12,
    ),
    (
        0xCCA9,
        "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        V_TLS12,
    ),
    (0x009E, "TLS_DHE_RSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0x009F, "TLS_DHE_RSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    // ---- TLS 1.2 AEAD：静态密钥交换（无前向保密）----
    (0x009C, "TLS_RSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0x009D, "TLS_RSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    (0xC02D, "TLS_ECDH_ECDSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0xC02E, "TLS_ECDH_ECDSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    (0xC031, "TLS_ECDH_RSA_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0xC032, "TLS_ECDH_RSA_WITH_AES_256_GCM_SHA384", V_TLS12),
    // ---- TLS 1.2 AEAD：匿名密钥交换（不验证服务器身份）----
    (0x00A6, "TLS_DH_anon_WITH_AES_128_GCM_SHA256", V_TLS12),
    (0x00A7, "TLS_DH_anon_WITH_AES_256_GCM_SHA384", V_TLS12),
    // ---- TLS 1.2 CBC-SHA256/384：临时密钥交换 ----
    (0xC027, "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0xC028, "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA384", V_TLS12),
    (0xC023, "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0xC024, "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA384", V_TLS12),
    (0x0067, "TLS_DHE_RSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0x006B, "TLS_DHE_RSA_WITH_AES_256_CBC_SHA256", V_TLS12),
    // ---- TLS 1.2 CBC-SHA256/384：静态密钥交换 ----
    (0x003C, "TLS_RSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0x003D, "TLS_RSA_WITH_AES_256_CBC_SHA256", V_TLS12),
    (0xC025, "TLS_ECDH_ECDSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0xC026, "TLS_ECDH_ECDSA_WITH_AES_256_CBC_SHA384", V_TLS12),
    (0xC029, "TLS_ECDH_RSA_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0xC02A, "TLS_ECDH_RSA_WITH_AES_256_CBC_SHA384", V_TLS12),
    // ---- TLS 1.2 CBC-SHA256：匿名密钥交换 ----
    (0x006C, "TLS_DH_anon_WITH_AES_128_CBC_SHA256", V_TLS12),
    (0x006D, "TLS_DH_anon_WITH_AES_256_CBC_SHA256", V_TLS12),
    // ---- CBC-SHA（TLS 1.0/1.1/1.2）：临时密钥交换 ----
    (0xC013, "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0xC014, "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0xC009, "TLS_ECDHE_ECDSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0xC00A, "TLS_ECDHE_ECDSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0x0033, "TLS_DHE_RSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0x0039, "TLS_DHE_RSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0x0045, "TLS_DHE_RSA_WITH_CAMELLIA_128_CBC_SHA", V_TLS10_12),
    (0x0088, "TLS_DHE_RSA_WITH_CAMELLIA_256_CBC_SHA", V_TLS10_12),
    // ---- CBC-SHA：静态密钥交换 ----
    (0x002F, "TLS_RSA_WITH_AES_128_CBC_SHA", V_SSL3_TLS12),
    (0x0035, "TLS_RSA_WITH_AES_256_CBC_SHA", V_SSL3_TLS12),
    (0x0041, "TLS_RSA_WITH_CAMELLIA_128_CBC_SHA", V_TLS10_12),
    (0x0084, "TLS_RSA_WITH_CAMELLIA_256_CBC_SHA", V_TLS10_12),
    (0x0010, "TLS_DH_RSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0x0031, "TLS_DH_RSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0x0037, "TLS_DH_RSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0xC004, "TLS_ECDH_ECDSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0xC005, "TLS_ECDH_ECDSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0xC00E, "TLS_ECDH_RSA_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0xC00F, "TLS_ECDH_RSA_WITH_AES_256_CBC_SHA", V_TLS10_12),
    // ---- CBC-SHA：匿名密钥交换 ----
    (0x0034, "TLS_DH_anon_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0x003A, "TLS_DH_anon_WITH_AES_256_CBC_SHA", V_TLS10_12),
    (0xC018, "TLS_ECDH_anon_WITH_AES_128_CBC_SHA", V_TLS10_12),
    (0xC019, "TLS_ECDH_anon_WITH_AES_256_CBC_SHA", V_TLS10_12),
    // ---- RC4（弱）----
    (0x0005, "TLS_RSA_WITH_RC4_128_SHA", V_SSL3_TLS12),
    (0x0004, "TLS_RSA_WITH_RC4_128_MD5", V_SSL3_TLS12),
    (0xC011, "TLS_ECDHE_RSA_WITH_RC4_128_SHA", V_TLS10_12),
    (0xC007, "TLS_ECDHE_ECDSA_WITH_RC4_128_SHA", V_TLS10_12),
    (0xC002, "TLS_ECDH_ECDSA_WITH_RC4_128_SHA", V_TLS10_12),
    (0xC00C, "TLS_ECDH_RSA_WITH_RC4_128_SHA", V_TLS10_12),
    (0xC016, "TLS_ECDH_anon_WITH_RC4_128_SHA", V_TLS10_12),
    (0x0018, "TLS_DH_anon_WITH_RC4_128_MD5", V_TLS11),
    // ---- 3DES（弱：64 位分组）----
    (0x000A, "TLS_RSA_WITH_3DES_EDE_CBC_SHA", V_SSL3_TLS12),
    (0xC012, "TLS_ECDHE_RSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0xC008, "TLS_ECDHE_ECDSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0x0016, "TLS_DHE_RSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0xC003, "TLS_ECDH_ECDSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0xC00D, "TLS_ECDH_RSA_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0xC017, "TLS_ECDH_anon_WITH_3DES_EDE_CBC_SHA", V_TLS10_12),
    (0x001B, "TLS_DH_anon_WITH_3DES_EDE_CBC_SHA", V_SSL3_TLS11),
    // ---- 单重 DES（弱：56 位密钥）----
    (0x0009, "TLS_RSA_WITH_DES_CBC_SHA", V_SSL3_TLS11),
    (0x0015, "TLS_DHE_RSA_WITH_DES_CBC_SHA", V_TLS11),
    (0x000F, "TLS_DH_RSA_WITH_DES_CBC_SHA", V_SSL3_TLS11),
    (0x001A, "TLS_DH_anon_WITH_DES_CBC_SHA", V_SSL3_TLS11),
    (0x0062, "TLS_RSA_EXPORT1024_WITH_DES_CBC_SHA", V_SSL3_TLS11),
    // ---- IDEA（弱：64 位分组）----
    (0x0007, "TLS_RSA_WITH_IDEA_CBC_SHA", V_SSL3_TLS12),
    // ---- EXPORT 级（弱：出口级密钥长度）----
    (0x0003, "TLS_RSA_EXPORT_WITH_RC4_40_MD5", V_SSL3_TLS12),
    (0x0006, "TLS_RSA_EXPORT_WITH_RC2_CBC_40_MD5", V_SSL3_TLS12),
    (0x0008, "TLS_RSA_EXPORT_WITH_DES40_CBC_SHA", V_SSL3_TLS12),
    (0x0060, "TLS_RSA_EXPORT1024_WITH_RC4_56_MD5", V_SSL3_TLS12),
    (0x0064, "TLS_RSA_EXPORT1024_WITH_RC4_56_SHA", V_SSL3_TLS12),
    (
        0x0014,
        "TLS_DHE_RSA_EXPORT_WITH_DES40_CBC_SHA",
        V_SSL3_TLS12,
    ),
    (0x000E, "TLS_DH_RSA_EXPORT_WITH_DES40_CBC_SHA", V_SSL3_TLS12),
    (0x0017, "TLS_DH_anon_EXPORT_WITH_RC4_40_MD5", V_SSL3_TLS12),
    (
        0x0019,
        "TLS_DH_anon_EXPORT_WITH_DES40_CBC_SHA",
        V_SSL3_TLS12,
    ),
    // ---- NULL 加密（弱：明文传输）----
    (0x0001, "TLS_RSA_WITH_NULL_MD5", V_SSL3_TLS11),
    (0x0002, "TLS_RSA_WITH_NULL_SHA", V_SSL3_TLS11),
    (0x003B, "TLS_RSA_WITH_NULL_SHA256", V_TLS12),
    (0xC010, "TLS_ECDHE_RSA_WITH_NULL_SHA", V_TLS10_12),
    (0xC006, "TLS_ECDHE_ECDSA_WITH_NULL_SHA", V_TLS10_12),
    (0xC00B, "TLS_ECDH_RSA_WITH_NULL_SHA", V_TLS10_12),
    (0xC001, "TLS_ECDH_ECDSA_WITH_NULL_SHA", V_TLS10_12),
    (0xC015, "TLS_ECDH_anon_WITH_NULL_SHA", V_TLS10_12),
];

/// 探测用 ClientHello 参数。默认只带常规扩展，专项探测按需打开对应开关
#[derive(Debug, Default)]
struct ClientHelloOptions {
    probe: ProbeVersion,
    cipher_codes: Vec<u16>,
    /// 同时提供 zlib 压缩方法，用于检测 CRIME 前提条件
    offer_zlib: bool,
    include_sni: bool,
    /// TLS 1.2 服务器通常要求 signature_algorithms 扩展
    include_sig_algs: bool,
    /// 携带空的 renegotiation_info 扩展（RFC 5746 安全重协商探测）
    include_renegotiation_info: bool,
    /// 声明支持心跳扩展（RFC 6520），Heartbleed 探测用
    include_heartbeat: bool,
}

/// 探测包随机数：无需密码学强度，避免每次发送相同内容即可
fn probe_random_bytes(len: usize) -> Vec<u8> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut state = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

fn push_extension(exts: &mut Vec<u8>, ext_type: u16, body: &[u8]) {
    exts.extend_from_slice(&ext_type.to_be_bytes());
    exts.extend_from_slice(&(body.len() as u16).to_be_bytes());
    exts.extend_from_slice(body);
}

/// 候选表中适用于指定协议版本的套件代码（保持表内的强弱顺序）
fn candidate_codes(version: &str) -> Vec<u16> {
    CANDIDATE_SUITES
        .iter()
        .filter(|(_, _, vs)| vs.contains(&version))
        .map(|(code, _, _)| *code)
        .collect()
}

/// 构造探测用（≤TLS 1.2）的原始 ClientHello
fn build_client_hello(domain: &str, opts: &ClientHelloOptions) -> Vec<u8> {
    let mut body = Vec::new();

    body.extend_from_slice(&[opts.probe.major, opts.probe.minor]); // client_version
    body.extend_from_slice(&probe_random_bytes(32));
    body.push(0x00); // session_id 长度 = 0

    // cipher_suites
    body.extend_from_slice(&((opts.cipher_codes.len() * 2) as u16).to_be_bytes());
    for code in &opts.cipher_codes {
        body.extend_from_slice(&code.to_be_bytes());
    }

    // compression_methods：null（可选 zlib）
    if opts.offer_zlib {
        body.extend_from_slice(&[0x02, 0x00, 0x01]);
    } else {
        body.extend_from_slice(&[0x01, 0x00]);
    }

    // SSL 3.0 不携带扩展
    if opts.probe != PROBE_SSL30 {
        let mut exts = Vec::new();

        if opts.include_sni && !domain.is_empty() {
            let mut list = vec![0x00u8];
            list.extend_from_slice(&(domain.len() as u16).to_be_bytes());
            list.extend_from_slice(domain.as_bytes());
            let mut sni_body = Vec::new();
            sni_body.extend_from_slice(&(list.len() as u16).to_be_bytes());
            sni_body.extend_from_slice(&list);
            push_extension(&mut exts, 0x0000, &sni_body);
        }

        // supported_groups（x25519 / secp256r1 / secp384r1 / secp521r1）+ ec_point_formats：
        // 所有带扩展的版本都带上。ECDHE/ECDH 套件要求客户端声明曲线，缺失时部分实现
        // （JSSE/schannel 等）不选 ECC 套件，RC4/3DES 的 ECC 变体就会漏报；
        // TLS 1.3 中该扩展与 signature_algorithms 均为必发（RFC 8446 §9.2）。
        // 注意不可重复添加，重复扩展会被服务器以 illegal_parameter 拒绝。
        push_extension(
            &mut exts,
            0x000a,
            &[0x00, 0x08, 0x00, 0x1d, 0x00, 0x17, 0x00, 0x18, 0x00, 0x19],
        );
        // ec_point_formats：格式个数(1) + uncompressed(0)
        push_extension(&mut exts, 0x000b, &[0x01, 0x00]);

        if opts.include_sig_algs {
            // 现代算法在前，SHA-1/DSA 置底以兼容只认旧算法的遗留服务器
            let algs: [u16; 13] = [
                0x0403, 0x0503, 0x0603, // ECDSA SHA256/384/512
                0x0804, 0x0805, 0x0806, // RSA-PSS
                0x0401, 0x0501, 0x0601, // RSA PKCS1
                0x0402, // DSA SHA256
                0x0201, 0x0203, 0x0202, // RSA / ECDSA / DSA with SHA1
            ];
            let mut body = Vec::new();
            body.extend_from_slice(&((algs.len() * 2) as u16).to_be_bytes());
            for alg in algs {
                body.extend_from_slice(&alg.to_be_bytes());
            }
            push_extension(&mut exts, 0x000d, &body);
        }

        // renegotiation_info：空的 renegotiated_connection（仅向量长度字节 0）。
        // RFC 5746 服务器应在 ServerHello 中原样回应
        if opts.include_renegotiation_info {
            push_extension(&mut exts, 0xff01, &[0x00]);
        }

        // heartbeat：heartbeat_mode = peer_allowed_to_send(1)
        if opts.include_heartbeat {
            push_extension(&mut exts, 0x000f, &[0x01]);
        }

        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);
    }

    // 记录层封装。记录版本按惯例：SSL 3.0 用 3.0，其余用 3.1
    let (rec_major, rec_minor) = if opts.probe == PROBE_SSL30 {
        (3u8, 0u8)
    } else {
        (3u8, 1u8)
    };
    let mut hello = Vec::new();
    hello.push(REC_HANDSHAKE);
    hello.extend_from_slice(&[rec_major, rec_minor]);
    hello.extend_from_slice(&((body.len() + 4) as u16).to_be_bytes());
    hello.push(0x01); // ClientHello
    let hs_len = (body.len() as u32).to_be_bytes();
    hello.extend_from_slice(&hs_len[1..4]);
    hello.extend_from_slice(&body);
    hello
}

/// 解析 ServerHello 提取的信息
#[derive(Debug, Default)]
struct ServerHelloInfo {
    /// ServerHello 的 legacy_version 字段
    legacy_version: Option<(u8, u8)>,
    cipher_suite: Option<u16>,
    /// legacy_compression_method（1 = zlib，即 CRIME 前提）
    compression_method: Option<u8>,
    /// renegotiation_info 扩展（0xff01）的扩展体；None = ServerHello 未携带
    renegotiation_info: Option<Vec<u8>>,
}

impl ServerHelloInfo {
    /// 服务器是否按 RFC 5746 回应了空的 renegotiation_info：
    /// 扩展体只含一个 0（空 renegotiated_connection 向量的长度字节）
    fn signals_secure_renegotiation(&self) -> bool {
        matches!(&self.renegotiation_info, Some(body) if body.as_slice() == [0x00])
    }
}

fn parse_server_hello(record: &[u8]) -> Option<ServerHelloInfo> {
    // 记录头 5 字节，其后是 ServerHello 握手消息
    if record.len() < 10 || record[0] != REC_HANDSHAKE || record[5] != HS_SERVER_HELLO {
        return None;
    }
    parse_server_hello_message(&record[5..])
}

/// 解析 ServerHello 握手消息（含 4 字节握手头）。消息体按握手头声明的长度
/// 截断——同一记录里可能尾随其他握手消息
fn parse_server_hello_message(msg: &[u8]) -> Option<ServerHelloInfo> {
    if msg.len() < 4 || msg[0] != HS_SERVER_HELLO {
        return None;
    }
    let declared = handshake_length(msg);
    let body = msg.get(4..)?;
    let body = if declared <= body.len() {
        &body[..declared]
    } else {
        body
    };

    // version(2) + random(32)
    if body.len() < 34 {
        return None;
    }
    let mut info = ServerHelloInfo {
        legacy_version: Some((body[0], body[1])),
        ..Default::default()
    };
    let mut p = 34usize;
    // session_id
    let sid_len = *body.get(p)? as usize;
    p += 1 + sid_len;
    // cipher_suite
    let cipher = body.get(p..p + 2)?;
    info.cipher_suite = Some(u16::from_be_bytes([cipher[0], cipher[1]]));
    p += 2;
    // compression method
    info.compression_method = body.get(p).copied();
    p += 1;

    // 扩展块：RFC 5746 的 renegotiation_info 在这里
    if let Some(ext_bytes) = body.get(p..p + 2) {
        let ext_total = u16::from_be_bytes([ext_bytes[0], ext_bytes[1]]) as usize;
        let end = (p + 2 + ext_total).min(body.len());
        let mut q = p + 2;
        while q + 4 <= end {
            let ext_type = u16::from_be_bytes([body[q], body[q + 1]]);
            let ext_len = u16::from_be_bytes([body[q + 2], body[q + 3]]) as usize;
            q += 4;
            let data_end = q.saturating_add(ext_len).min(end);
            let data = &body[q..data_end];
            if ext_type == 0xff01 {
                info.renegotiation_info = Some(data.to_vec());
            }
            q = q.saturating_add(ext_len);
        }
    }

    Some(info)
}

/// 握手消息头（type + 3 字节长度）中的 24 位长度
fn handshake_length(header: &[u8]) -> usize {
    ((header[1] as usize) << 16) | ((header[2] as usize) << 8) | header[3] as usize
}

/// 单次探测的结论。只有「明确拒绝」才能得出"服务器不支持"的结论——丢包链路上
/// 超时与连接失败同样会出现，把「未能完成」当成拒绝会随机漏报弱协议与弱套件
enum ProbeOutcome<T> {
    /// 探测完成并得到结果
    Completed(T),
    /// 服务器明确拒绝（alert、未发一字节即关闭连接、协议层报错）
    Rejected,
    /// 连接/写入阶段失败（连不上、连接被重置）：丢包的典型表现，充分重试
    Unreachable,
    /// 请求已发出但服务器在时限内没有回应：可能是丢包，也可能是服务器对该请求
    /// 静默不答（不少服务器对 SSL 2.0 等不支持的协议不应答），只重试一次加以区分
    Silent,
}

/// 单次探测每个网络步骤（连接 / 写入 / 读取）的时限。高延迟且有丢包的链路上，
/// 一次带重传的成功往返实测可超过 3 秒，时限过短会把慢响应误判成「静默」
const PROBE_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// 连接阶段失败的最多尝试次数；静默超时的最多尝试次数。
/// 重试退避：第 n 次重试前等待 n 倍基数
const PROBE_ATTEMPTS: usize = 3;
const SILENT_ATTEMPTS: usize = 2;
const PROBE_RETRY_DELAY: Duration = Duration::from_millis(400);

/// 反复执行探测直到得到结论：按失败类型重试，耗尽后与「明确拒绝」一样返回 None。
/// `retry_delay` 可注入（测试传 ZERO，避免真实等待）
async fn probe_until_concluded<T, Fut, F>(mut attempt: F, retry_delay: Duration) -> Option<T>
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = ProbeOutcome<T>>,
{
    let mut unreachable = 0usize;
    let mut silent = 0usize;
    loop {
        let retries = match attempt(unreachable + silent).await {
            ProbeOutcome::Completed(value) => return Some(value),
            ProbeOutcome::Rejected => return None,
            ProbeOutcome::Unreachable => {
                unreachable += 1;
                unreachable >= PROBE_ATTEMPTS
            }
            ProbeOutcome::Silent => {
                silent += 1;
                silent >= SILENT_ATTEMPTS
            }
        };
        if retries {
            return None;
        }
        tokio::time::sleep(retry_delay).await;
    }
}

/// 发送原始 ClientHello 并读取服务器返回的第一个记录（单次尝试）
async fn probe_tls_handshake_once(
    target: &ScanTarget,
    port: u16,
    hello: &[u8],
) -> ProbeOutcome<Vec<u8>> {
    let stream = match tokio::time::timeout(PROBE_IO_TIMEOUT, tcp_connect(target, port)).await {
        Ok(Ok(stream)) => stream,
        _ => return ProbeOutcome::Unreachable,
    };

    let mut stream = stream;
    let written = tokio::time::timeout(PROBE_IO_TIMEOUT, stream.write_all(hello)).await;
    if !matches!(written, Ok(Ok(()))) {
        return ProbeOutcome::Unreachable;
    }

    let mut header = [0u8; 5];
    match tokio::time::timeout(PROBE_IO_TIMEOUT, stream.read_exact(&mut header)).await {
        Ok(Ok(_)) => {}
        // 服务器未发一字节就关闭连接：不少实现以此表示不支持
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return ProbeOutcome::Rejected;
        }
        // 超时 = 请求已发出但无回应；读出错 = 连接被重置等网络问题
        Err(_) => return ProbeOutcome::Silent,
        Ok(Err(_)) => return ProbeOutcome::Unreachable,
    }

    if header[0] == REC_ALERT {
        // 服务器返回 alert：拒绝本次握手（协议或套件不受支持）
        return ProbeOutcome::Rejected;
    }

    let len = u16::from_be_bytes([header[3], header[4]]) as usize;
    let mut body = vec![0u8; len];
    if len > 0 {
        let read = tokio::time::timeout(PROBE_IO_TIMEOUT, stream.read_exact(&mut body)).await;
        if !matches!(read, Ok(Ok(_))) {
            return ProbeOutcome::Unreachable;
        }
    }

    let mut record = header.to_vec();
    record.extend_from_slice(&body);
    ProbeOutcome::Completed(record)
}

/// 发送原始 ClientHello 并读取服务器返回的第一个记录。
/// 连不上与静默超时都会重试；服务器明确拒绝（或重试耗尽）时返回 None
async fn probe_tls_handshake(target: &ScanTarget, port: u16, hello: &[u8]) -> Option<Vec<u8>> {
    probe_until_concluded(
        |_| probe_tls_handshake_once(target, port, hello),
        PROBE_RETRY_DELAY,
    )
    .await
}

/// 建立探测用 TCP 连接（5 秒超时）
async fn connect_probe(target: &ScanTarget, port: u16) -> Option<tokio::net::TcpStream> {
    tokio::time::timeout(PROBE_IO_TIMEOUT, tcp_connect(target, port))
        .await
        .ok()?
        .ok()
}

/// ClientHello 之后、ServerHelloDone 之前的握手观测
#[derive(Debug, Default)]
struct ServerHandshake {
    server_hello: Option<ServerHelloInfo>,
    /// ServerKeyExchange 消息体（跨记录重组后的完整内容）
    server_key_exchange: Option<Vec<u8>>,
    /// Certificate 消息体（跨记录重组后的完整内容）
    certificate: Option<Vec<u8>>,
    /// 是否读到 ServerHelloDone
    hello_done: bool,
}

/// 持续读取握手记录直到 ServerHelloDone，重组跨记录/多消息的握手消息。
/// alert、超时、畸形数据都会提前结束，返回已读到的部分
async fn read_server_handshake<S>(stream: &mut S, budget: Duration) -> ServerHandshake
where
    S: AsyncRead + Unpin,
{
    let deadline = tokio::time::Instant::now() + budget;
    let mut hs = ServerHandshake::default();
    let mut buf = Vec::new();
    let mut total = 0usize;

    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let mut header = [0u8; 5];
        if !read_within(stream, &mut header, left).await {
            break;
        }
        let len = u16::from_be_bytes([header[3], header[4]]) as usize;
        if len > MAX_RECORD_LEN {
            break;
        }
        let mut body = vec![0u8; len];
        if len > 0 && !read_within(stream, &mut body, left).await {
            break;
        }
        total += len;
        if total > MAX_HANDSHAKE_BYTES {
            break;
        }
        match header[0] {
            REC_HANDSHAKE => {
                buf.extend_from_slice(&body);
                if drain_handshake_messages(&mut buf, &mut hs) {
                    break;
                }
            }
            // alert：服务器拒绝握手。其余记录类型（CCS 等）与当前阶段无关，跳过
            REC_ALERT => break,
            _ => {}
        }
    }
    hs
}

/// 在给定时限内读满缓冲；超时或连接中断返回 false
async fn read_within<S>(stream: &mut S, buf: &mut [u8], left: Duration) -> bool
where
    S: AsyncRead + Unpin,
{
    matches!(
        tokio::time::timeout(left, stream.read_exact(buf)).await,
        Ok(Ok(_))
    )
}

/// 从重组缓冲取出完整握手消息并更新观测；返回是否已读到 ServerHelloDone
fn drain_handshake_messages(buf: &mut Vec<u8>, hs: &mut ServerHandshake) -> bool {
    loop {
        if buf.len() < 4 {
            return false;
        }
        let len = handshake_length(buf);
        if buf.len() < 4 + len {
            return false; // 消息尚未到齐，等待后续记录
        }
        let msg_type = buf[0];
        let message: Vec<u8> = buf.drain(..4 + len).collect();
        match msg_type {
            HS_SERVER_HELLO => hs.server_hello = parse_server_hello_message(&message),
            HS_SERVER_KEY_EXCHANGE => hs.server_key_exchange = Some(message[4..].to_vec()),
            HS_CERTIFICATE => hs.certificate = Some(message[4..].to_vec()),
            HS_SERVER_HELLO_DONE => {
                hs.hello_done = true;
                return true;
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Heartbleed（CVE-2014-0160）探测
// ---------------------------------------------------------------------------

/// 心跳请求中声明的载荷长度：实际不携带载荷，漏洞实现会按声明长度回显内存
const HEARTBEAT_DECLARED_LEN: u16 = 0x4000;
/// 判定回显构成泄露的记录长度阈值。合法回显最多为 1 + 2 + 0 + 16 = 19 字节，
/// 漏洞实现的回显为 3 + 0x4000 + 16 字节。阈值取远高于合法值、远低于泄露值，
/// 避免把合规实现的小回显误报为 CRITICAL
const HEARTBLEED_ECHO_THRESHOLD: usize = 1024;

/// 等待心跳响应记录头的时限
const HEARTBEAT_RESPONSE_WAIT: Duration = Duration::from_secs(3);

/// 在已建立的 TCP 连接上完成一次 Heartbleed 探测。
async fn heartbleed_exchange<S>(
    domain: &str,
    probe: ProbeVersion,
    stream: &mut S,
) -> HeartbleedStatus
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    heartbleed_exchange_with(domain, probe, stream, HEARTBEAT_RESPONSE_WAIT).await
}

/// 声明支持心跳的 ClientHello → 读到 ServerHelloDone → 发送超长声明的心跳请求 →
/// 只看响应记录头。不读取、不保存、不展示任何可能被回显的内存内容。
/// `response_wait` 为等待响应的时限（测试注入短时限，避免真实等待）
async fn heartbleed_exchange_with<S>(
    domain: &str,
    probe: ProbeVersion,
    stream: &mut S,
    response_wait: Duration,
) -> HeartbleedStatus
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: candidate_codes(probe.name),
        include_sni: true,
        include_sig_algs: probe == PROBE_TLS12,
        include_heartbeat: true,
        ..Default::default()
    };
    let hello = build_client_hello(domain, &opts);
    let written = tokio::time::timeout(Duration::from_secs(3), stream.write_all(&hello)).await;
    if !matches!(written, Ok(Ok(()))) {
        return HeartbleedStatus::Unknown;
    }

    let hs = read_server_handshake(stream, Duration::from_secs(6)).await;
    if !hs.hello_done {
        return HeartbleedStatus::Unknown;
    }
    let (major, minor) = hs
        .server_hello
        .as_ref()
        .and_then(|h| h.legacy_version)
        .unwrap_or((probe.major, probe.minor));

    // heartbeat_request: type=1，声明 0x4000 字节载荷但不携带载荷与填充
    let request = [
        REC_HEARTBEAT,
        major,
        minor,
        0x00,
        0x03,
        0x01,
        (HEARTBEAT_DECLARED_LEN >> 8) as u8,
        (HEARTBEAT_DECLARED_LEN & 0xFF) as u8,
    ];
    let written = tokio::time::timeout(Duration::from_secs(3), stream.write_all(&request)).await;
    if !matches!(written, Ok(Ok(()))) {
        return HeartbleedStatus::Unknown;
    }

    // 到这一步服务器已完成握手协商。畸形心跳请求被静默丢弃（超时）、拒绝
    // （alert）或直接断开，都说明服务器没有按声明长度回显
    let mut header = [0u8; 5];
    let responded = tokio::time::timeout(response_wait, stream.read_exact(&mut header)).await;
    let Ok(Ok(_)) = responded else {
        return HeartbleedStatus::NotVulnerable;
    };
    if header[0] != REC_HEARTBEAT {
        return HeartbleedStatus::NotVulnerable;
    }
    let echoed = u16::from_be_bytes([header[3], header[4]]) as usize;
    if echoed >= HEARTBLEED_ECHO_THRESHOLD {
        HeartbleedStatus::Vulnerable(echoed)
    } else {
        HeartbleedStatus::NotVulnerable
    }
}

/// Heartbleed 探测：按 TLS 1.2 → 1.1 → 1.0 依次在服务器支持的版本上探测，
/// 取第一个结论性结果。仅支持 TLS 1.3 的服务器不适用（TLS 1.3 无心跳机制）。
/// 「未能完成」（握手被网络问题打断）会重试，不因丢包放弃判定
async fn probe_heartbleed(
    target: &ScanTarget,
    port: u16,
    supported_versions: &[String],
) -> HeartbleedStatus {
    let mut status = HeartbleedStatus::Unknown;
    for name in ["TLS 1.2", "TLS 1.1", "TLS 1.0"] {
        if !supported_versions.iter().any(|v| v == name) {
            continue;
        }
        let Some(probe) = probe_version_by_name(name) else {
            continue;
        };
        let probed = probe_until_concluded(
            |_| async {
                match connect_probe(target, port).await {
                    Some(mut stream) => {
                        match heartbleed_exchange(&target.domain, probe, &mut stream).await {
                            HeartbleedStatus::Unknown => ProbeOutcome::Silent,
                            concluded => ProbeOutcome::Completed(concluded),
                        }
                    }
                    None => ProbeOutcome::Unreachable,
                }
            },
            PROBE_RETRY_DELAY,
        )
        .await;
        if let Some(concluded) = probed {
            status = concluded;
            break;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// DH 参数强度（Logjam，CVE-2015-4000）探测
// ---------------------------------------------------------------------------

/// DHE 握手中观测到的 DH 参数强度
#[derive(Debug, Clone, PartialEq, Eq)]
struct DhParams {
    /// DH 素数 p 的位长
    bits: u32,
    /// 观测所用套件
    suite: String,
}

/// 解析 DHE 的 ServerKeyExchange（RFC 5246 §7.4.3）中的 DH 素数 p 位长：
/// dh_p / dh_g / dh_Ys 三个变长向量依次排列
fn parse_dh_param_bits(server_key_exchange: &[u8]) -> Option<u32> {
    let p_len = read_u16(server_key_exchange, 0)? as usize;
    unsigned_bit_len(server_key_exchange.get(2..2 + p_len)?)
}

/// 大端整数的有效位长（剥去前导 0x00）
fn unsigned_bit_len(bytes: &[u8]) -> Option<u32> {
    let significant = &bytes[bytes.iter().position(|&b| b != 0)?..];
    Some((significant.len() * 8 - significant[0].leading_zeros() as usize) as u32)
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

/// 认证型 DHE 密钥交换套件（匿名 DH 另有发现项覆盖）
fn is_dhe_suite(name: &str) -> bool {
    name.starts_with("TLS_DHE_")
}

/// DH 参数探测目标：服务器已确认支持的 DHE 套件里，非出口级与出口级各取一个
/// （出口级套件强制服务器使用 ≤512 位素数，是 Logjam 的直接证据）。
/// 版本优先 TLS 1.2 → 1.1 → 1.0
fn dh_probe_targets(per_version: &[(String, Vec<CipherSuite>)]) -> Vec<(ProbeVersion, u16)> {
    let mut targets = Vec::new();
    for export_only in [false, true] {
        for version in ["TLS 1.2", "TLS 1.1", "TLS 1.0"] {
            let found = per_version
                .iter()
                .find(|(v, _)| v.as_str() == version)
                .and_then(|(_, suites)| {
                    suites
                        .iter()
                        .find(|s| is_dhe_suite(&s.name) && s.name.contains("EXPORT") == export_only)
                });
            let Some((code, _, _)) = found.and_then(|suite| {
                CANDIDATE_SUITES
                    .iter()
                    .find(|(_, name, _)| *name == suite.name)
            }) else {
                continue;
            };
            if let Some(probe) = probe_version_by_name(version) {
                targets.push((probe, *code));
            }
            break;
        }
    }
    targets
}

/// 在已建立的 TCP 连接上用单个 DHE 套件握手到 ServerHelloDone，
/// 读取 ServerKeyExchange 中的 DH 素数位长
async fn dh_exchange<S>(domain: &str, probe: ProbeVersion, code: u16, stream: &mut S) -> Option<u32>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: vec![code],
        include_sni: true,
        include_sig_algs: probe == PROBE_TLS12,
        ..Default::default()
    };
    let hello = build_client_hello(domain, &opts);
    let written = tokio::time::timeout(Duration::from_secs(3), stream.write_all(&hello)).await;
    if !matches!(written, Ok(Ok(()))) {
        return None;
    }
    let hs = read_server_handshake(stream, Duration::from_secs(6)).await;
    // 服务器必须选中请求的 DHE 套件，否则 ServerKeyExchange 不是 DH 格式
    let selected = hs.server_hello.as_ref().and_then(|h| h.cipher_suite);
    if !hs.hello_done || selected != Some(code) {
        return None;
    }
    parse_dh_param_bits(hs.server_key_exchange.as_deref()?)
}

/// DH 参数探测：返回各目标中观测到的最小 DH 素数位长。
/// 服务器未启用 DHE 时返回 None；连接失败或握手未读完会重试
async fn probe_dh_params(
    target: &ScanTarget,
    port: u16,
    per_version: &[(String, Vec<CipherSuite>)],
) -> Option<DhParams> {
    let mut weakest: Option<DhParams> = None;
    for (probe, code) in dh_probe_targets(per_version) {
        let observed = probe_until_concluded(
            |_| async {
                let Some(mut stream) = connect_probe(target, port).await else {
                    return ProbeOutcome::Unreachable;
                };
                match dh_exchange(&target.domain, probe, code, &mut stream).await {
                    Some(bits) => ProbeOutcome::Completed(bits),
                    None => ProbeOutcome::Silent,
                }
            },
            PROBE_RETRY_DELAY,
        )
        .await;
        let Some(bits) = observed else {
            continue;
        };
        let suite = CANDIDATE_SUITES
            .iter()
            .find(|(c, _, _)| *c == code)
            .map(|(_, name, _)| name.to_string())
            .unwrap_or_default();
        if weakest.as_ref().is_none_or(|w| bits < w.bits) {
            weakest = Some(DhParams { bits, suite });
        }
    }
    weakest
}

// ---------------------------------------------------------------------------
// RFC 5746 安全重协商探测
// ---------------------------------------------------------------------------

/// 安全重协商探测：在服务器支持的最高 ≤TLS 1.2 版本上携带空 renegotiation_info
/// 扩展，观察 ServerHello 是否回应。仅 TLS 1.3 的服务器不适用（无重协商机制）
async fn probe_secure_renegotiation(
    target: &ScanTarget,
    port: u16,
    supported_versions: &[String],
) -> RenegotiationStatus {
    let Some(version) = ["TLS 1.2", "TLS 1.1", "TLS 1.0"]
        .into_iter()
        .find(|v| supported_versions.iter().any(|s| s == v))
    else {
        return RenegotiationStatus::Unknown;
    };
    let Some(probe) = probe_version_by_name(version) else {
        return RenegotiationStatus::Unknown;
    };
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: candidate_codes(version),
        include_sni: true,
        include_sig_algs: probe == PROBE_TLS12,
        include_renegotiation_info: true,
        ..Default::default()
    };
    let hello = build_client_hello(&target.domain, &opts);
    let Some(record) = probe_tls_handshake(target, port, &hello).await else {
        return RenegotiationStatus::Unknown;
    };
    match parse_server_hello(&record) {
        Some(info) if info.legacy_version == Some((probe.major, probe.minor)) => {
            if info.signals_secure_renegotiation() {
                RenegotiationStatus::Secure
            } else {
                RenegotiationStatus::NotSupported
            }
        }
        _ => RenegotiationStatus::Unknown,
    }
}

/// SSL 2.0 V2 格式的 ClientHello
fn ssl_v2_client_hello() -> Vec<u8> {
    // V2 cipher-spec：RC4-128-MD5 / RC4-128-EXPORT / RC2-CBC-MD5 / RC2-CBC-EXPORT /
    // DES-CBC-MD5 / DES-CBC3-MD5
    let ciphers: [[u8; 3]; 6] = [
        [0x01, 0x00, 0x80],
        [0x02, 0x00, 0x80],
        [0x03, 0x00, 0x80],
        [0x04, 0x00, 0x80],
        [0x06, 0x00, 0x40],
        [0x07, 0x00, 0xC0],
    ];
    let challenge = probe_random_bytes(16);

    let mut body = vec![0x01u8, 0x02, 0x00]; // ClientHello + 版本 SSL 2.0
    body.extend_from_slice(&((ciphers.len() * 3) as u16).to_be_bytes());
    body.extend_from_slice(&[0x00, 0x00]); // session_id 长度 = 0
    body.extend_from_slice(&[0x00, 0x10]); // challenge 长度 = 16
    for c in ciphers {
        body.extend_from_slice(&c);
    }
    body.extend_from_slice(&challenge);

    let mut hello = ((body.len() as u16) | 0x8000).to_be_bytes().to_vec();
    hello.extend_from_slice(&body);
    hello
}

/// SSL 2.0 V2 格式握手探测（单次尝试）
async fn probe_ssl_v2_once(target: &ScanTarget, port: u16, hello: &[u8]) -> ProbeOutcome<bool> {
    let stream = match tokio::time::timeout(PROBE_IO_TIMEOUT, tcp_connect(target, port)).await {
        Ok(Ok(stream)) => stream,
        _ => return ProbeOutcome::Unreachable,
    };

    let mut stream = stream;
    let written = tokio::time::timeout(PROBE_IO_TIMEOUT, stream.write_all(hello)).await;
    if !matches!(written, Ok(Ok(()))) {
        return ProbeOutcome::Unreachable;
    }

    let mut buffer = [0u8; 256];
    let read = tokio::time::timeout(PROBE_IO_TIMEOUT, stream.read(&mut buffer)).await;
    let n = match read {
        // 未回应任何数据就关闭连接：明确拒绝
        Ok(Ok(0)) => return ProbeOutcome::Rejected,
        Ok(Ok(n)) => n,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return ProbeOutcome::Rejected;
        }
        Ok(Err(_)) => return ProbeOutcome::Unreachable, // 连接被重置等网络问题
        Err(_) => return ProbeOutcome::Silent,          // 超时未回应
    };

    if n < 8 {
        return ProbeOutcome::Rejected;
    }
    // TLS 格式响应（0x16/0x15）说明服务器不支持 SSLv2；
    // V2 ServerHello：消息类型 0x04，版本 0x02 0x00
    let resp = &buffer[..n];
    if resp[0] == 0x16 || resp[0] == 0x15 {
        return ProbeOutcome::Rejected;
    }
    ProbeOutcome::Completed(resp[2] == 0x04 && resp[6] == 0x02 && resp[7] == 0x00)
}

/// SSL 2.0 是否受支持。连不上与静默超时都会重试；明确拒绝（或重试耗尽）时为 false
async fn probe_ssl_v2(target: &ScanTarget, port: u16) -> bool {
    let hello = ssl_v2_client_hello();
    probe_until_concluded(
        |_| probe_ssl_v2_once(target, port, &hello),
        PROBE_RETRY_DELAY,
    )
    .await
    .unwrap_or(false)
}

/// 枚举服务器在指定协议版本下真实接受的加密套件。
/// 返回 (套件列表, 服务器是否选择了 zlib 压缩)。`limiter` 为整个检测共享的并发限额
async fn probe_cipher_suites_for_version(
    target: &ScanTarget,
    port: u16,
    version: &str,
    limiter: Arc<tokio::sync::Semaphore>,
) -> (Vec<CipherSuite>, bool) {
    // TLS 1.3 用 rustls 逐套件做真实握手（见 probe_tls13_suites）
    let probe = match probe_version_by_name(version) {
        Some(p) => p,
        None => return (probe_tls13_suites(target, port).await, false),
    };

    let jobs: Vec<(u16, &str)> = CANDIDATE_SUITES
        .iter()
        .filter(|(_, _, vs)| vs.contains(&version))
        .map(|(code, name, _)| (*code, *name))
        .collect();

    // 并发探测（受全局并发限额约束，单次连接 3s 超时）
    let semaphore = limiter;
    let mut set = tokio::task::JoinSet::new();

    for (code, name) in jobs {
        let semaphore = semaphore.clone();
        let target = target.clone();
        let version_owned = version.to_string();
        set.spawn(async move {
            let _permit = semaphore.acquire().await;
            let opts = ClientHelloOptions {
                probe,
                cipher_codes: vec![code],
                // 仅 TLS 1.0 ~ 1.2 提供 zlib 以检测 CRIME 前提：
                // SSL 3.0 无 zlib 标准依据
                offer_zlib: probe != PROBE_SSL30,
                include_sni: true,
                include_sig_algs: probe == PROBE_TLS12,
                ..Default::default()
            };
            let hello = build_client_hello(&target.domain, &opts);
            let mut accepted = false;
            let mut zlib = false;
            if let Some(record) = probe_tls_handshake(&target, port, &hello).await {
                if let Some(info) = parse_server_hello(&record) {
                    // 必须精确匹配响应版本：服务器响应其他版本不能视为支持
                    if info.legacy_version == Some((probe.major, probe.minor)) {
                        accepted = info.cipher_suite == Some(code);
                        zlib = info.compression_method == Some(1);
                    }
                }
            }
            (version_owned, name.to_string(), accepted, zlib)
        });
    }

    let mut suites = Vec::new();
    let mut zlib_accepted = false;
    while let Some(result) = set.join_next().await {
        if let Ok((_, name, accepted, zlib)) = result {
            if accepted {
                suites.push(CipherSuite {
                    name,
                    versions: vec![version.to_string()],
                    strength: String::new(), // 聚合时统一计算
                    server_order: false,
                });
            }
            zlib_accepted |= zlib;
        }
    }
    for suite in suites.iter_mut() {
        suite.strength = classify_cipher_suite_strength(&suite.name);
    }

    (suites, zlib_accepted)
}

/// 版本展示顺序，用于套件的 versions 排序
fn version_display_order(version: &str) -> usize {
    PROBED_VERSIONS
        .iter()
        .position(|v| *v == version)
        .unwrap_or(usize::MAX)
}

/// 把各协议版本的探测结果按套件名聚合，合并接受的版本列表
fn aggregate_cipher_suites(
    per_version: Vec<(String, Vec<CipherSuite>)>,
    negotiated: Option<CipherSuite>,
) -> Vec<CipherSuite> {
    let mut merged: Vec<CipherSuite> = Vec::new();

    let mut apply = |suite: &CipherSuite| {
        if let Some(existing) = merged.iter_mut().find(|e| e.name == suite.name) {
            for v in &suite.versions {
                if !existing.versions.contains(v) {
                    existing.versions.push(v.clone());
                }
            }
        } else {
            merged.push(CipherSuite {
                name: suite.name.clone(),
                versions: suite.versions.clone(),
                strength: suite.strength.clone(),
                server_order: suite.server_order,
            });
        }
    };

    for (_, list) in &per_version {
        for suite in list {
            apply(suite);
        }
    }
    if let Some(negotiated) = &negotiated {
        apply(negotiated);
    }

    for suite in merged.iter_mut() {
        suite.versions.sort_by_key(|v| version_display_order(v));
    }
    merged
}

async fn check_spdy_support(target: &ScanTarget, port: u16) -> Result<bool, String> {
    // SPDY is deprecated and rarely used, but we can check for it
    // Most modern servers have disabled SPDY in favor of HTTP/2
    let url = format!("https://{}:{}", target.domain, port);

    match probe_client_builder(target).build() {
        Ok(client) => {
            match client.head(&url).send().await {
                Ok(response) => {
                    // Check response headers for SPDY indicators
                    if let Some(headers) = response.headers().get("x-spdy-used") {
                        return Ok(headers.to_str().unwrap_or("") == "true");
                    }

                    // Check if the server advertises SPDY via ALPN
                    if let Some(alpn) = response.headers().get("alt-svc") {
                        if let Ok(alpn_str) = alpn.to_str() {
                            return Ok(alpn_str.contains("spdy"));
                        }
                    }

                    Ok(false)
                }
                Err(_) => Ok(false),
            }
        }
        Err(_) => Ok(false),
    }
}

async fn check_http3_support(target: &ScanTarget, _port: u16) -> Result<bool, String> {
    // HTTP/3 检测通过多种方法:
    // 1. 检查 Alt-Svc 头部是否支持 h3
    // 2. 尝试 UDP QUIC 连接
    // 3. 检查 DNS HTTPS 记录

    // Method 1: Check Alt-Svc header for HTTP/3 (h3) support
    let url = format!("https://{}/", target.domain);
    match probe_client_builder(target).build() {
        Ok(client) => {
            match client.head(&url).send().await {
                Ok(response) => {
                    // Check Alt-Svc header for HTTP/3 support
                    if let Some(alt_svc) = response.headers().get("alt-svc") {
                        if let Ok(alt_svc_str) = alt_svc.to_str() {
                            // Look for h3, h3-29, h3-27, etc.
                            return Ok(alt_svc_str.to_lowercase().contains("h3"));
                        }
                    }

                    // Check for HTTP/3 indicators in other headers
                    if let Some(server) = response.headers().get("server") {
                        if let Ok(server_str) = server.to_str() {
                            // Some servers advertise HTTP/3 capabilities in server headers
                            if server_str.to_lowercase().contains("quic")
                                || server_str.to_lowercase().contains("h3")
                            {
                                return Ok(true);
                            }
                        }
                    }

                    // Check for QUIC indicators
                    Ok(response.headers().contains_key("quic-status")
                        || response.headers().contains_key("alt-used"))
                }
                Err(_) => Ok(false),
            }
        }
        Err(_) => Ok(false),
    }
}

async fn check_alpn_support(target: &ScanTarget, port: u16) -> Result<Vec<String>, String> {
    // Initialize crypto provider
    let _ = ring_provider().install_default();

    let server_name = match ServerName::try_from(target.domain.to_string()) {
        Ok(name) => name,
        Err(_) => return Ok(vec![]),
    };

    // 显式声明 ALPN 偏好：不设置时 rustls 不发 ALPN 扩展，
    // 服务器不会协商任何协议，ALPN 探测恒为空
    let (mut config, _) = diagnostics_client_config();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let connector = TlsConnector::from(Arc::new(config));

    let stream =
        match tokio::time::timeout(Duration::from_secs(10), tcp_connect(target, port)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(_)) => return Ok(vec![]),
            Err(_) => return Ok(vec![]), // 超时
        };

    let tls_stream = match tokio::time::timeout(
        Duration::from_secs(10),
        connector.connect(server_name, stream),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(_)) => return Ok(vec![]),
        Err(_) => return Ok(vec![]), // 超时
    };

    // Get ALPN protocol from the connection
    let (_, connection_info) = tls_stream.get_ref();

    if let Some(alpn_protocol) = connection_info.alpn_protocol() {
        match std::str::from_utf8(alpn_protocol) {
            Ok(protocol) => Ok(vec![protocol.to_string()]),
            Err(_) => Ok(vec![]),
        }
    } else {
        Ok(vec![])
    }
}

async fn check_server_cipher_order(_domain: &str, _port: u16) -> Result<Option<bool>, String> {
    // 尚未实现探测（需用两份顺序不同的套件列表各握手一次再比较选中结果）。
    // 返回 None 让页面不显示结论——恒返回 false 曾让每个服务器都显示
    // 「客户端优先」这一未经探测的断言
    Ok(None)
}

/// 客户端信任库（webpki roots）
fn trust_root_store() -> RootCertStore {
    let mut store = RootCertStore::empty();
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    store
}

/// 标准证书验证在握手期间发现的问题
#[derive(Debug, Clone)]
struct VerifyIssue {
    /// 问题类别（发现项生成按类别判定，不对中文文案做字符串匹配）
    kind: VerifyIssueKind,
    /// 面向用户的中文说明
    message: String,
}

/// 问题类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerifyIssueKind {
    Expired,
    NotValidYet,
    UntrustedIssuer,
    NameMismatch,
    Revoked,
    /// 证书签名无法用颁发者公钥验证
    BadSignature,
    /// 证书链使用了验证方拒绝的签名算法（如 SHA-1）
    UnsupportedSignature,
    /// 证书用途（EKU）不含服务器认证
    InvalidPurpose,
    /// TLS 握手报文签名验证失败
    HandshakeSignature,
    Other,
}

/// 把 rustls 证书验证错误分类并翻译为面向用户的说明
fn classify_certificate_error(err: &rustls::Error) -> (VerifyIssueKind, String) {
    use CertificateError as CertErr;
    use VerifyIssueKind as Kind;

    let (kind, text) = match err {
        rustls::Error::InvalidCertificate(CertErr::Expired | CertErr::ExpiredContext { .. }) => {
            (Kind::Expired, "证书已过期")
        }
        rustls::Error::InvalidCertificate(
            CertErr::NotValidYet | CertErr::NotValidYetContext { .. },
        ) => (Kind::NotValidYet, "证书尚未生效"),
        rustls::Error::InvalidCertificate(CertErr::UnknownIssuer) => (
            Kind::UntrustedIssuer,
            "证书链无法锚定到受信任的根 CA（自签名或非公认 CA 签发）",
        ),
        rustls::Error::InvalidCertificate(
            CertErr::NotValidForName | CertErr::NotValidForNameContext { .. },
        ) => (Kind::NameMismatch, "证书不包含当前访问的域名（SAN 不匹配）"),
        rustls::Error::InvalidCertificate(CertErr::Revoked) => (Kind::Revoked, "证书已被吊销"),
        rustls::Error::InvalidCertificate(CertErr::UnhandledCriticalExtension) => {
            (Kind::Other, "证书包含未被处理的 critical 扩展")
        }
        rustls::Error::InvalidCertificate(CertErr::BadSignature) => {
            (Kind::BadSignature, "证书签名无法通过其颁发者公钥验证")
        }
        rustls::Error::InvalidCertificate(
            CertErr::UnsupportedSignatureAlgorithmContext { .. }
            | CertErr::UnsupportedSignatureAlgorithmForPublicKeyContext { .. },
        ) => (
            Kind::UnsupportedSignature,
            "证书链包含不受支持或已弃用的签名算法（如 SHA-1）",
        ),
        // rustls 对 webpki 的该类错误仍会产出此弃用变体
        #[allow(deprecated)]
        rustls::Error::InvalidCertificate(CertErr::UnsupportedSignatureAlgorithm) => (
            Kind::UnsupportedSignature,
            "证书链包含不受支持或已弃用的签名算法（如 SHA-1）",
        ),
        rustls::Error::InvalidCertificate(
            CertErr::InvalidPurpose | CertErr::InvalidPurposeContext { .. },
        ) => (
            Kind::InvalidPurpose,
            "证书用途（Extended Key Usage）不包含服务器认证",
        ),
        _ => (Kind::Other, "证书验证失败"),
    };
    (
        kind,
        tf("{}；标准验证错误：{}", &[t(text), &err.to_string()]),
    )
}

/// 诊断握手中的观测结果：标准验证问题 + OCSP Stapling
#[derive(Debug, Default)]
struct HandshakeObservations {
    issues: Mutex<Vec<VerifyIssue>>,
    /// 服务器是否在握手中装订了 OCSP 响应（rustls 始终在 ClientHello 中请求）
    ocsp_stapled: AtomicBool,
}

impl HandshakeObservations {
    fn issues(&self) -> Vec<VerifyIssue> {
        self.issues.lock().unwrap().clone()
    }

    fn ocsp_stapled(&self) -> bool {
        self.ocsp_stapled.load(Ordering::SeqCst)
    }
}

/// 诊断用途的服务器证书验证器：完整执行 webpki 标准验证并记录失败原因，
/// 无论结果如何都放行握手——证书过期/自签名/域名不匹配的服务器正是
/// 本工具要诊断的对象，不能因验证失败而拿不到任何证书信息。
#[derive(Debug)]
struct DiagnosticsCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
    observations: Arc<HandshakeObservations>,
}

impl DiagnosticsCertVerifier {
    fn new(observations: Arc<HandshakeObservations>) -> Arc<Self> {
        let inner = WebPkiServerVerifier::builder_with_provider(
            Arc::new(trust_root_store()),
            Arc::new(ring_provider()),
        )
        .build()
        .expect("webpki 服务器验证器构建失败");
        Arc::new(Self {
            inner,
            observations,
        })
    }

    fn record(&self, issue: VerifyIssue) {
        let mut issues = self.observations.issues.lock().unwrap();
        if !issues.iter().any(|i| i.message == issue.message) {
            issues.push(issue);
        }
    }
}

impl ServerCertVerifier for DiagnosticsCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.observations
            .ocsp_stapled
            .store(!ocsp_response.is_empty(), Ordering::SeqCst);
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(e) => {
                let (kind, message) = classify_certificate_error(&e);
                self.record(VerifyIssue { kind, message });
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        match self.inner.verify_tls12_signature(message, cert, dss) {
            Ok(valid) => Ok(valid),
            Err(e) => {
                self.record(VerifyIssue {
                    kind: VerifyIssueKind::HandshakeSignature,
                    message: tf(
                        "TLS 1.2 握手签名验证失败；标准验证错误：{}",
                        &[&e.to_string()],
                    ),
                });
                Ok(HandshakeSignatureValid::assertion())
            }
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        match self.inner.verify_tls13_signature(message, cert, dss) {
            Ok(valid) => Ok(valid),
            Err(e) => {
                self.record(VerifyIssue {
                    kind: VerifyIssueKind::HandshakeSignature,
                    message: tf(
                        "TLS 1.3 握手签名验证失败；标准验证错误：{}",
                        &[&e.to_string()],
                    ),
                });
                Ok(HandshakeSignatureValid::assertion())
            }
        }
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// 诊断用客户端配置（默认协议版本）：证书验证失败也放行握手，
/// 并返回记录握手观测的事件槽
fn diagnostics_client_config() -> (rustls::ClientConfig, Arc<HandshakeObservations>) {
    diagnostics_client_config_with_versions(rustls::DEFAULT_VERSIONS)
}

/// 诊断用客户端配置（指定协议版本），供单版本协议探测使用
fn diagnostics_client_config_with_versions(
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> (rustls::ClientConfig, Arc<HandshakeObservations>) {
    diagnostics_client_config_with(versions, None)
}

/// 诊断用客户端配置（指定协议版本，可选再限定单个套件）。
/// 限定套件时基于 ring provider 克隆一份只含该套件的 provider——rustls 的套件
/// 选择由 provider 决定
fn diagnostics_client_config_with(
    versions: &[&'static rustls::SupportedProtocolVersion],
    only_suite: Option<rustls::SupportedCipherSuite>,
) -> (rustls::ClientConfig, Arc<HandshakeObservations>) {
    let observations = Arc::new(HandshakeObservations::default());
    let verifier = DiagnosticsCertVerifier::new(observations.clone());
    let builder = match only_suite {
        None => rustls::ClientConfig::builder_with_provider(Arc::new(ring_provider()))
            .with_protocol_versions(versions)
            .expect("指定协议版本与 ring provider 套件兼容，必然有效"),
        Some(suite) => {
            let mut provider = ring_provider();
            provider.cipher_suites = vec![suite];
            rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_protocol_versions(versions)
                .expect("TLS 1.3 单套件配置必然有效")
        }
    };
    let config = builder
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    (config, observations)
}

/// 主 TLS 连接（rustls 默认版本协商）的握手结果
#[derive(Debug)]
struct TlsSession {
    /// 终端证书 DER
    cert_der: Vec<u8>,
    /// 真实协商到的套件（含协议版本）
    negotiated_suites: Vec<CipherSuite>,
    /// 服务器发送的完整证书链（DER，保持发送顺序）
    cert_chain_ders: Vec<Vec<u8>>,
    /// 标准证书验证发现的问题
    issues: Vec<VerifyIssue>,
    /// OCSP Stapling 观测；None = 该连接方式无法观测（原始握手回退路径）
    ocsp_stapled: Option<bool>,
}

async fn check_tls_connection(target: &ScanTarget, port: u16) -> Result<TlsSession, String> {
    // Initialize crypto provider
    let _ = ring_provider().install_default();

    let server_name = match ServerName::try_from(target.domain.to_string()) {
        Ok(name) => name,
        Err(_) => return Err(t("无效的域名").to_string()),
    };

    let (config, observations) = diagnostics_client_config();

    let connector = TlsConnector::from(Arc::new(config));

    // TCP 连接与 TLS 握手都包超时：目标不可达时内核连接超时可达 75s+，
    // 对端接受连接后不应答 ClientHello 时握手会永久挂起
    let stream =
        match tokio::time::timeout(Duration::from_secs(10), tcp_connect(target, port)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return Err(tf("TCP 连接失败: {}", &[&e.to_string()])),
            Err(_) => return Err(t("TCP 连接超时（10 秒）").to_string()),
        };

    let tls_stream = match tokio::time::timeout(
        Duration::from_secs(10),
        connector.connect(server_name, stream),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => return Err(tf("TLS 连接失败: {}", &[&e.to_string()])),
        Err(_) => return Err(t("TLS 握手超时（10 秒）").to_string()),
    };

    // Get connection info and cipher suites
    let (_, connection_info) = tls_stream.get_ref();

    let mut cipher_suites = Vec::new();
    let mut cert_chain = Vec::new();

    // Get peer certificates
    if let Some(certs) = connection_info.peer_certificates() {
        // Store all certificates in the chain
        for cert in certs {
            cert_chain.push(cert.to_vec());
        }

        if let Some(cert) = certs.first() {
            // Get the negotiated cipher suite（真实协商结果，不再补充演示数据）
            if let Some(cipher_suite) = connection_info.negotiated_cipher_suite() {
                let cipher_name = iana_suite_name(cipher_suite.suite());
                let strength = classify_cipher_suite_strength(&cipher_name);
                let version_str = connection_info
                    .protocol_version()
                    .map(protocol_version_name)
                    .unwrap_or_else(|| "TLS 1.2".to_string());

                cipher_suites.push(CipherSuite {
                    name: cipher_name,
                    versions: vec![version_str],
                    strength,
                    server_order: false,
                });
            }

            return Ok(TlsSession {
                cert_der: cert.to_vec(),
                negotiated_suites: cipher_suites,
                cert_chain_ders: cert_chain,
                issues: observations.issues(),
                ocsp_stapled: Some(observations.ocsp_stapled()),
            });
        }
    }

    Err(t("未找到证书").to_string())
}

/// 解析 TLS ≤1.2 的 Certificate 握手消息（RFC 5246 §7.4.2）：
/// 3 字节列表总长 + 若干「3 字节长度 + DER 证书」。返回按发送顺序的 DER 列表
fn parse_certificate_message(body: &[u8]) -> Option<Vec<Vec<u8>>> {
    let list = body.get(3..)?;
    let mut certs = Vec::new();
    let mut p = 0usize;
    while p < list.len() {
        let length = list.get(p..p + 3)?;
        let len = ((length[0] as usize) << 16) | ((length[1] as usize) << 8) | length[2] as usize;
        let der = list.get(p + 3..p + 3 + len)?;
        if der.is_empty() {
            return None;
        }
        certs.push(der.to_vec());
        p += 3 + len;
    }
    if certs.is_empty() {
        None
    } else {
        Some(certs)
    }
}

/// 在已建立的连接上用指定版本做原始握手，取出 Certificate 消息里的证书链
/// （DER，发送顺序）与协商到的套件代码。服务器必须以该版本回应并选中候选表内的套件
async fn raw_certificate_exchange<S>(
    domain: &str,
    probe: ProbeVersion,
    stream: &mut S,
) -> Option<(Vec<Vec<u8>>, u16)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let opts = ClientHelloOptions {
        probe,
        cipher_codes: candidate_codes(probe.name),
        include_sni: probe != PROBE_SSL30,
        include_sig_algs: probe == PROBE_TLS12,
        ..Default::default()
    };
    let hello = build_client_hello(domain, &opts);
    let written = tokio::time::timeout(Duration::from_secs(3), stream.write_all(&hello)).await;
    if !matches!(written, Ok(Ok(()))) {
        return None;
    }
    let hs = read_server_handshake(stream, Duration::from_secs(6)).await;
    let server_hello = hs.server_hello?;
    if server_hello.legacy_version != Some((probe.major, probe.minor)) {
        return None;
    }
    let code = server_hello.cipher_suite?;
    if !candidate_codes(probe.name).contains(&code) {
        return None;
    }
    let chain = parse_certificate_message(hs.certificate.as_deref()?)?;
    Some((chain, code))
}

/// 由原始握手取到的证书链离线执行标准验证，组装出与 rustls 握手同形的会话结果。
/// 无法观测 OCSP 装订与握手签名，对应字段留空/不适用
fn session_from_raw_chain(
    domain: &str,
    chain: &[Vec<u8>],
    cipher_code: u16,
    version: &'static str,
) -> Option<TlsSession> {
    let end_entity = CertificateDer::from(chain.first()?.clone());
    let intermediates: Vec<CertificateDer<'_>> = chain[1..]
        .iter()
        .cloned()
        .map(CertificateDer::from)
        .collect();
    let server_name = ServerName::try_from(domain.to_string()).ok()?;

    let observations = Arc::new(HandshakeObservations::default());
    let verifier = DiagnosticsCertVerifier::new(observations.clone());
    // 结果不影响流程：放行型验证器已把验证问题记进 observations
    let _ = verifier.verify_server_cert(
        &end_entity,
        &intermediates,
        &server_name,
        &[],
        UnixTime::now(),
    );

    let name = CANDIDATE_SUITES
        .iter()
        .find(|(code, _, _)| *code == cipher_code)
        .map(|(_, name, _)| name.to_string())
        .unwrap_or_else(|| format!("UNKNOWN_{cipher_code:#06X}"));
    Some(TlsSession {
        cert_der: chain[0].clone(),
        negotiated_suites: vec![CipherSuite {
            strength: classify_cipher_suite_strength(&name),
            name,
            versions: vec![version.to_string()],
            server_order: false,
        }],
        cert_chain_ders: chain.to_vec(),
        issues: observations.issues(),
        ocsp_stapled: None,
    })
}

/// rustls 协商失败时的回退：服务器可能只提供 rustls 没有的套件或协议
/// （RC4/3DES/DHE/NULL-only、仅旧协议）——这类弱配置正是要诊断的对象，
/// 没有回退就只会得到一句「TLS 连接失败」。按 TLS 1.2 → 1.1 → 1.0 → SSL 3.0
/// 依次用原始握手取证书链，后续的协议/套件/漏洞探测本就不依赖 rustls
async fn raw_tls_session(target: &ScanTarget, port: u16) -> Option<TlsSession> {
    for probe in [PROBE_TLS12, PROBE_TLS11, PROBE_TLS10, PROBE_SSL30] {
        let Some(mut stream) = connect_probe(target, port).await else {
            continue;
        };
        let Some((chain, cipher_code)) =
            raw_certificate_exchange(&target.domain, probe, &mut stream).await
        else {
            continue;
        };
        if let Some(session) =
            session_from_raw_chain(&target.domain, &chain, cipher_code, probe.name)
        {
            return Some(session);
        }
    }
    None
}

/// rustls 套件 → 展示名。rustls 的 Debug 名把 TLS 1.3 套件写成 TLS13_ 前缀，
/// 与 IANA 名称不一致，统一按候选表（IANA）的名称展示，避免与逐套件探测结果重复
fn iana_suite_name(suite: rustls::CipherSuite) -> String {
    let code = u16::from(suite);
    CANDIDATE_SUITES
        .iter()
        .find(|(candidate, _, _)| *candidate == code)
        .map(|(_, name, _)| name.to_string())
        .unwrap_or_else(|| format!("{suite:?}"))
}

fn protocol_version_name(version: rustls::ProtocolVersion) -> String {
    match version {
        rustls::ProtocolVersion::SSLv3 => "SSL 3.0".to_string(),
        rustls::ProtocolVersion::TLSv1_0 => "TLS 1.0".to_string(),
        rustls::ProtocolVersion::TLSv1_1 => "TLS 1.1".to_string(),
        rustls::ProtocolVersion::TLSv1_2 => "TLS 1.2".to_string(),
        rustls::ProtocolVersion::TLSv1_3 => "TLS 1.3".to_string(),
        other => format!("{:?}", other),
    }
}

fn build_certificate_chain(server_ders: &[Vec<u8>]) -> Result<CertificateChain, String> {
    if server_ders.is_empty() {
        return Err("No certificates in chain".to_string());
    }

    // 一次性解析全部服务器发送的证书（按 DER 去重）。
    // X509Certificate 借用 DER 缓冲，两者以相同下标平行保存。
    let mut infos: Vec<SslCertificate> = Vec::new();
    let mut x509s: Vec<X509Certificate> = Vec::new();
    let mut chain_errors: Vec<String> = Vec::new();
    let mut seen_ders: Vec<&[u8]> = Vec::new();
    let mut server_counter = 0usize;

    for der in server_ders {
        server_counter += 1;
        if seen_ders.contains(&der.as_slice()) {
            continue;
        }
        seen_ders.push(der);
        match parse_certificate_with_x509(der) {
            Ok((info, cert)) => {
                infos.push(info);
                x509s.push(cert);
            }
            Err(e) => chain_errors.push(tf(
                "解析证书 {} 时出错: {}",
                &[&server_counter.to_string(), &e],
            )),
        }
    }
    if x509s.is_empty() {
        return Err(chain_errors.join("; "));
    }

    // 单链构建：只使用服务器发送的证书，按颁发关系重排
    // （服务器乱序发送时不误报链中断；不联网补全、不做多路径枚举）
    let inputs: Vec<PathInput> = x509s
        .iter()
        .map(|cert| {
            let (ca, path_len) = ca_and_path_len(cert);
            PathInput {
                subject: cert.subject().as_raw(),
                issuer: cert.issuer().as_raw(),
                ca,
                path_len,
            }
        })
        .collect();
    let chain = build_chain(&inputs, find_trust_anchor);

    // 节点顺序：链（终端在前）+ 未在链上的其余证书（保持解析顺序）
    let chain_nodes: Vec<usize> = chain
        .as_ref()
        .map(|chain| chain.nodes.clone())
        .unwrap_or_default();
    let mut order: Vec<usize> = chain_nodes.clone();
    for i in 0..x509s.len() {
        if !chain_nodes.contains(&i) {
            order.push(i);
        }
    }

    let mut certificates = Vec::new();
    for &i in &order {
        let cert = &x509s[i];
        // 链上节点用链位置做级别；链外证书沿用上下文判定
        let level = chain_nodes
            .iter()
            .position(|&n| n == i)
            .unwrap_or_else(|| determine_chain_level(cert, &x509s));
        let self_signed = is_self_signed(cert);
        let is_leaf = level == 0;
        let is_root = level == 2;

        let trust_status = if is_leaf {
            "end-entity".to_string()
        } else if is_root && self_signed {
            "self-signed".to_string()
        } else if is_root {
            // 链顶非自签名 CA 且无 pathlen：交叉签名形式的根证书
            "root-ca".to_string()
        } else {
            "intermediate".to_string()
        };

        let info = &infos[i];
        let validation_errors: Vec<String> = certificate_defects(info)
            .iter()
            .filter_map(|defect| defect.validation_message(info))
            .collect();

        certificates.push(CertificateChainNode {
            certificate: info.clone(),
            is_root,
            is_leaf,
            chain_level: level as u32,
            trust_status,
            validation_errors,
        });
    }

    let is_complete = chain.as_ref().is_some_and(|chain| chain.complete);
    // root_in_chain：服务器自己发送了根（或交叉签名根）形态的链顶证书。
    // TrustedRoot 终点表示上级根不在服务器发送的集合里（由客户端信任库提供），不算发送
    let root_in_chain = chain.as_ref().is_some_and(|chain| {
        matches!(
            &chain.terminal,
            PathTerminal::SelfSignedRoot | PathTerminal::CrossSignedRoot
        )
    });
    let trust_anchor_info = match chain.as_ref().map(|chain| &chain.terminal) {
        Some(PathTerminal::TrustedRoot(anchor)) => Some(anchor.clone()),
        _ => chain.as_ref().and_then(|chain| {
            let top = &x509s[*chain.nodes.last().expect("链节点非空")];
            find_trust_anchor(top.issuer().as_raw())
                .or_else(|| find_trust_anchor(top.subject().as_raw()))
        }),
    };

    let chain_validation_status = if chain_errors.is_empty()
        && is_complete
        && certificates.iter().all(|c| c.validation_errors.is_empty())
    {
        "valid".to_string()
    } else if chain_errors.is_empty() && is_complete {
        "valid-with-warnings".to_string()
    } else {
        "invalid".to_string()
    };

    // 根 CA 信息：优先展示信任锚，说明根证书来源
    let root_ca_info = match &trust_anchor_info {
        Some(anchor) if root_in_chain => Some(tf("{}（服务器已发送）", &[anchor])),
        Some(anchor) => Some(tf(
            "{}（服务器未发送根证书，由客户端信任库提供，属标准配置）",
            &[anchor],
        )),
        None => Some(tf(
            "{}（未能匹配到受信任的根 CA）",
            &[&certificates.last().expect("证书非空").certificate.subject],
        )),
    };

    Ok(CertificateChain {
        certificates,
        chain_length: order.len() as u32,
        is_complete,
        root_in_chain,
        trust_anchor_info,
        root_ca_info,
        chain_validation_status,
        chain_errors,
    })
}

/// 公钥算法与位长摘要。Ed25519/Ed448 没有传统意义上的模长，只给算法名——
/// 它们分别等价于约 128/224 位对称强度，不属于弱密钥
fn public_key_summary(cert: &X509Certificate) -> (String, Option<u32>) {
    match cert.public_key().algorithm.algorithm.to_string().as_str() {
        "1.3.101.112" => ("Ed25519".to_string(), None),
        "1.3.101.113" => ("Ed448".to_string(), None),
        _ => match cert.public_key().parsed() {
            Ok(PublicKey::RSA(rsa_key)) => ("RSA".to_string(), Some(rsa_key.key_size() as u32)),
            Ok(PublicKey::EC(ec_point)) => {
                let size = ec_point.key_size() as u32;
                ("EC".to_string(), if size == 0 { None } else { Some(size) })
            }
            Ok(PublicKey::DSA(_)) => ("DSA".to_string(), None),
            _ => ("Unknown".to_string(), None),
        },
    }
}

/// RSA 密钥位长阈值：< 1024 位可被直接分解，< 2048 位为弱密钥
const RSA_INSECURE_KEY_BITS: u32 = 1024;
/// 当前要求的密钥位长下限（RSA ≥ 2048 / EC ≥ 256）
const RSA_MIN_KEY_BITS: u32 = 2048;
const EC_MIN_KEY_BITS: u32 = 256;

/// 证书密钥位长是否低于当前安全标准
fn is_weak_key(public_key_algorithm: &str, key_size: u32) -> bool {
    match public_key_algorithm {
        "RSA" => key_size < RSA_MIN_KEY_BITS,
        "EC" => key_size < EC_MIN_KEY_BITS,
        _ => false,
    }
}

/// 证书自身的安全缺陷：只看证书内容，与握手验证无关。
/// 终端证书与链上 CA 证书共用同一套判定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CertDefect {
    Expired,
    NotYetValid,
    /// MD2/MD4/MD5 等已破解摘要的签名
    BrokenSignature,
    Sha1Signature,
    /// 密钥长度低于当前标准（位）
    WeakKey(u32),
}

fn certificate_defects(cert: &SslCertificate) -> Vec<CertDefect> {
    let now = chrono::Utc::now();
    let mut defects = Vec::new();

    if let Ok(valid_to) = chrono::DateTime::parse_from_rfc3339(&cert.valid_to) {
        if valid_to.with_timezone(&chrono::Utc) < now {
            defects.push(CertDefect::Expired);
        }
    }
    if let Ok(valid_from) = chrono::DateTime::parse_from_rfc3339(&cert.valid_from) {
        if valid_from.with_timezone(&chrono::Utc) > now {
            defects.push(CertDefect::NotYetValid);
        }
    }
    if uses_broken_signature_hash(&cert.signature_algorithm) {
        defects.push(CertDefect::BrokenSignature);
    } else if uses_sha1_signature(&cert.signature_algorithm) {
        defects.push(CertDefect::Sha1Signature);
    }
    if let Some(bits) = cert.key_size {
        if is_weak_key(&cert.public_key_algorithm, bits) {
            defects.push(CertDefect::WeakKey(bits));
        }
    }
    defects
}

impl CertDefect {
    /// 证书链节点「验证错误」行的文案
    fn validation_message(self, cert: &SslCertificate) -> Option<String> {
        match self {
            Self::Expired => Some(t("证书已过期").to_string()),
            Self::NotYetValid => Some(t("证书尚未生效").to_string()),
            Self::BrokenSignature => Some(t("使用已破解的 MD5 签名算法").to_string()),
            Self::Sha1Signature => Some(t("使用已弃用的SHA-1签名算法").to_string()),
            Self::WeakKey(bits) => match cert.public_key_algorithm.as_str() {
                "RSA" => Some(tf("RSA密钥长度过短: {} 位", &[&bits.to_string()])),
                "EC" => Some(tf("EC密钥长度过短: {} 位", &[&bits.to_string()])),
                _ => None,
            },
        }
    }
}

fn parse_certificate(cert_der: &[u8]) -> Result<SslCertificate, String> {
    parse_certificate_with_x509(cert_der).map(|(info, _)| info)
}

fn parse_certificate_with_x509(
    cert_der: &[u8],
) -> Result<(SslCertificate, X509Certificate<'_>), String> {
    let (_rem, cert) =
        parse_x509_certificate(cert_der).map_err(|e| format!("Certificate parse error: {}", e))?;

    let subject = cert.subject().to_string();
    let issuer = cert.issuer().to_string();

    let valid_from = {
        let dt = cert.validity().not_before.to_datetime();
        let utc_time = chrono::DateTime::from_timestamp(dt.unix_timestamp(), 0).unwrap_or_default();
        let shanghai_time = utc_time.with_timezone(&Shanghai);
        shanghai_time.to_rfc3339()
    };
    let valid_to = {
        let dt = cert.validity().not_after.to_datetime();
        let utc_time = chrono::DateTime::from_timestamp(dt.unix_timestamp(), 0).unwrap_or_default();
        let shanghai_time = utc_time.with_timezone(&Shanghai);
        shanghai_time.to_rfc3339()
    };

    let fingerprint = {
        // 使用CryptoUtils计算SHA256指纹
        crate::utils::crypto::CryptoUtils::calculate_sha256_fingerprint(cert_der)
    };

    let serial_number = {
        let serial = &cert.serial;
        hex::encode(serial.to_bytes_be()).to_uppercase()
    };

    let signature_algorithm = get_signature_algorithm_name(&cert.signature_algorithm.algorithm);

    let (public_key_algorithm, key_size) = public_key_summary(&cert);

    let san_domains = cert.extensions().iter().find_map(|ext| {
        if let ParsedExtension::SubjectAlternativeName(san) = ext.parsed_extension() {
            let domains: Vec<String> = san
                .general_names
                .iter()
                .filter_map(|name| {
                    if let GeneralName::DNSName(dns) = name {
                        Some(dns.to_string())
                    } else {
                        None
                    }
                })
                .collect();
            if domains.is_empty() {
                None
            } else {
                Some(domains)
            }
        } else {
            None
        }
    });

    Ok((
        SslCertificate {
            subject,
            issuer,
            valid_from,
            valid_to,
            fingerprint,
            serial_number,
            signature_algorithm,
            public_key_algorithm,
            key_size,
            san_domains,
        },
        cert,
    ))
}

// 从 EC 曲线 OID 推导密钥位长的辅助已不再需要：x509-parser 的
// `ECPoint::key_size()` 可直接从公钥点长度得出位长。

// ---------------------------------------------------------------------------
// 套件分类：发现项、评分与策略检查共用，全部基于 IANA 套件名
// ---------------------------------------------------------------------------

/// 密钥交换类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyExchange {
    /// 临时密钥交换（ECDHE/DHE），具备前向保密
    Ephemeral,
    /// 静态密钥交换（RSA/DH/ECDH）：私钥泄露即可解密历史流量
    Static,
    /// 匿名密钥交换：不验证服务器身份
    Anonymous,
}

/// 从套件名解析密钥交换类型。TLS 1.3 套件名不含密钥交换段
/// （协议强制临时交换），返回 None
fn key_exchange(suite_name: &str) -> Option<KeyExchange> {
    let (kex, _) = suite_name.split_once("_WITH_")?;
    let kex = kex.strip_prefix("TLS_").unwrap_or(kex);
    if kex.contains("anon") {
        Some(KeyExchange::Anonymous)
    } else if kex.starts_with("ECDHE_") || kex.starts_with("DHE_") {
        Some(KeyExchange::Ephemeral)
    } else {
        Some(KeyExchange::Static)
    }
}

fn is_aead_suite(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("gcm") || lower.contains("chacha20") || lower.contains("ccm")
}

fn is_cbc_suite(name: &str) -> bool {
    name.contains("_CBC")
}

fn is_export_suite(name: &str) -> bool {
    name.contains("EXPORT")
}

fn is_rc4_suite(name: &str) -> bool {
    name.contains("RC4")
}

/// NULL 加密或匿名密钥交换：前者不加密，后者不验证身份
fn is_null_or_anonymous_suite(name: &str) -> bool {
    name.contains("NULL") || key_exchange(name) == Some(KeyExchange::Anonymous)
}

/// 单重 DES：56 位有效密钥
fn is_single_des_suite(name: &str) -> bool {
    name.contains("DES") && !name.contains("3DES")
}

/// 64 位分组密码（Sweet32 攻击面）：3DES 与 IDEA。单重 DES 另有独立发现项
fn is_block64_suite(name: &str) -> bool {
    name.contains("3DES") || name.contains("IDEA")
}

/// 按谓词筛出套件并格式化为证据文本：`名称（版本1/版本2）`，按名称排序
fn matched_suites(suites: &[CipherSuite], pred: impl Fn(&CipherSuite) -> bool) -> Vec<String> {
    let mut out: Vec<String> = suites
        .iter()
        .filter(|s| pred(s))
        .map(|s| format!("{}（{}）", s.name, s.versions.join("/")))
        .collect();
    out.sort();
    out
}

/// 严重程度排序键（越小越严重）
fn severity_rank(severity: &str) -> u8 {
    match severity {
        "CRITICAL" => 0,
        "HIGH" => 1,
        "MEDIUM" => 2,
        _ => 3,
    }
}

/// 发现项构造辅助：文案经 i18n，证据为实际观测内容（参数较多，允许 clippy 豁免）
#[allow(clippy::too_many_arguments)]
fn finding(
    id: &str,
    name: String,
    description: String,
    severity: &'static str,
    category: &'static str,
    evidence: String,
    cve_ids: &[&str],
    affected_components: Vec<String>,
    remediation: String,
    references: &[&str],
    grade_cap: &'static str,
) -> SecurityVulnerability {
    SecurityVulnerability {
        id: id.to_string(),
        name,
        description,
        severity: severity.to_string(),
        category: category.to_string(),
        evidence,
        cve_ids: cve_ids.iter().map(|s| s.to_string()).collect(),
        affected_components,
        remediation,
        references: references.iter().map(|s| s.to_string()).collect(),
        grade_cap: grade_cap.to_string(),
    }
}

/// 证据驱动的安全发现：每条发现都对应一项实际观测到的证据——握手回应、
/// ServerKeyExchange 内容、证书字段或 HTTP 响应头。无法远程可靠判定的漏洞
/// （依赖协议实现的各类 Padding Oracle 等）不在此列出，UI 会说明这一限制。
/// 基于服务器头披露版本的 Web 服务 CVE 匹配由 ssl_service_cves 单独产出，
/// 属「潜在风险」类（grade_cap 留空），与本函数的握手确认类发现合并展示。
fn detect_cve_vulnerabilities(
    cert: &SslCertificate,
    evidence: &ScanEvidence,
) -> Vec<SecurityVulnerability> {
    let suites = &evidence.cipher_suites;
    let has_version = |v: &str| evidence.supported_versions.iter().any(|x| x == v);
    // 某协议版本上被接受且满足谓词的套件（证据文本）
    let accepted_on = |version: &str, pred: fn(&str) -> bool| -> Vec<String> {
        matched_suites(suites, |s| {
            s.versions.iter().any(|v| v == version) && pred(&s.name)
        })
    };
    let mut findings = Vec::new();

    // ---- 握手层实现漏洞 ----

    if let HeartbleedStatus::Vulnerable(echoed) = evidence.heartbleed {
        findings.push(finding(
            "HEARTBLEED",
            t("存在 Heartbleed 心跳内存泄露漏洞").to_string(),
            t("服务器的心跳（RFC 6520）实现未校验载荷长度：声明 16384 字节却只发送 0 字节时，会把进程内存原样回显，可泄露私钥、会话票据与明文请求。").to_string(),
            "CRITICAL",
            "handshake",
            tf(
                "心跳请求声明 {} 字节载荷但实际携带 0 字节，服务器回显了 {} 字节内存数据",
                &[
                    &(HEARTBEAT_DECLARED_LEN as usize).to_string(),
                    &echoed.to_string(),
                ],
            ),
            &["CVE-2014-0160"],
            vec![t("TLS 心跳扩展实现").to_string()],
            t("立即升级 OpenSSL 到 1.0.1g 及以上（或发行版的安全补丁版本）并重启服务；升级前应视同私钥已泄露，升级后轮换私钥并重新签发证书。").to_string(),
            &[
                "https://nvd.nist.gov/vuln/detail/CVE-2014-0160",
                "https://heartbleed.com/",
                "https://www.openssl.org/news/secadv/20140407.txt",
            ],
            "F",
        ));
    }

    if evidence.renegotiation == RenegotiationStatus::NotSupported {
        findings.push(finding(
            "RENEGOTIATION",
            t("不支持安全重协商（RFC 5746）").to_string(),
            t("服务器未回应 renegotiation_info 扩展，表明其未实现 RFC 5746 的重协商绑定。中间人可借协议降级触发不安全的重协商，向 HTTPS 会话注入明文前缀。").to_string(),
            "MEDIUM",
            "handshake",
            t("ClientHello 携带空的 renegotiation_info 扩展，服务器 ServerHello 未回应该扩展").to_string(),
            &["CVE-2009-3555"],
            vec![t("TLS 重协商").to_string()],
            t("升级 TLS 库到支持 RFC 5746 的版本；无法升级时彻底禁用重协商（OpenSSL 1.1.1+ 默认禁止服务器侧重协商，旧版本可用 SSL_OP_NO_RENEGOTIATION 选项）。").to_string(),
            &[
                "https://nvd.nist.gov/vuln/detail/CVE-2009-3555",
                "https://datatracker.ietf.org/doc/html/rfc5746",
            ],
            "B",
        ));
    }

    // ---- 协议类发现 ----

    if has_version("SSL 2.0") {
        findings.push(finding(
            "SSL-2.0",
            t("支持已废止的 SSL 2.0 协议").to_string(),
            t("SSL 2.0 存在多个根本性设计缺陷，是 DROWN 攻击的基础，RFC 6176 已于 2011 年废止该协议。").to_string(),
            "CRITICAL",
            "protocol",
            t("向服务器发送 SSL 2.0 握手探测，服务器以 SSLv2 ServerHello 应答").to_string(),
            &["CVE-2016-0800"],
            vec!["SSL 2.0".to_string()],
            t("完全禁用 SSL 2.0。现代服务器软件默认已移除该协议，请检查是否使用了过旧的服务器软件或代理。").to_string(),
            &[
                "https://drownattack.com/",
                "https://nvd.nist.gov/vuln/detail/CVE-2016-0800",
                "https://datatracker.ietf.org/doc/html/rfc6176",
            ],
            "F",
        ));
    }

    if has_version("SSL 3.0") {
        findings.push(finding(
            "SSL-3.0",
            t("支持已废止的 SSL 3.0 协议").to_string(),
            t("SSL 3.0 受 POODLE 填充预言攻击影响，RFC 7568 已于 2015 年废止该协议。").to_string(),
            "HIGH",
            "protocol",
            t("向服务器发送 SSL 3.0 握手探测，服务器精确协商 SSL 3.0").to_string(),
            &["CVE-2014-3566"],
            vec!["SSL 3.0".to_string()],
            t("完全禁用 SSL 3.0，仅保留 TLS 1.2 及以上版本。").to_string(),
            &[
                "https://nvd.nist.gov/vuln/detail/CVE-2014-3566",
                "https://datatracker.ietf.org/doc/html/rfc7568",
            ],
            "F",
        ));
    }

    if has_version("TLS 1.0") {
        // CBC 套件在 TLS 1.0 上是 BEAST 与 Lucky13 时序攻击的前提
        let cbc = accepted_on("TLS 1.0", is_cbc_suite);
        let (evidence_text, cves): (String, Vec<&str>) = if cbc.is_empty() {
            (
                t("向服务器发送 TLS 1.0 握手探测，服务器精确协商 TLS 1.0").to_string(),
                vec!["CVE-2011-3389"],
            )
        } else {
            (
                tf(
                    "向服务器发送 TLS 1.0 握手探测，服务器精确协商 TLS 1.0，且接受 CBC 模式套件（BEAST 利用前提）：{}",
                    &[&cbc.join("、")],
                ),
                vec!["CVE-2011-3389", "CVE-2013-0169"],
            )
        };
        findings.push(finding(
            "TLS-1.0",
            t("支持已废弃的 TLS 1.0 协议").to_string(),
            t("TLS 1.0 已于 2021 年被 RFC 8996 正式废弃，主流合规标准（PCI DSS 等）均要求禁用；配合 CBC 套件时受 BEAST 影响。").to_string(),
            "MEDIUM",
            "protocol",
            evidence_text,
            &cves,
            vec!["TLS 1.0".to_string()],
            t("禁用 TLS 1.0，仅保留 TLS 1.2 及以上版本。").to_string(),
            &[
                "https://nvd.nist.gov/vuln/detail/CVE-2011-3389",
                "https://datatracker.ietf.org/doc/html/rfc8996",
            ],
            "B",
        ));
    }

    if has_version("TLS 1.1") {
        let cbc = accepted_on("TLS 1.1", is_cbc_suite);
        let (evidence_text, cves): (String, Vec<&str>) = if cbc.is_empty() {
            (
                t("向服务器发送 TLS 1.1 握手探测，服务器精确协商 TLS 1.1").to_string(),
                Vec::new(),
            )
        } else {
            (
                tf(
                    "向服务器发送 TLS 1.1 握手探测，服务器精确协商 TLS 1.1，且接受 CBC 模式套件（Lucky13 时序攻击前提）：{}",
                    &[&cbc.join("、")],
                ),
                vec!["CVE-2013-0169"],
            )
        };
        findings.push(finding(
            "TLS-1.1",
            t("支持已废弃的 TLS 1.1 协议").to_string(),
            t("TLS 1.1 已于 2021 年被 RFC 8996 正式废弃，应迁移到 TLS 1.2 及以上版本。")
                .to_string(),
            "LOW",
            "protocol",
            evidence_text,
            &cves,
            vec!["TLS 1.1".to_string()],
            t("禁用 TLS 1.1，仅保留 TLS 1.2 及以上版本。").to_string(),
            &["https://datatracker.ietf.org/doc/html/rfc8996"],
            "B",
        ));
    }

    if !has_version("TLS 1.3") {
        findings.push(finding(
            "TLS-1.3-MISSING",
            t("未启用 TLS 1.3").to_string(),
            t("TLS 1.3 提供更快的握手、强制前向保密，并移除了 CBC 与静态密钥交换等遗留特性；SSL Labs 自 2025 年 5 月起对不支持 TLS 1.3 的服务器给出警告，并把评级上限设为 A-。").to_string(),
            "LOW",
            "protocol",
            t("握手探测确认服务器未协商 TLS 1.3").to_string(),
            &[],
            vec!["TLS 1.3".to_string()],
            t("启用 TLS 1.3：OpenSSL ≥ 1.1.1 的服务器在协议列表中加入 TLSv1.3（Nginx：ssl_protocols TLSv1.2 TLSv1.3）。").to_string(),
            &[
                "https://datatracker.ietf.org/doc/html/rfc8446",
                "https://github.com/ssllabs/research/wiki/SSL-Server-Rating-Guide",
            ],
            "A-",
        ));
    }

    if evidence.compression_supported {
        findings.push(finding(
            "TLS-COMPRESSION",
            t("启用 TLS 级压缩").to_string(),
            t("TLS 压缩是 CRIME 信息泄露攻击的前提，攻击者可据此恢复会话 Cookie 等明文内容。")
                .to_string(),
            "HIGH",
            "protocol",
            t("握手探测中服务器在 ServerHello 中选择了 zlib 压缩方法").to_string(),
            &["CVE-2012-4929"],
            vec![t("TLS 压缩").to_string()],
            t("禁用 TLS 压缩。Apache：SSLCompression off；Nginx：ssl_compression off。")
                .to_string(),
            &["https://nvd.nist.gov/vuln/detail/CVE-2012-4929"],
            "C",
        ));
    }

    // ---- 套件类发现 ----

    let null_suites = matched_suites(suites, |s| is_null_or_anonymous_suite(&s.name));
    if !null_suites.is_empty() {
        findings.push(finding(
            "NULL-CIPHER",
            t("接受 NULL 加密或匿名协商套件").to_string(),
            t("NULL 套件不加密流量，匿名（aNULL）套件不验证服务器身份，均等同于明文通信。")
                .to_string(),
            "CRITICAL",
            "cipher",
            tf(
                "握手探测确认服务器接受了无加密/匿名套件：{}",
                &[&null_suites.join("、")],
            ),
            &[],
            null_suites.clone(),
            t("禁用所有 NULL 与匿名（aNULL/anon）加密套件。").to_string(),
            &["https://datatracker.ietf.org/doc/html/rfc7525"],
            "F",
        ));
    }

    let export_suites = matched_suites(suites, |s| is_export_suite(&s.name));
    if !export_suites.is_empty() {
        findings.push(finding(
            "EXPORT-CIPHER",
            t("接受出口级（EXPORT）加密套件").to_string(),
            t("出口级套件使用 40/56 位对称密钥或 512 位 DH 参数，可被现代算力实时破解，是 FREAK 和 Logjam 攻击的前提。").to_string(),
            "HIGH",
            "cipher",
            tf(
                "握手探测确认服务器接受了出口级套件：{}",
                &[&export_suites.join("、")],
            ),
            &["CVE-2015-0204", "CVE-2015-4000"],
            export_suites.clone(),
            t("从服务器配置中移除所有 EXPORT 级加密套件，并更新 OpenSSL 到已修补版本。").to_string(),
            &[
                "https://freakattack.com/",
                "https://weakdh.org/",
                "https://nvd.nist.gov/vuln/detail/CVE-2015-0204",
            ],
            "F",
        ));
    }

    let rc4_suites = matched_suites(suites, |s| is_rc4_suite(&s.name));
    if !rc4_suites.is_empty() {
        findings.push(finding(
            "RC4-CIPHER",
            t("接受 RC4 加密套件").to_string(),
            t("RC4 流密码存在多个偏差攻击（如 RC4 NOMORE），IETF 已于 RFC 7465 禁止其用于 TLS。")
                .to_string(),
            "HIGH",
            "cipher",
            tf(
                "握手探测确认服务器接受了 RC4 套件：{}",
                &[&rc4_suites.join("、")],
            ),
            &["CVE-2013-2566", "CVE-2015-2808"],
            rc4_suites.clone(),
            t("禁用所有 RC4 加密套件，改用 AES-GCM 或 ChaCha20-Poly1305。").to_string(),
            &[
                "https://www.rc4nomore.com/",
                "https://nvd.nist.gov/vuln/detail/CVE-2013-2566",
            ],
            "F",
        ));
    }

    let des_suites = matched_suites(suites, |s| is_single_des_suite(&s.name));
    if !des_suites.is_empty() {
        findings.push(finding(
            "DES-CIPHER",
            t("接受单重 DES 加密套件").to_string(),
            t("单重 DES 仅 56 位有效密钥，可在数小时内被穷举破解，RFC 7525 要求禁止协商；64 位分组同样受 Sweet32 影响。").to_string(),
            "HIGH",
            "cipher",
            tf(
                "握手探测确认服务器接受了单重 DES 套件：{}",
                &[&des_suites.join("、")],
            ),
            &["CVE-2016-2183"],
            des_suites.clone(),
            t("禁用所有单重 DES 套件，改用 AES-GCM 或 ChaCha20-Poly1305。").to_string(),
            &["https://datatracker.ietf.org/doc/html/rfc7525"],
            "F",
        ));
    }

    let block64_suites = matched_suites(suites, |s| is_block64_suite(&s.name));
    if !block64_suites.is_empty() {
        findings.push(finding(
            "3DES-CIPHER",
            t("接受 64 位分组密码（3DES/IDEA）").to_string(),
            t("64 位分组密码受 Sweet32 生日攻击影响，长期会话可在数小时内泄露明文内容。")
                .to_string(),
            "MEDIUM",
            "cipher",
            tf(
                "握手探测确认服务器接受了 64 位分组密码套件：{}",
                &[&block64_suites.join("、")],
            ),
            &["CVE-2016-2183"],
            block64_suites.clone(),
            t("禁用 3DES 和 IDEA 套件，改用 AES-GCM 或 ChaCha20-Poly1305。").to_string(),
            &[
                "https://sweet32.info/",
                "https://nvd.nist.gov/vuln/detail/CVE-2016-2183",
            ],
            "C",
        ));
    }

    let has_aead = suites.iter().any(|s| is_aead_suite(&s.name));
    if !suites.is_empty() && !has_aead {
        let all_suites = matched_suites(suites, |_| true);
        findings.push(finding(
            "NO-AEAD",
            t("未提供 AEAD 认证加密套件").to_string(),
            t("服务器未启用任何 AEAD 套件（AES-GCM / ChaCha20-Poly1305 / AES-CCM），只能依赖 CBC 或流密码与 MAC 的组合，缺少认证加密保护。").to_string(),
            "MEDIUM",
            "cipher",
            tf(
                "握手探测到的全部套件均非 AEAD：{}",
                &[&all_suites.join("、")],
            ),
            &[],
            all_suites,
            t("优先启用 TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256、TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 等 AEAD 套件。").to_string(),
            &[
                "https://datatracker.ietf.org/doc/html/rfc7525",
                "https://ssl-config.mozilla.org/",
            ],
            "B",
        ));
    }

    // ---- 密钥交换类发现 ----

    let static_suites = matched_suites(suites, |s| {
        key_exchange(&s.name) == Some(KeyExchange::Static)
    });
    if !static_suites.is_empty() {
        findings.push(finding(
            "STATIC-KEY-EXCHANGE",
            t("接受无前向保密的静态密钥交换").to_string(),
            t("静态密钥交换不具备前向保密性：服务器私钥一旦泄露，历史流量可被完整解密。")
                .to_string(),
            "MEDIUM",
            "key-exchange",
            tf(
                "握手探测确认服务器接受了静态密钥交换套件：{}",
                &[&static_suites.join("、")],
            ),
            &[],
            static_suites.clone(),
            t("仅保留 ECDHE/DHE 密钥交换套件以启用前向保密。").to_string(),
            &["https://datatracker.ietf.org/doc/html/rfc7525"],
            "B",
        ));
    }

    // 出口级 DHE 套件的 512 位参数已由 EXPORT-CIPHER 报告（封顶更低），不重复
    let weak_dh = evidence.dh_param_bits.filter(|_| {
        evidence
            .dh_suite
            .as_deref()
            .is_some_and(|suite| !is_export_suite(suite))
    });
    if let Some(bits) = weak_dh.filter(|bits| *bits < DH_MIN_BITS) {
        let insecure = bits < DH_INSECURE_BITS;
        findings.push(finding(
            "WEAK-DH",
            if insecure {
                t("使用不安全的 DH 参数（< 1024 位）").to_string()
            } else {
                t("使用弱 DH 参数（< 2048 位）").to_string()
            },
            tf(
                "DHE 握手中服务器提供的 DH 素数 p 仅 {} 位，低于 RFC 7919 要求的 2048 位下限；Logjam 攻击可对被广泛复用的素数做预计算后解密会话。",
                &[&bits.to_string()],
            ),
            if insecure { "HIGH" } else { "MEDIUM" },
            "key-exchange",
            tf(
                "套件 {} 的 ServerKeyExchange 中 DH 素数 p 为 {} 位",
                &[
                    evidence.dh_suite.as_deref().unwrap_or_default(),
                    &bits.to_string(),
                ],
            ),
            &["CVE-2015-4000"],
            vec![tf("DH 参数 {} 位", &[&bits.to_string()])],
            t("把 dhparam 配置替换为 RFC 7919 的 ffdhe2048 及以上标准群组，或移除 DHE 套件、仅保留 ECDHE。").to_string(),
            &[
                "https://weakdh.org/",
                "https://nvd.nist.gov/vuln/detail/CVE-2015-4000",
                "https://datatracker.ietf.org/doc/html/rfc7919",
            ],
            if insecure { "F" } else { "B" },
        ));
    }

    // ---- 安全策略基线（HTTP 层）----

    match evidence.hsts.as_ref() {
        Some(hsts) if !hsts.present => findings.push(finding(
            "HSTS-MISSING",
            t("未启用 HSTS").to_string(),
            t("HTTPS 响应未返回 Strict-Transport-Security 头，浏览器不会强制使用 HTTPS，用户误输 http:// 或首次访问时可被 SSL 剥离攻击降级；SSL Labs 自 2025 年 5 月起对此给出警告并把评级设为 A-。").to_string(),
            "LOW",
            "policy",
            t("HTTPS 响应未包含 Strict-Transport-Security 头").to_string(),
            &[],
            vec![],
            t("在 HTTPS 响应中启用 HSTS：Strict-Transport-Security: max-age=31536000; includeSubDomains; preload（确认全站支持 HTTPS 后再加 includeSubDomains 与 preload）。").to_string(),
            &[
                "https://datatracker.ietf.org/doc/html/rfc6797",
                "https://hstspreload.org/",
            ],
            "A-",
        )),
        Some(hsts) if !hsts.is_valid() => findings.push(finding(
            "HSTS-INVALID",
            t("HSTS 配置无效").to_string(),
            t("Strict-Transport-Security 头缺少可解析的 max-age 指令，按 RFC 6797 该头无效，浏览器不会强制使用 HTTPS。").to_string(),
            "LOW",
            "policy",
            t("Strict-Transport-Security 头缺少可解析的 max-age 指令").to_string(),
            &[],
            vec![],
            t("在 Strict-Transport-Security 头中补充有效的 max-age 指令，建议 max-age=31536000。").to_string(),
            &["https://datatracker.ietf.org/doc/html/rfc6797"],
            "A-",
        )),
        _ => {}
    }

    // ---- 证书类发现 ----

    let days_until_expiry = chrono::DateTime::parse_from_rfc3339(&cert.valid_to)
        .ok()
        .map(|valid_to| (valid_to.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days());

    if let Some(days) = days_until_expiry {
        if days < 0 {
            findings.push(finding(
                "EXPIRED-CERT",
                t("证书已过期").to_string(),
                t("过期的证书会导致所有现代浏览器直接拒绝连接。").to_string(),
                "CRITICAL",
                "certificate",
                tf(
                    "证书已于 {} 过期（{} 天前）",
                    &[&cert.valid_to, &(-days).to_string()],
                ),
                &[],
                vec![tf("有效期至 {}", &[&cert.valid_to])],
                t("立即更换证书。建议使用 Let's Encrypt certbot 等工具实现自动化续期。")
                    .to_string(),
                &[],
                "F",
            ));
        } else if days < 30 {
            findings.push(finding(
                "EXPIRING-CERT",
                t("证书即将过期").to_string(),
                t("证书将在 30 天内过期，需安排续期以避免服务中断。").to_string(),
                "MEDIUM",
                "certificate",
                tf(
                    "证书将于 {} 天后过期（{}）",
                    &[&days.to_string(), &cert.valid_to],
                ),
                &[],
                vec![tf("有效期至 {}", &[&cert.valid_to])],
                t("尽快续期证书，并配置到期监控或自动续期。").to_string(),
                &[],
                "",
            ));
        }
    }

    if let Ok(valid_from) = chrono::DateTime::parse_from_rfc3339(&cert.valid_from) {
        if valid_from.with_timezone(&chrono::Utc) > chrono::Utc::now() {
            findings.push(finding(
                "NOT-YET-VALID-CERT",
                t("证书尚未生效").to_string(),
                t("尚未生效的证书会导致所有现代浏览器直接拒绝连接。").to_string(),
                "CRITICAL",
                "certificate",
                tf("证书将于 {} 生效", &[&cert.valid_from]),
                &[],
                vec![tf("有效期自 {}", &[&cert.valid_from])],
                t("检查服务器时间与证书有效期配置；如为误签发请更换为已生效的证书。").to_string(),
                &[],
                "F",
            ));
        }
    }

    if uses_broken_signature_hash(&cert.signature_algorithm) {
        findings.push(finding(
            "MD5-SIG",
            t("使用已破解的 MD5 签名算法").to_string(),
            t("MD5 签名可被伪造（已有选择前缀碰撞的实践案例），攻击者可制作假证书。").to_string(),
            "CRITICAL",
            "certificate",
            tf("证书签名为 {}", &[&cert.signature_algorithm]),
            &[],
            vec![cert.signature_algorithm.clone()],
            t("立即更换为 SHA-256 或更强的签名算法。").to_string(),
            &[],
            "F",
        ));
    } else if uses_sha1_signature(&cert.signature_algorithm) {
        findings.push(finding(
            "SHA1-SIG",
            t("使用已弃用的 SHA-1 签名算法").to_string(),
            t("SHA-1 已可被构造碰撞，所有主流浏览器自 2017 年起拒绝 SHA-1 证书。").to_string(),
            "HIGH",
            "certificate",
            tf("证书签名为 {}", &[&cert.signature_algorithm]),
            &[],
            vec![cert.signature_algorithm.clone()],
            t("更换为 SHA-256 或更强的签名算法。").to_string(),
            &[],
            "C",
        ));
    }

    if let Some(key_size) = cert.key_size {
        if is_weak_key(&cert.public_key_algorithm, key_size) {
            let insecure = cert.public_key_algorithm == "RSA" && key_size < RSA_INSECURE_KEY_BITS;
            findings.push(finding(
                "WEAK-KEY",
                if insecure {
                    t("证书密钥可被破解").to_string()
                } else {
                    t("证书密钥长度不足").to_string()
                },
                tf(
                    "{} 位{}密钥不符合当前安全标准（RSA 至少 2048 位 / EC 至少 256 位）。",
                    &[&key_size.to_string(), &cert.public_key_algorithm],
                ),
                if insecure { "CRITICAL" } else { "HIGH" },
                "certificate",
                tf(
                    "证书使用 {} 密钥，长度 {} 位",
                    &[&cert.public_key_algorithm, &key_size.to_string()],
                ),
                &[],
                vec![tf(
                    "{} 密钥 {} 位",
                    &[&cert.public_key_algorithm, &key_size.to_string()],
                )],
                match cert.public_key_algorithm.as_str() {
                    "RSA" => t("更换为至少 2048 位的 RSA 密钥，推荐 3072 位以上。"),
                    _ => t("更换为至少 256 位的 ECC 密钥（如 P-256）。"),
                }
                .to_string(),
                &["https://www.keylength.com/"],
                if insecure { "F" } else { "C" },
            ));
        }
    }

    findings
}

/// 全部发现项：证据驱动的协议/套件/证书缺陷 + 握手验证发现的信任问题。
/// 按严重程度降序排列，同级保持规则书写顺序
fn detect_findings(
    leaf: &SslCertificate,
    ca_certs: &[SslCertificate],
    handshake_issues: &[VerifyIssue],
    evidence: &ScanEvidence,
) -> Vec<SecurityVulnerability> {
    let mut findings = detect_cve_vulnerabilities(leaf, evidence);
    findings.extend(cert_trust_findings(handshake_issues, leaf, ca_certs));
    findings.sort_by_key(|f| severity_rank(&f.severity));
    findings
}

/// 由握手验证问题生成证书信任类发现项。标准验证失败意味着浏览器会直接拒绝
/// 连接，任何一类问题都必须有对应的封顶发现项——否则无效证书也能拿到高评级。
/// 终端证书的时效缺陷已由 EXPIRED-CERT / NOT-YET-VALID-CERT 覆盖，此处不重复；
/// 链上证书的问题尽量指明是哪一张证书
fn cert_trust_findings(
    issues: &[VerifyIssue],
    leaf: &SslCertificate,
    ca_certs: &[SslCertificate],
) -> Vec<SecurityVulnerability> {
    let leaf_defects = certificate_defects(leaf);
    // 链上首张带指定缺陷的 CA 证书
    let ca_with = |defect: CertDefect| {
        ca_certs
            .iter()
            .find(|cert| certificate_defects(cert).contains(&defect))
    };
    let mut reported: Vec<VerifyIssueKind> = Vec::new();
    let mut findings = Vec::new();

    for issue in issues {
        // 同一问题可能在多条握手消息上被重复记录，按类别只报一次
        if reported.contains(&issue.kind) {
            continue;
        }
        reported.push(issue.kind);
        let message = issue.message.clone();
        // 文案参数均为字面量（'static），经 i18n 翻译后进入发现项
        let mut push = |id: &str,
                        name: &'static str,
                        description: &'static str,
                        severity: &'static str,
                        evidence: String,
                        remediation: &'static str,
                        references: &[&str]| {
            findings.push(finding(
                id,
                t(name).to_string(),
                t(description).to_string(),
                severity,
                "certificate",
                evidence,
                &[],
                vec![],
                t(remediation).to_string(),
                references,
                "F",
            ));
        };
        match issue.kind {
            VerifyIssueKind::Expired if leaf_defects.contains(&CertDefect::Expired) => {}
            VerifyIssueKind::NotValidYet if leaf_defects.contains(&CertDefect::NotYetValid) => {}
            VerifyIssueKind::Expired => {
                let evidence = match ca_with(CertDefect::Expired) {
                    Some(ca) => tf("CA 证书 {} 已于 {} 过期", &[&ca.subject, &ca.valid_to]),
                    None => message,
                };
                push(
                    "CHAIN-EXPIRED-CERT",
                    "证书链中存在已过期的证书",
                    "链上任一证书过期都会使整条链的签名验证失败，浏览器将直接拒绝连接。",
                    "CRITICAL",
                    evidence,
                    "更新中间证书为该 CA 的有效版本，并检查证书链是否被缓存或拼装出错；自建 CA 需重新签发。",
                    &[],
                );
            }
            VerifyIssueKind::NotValidYet => {
                let evidence = match ca_with(CertDefect::NotYetValid) {
                    Some(ca) => tf("CA 证书 {} 将于 {} 生效", &[&ca.subject, &ca.valid_from]),
                    None => message,
                };
                push(
                    "CHAIN-NOT-YET-VALID",
                    "证书链中存在尚未生效的证书",
                    "链上任一证书未生效都会使整条链的签名验证失败，浏览器将直接拒绝连接。",
                    "CRITICAL",
                    evidence,
                    "检查服务器时间是否准确，并更换为已生效的中间证书。",
                    &[],
                );
            }
            VerifyIssueKind::UntrustedIssuer => push(
                "CERT-UNTRUSTED",
                "证书链不受信任",
                "证书链无法锚定到客户端信任库中的根 CA（自签名或非公认 CA 签发），现代浏览器会直接拒绝连接。",
                "CRITICAL",
                message,
                "使用受信任 CA 签发的证书；内网/自建服务可改用企业受信 CA 签发，或将根证书分发安装到客户端信任库。",
                &["https://datatracker.ietf.org/doc/html/rfc7525"],
            ),
            VerifyIssueKind::NameMismatch => push(
                "CERT-NAME-MISMATCH",
                "证书域名不匹配",
                "证书的 SAN 不包含当前访问的域名，浏览器会直接拒绝连接。",
                "HIGH",
                message,
                "更换为覆盖该域名（含通配符）的证书，或在证书中补充对应 SAN 条目。",
                &["https://datatracker.ietf.org/doc/html/rfc6125"],
            ),
            VerifyIssueKind::Revoked => push(
                "CERT-REVOKED",
                "证书已被吊销",
                "被吊销的证书已被签发机构宣告失效（私钥泄露或签发错误），浏览器会直接拒绝连接。",
                "CRITICAL",
                message,
                "立即更换为未被吊销的新证书，并排查私钥是否泄露。",
                &[],
            ),
            VerifyIssueKind::BadSignature => push(
                "CERT-BAD-SIGNATURE",
                "证书签名无效",
                "证书的签名无法用其颁发者的公钥验证，说明证书被篡改、损坏或与链上证书不匹配，浏览器会直接拒绝连接。",
                "CRITICAL",
                message,
                "重新签发证书，并确保服务器按「终端证书 → 中间证书」的顺序发送完整且未被改写的证书链。",
                &[],
            ),
            VerifyIssueKind::UnsupportedSignature => {
                // 优先指出具体是哪张 CA 证书用了弱签名算法
                let weak = ca_with(CertDefect::BrokenSignature)
                    .or_else(|| ca_with(CertDefect::Sha1Signature));
                match weak {
                    Some(ca) => push(
                        "CHAIN-WEAK-SIGNATURE",
                        "证书链中存在使用弱签名算法的 CA 证书",
                        "链上 CA 证书使用 MD5 或 SHA-1 签名，现代浏览器与验证库拒绝接受，会使整条链失去可信。",
                        "CRITICAL",
                        format!(
                            "{}{}{}",
                            tf("CA 证书 {} 使用 {} 签名", &[&ca.subject, &ca.signature_algorithm]),
                            t("；"),
                            message
                        ),
                        "更换为 CA 使用 SHA-256 及以上算法签发的中间证书，或改用其他受信任 CA。",
                        &[],
                    ),
                    None => push(
                        "CERT-VALIDATION-FAILED",
                        "证书验证失败",
                        "标准证书验证未通过，浏览器会直接拒绝连接。",
                        "HIGH",
                        message,
                        "根据验证错误信息排查证书链配置。",
                        &[],
                    ),
                }
            }
            VerifyIssueKind::InvalidPurpose => push(
                "CERT-INVALID-PURPOSE",
                "证书用途不含服务器认证",
                "证书的 Extended Key Usage 扩展未声明 serverAuth，浏览器拒绝将其用于 TLS 服务器认证。",
                "HIGH",
                message,
                "更换为包含 serverAuth 用途（或不带 EKU 扩展）的服务器证书。",
                &[],
            ),
            VerifyIssueKind::HandshakeSignature => push(
                "HANDSHAKE-SIGNATURE",
                "TLS 握手签名验证失败",
                "服务器对握手的签名无法用其证书公钥验证，连接可能被中间人劫持或服务器配置损坏。",
                "CRITICAL",
                message,
                "检查服务器证书与私钥是否匹配、是否配置了错误的证书链；必要时重新签发并部署。",
                &[],
            ),
            VerifyIssueKind::Other => push(
                "CERT-VALIDATION-FAILED",
                "证书验证失败",
                "标准证书验证未通过，浏览器会直接拒绝连接。",
                "HIGH",
                message,
                "根据验证错误信息排查证书链配置。",
                &[],
            ),
        }
    }
    findings
}

/// 检查项状态取值
const CHECK_PASS: &str = "pass";
const CHECK_FAIL: &str = "fail";
const CHECK_UNKNOWN: &str = "unknown";
const CHECK_NOT_APPLICABLE: &str = "na";

fn security_check(id: &str, name: &str, status: &str, detail: String) -> SecurityCheck {
    SecurityCheck {
        id: id.to_string(),
        name: name.to_string(),
        status: status.to_string(),
        detail,
    }
}

/// 安全策略检查清单：逐项给出 通过 / 未通过 / 未能判定 / 不适用。
/// "通过"同样是一份观测结论——用户需要看到哪些项已检查且没有问题，
/// 而不是只看到失败项
fn build_security_checks(evidence: &ScanEvidence) -> Vec<SecurityCheck> {
    let suites = &evidence.cipher_suites;
    let versions = &evidence.supported_versions;
    let tls13_only = !versions.is_empty() && versions.iter().all(|v| v == "TLS 1.3");
    let mut checks = Vec::new();

    let (status, detail) = match (&evidence.heartbleed, tls13_only) {
        (HeartbleedStatus::Vulnerable(echoed), _) => (
            CHECK_FAIL,
            tf("服务器回显了 {} 字节内存数据", &[&echoed.to_string()]),
        ),
        (HeartbleedStatus::NotVulnerable, _) => (
            CHECK_PASS,
            t("发送超长声明的心跳请求后，服务器未回显数据").to_string(),
        ),
        (_, true) => (
            CHECK_NOT_APPLICABLE,
            t("服务器未启用 TLS 1.2 及以下版本，不受该漏洞影响").to_string(),
        ),
        _ => (
            CHECK_UNKNOWN,
            t("未能完成 TLS 握手探测，无法判定").to_string(),
        ),
    };
    checks.push(security_check(
        "HEARTBLEED",
        t("Heartbleed 心跳回显"),
        status,
        detail,
    ));

    let (status, detail) = match (evidence.renegotiation, tls13_only) {
        (RenegotiationStatus::Secure, _) => (
            CHECK_PASS,
            t("ServerHello 回应了 renegotiation_info 扩展").to_string(),
        ),
        (RenegotiationStatus::NotSupported, _) => (
            CHECK_FAIL,
            t("ServerHello 未回应 renegotiation_info 扩展").to_string(),
        ),
        (_, true) => (
            CHECK_NOT_APPLICABLE,
            t("TLS 1.3 不存在重协商机制").to_string(),
        ),
        _ => (
            CHECK_UNKNOWN,
            t("未能获取 ServerHello，无法判定").to_string(),
        ),
    };
    checks.push(security_check(
        "RENEGOTIATION",
        t("安全重协商 (RFC 5746)"),
        status,
        detail,
    ));

    let has_dhe = suites.iter().any(|s| is_dhe_suite(&s.name));
    let (status, detail) = match evidence.dh_param_bits {
        Some(bits) => {
            let status = if bits >= DH_MIN_BITS {
                CHECK_PASS
            } else {
                CHECK_FAIL
            };
            (status, tf("DH 素数 {} 位", &[&bits.to_string()]))
        }
        None if has_dhe => (
            CHECK_UNKNOWN,
            t("服务器支持 DHE，但未能解析 DH 参数").to_string(),
        ),
        None => (CHECK_NOT_APPLICABLE, t("未启用 DHE 密钥交换").to_string()),
    };
    checks.push(security_check(
        "DH-PARAMS",
        t("DH 参数强度"),
        status,
        detail,
    ));

    let tls13 = versions.iter().any(|v| v == "TLS 1.3");
    checks.push(security_check(
        "TLS13",
        t("TLS 1.3 支持"),
        if tls13 { CHECK_PASS } else { CHECK_FAIL },
        if tls13 {
            t("服务器支持 TLS 1.3").to_string()
        } else {
            t("服务器不支持 TLS 1.3").to_string()
        },
    ));

    // 前向保密：静态交换没有前向保密；匿名交换虽为临时密钥但不验证服务器身份
    let static_suites = matched_suites(suites, |s| {
        key_exchange(&s.name) == Some(KeyExchange::Static)
    });
    let anon_suites = matched_suites(suites, |s| {
        key_exchange(&s.name) == Some(KeyExchange::Anonymous)
    });
    let (status, detail) = if suites.is_empty() {
        (CHECK_UNKNOWN, t("未枚举到任何加密套件").to_string())
    } else if !static_suites.is_empty() {
        (
            CHECK_FAIL,
            format!(
                "{}{}",
                t("接受静态密钥交换套件："),
                static_suites.join("、")
            ),
        )
    } else if !anon_suites.is_empty() {
        (
            CHECK_FAIL,
            format!("{}{}", t("接受匿名密钥交换套件："), anon_suites.join("、")),
        )
    } else {
        (CHECK_PASS, t("全部套件均使用临时密钥交换").to_string())
    };
    checks.push(security_check(
        "FORWARD-SECRECY",
        t("前向保密"),
        status,
        detail,
    ));

    let (status, detail) = if suites.is_empty() {
        (CHECK_UNKNOWN, t("未枚举到任何加密套件").to_string())
    } else if suites.iter().any(|s| is_aead_suite(&s.name)) {
        (CHECK_PASS, t("已提供 AEAD 认证加密套件").to_string())
    } else {
        (CHECK_FAIL, t("未提供任何 AEAD 认证加密套件").to_string())
    };
    checks.push(security_check(
        "AEAD",
        t("AEAD 认证加密套件"),
        status,
        detail,
    ));

    let (status, detail) = match evidence.hsts.as_ref() {
        Some(hsts) if !hsts.present => (
            CHECK_FAIL,
            t("HTTPS 响应未包含 Strict-Transport-Security 头").to_string(),
        ),
        Some(hsts) if !hsts.is_valid() => (
            CHECK_FAIL,
            t("Strict-Transport-Security 头缺少可解析的 max-age 指令").to_string(),
        ),
        Some(hsts) => {
            let mut detail = format!("max-age={}", hsts.max_age.unwrap_or_default());
            if hsts.include_sub_domains {
                detail.push_str("; includeSubDomains");
            }
            if hsts.preload {
                detail.push_str("; preload");
            }
            (CHECK_PASS, detail)
        }
        None => (
            CHECK_UNKNOWN,
            t("未获取到 HTTPS 响应，无法判定").to_string(),
        ),
    };
    checks.push(security_check("HSTS", t("HSTS 策略"), status, detail));

    checks
}

/// 生效的等级封顶说明
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GradeCapInfo {
    /// 触发封顶的发现项名称
    pub finding: String,
    /// 封顶等级（如 "B"）
    pub cap: String,
    /// 证据/原因
    pub reason: String,
}

/// 统一安全评估结果：Overview 的 SSL Labs 评级与 Security 页的分数同源
#[derive(Debug)]
struct SecurityAssessment {
    certificate_score: u32,
    protocol_score: u32,
    key_exchange_score: u32,
    cipher_strength_score: u32,
    /// 封顶后的最终分数
    score: u32,
    grade: String,
    has_warnings: bool,
    has_errors: bool,
    applied_caps: Vec<GradeCapInfo>,
    details: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SslLabsRating {
    pub grade: String,
    pub score: u32,
    pub has_warnings: bool,
    pub has_errors: bool,
    pub certificate_score: u32,
    pub protocol_score: u32,
    pub key_exchange_score: u32,
    pub cipher_strength_score: u32,
    pub applied_caps: Vec<GradeCapInfo>,
    pub details: String,
}

/// 统一评分引擎：四类加权分 + 发现项等级封顶 + A+ 准入。
/// 发现项不再逐条扣分，而是对总分设置上限（对应等级区间的上界），
/// 同一根因只封顶一次，避免同一问题被多条发现重复惩罚。
/// A+ 是奖励等级：只发给分数达标且 HSTS 有效、max-age ≥ 6 个月的服务器
fn assess_security(
    cert: &SslCertificate,
    evidence: &ScanEvidence,
    findings: &[SecurityVulnerability],
) -> SecurityAssessment {
    let certificate_score = calculate_certificate_score(cert);
    let protocol_score = calculate_protocol_score(&evidence.supported_versions);
    let key_exchange_score = calculate_key_exchange_score(&evidence.cipher_suites);
    let cipher_strength_score = calculate_cipher_strength_score(&evidence.cipher_suites);

    // 权重沿用 SSL Labs：证书 30% / 协议 30% / 密钥交换 30% / 套件强度 10%
    let weighted_score = ((certificate_score as f32 * 0.30)
        + (protocol_score as f32 * 0.30)
        + (key_exchange_score as f32 * 0.30)
        + (cipher_strength_score as f32 * 0.10)) as u32;

    let mut applied_caps: Vec<GradeCapInfo> = findings
        .iter()
        .filter(|f| !f.grade_cap.is_empty())
        .map(|f| GradeCapInfo {
            finding: f.name.clone(),
            cap: f.grade_cap.clone(),
            reason: f.evidence.clone(),
        })
        .collect();
    // 按封顶严重程度排序（F 在前）
    applied_caps.sort_by_key(|c| cap_score_ceiling(&c.cap));

    let mut score = weighted_score;
    for cap in &applied_caps {
        score = score.min(cap_score_ceiling(&cap.cap));
    }

    let has_errors = findings.iter().any(|f| f.severity == "CRITICAL") || score < 50;
    let has_warnings = findings
        .iter()
        .any(|f| f.severity == "HIGH" || f.severity == "MEDIUM")
        || !applied_caps.is_empty()
        || score < 80;

    // A+ 是奖励等级，不是分数的自动结果：HSTS 缺失或 max-age 不足时只给 A
    let raw_grade = grade_from_score(score);
    let a_plus_withheld = raw_grade == "A+"
        && !evidence
            .hsts
            .as_ref()
            .is_some_and(HstsInfo::qualifies_for_a_plus);
    let grade = if a_plus_withheld {
        "A".to_string()
    } else {
        raw_grade
    };

    let mut details = if applied_caps.is_empty() && weighted_score >= 80 {
        t("未发现封顶级安全问题").to_string()
    } else if applied_caps.is_empty() {
        tf(
            "加权得分 {}，未触发等级封顶",
            &[&weighted_score.to_string()],
        )
    } else {
        tf(
            "加权得分 {}，受 {} 项发现封顶至 {}",
            &[
                &weighted_score.to_string(),
                &applied_caps.len().to_string(),
                &score.to_string(),
            ],
        )
    };
    if a_plus_withheld {
        let reason = match evidence.hsts.as_ref() {
            Some(_) => t("HSTS max-age 不足 6 个月，未获 A+"),
            None => t("未能确认 HSTS 配置，未获 A+"),
        };
        details = format!("{}{}{}", details, t("；"), reason);
    }

    SecurityAssessment {
        certificate_score,
        protocol_score,
        key_exchange_score,
        cipher_strength_score,
        score,
        grade,
        has_warnings,
        has_errors,
        applied_caps,
        details,
    }
}

/// 封顶等级对应的分数上限（即该等级区间的上界）
fn cap_score_ceiling(cap: &str) -> u32 {
    match cap {
        "F" => 30,
        "D" => 59,
        "C" => 69,
        "B" => 79,
        "A-" => 89,
        "A" => 94,
        _ => 100,
    }
}

/// 从分数映射等级：A+ ≥95 / A ≥90 / A- ≥80 / B ≥70 / C ≥60 / D ≥50 / 否则 F
fn grade_from_score(score: u32) -> String {
    match score {
        95..=100 => "A+",
        90..=94 => "A",
        80..=89 => "A-",
        70..=79 => "B",
        60..=69 => "C",
        50..=59 => "D",
        _ => "F",
    }
    .to_string()
}

/// 从发现项与证据生成 Security 页的漏洞/建议文案列表。
/// 建议只针对实际观测到的缺口：已经满足的项不再泛泛地重复建议
fn derive_security_lists(
    findings: &[SecurityVulnerability],
    score: u32,
    evidence: &ScanEvidence,
) -> (Vec<String>, Vec<String>) {
    let vulnerabilities = findings
        .iter()
        .map(|f| format!("{}{}{}", f.name, t("："), f.evidence))
        .collect();

    let mut recommendations: Vec<String> = findings
        .iter()
        .filter(|f| !f.remediation.is_empty())
        .map(|f| f.remediation.clone())
        .collect();

    if score >= 90 {
        recommendations.push(t("SSL/TLS 配置优秀，建议定期复查。").to_string());
    } else if score >= 70 {
        recommendations.push(t("SSL/TLS 配置良好，仍有优化空间。").to_string());
    } else if score >= 50 {
        recommendations.push(t("SSL/TLS 配置需要改进，存在安全风险。").to_string());
    } else {
        recommendations.push(t("SSL/TLS 配置存在严重安全风险，需要立即修复。").to_string());
    }

    // HSTS 已启用但 max-age 不足 6 个月：没有对应的发现项，只差 A+ 门槛
    if evidence
        .hsts
        .as_ref()
        .is_some_and(|hsts| hsts.is_valid() && !hsts.qualifies_for_a_plus())
    {
        recommendations.push(
            t("HSTS 的 max-age 不足 6 个月，建议提高到 15552000 秒以上以满足 A+ 评级要求。")
                .to_string(),
        );
    }

    // CBC 与 AEAD 并存属于加固项；只有 CBC 的情况已由 NO-AEAD 发现项给出建议
    let has_cbc = evidence.cipher_suites.iter().any(|s| is_cbc_suite(&s.name));
    let has_aead = evidence
        .cipher_suites
        .iter()
        .any(|s| is_aead_suite(&s.name));
    if has_cbc && has_aead {
        recommendations.push(
            t("在兼容性允许的前提下移除 CBC 套件，消除 BEAST / Lucky13 类时序攻击面。").to_string(),
        );
    }

    (vulnerabilities, recommendations)
}

// Individual scoring components
fn calculate_certificate_score(cert: &SslCertificate) -> u32 {
    let mut score = 100u32;
    let now = chrono::Utc::now();

    // Certificate validity
    if let Ok(valid_to) = chrono::DateTime::parse_from_rfc3339(&cert.valid_to) {
        let days_until_expiry = (valid_to.with_timezone(&chrono::Utc) - now).num_days();

        if days_until_expiry < 0 {
            score = 0; // Expired certificate = 0 points
        } else if days_until_expiry < 7 {
            score = score.saturating_sub(50);
        } else if days_until_expiry < 30 {
            score = score.saturating_sub(20);
        }
    }
    if let Ok(valid_from) = chrono::DateTime::parse_from_rfc3339(&cert.valid_from) {
        if valid_from.with_timezone(&chrono::Utc) > now {
            score = 0; // 尚未生效与过期同样致命
        }
    }

    // Key size scoring: < 1024 位可被直接分解，< 2048 位为弱密钥
    if let Some(key_size) = cert.key_size {
        let key_penalty = match cert.public_key_algorithm.as_str() {
            "RSA" => match key_size {
                size if size < RSA_INSECURE_KEY_BITS => 80,
                size if size < RSA_MIN_KEY_BITS => 30,
                size if size < 3072 => 5, // Minor penalty for 2048-bit
                _ => 0,
            },
            "EC" => match key_size {
                size if size < EC_MIN_KEY_BITS => 40,
                size if size < 384 => 10,
                _ => 0,
            },
            _ => 0,
        };
        score = score.saturating_sub(key_penalty);
    }

    // Signature algorithm scoring
    let sig_lower = cert.signature_algorithm.to_lowercase();
    let sig_penalty = if uses_broken_signature_hash(&cert.signature_algorithm) {
        50 // MD2/MD4/MD5 are completely broken
    } else if uses_sha1_signature(&cert.signature_algorithm) {
        if sig_lower.contains("rsa") {
            40 // SHA-1 with RSA is particularly bad
        } else {
            30 // SHA-1 in general
        }
    } else if [
        "sha256",
        "sha384",
        "sha512",
        "ed25519",
        "ed448",
        "rsassa-pss",
    ]
    .iter()
    .any(|alg| sig_lower.contains(alg))
    {
        0 // Strong hash / modern signature algorithms
    } else {
        10 // Unknown algorithm, small penalty
    };
    score = score.saturating_sub(sig_penalty);

    score
}

fn calculate_protocol_score(ssl_versions: &[String]) -> u32 {
    let mut score = 100u32;

    let has_ssl2 = ssl_versions.contains(&"SSL 2.0".to_string());
    let has_ssl3 = ssl_versions.contains(&"SSL 3.0".to_string());
    let has_tls10 = ssl_versions.contains(&"TLS 1.0".to_string());
    let has_tls11 = ssl_versions.contains(&"TLS 1.1".to_string());
    let has_tls12 = ssl_versions.contains(&"TLS 1.2".to_string());
    let has_tls13 = ssl_versions.contains(&"TLS 1.3".to_string());

    // Severe penalties for deprecated protocols
    if has_ssl2 {
        score = 0; // SSL 2.0 = immediate F grade
    } else if has_ssl3 {
        score = score.saturating_sub(80); // SSL 3.0 is very bad
    }

    // Penalties for weak TLS versions
    if has_tls10 {
        score = score.saturating_sub(20);
    }
    if has_tls11 {
        score = score.saturating_sub(10);
    }

    // Bonus for modern protocols
    if has_tls13 {
        score = std::cmp::min(100, score + 5); // Small bonus for TLS 1.3
    }

    // Must support at least TLS 1.2
    if !has_tls12 && !has_tls13 {
        score = score.saturating_sub(50);
    }

    score
}

fn calculate_key_exchange_score(cipher_suites: &[CipherSuite]) -> u32 {
    let mut score = 100u32;

    // TLS 1.3 套件（None）协议层强制临时密钥交换，必然具备前向保密
    let has_ephemeral = cipher_suites.iter().any(|cs| {
        !matches!(
            key_exchange(&cs.name),
            Some(KeyExchange::Static) | Some(KeyExchange::Anonymous)
        )
    });
    let has_static = cipher_suites
        .iter()
        .any(|cs| key_exchange(&cs.name) == Some(KeyExchange::Static));
    let has_ecdhe = cipher_suites.iter().any(|cs| cs.name.contains("ECDHE"));

    // Forward secrecy is critical
    if !has_ephemeral {
        score = score.saturating_sub(40); // No forward secrecy
    }

    // Static key exchange without PFS is penalized
    if has_static {
        score = score.saturating_sub(20);
    }

    // Bonus for ECDHE (preferred over DHE)
    if has_ecdhe {
        score = std::cmp::min(100, score + 5);
    }

    score
}

fn calculate_cipher_strength_score(cipher_suites: &[CipherSuite]) -> u32 {
    if cipher_suites.is_empty() {
        return 0;
    }

    let weak_count = cipher_suites
        .iter()
        .filter(|cs| cs.strength == "WEAK")
        .count();
    let medium_count = cipher_suites
        .iter()
        .filter(|cs| cs.strength == "MEDIUM")
        .count();
    let high_count = cipher_suites
        .iter()
        .filter(|cs| cs.strength == "HIGH")
        .count();
    let total_count = cipher_suites.len();

    // Calculate percentage-based score
    let weak_penalty = (weak_count as f32 / total_count as f32 * 60.0) as u32;
    let medium_penalty = (medium_count as f32 / total_count as f32 * 20.0) as u32;

    let mut score = 100u32;
    score = score.saturating_sub(weak_penalty);
    score = score.saturating_sub(medium_penalty);

    // Bonus for having high-strength ciphers
    if high_count > 0 {
        let high_bonus = std::cmp::min(10, (high_count as f32 / total_count as f32 * 10.0) as u32);
        score = std::cmp::min(100, score + high_bonus);
    }

    score
}

/// 规范化用户输入的检测目标：接受裸域名、URL（含协议/路径/查询/片段）、
/// 可选端口与末尾点的 FQDN 写法，提取主机名并转小写。无法提取时返回空串。
///
/// 端口一律剥离（检测固定走 443）；IPv6 字面量原样返回，交由校验拒绝。
pub fn normalize_domain_input(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // 剥离 scheme（https:// 等）
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    // 剥离路径 / 查询 / 片段
    let host_part = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    // 剥离 userinfo（user:pass@host）
    let host_part = match host_part.rfind('@') {
        Some(pos) => &host_part[pos + 1..],
        None => host_part,
    };
    // 剥离端口：仅在「单冒号 + 纯数字端口」时处理，IPv6 字面量保持原样
    let host = if host_part.contains(']') || host_part.matches(':').count() > 1 {
        host_part
    } else {
        match host_part.rfind(':') {
            Some(pos) if host_part[pos + 1..].bytes().all(|b| b.is_ascii_digit()) => {
                &host_part[..pos]
            }
            _ => host_part,
        }
    };
    // 去掉 FQDN 末尾点（只去一个：example.com.. 仍应被校验拒绝）
    let host = host.strip_suffix('.').unwrap_or(host);
    host.to_lowercase()
}

/// 域名校验（多段、每段字母数字与中划线、不以 - 开头/结尾、总长 ≤ 253）。
pub fn is_valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[label.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

pub async fn check_ssl_info(domain: String, target_ip: Option<IpAddr>) -> Result<SslInfo, String> {
    let domain = normalize_domain_input(&domain);

    if domain.is_empty() {
        return Err(t("域名不能为空").to_string());
    }

    // 检测目标：指定 IP 仅改变连接目标，SNI / 证书校验仍按域名
    let target = ScanTarget {
        ip: target_ip,
        ..ScanTarget::new(&domain)
    };

    // Resolve IP address（指定 IP 直接采用；否则系统解析首个 IP）
    let server_ip = match target_ip {
        Some(ip) => Some(ip.to_string()),
        None => resolve_domain_ip(&domain).ok().map(|ip| ip.to_string()),
    };

    // 阶段 1（并发）：主 TLS 连接、服务器头与 HSTS、ALPN/SPDY/HTTP3、各协议版本支持、
    // hosts 绑定观测。相互独立，串行执行时高延迟链路会把总耗时放大数倍
    let (main_session, headers, features, version_support, hosts_binding) = tokio::join!(
        check_tls_connection(&target, 443),
        fetch_https_headers(&target),
        probe_http_features(&target, 443),
        probe_protocol_versions(&target, 443),
        probe_hosts_binding(&domain, target_ip),
    );
    let server_info = headers
        .as_ref()
        .and_then(|h| h.server_info.clone())
        .or_else(|| get_server_info(&domain, 443))
        .or_else(|| get_server_info(&domain, 80));

    // rustls 协商失败不等于服务器不可达：只提供 rustls 没有的套件/协议的服务器改走
    // 原始握手，否则弱配置服务器根本扫不了；两条路都失败才把原因带回用户
    let session = match main_session {
        Ok(session) => session,
        Err(rustls_err) => {
            // 两条路都失败时整体再试一轮：丢包等瞬时故障不应直接变成「检测失败」
            let session = match raw_tls_session(&target, 443).await {
                Some(session) => Some(session),
                None => match check_tls_connection(&target, 443).await {
                    Ok(session) => Some(session),
                    Err(_) => raw_tls_session(&target, 443).await,
                },
            };
            session.ok_or(rustls_err)?
        }
    };
    let cert = parse_certificate(&session.cert_der).map_err(|e| tf("证书解析失败: {}", &[&e]))?;

    // Build certificate chain（与 CertificateViewer 共用链级别判定）；
    // 只使用服务器发送的证书，不联网补全
    let certificate_chain = build_certificate_chain(&session.cert_chain_ders).ok();

    // 阶段 2（并发）：各受支持版本的套件枚举（共享并发限额）、Heartbleed、安全重协商
    let supported_versions: Vec<String> = version_support
        .iter()
        .filter(|(_, supported)| *supported)
        .map(|(version, _)| version.to_string())
        .collect();
    let limiter = Arc::new(tokio::sync::Semaphore::new(SCAN_MAX_CONCURRENCY));
    let enumerations =
        futures::future::join_all(supported_versions.iter().map(|version| {
            probe_cipher_suites_for_version(&target, 443, version, limiter.clone())
        }));
    // 同阶段并发在线查询 NVD（Web 服务披露版本的 CVE 匹配）；网络异常时其
    // 内部回退内置快照，不影响检测结果与耗时（阶段 2 本就长于 NVD 查询）
    let (enumerations, heartbleed, renegotiation, service_findings, client_compatibility) = tokio::join!(
        enumerations,
        probe_heartbleed(&target, 443, &supported_versions),
        probe_secure_renegotiation(&target, 443, &supported_versions),
        service_cve_findings_online(server_info.as_deref()),
        probe_client_compatibility(&target, 443, limiter.clone()),
    );
    let scan = assemble_protocol_support(&version_support, enumerations, &features);
    let ProtocolScan {
        protocol_support,
        per_version,
        compression_supported,
    } = scan;

    // 聚合各协议版本真实探测到的套件 + 实际协商到的套件
    let cipher_suites = aggregate_cipher_suites(
        per_version.clone(),
        session.negotiated_suites.first().cloned(),
    );

    // 阶段 3：依赖枚举结果的探测——按服务器确实接受的 DHE 套件读 DH 参数强度
    let dh = probe_dh_params(&target, 443, &per_version).await;
    let server_cipher_order = check_server_cipher_order(&domain, 443).await.ok().flatten();

    let evidence = ScanEvidence {
        supported_versions,
        cipher_suites,
        compression_supported,
        heartbleed,
        renegotiation,
        dh_param_bits: dh.as_ref().map(|params| params.bits),
        dh_suite: dh.map(|params| params.suite),
        hsts: headers.as_ref().and_then(|h| h.hsts.clone()),
    };

    let ca_certs: Vec<SslCertificate> = certificate_chain
        .iter()
        .flat_map(|chain| chain.certificates.iter())
        .filter(|node| node.chain_level > 0)
        .map(|node| node.certificate.clone())
        .collect();
    let mut findings = detect_findings(&cert, &ca_certs, &session.issues, &evidence);
    // Web 服务披露版本的 CVE 匹配（Server / X-Powered-By 头，NVD 在线数据，
    // 失败时回退快照）：基于版本区间的「潜在风险」——发行版可能已回移植修复，
    // grade_cap 留空不参与评分封顶，但进发现列表、计数与修复建议
    findings.extend(service_findings);
    findings.sort_by_key(|f| severity_rank(&f.severity));

    // 统一评分：四类加权分 + 等级封顶，Overview 与 Security 页共用
    let assessment = assess_security(&cert, &evidence, &findings);
    let (vulns, recs) = derive_security_lists(&findings, assessment.score, &evidence);

    let rating = SslLabsRating {
        grade: assessment.grade.clone(),
        score: assessment.score,
        has_warnings: assessment.has_warnings,
        has_errors: assessment.has_errors,
        certificate_score: assessment.certificate_score,
        protocol_score: assessment.protocol_score,
        key_exchange_score: assessment.key_exchange_score,
        cipher_strength_score: assessment.cipher_strength_score,
        applied_caps: assessment.applied_caps.clone(),
        details: assessment.details,
    };

    let handshake_validation_errors = if session.issues.is_empty() {
        None
    } else {
        Some(
            session
                .issues
                .iter()
                .map(|issue| issue.message.clone())
                .collect(),
        )
    };

    Ok(SslInfo {
        domain,
        server_ip,
        server_info,
        certificate: Some(cert),
        certificate_chain,
        ssl_versions: Some(evidence.supported_versions.clone()),
        cipher_suites: Some(evidence.cipher_suites.clone()),
        protocol_support: Some(protocol_support),
        server_cipher_order,
        security_score: Some(assessment.score),
        ssl_labs_rating: Some(rating),
        vulnerabilities: Some(vulns),
        recommendations: Some(recs),
        cve_vulnerabilities: Some(findings),
        http2_support: features.http2_support,
        spdy_support: features.spdy_support,
        http3_support: features.http3_support,
        alpn_protocols: features.alpn_protocols.clone(),
        handshake_validation_errors,
        hsts: evidence.hsts.clone(),
        ocsp_stapling: session.ocsp_stapled,
        security_checks: Some(build_security_checks(&evidence)),
        hosts_binding: Some(hosts_binding),
        client_compatibility: Some(client_compatibility),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ===== 套件强度分类 =====

    #[test]
    fn test_cipher_strength_classification() {
        // AES_128_GCM 曾因包含 "aes128" 被误判为 MEDIUM，回归验证
        assert_eq!(
            classify_cipher_suite_strength("TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"),
            "HIGH"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_AES_128_GCM_SHA256"),
            "HIGH"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_AES_256_GCM_SHA384"),
            "HIGH"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_CHACHA20_POLY1305_SHA256"),
            "HIGH"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_AES_128_CCM_SHA256"),
            "HIGH"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_AES_128_CBC_SHA"),
            "MEDIUM"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_3DES_EDE_CBC_SHA"),
            "MEDIUM"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_RC4_128_SHA"),
            "WEAK"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_DES_CBC_SHA"),
            "WEAK"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_EXPORT_WITH_RC4_40_MD5"),
            "WEAK"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_NULL_SHA"),
            "WEAK"
        );
        assert_eq!(
            classify_cipher_suite_strength("TLS_RSA_WITH_IDEA_CBC_SHA"),
            "WEAK"
        );
        // 套件是 AEAD，只要密钥交换匿名，整体就是弱套件
        assert_eq!(
            classify_cipher_suite_strength("TLS_DH_anon_WITH_AES_128_GCM_SHA256"),
            "WEAK"
        );
    }

    #[test]
    fn test_suite_predicates_and_key_exchange() {
        assert_eq!(
            key_exchange("TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"),
            Some(KeyExchange::Ephemeral)
        );
        assert_eq!(
            key_exchange("TLS_DHE_RSA_WITH_AES_128_CBC_SHA"),
            Some(KeyExchange::Ephemeral)
        );
        assert_eq!(
            key_exchange("TLS_RSA_WITH_AES_128_GCM_SHA256"),
            Some(KeyExchange::Static)
        );
        assert_eq!(
            key_exchange("TLS_ECDH_ECDSA_WITH_AES_128_CBC_SHA"),
            Some(KeyExchange::Static)
        );
        assert_eq!(
            key_exchange("TLS_DH_RSA_WITH_AES_256_CBC_SHA"),
            Some(KeyExchange::Static)
        );
        assert_eq!(
            key_exchange("TLS_DH_anon_WITH_AES_128_GCM_SHA256"),
            Some(KeyExchange::Anonymous)
        );
        assert_eq!(
            key_exchange("TLS_ECDH_anon_WITH_AES_128_CBC_SHA"),
            Some(KeyExchange::Anonymous)
        );
        // TLS 1.3 套件名没有密钥交换段
        assert_eq!(key_exchange("TLS_AES_128_GCM_SHA256"), None);

        assert!(is_null_or_anonymous_suite(
            "TLS_DH_anon_WITH_AES_128_GCM_SHA256"
        ));
        assert!(is_null_or_anonymous_suite("TLS_ECDHE_RSA_WITH_NULL_SHA"));
        assert!(!is_null_or_anonymous_suite(
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA"
        ));

        assert!(is_single_des_suite("TLS_RSA_WITH_DES_CBC_SHA"));
        assert!(is_single_des_suite("TLS_RSA_EXPORT_WITH_DES40_CBC_SHA"));
        assert!(!is_single_des_suite("TLS_RSA_WITH_3DES_EDE_CBC_SHA"));

        assert!(is_block64_suite("TLS_RSA_WITH_3DES_EDE_CBC_SHA"));
        assert!(is_block64_suite("TLS_RSA_WITH_IDEA_CBC_SHA"));
        assert!(!is_block64_suite("TLS_RSA_WITH_DES_CBC_SHA"));

        assert!(is_aead_suite("TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"));
        assert!(is_aead_suite("TLS_AES_128_CCM_SHA256"));
        assert!(!is_aead_suite("TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256"));
        assert!(is_cbc_suite("TLS_DHE_RSA_WITH_AES_128_CBC_SHA256"));
    }

    fn candidate_name(code: u16) -> Option<&'static str> {
        CANDIDATE_SUITES
            .iter()
            .find(|(c, _, _)| *c == code)
            .map(|(_, name, _)| *name)
    }

    #[test]
    fn test_candidate_suites_are_unique_and_versioned() {
        let mut codes: Vec<u16> = CANDIDATE_SUITES.iter().map(|(code, _, _)| *code).collect();
        let total = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), total, "候选表存在重复的套件代码");

        let mut names: Vec<&str> = CANDIDATE_SUITES.iter().map(|(_, name, _)| *name).collect();
        let name_total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), name_total, "候选表存在重复的套件名");

        for (code, name, versions) in CANDIDATE_SUITES {
            assert!(!versions.is_empty(), "{name} 未声明适用版本");
            for version in versions.iter() {
                assert!(
                    PROBED_VERSIONS.contains(version),
                    "{name} 声明了未知版本 {version}"
                );
            }
            if versions.contains(&"TLS 1.3") {
                assert_eq!(versions.len(), 1, "{name}: TLS 1.3 套件不应跨版本");
                assert!(is_aead_suite(name), "{name}: TLS 1.3 套件必须是 AEAD");
                assert!(!candidate_codes("TLS 1.2").contains(code));
            }
        }
    }

    #[test]
    fn test_candidate_table_iana_landmarks() {
        // 曾被标错的三个编号：0x006D 实为匿名套件，却曾被当作高强度 GCM
        assert_eq!(
            candidate_name(0x0067),
            Some("TLS_DHE_RSA_WITH_AES_128_CBC_SHA256")
        );
        assert_eq!(
            candidate_name(0x006D),
            Some("TLS_DH_anon_WITH_AES_256_CBC_SHA256")
        );
        assert!(
            CANDIDATE_SUITES
                .iter()
                .all(|(_, name, _)| !name.contains("_DSS_")),
            "DSS 套件需要 DSA 证书，不在候选表内"
        );
        // 真正的 DHE GCM 套件与 Logjam 对应的 DHE 出口级套件必须在表里
        assert_eq!(
            candidate_name(0x009E),
            Some("TLS_DHE_RSA_WITH_AES_128_GCM_SHA256")
        );
        assert_eq!(
            candidate_name(0x009F),
            Some("TLS_DHE_RSA_WITH_AES_256_GCM_SHA384")
        );
        assert_eq!(
            candidate_name(0x0014),
            Some("TLS_DHE_RSA_EXPORT_WITH_DES40_CBC_SHA")
        );
        assert_eq!(
            candidate_name(0xC019),
            Some("TLS_ECDH_anon_WITH_AES_256_CBC_SHA")
        );
        // 修正编号后分类各归其位：匿名 → WEAK，CBC-SHA256 → MEDIUM
        assert_eq!(
            classify_cipher_suite_strength(candidate_name(0x006D).unwrap()),
            "WEAK"
        );
        assert_eq!(
            classify_cipher_suite_strength(candidate_name(0x0067).unwrap()),
            "MEDIUM"
        );
    }

    #[test]
    fn test_candidate_table_weak_classes_are_classified_weak() {
        for (_, name, _) in CANDIDATE_SUITES {
            let weak = is_export_suite(name)
                || is_rc4_suite(name)
                || is_null_or_anonymous_suite(name)
                || is_single_des_suite(name);
            if weak {
                assert_eq!(classify_cipher_suite_strength(name), "WEAK", "{name}");
            }
        }
        // 每个遗留版本都必须有可探测的弱套件：表里没有的弱套件永远不会被发现
        for version in ["SSL 3.0", "TLS 1.0", "TLS 1.1", "TLS 1.2"] {
            let names: Vec<&str> = CANDIDATE_SUITES
                .iter()
                .filter(|(_, _, vs)| vs.contains(&version))
                .map(|(_, name, _)| *name)
                .collect();
            assert!(
                names.iter().any(|n| n.contains("EXPORT")),
                "{version} 缺少 EXPORT 探测"
            );
            assert!(
                names.iter().any(|n| n.contains("RC4")),
                "{version} 缺少 RC4 探测"
            );
            assert!(
                names.iter().any(|n| n.contains("3DES")),
                "{version} 缺少 3DES 探测"
            );
            assert!(
                names.iter().any(|n| is_null_or_anonymous_suite(n)),
                "{version} 缺少 NULL/匿名探测"
            );
        }
        for version in ["TLS 1.0", "TLS 1.1", "TLS 1.2"] {
            let names: Vec<&str> = CANDIDATE_SUITES
                .iter()
                .filter(|(_, _, vs)| vs.contains(&version))
                .map(|(_, name, _)| *name)
                .collect();
            assert!(
                names.iter().any(|n| is_dhe_suite(n)),
                "{version} 缺少 DHE 探测"
            );
            // 匿名套件（名称含小写 anon）是 CRITICAL 级弱套件，重建候选表时最容易被漏掉
            assert!(
                names
                    .iter()
                    .any(|n| key_exchange(n) == Some(KeyExchange::Anonymous)),
                "{version} 缺少匿名密钥交换套件探测"
            );
        }
    }

    #[test]
    fn test_candidate_codes_filtered_by_version() {
        let tls12 = candidate_codes("TLS 1.2");
        // 保持表内的强弱顺序：最强套件排第一
        assert_eq!(tls12.first(), Some(&0xC02F));
        assert!(tls12.contains(&0x009E) && !tls12.contains(&0x1301));
        assert_eq!(
            candidate_codes("TLS 1.3"),
            vec![0x1301, 0x1302, 0x1303, 0x1304, 0x1305]
        );
        // SSL 3.0 没有 EC 套件（EC 套件依赖扩展声明曲线）
        assert!(candidate_codes("SSL 3.0")
            .iter()
            .all(|code| !(0xC000..=0xC0FF).contains(code)));
    }

    // ===== 等级映射与封顶 =====

    #[test]
    fn test_grade_from_score_boundaries() {
        assert_eq!(grade_from_score(100), "A+");
        assert_eq!(grade_from_score(95), "A+");
        assert_eq!(grade_from_score(94), "A");
        assert_eq!(grade_from_score(90), "A");
        assert_eq!(grade_from_score(89), "A-");
        assert_eq!(grade_from_score(80), "A-");
        assert_eq!(grade_from_score(79), "B");
        assert_eq!(grade_from_score(70), "B");
        assert_eq!(grade_from_score(69), "C");
        assert_eq!(grade_from_score(60), "C");
        assert_eq!(grade_from_score(59), "D");
        assert_eq!(grade_from_score(50), "D");
        assert_eq!(grade_from_score(49), "F");
        assert_eq!(grade_from_score(0), "F");
    }

    #[test]
    fn test_cap_score_ceiling() {
        assert_eq!(cap_score_ceiling("F"), 30);
        assert_eq!(cap_score_ceiling("C"), 69);
        assert_eq!(cap_score_ceiling("B"), 79);
        assert_eq!(cap_score_ceiling("A-"), 89);
        assert_eq!(cap_score_ceiling(""), 100);
    }

    /// 距今天指定天数的 RFC3339 时间串（与证书解析一致，使用 +08:00 时区）。
    /// 相对时间避免写死日期的测试在若干天/月后自然失效
    fn days_from_now(days: i64) -> String {
        (chrono::Utc::now() + chrono::Duration::days(days))
            .with_timezone(&Shanghai)
            .to_rfc3339()
    }

    fn sample_cert() -> SslCertificate {
        SslCertificate {
            subject: "CN=example.test".to_string(),
            issuer: "CN=Test CA".to_string(),
            valid_from: days_from_now(-30),
            valid_to: days_from_now(365),
            fingerprint: "aa".to_string(),
            serial_number: "01".to_string(),
            signature_algorithm: "SHA256withRSA".to_string(),
            public_key_algorithm: "RSA".to_string(),
            key_size: Some(2048),
            san_domains: None,
        }
    }

    fn suite(name: &str, versions: &[&str], strength: &str) -> CipherSuite {
        CipherSuite {
            name: name.to_string(),
            versions: versions.iter().map(|s| s.to_string()).collect(),
            strength: strength.to_string(),
            server_order: false,
        }
    }

    fn vuln(id: &str, severity: &str, cap: &str) -> SecurityVulnerability {
        SecurityVulnerability {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            severity: severity.to_string(),
            category: "protocol".to_string(),
            evidence: "test evidence".to_string(),
            cve_ids: vec![],
            affected_components: vec![],
            remediation: String::new(),
            references: vec![],
            grade_cap: cap.to_string(),
        }
    }

    /// 现代配置的套件组合：TLS 1.2 ECDHE-GCM + TLS 1.3
    fn modern_suites() -> Vec<CipherSuite> {
        vec![
            suite(
                "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
                &["TLS 1.2"],
                "HIGH",
            ),
            suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH"),
        ]
    }

    fn hsts(present: bool, max_age: Option<u64>) -> HstsInfo {
        HstsInfo {
            present,
            max_age,
            include_sub_domains: false,
            preload: false,
        }
    }

    /// 健康基线的证据：各专项探测都已通过，测试只翻转需要验证的那一项
    fn evidence(versions: &[&str], suites: Vec<CipherSuite>) -> ScanEvidence {
        ScanEvidence {
            supported_versions: versions.iter().map(|v| v.to_string()).collect(),
            cipher_suites: suites,
            compression_supported: false,
            heartbleed: HeartbleedStatus::NotVulnerable,
            renegotiation: RenegotiationStatus::Secure,
            dh_param_bits: None,
            dh_suite: None,
            hsts: Some(hsts(true, Some(31536000))),
        }
    }

    fn finding_ids(findings: &[SecurityVulnerability]) -> Vec<&str> {
        findings.iter().map(|f| f.id.as_str()).collect()
    }

    /// 按 id 取出发现项（返回克隆，便于直接消费一次性的探测结果）
    fn finding_by_id<F: AsRef<[SecurityVulnerability]>>(
        findings: F,
        id: &str,
    ) -> SecurityVulnerability {
        let findings = findings.as_ref();
        findings
            .iter()
            .find(|f| f.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("缺少发现项 {id}，实际: {:?}", finding_ids(findings)))
    }

    #[test]
    fn test_assess_security_caps_applied_once() {
        // 加权分接近满分，但 TLS 1.0（封顶 B）与 3DES（封顶 C）并存 → 取更低封顶 69 → C
        let cert = sample_cert();
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let findings = vec![
            vuln("TLS-1.0", "MEDIUM", "B"),
            vuln("3DES-CIPHER", "MEDIUM", "C"),
        ];
        let assessment = assess_security(&cert, &ev, &findings);
        assert_eq!(assessment.score, 69);
        assert_eq!(assessment.grade, "C");
        assert_eq!(assessment.applied_caps.len(), 2);
        // 封顶按严重程度排序，C 在 B 前
        assert_eq!(assessment.applied_caps[0].cap, "C");
    }

    #[test]
    fn test_assess_security_no_findings_keeps_weighted() {
        let cert = sample_cert();
        let ev = evidence(
            &["TLS 1.3"],
            vec![suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH")],
        );
        let assessment = assess_security(&cert, &ev, &[]);
        assert_eq!(assessment.score, assessment.weighted_hint());
        assert!(assessment.applied_caps.is_empty());
        assert_eq!(assessment.details, t("未发现封顶级安全问题").to_string());
    }

    impl SecurityAssessment {
        // 测试辅助：从四类分重算加权分，验证封顶前的期望值
        fn weighted_hint(&self) -> u32 {
            ((self.certificate_score as f32 * 0.30)
                + (self.protocol_score as f32 * 0.30)
                + (self.key_exchange_score as f32 * 0.30)
                + (self.cipher_strength_score as f32 * 0.10)) as u32
        }
    }

    #[test]
    fn test_assess_security_a_plus_requires_hsts() {
        let cert = sample_cert();
        let ev = |hsts: Option<HstsInfo>| {
            let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
            ev.hsts = hsts;
            ev
        };

        // HSTS 有效且 max-age ≥ 6 个月 → A+；分数不受 HSTS 影响
        let assessment = assess_security(&cert, &ev(Some(hsts(true, Some(15552000)))), &[]);
        assert_eq!(assessment.grade, "A+");
        assert_eq!(assessment.score, assessment.weighted_hint());

        // 未取到 HSTS、未启用、max-age 不足：都只给 A，不扣分
        for hsts_case in [
            None,
            Some(hsts(false, None)),
            Some(hsts(true, Some(15551999))),
        ] {
            let assessment = assess_security(&cert, &ev(hsts_case.clone()), &[]);
            assert_eq!(assessment.grade, "A", "{hsts_case:?}");
            assert_eq!(assessment.score, assessment.weighted_hint());
            assert!(assessment.applied_caps.is_empty());
            // 评分说明必须解释 A+ 被扣留的原因（"A+" 在中英文案里都出现）
            assert!(assessment.details.contains("A+"), "{}", assessment.details);
        }
        // 分数本来就不到 A+ 时，不产生扣留说明
        let low = assess_security(&cert, &ev(None), &[vuln("TLS-1.0", "MEDIUM", "B")]);
        assert_eq!(low.grade, "B");

        // 明确未启用 / 配置无效：由发现项把分数封到 A-
        for (hsts_case, expected_id) in [
            (hsts(false, None), "HSTS-MISSING"),
            (hsts(true, None), "HSTS-INVALID"),
        ] {
            let findings = detect_cve_vulnerabilities(&cert, &ev(Some(hsts_case.clone())));
            assert_eq!(finding_ids(&findings), [expected_id]);
            let assessment = assess_security(&cert, &ev(Some(hsts_case)), &findings);
            assert_eq!(assessment.grade, "A-");
            assert_eq!(assessment.score, cap_score_ceiling("A-"));
        }
    }

    #[test]
    fn test_certificate_score_penalizes_invalid_and_weak_material() {
        let mut cert = sample_cert();
        assert_eq!(calculate_certificate_score(&cert), 95); // 2048 位 RSA 的小幅扣分

        // 尚未生效与过期同样致命
        cert.valid_from = days_from_now(10);
        assert_eq!(calculate_certificate_score(&cert), 0);
        cert.valid_from = days_from_now(-30);
        cert.valid_to = days_from_now(3);
        assert_eq!(calculate_certificate_score(&cert), 45);
        cert.valid_to = days_from_now(365);

        cert.key_size = Some(512);
        assert_eq!(calculate_certificate_score(&cert), 20);
        cert.key_size = Some(3072);
        assert_eq!(calculate_certificate_score(&cert), 100);

        // 现代签名算法不应因"未知"被扣分
        for algorithm in ["Ed25519", "RSASSA-PSS", "SHA384withECDSA"] {
            cert.signature_algorithm = algorithm.to_string();
            assert_eq!(calculate_certificate_score(&cert), 100, "{algorithm}");
        }
        cert.signature_algorithm = "MD5withRSA".to_string();
        assert_eq!(calculate_certificate_score(&cert), 50);
    }

    #[test]
    fn test_key_exchange_score_treats_static_dh_ecdh_like_rsa() {
        let ephemeral = suite(
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            &["TLS 1.2"],
            "HIGH",
        );
        assert_eq!(
            calculate_key_exchange_score(std::slice::from_ref(&ephemeral)),
            100
        );

        // 静态 DH / ECDH 与静态 RSA 一样没有前向保密
        for name in [
            "TLS_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDH_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_DH_RSA_WITH_AES_256_CBC_SHA",
        ] {
            let suites = vec![ephemeral.clone(), suite(name, &["TLS 1.2"], "HIGH")];
            assert_eq!(calculate_key_exchange_score(&suites), 85, "{name}");
        }

        // TLS 1.3 套件恒为临时密钥交换
        let tls13 = vec![suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH")];
        assert_eq!(calculate_key_exchange_score(&tls13), 100);
    }

    // ===== ServerHello 解析 =====

    /// 构造一个不带扩展的合成 ServerHello 记录
    fn synth_server_hello(
        version: [u8; 2],
        random: [u8; 32],
        cipher: u16,
        compression: u8,
    ) -> Vec<u8> {
        synth_server_hello_ext(version, random, cipher, compression, &[])
    }

    /// 构造带指定扩展块（不含总长度字段）的合成 ServerHello 记录
    fn synth_server_hello_ext(
        version: [u8; 2],
        random: [u8; 32],
        cipher: u16,
        compression: u8,
        extensions: &[u8],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&version);
        body.extend_from_slice(&random);
        body.push(0x00); // session_id 长度 0
        body.extend_from_slice(&cipher.to_be_bytes());
        body.push(compression);
        if !extensions.is_empty() {
            body.extend_from_slice(&(extensions.len() as u16).to_be_bytes());
            body.extend_from_slice(extensions);
        }
        record(REC_HANDSHAKE, &handshake_message(HS_SERVER_HELLO, &body))
    }

    /// 记录层封装（记录版本统一写 3.3）
    fn record(content_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut rec = vec![content_type, 0x03, 0x03];
        rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        rec.extend_from_slice(payload);
        rec
    }

    /// 握手消息：1 字节类型 + 3 字节长度 + 消息体
    fn handshake_message(msg_type: u8, body: &[u8]) -> Vec<u8> {
        let mut msg = vec![msg_type];
        msg.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        msg.extend_from_slice(body);
        msg
    }

    /// 不带扩展的 ServerHello 消息体
    fn server_hello_body(version: [u8; 2], cipher: u16) -> Vec<u8> {
        let mut body = version.to_vec();
        body.extend_from_slice(&[0u8; 32]);
        body.push(0x00); // session_id 长度 0
        body.extend_from_slice(&cipher.to_be_bytes());
        body.push(0x00); // compression
        body
    }

    #[test]
    fn test_parse_server_hello_tls12() {
        let record = synth_server_hello([3, 3], [0u8; 32], 0xC02F, 0);
        let info = parse_server_hello(&record).expect("应解析成功");
        assert_eq!(info.legacy_version, Some((3, 3)));
        assert_eq!(info.cipher_suite, Some(0xC02F));
        assert_eq!(info.compression_method, Some(0));
        assert!(!info.signals_secure_renegotiation());
    }

    #[test]
    fn test_parse_server_hello_rejects_alert_record() {
        // alert 记录（0x15）与握手类型非 ServerHello 的记录应被拒绝
        let alert = vec![0x15u8, 0x03, 0x01, 0x00, 0x02, 0x00, 0x2E];
        assert!(parse_server_hello(&alert).is_none());
        let mut not_sh = synth_server_hello([3, 3], [0u8; 32], 0x002F, 0);
        not_sh[5] = 0x0B; // Certificate 类型
        assert!(parse_server_hello(&not_sh).is_none());
    }

    #[test]
    fn test_parse_server_hello_renegotiation_info() {
        // RFC 5746：扩展体为单个 0（空 renegotiated_connection 向量的长度字节）
        let record =
            synth_server_hello_ext([3, 3], [0; 32], 0xC02F, 0, &[0xff, 0x01, 0x00, 0x01, 0x00]);
        assert!(parse_server_hello(&record)
            .unwrap()
            .signals_secure_renegotiation());

        // 未携带扩展 = 未实现安全重协商
        let record = synth_server_hello([3, 3], [0; 32], 0xC02F, 0);
        let info = parse_server_hello(&record).unwrap();
        assert!(info.renegotiation_info.is_none());
        assert!(!info.signals_secure_renegotiation());

        // 非空向量不是初次握手的安全重协商信号
        let record = synth_server_hello_ext(
            [3, 3],
            [0; 32],
            0xC02F,
            0,
            &[0xff, 0x01, 0x00, 0x02, 0x01, 0x41],
        );
        assert!(!parse_server_hello(&record)
            .unwrap()
            .signals_secure_renegotiation());

        // 与其他扩展共存时仍能识别（renegotiation_info 排在无关扩展之后）
        let mut extensions = Vec::new();
        push_extension(&mut extensions, 0x000b, &[0x01, 0x00]);
        push_extension(&mut extensions, 0xff01, &[0x00]);
        let record = synth_server_hello_ext([3, 3], [0; 32], 0xC02F, 0, &extensions);
        let info = parse_server_hello(&record).unwrap();
        assert_eq!(info.cipher_suite, Some(0xC02F));
        assert!(info.signals_secure_renegotiation());
    }

    #[test]
    fn test_parse_server_hello_ignores_trailing_handshake_data() {
        // 同一记录里 ServerHello 之后尾随 Certificate 消息
        let mut record = synth_server_hello([3, 3], [0; 32], 0xC02F, 0);
        record.extend_from_slice(&handshake_message(0x0B, &[0x30, 0x00]));
        record.extend_from_slice(&handshake_message(HS_SERVER_HELLO_DONE, &[]));
        let info = parse_server_hello(&record).unwrap();
        assert_eq!(info.cipher_suite, Some(0xC02F));
        assert_eq!(info.compression_method, Some(0));
        assert!(!info.signals_secure_renegotiation());

        // 截断的记录不得 panic，按无法解析处理
        let mut truncated = synth_server_hello([3, 3], [0; 32], 0xC02F, 0);
        truncated.truncate(20);
        assert!(parse_server_hello(&truncated).is_none());
    }

    #[test]
    fn test_tls13_candidate_suites_match_rustls_provider() {
        let candidates = tls13_candidate_suites();
        // ring provider 实现的三个 TLS 1.3 套件；AES-CCM 不在其中，不会被列为可探测
        assert_eq!(
            candidates
                .iter()
                .map(|(code, _, _)| *code)
                .collect::<Vec<_>>(),
            vec![0x1301, 0x1302, 0x1303]
        );
        for (code, name, suite) in &candidates {
            assert_eq!(u16::from(suite.suite()), *code, "{name}");
            assert_eq!(suite.version().version, rustls::ProtocolVersion::TLSv1_3);
        }
    }

    // ===== 握手消息重组 =====

    /// 构造 DHE ServerKeyExchange：p / g / Ys 三个变长向量。
    /// p 带前导 0x00（DER 正整数编码），其后全 0xFF → 有效位长恰为 bits
    fn dh_ske_body(bits: u32) -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend(std::iter::repeat_n(0xFF, bits as usize / 8));
        let mut body = Vec::new();
        body.extend_from_slice(&(p.len() as u16).to_be_bytes());
        body.extend_from_slice(&p);
        body.extend_from_slice(&1u16.to_be_bytes());
        body.push(0x02); // g
        body.extend_from_slice(&1u16.to_be_bytes());
        body.push(0x42); // Ys
        body
    }

    async fn read_record(stream: &mut tokio::io::DuplexStream) -> Vec<u8> {
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).await.unwrap();
        let mut rec = header.to_vec();
        let len = u16::from_be_bytes([header[3], header[4]]) as usize;
        rec.resize(5 + len, 0);
        stream.read_exact(&mut rec[5..]).await.unwrap();
        rec
    }

    #[test]
    fn test_drain_handshake_messages_reassembles_fragments() {
        let server_hello = handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F));
        let ske_body = dh_ske_body(1024);
        let mut stream = Vec::new();
        for message in [
            server_hello,
            handshake_message(0x0B, &[0xAA; 300]), // Certificate
            handshake_message(HS_SERVER_KEY_EXCHANGE, &ske_body),
            handshake_message(HS_SERVER_HELLO_DONE, &[]),
        ] {
            stream.extend_from_slice(&message);
        }

        let mut hs = ServerHandshake::default();
        let mut buf = Vec::new();
        let mut reached_done = false;
        // 每次喂 7 字节：消息被任意切分、多条消息挤在同一缓冲
        for chunk in stream.chunks(7) {
            buf.extend_from_slice(chunk);
            reached_done = drain_handshake_messages(&mut buf, &mut hs);
        }
        assert!(reached_done);
        assert!(hs.hello_done);
        assert_eq!(
            hs.server_hello.as_ref().and_then(|h| h.cipher_suite),
            Some(0xC02F)
        );
        assert_eq!(hs.server_key_exchange.as_deref(), Some(ske_body.as_slice()));
        assert_eq!(hs.certificate.as_deref(), Some([0xAA; 300].as_slice()));
    }

    #[tokio::test]
    async fn test_read_server_handshake_reassembles_records() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        let mut messages = handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0x009E));
        messages.extend_from_slice(&handshake_message(0x0B, &[0xBB; 500]));
        messages.extend_from_slice(&handshake_message(
            HS_SERVER_KEY_EXCHANGE,
            &dh_ske_body(2048),
        ));
        messages.extend_from_slice(&handshake_message(HS_SERVER_HELLO_DONE, &[]));
        tokio::spawn(async move {
            // 任意切分成多条记录（含一条与握手无关的 CCS 记录），模拟跨记录分片
            for (i, chunk) in messages.chunks(97).enumerate() {
                if i == 1 {
                    server.write_all(&record(0x14, &[0x01])).await.unwrap();
                }
                server
                    .write_all(&record(REC_HANDSHAKE, chunk))
                    .await
                    .unwrap();
            }
            std::future::pending::<()>().await;
        });

        let hs = read_server_handshake(&mut client, Duration::from_secs(5)).await;
        assert!(hs.hello_done);
        assert_eq!(
            hs.server_hello.as_ref().and_then(|h| h.cipher_suite),
            Some(0x009E)
        );
        assert_eq!(
            parse_dh_param_bits(hs.server_key_exchange.as_deref().unwrap()),
            Some(2048)
        );
    }

    #[tokio::test]
    async fn test_read_server_handshake_stops_on_alert() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            // handshake_failure
            server
                .write_all(&record(REC_ALERT, &[0x02, 0x28]))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        let hs = read_server_handshake(&mut client, Duration::from_secs(5)).await;
        assert!(!hs.hello_done);
        assert!(hs.server_hello.is_some());
        assert!(hs.server_key_exchange.is_none());
    }

    // ===== rustls 协商失败时的原始握手回退 =====

    /// 构造 TLS ≤1.2 的 Certificate 握手消息：列表总长 + 若干「长度 + DER」
    fn certificate_message(ders: &[Vec<u8>]) -> Vec<u8> {
        let mut list = Vec::new();
        for der in ders {
            list.extend_from_slice(&(der.len() as u32).to_be_bytes()[1..]);
            list.extend_from_slice(der);
        }
        let mut body = (list.len() as u32).to_be_bytes()[1..].to_vec();
        body.extend_from_slice(&list);
        handshake_message(HS_CERTIFICATE, &body)
    }

    #[test]
    fn test_parse_certificate_message() {
        let ders = vec![b"leaf-der".to_vec(), b"intermediate-der".to_vec()];
        let message = certificate_message(&ders);
        assert_eq!(parse_certificate_message(&message[4..]), Some(ders));
        assert_eq!(parse_certificate_message(&[]), None);
        assert_eq!(parse_certificate_message(&[0, 0, 0]), None); // 空列表
                                                                 // 截断的长度字段 / 零长度证书 → None，不 panic
        assert_eq!(parse_certificate_message(&[0, 0, 4, 0, 0]), None);
        assert_eq!(parse_certificate_message(&[0, 0, 3, 0, 0, 0]), None);
    }

    #[tokio::test]
    async fn test_raw_certificate_exchange_reads_chain() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        let chain = vec![b"leaf-der".to_vec(), b"intermediate-der".to_vec()];
        let scripted_chain = chain.clone();
        tokio::spawn(async move {
            let hello = read_record(&mut server).await;
            assert_eq!(&hello[9..11], &[0x03, 0x03]); // client_version TLS 1.2
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0x0005));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            // Certificate 消息被切分在两条记录里
            let cert_message = certificate_message(&scripted_chain);
            server
                .write_all(&record(REC_HANDSHAKE, &cert_message[..6]))
                .await
                .unwrap();
            server
                .write_all(&record(REC_HANDSHAKE, &cert_message[6..]))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                ))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        let (got, code) = raw_certificate_exchange("example.com", PROBE_TLS12, &mut client)
            .await
            .unwrap();
        assert_eq!(code, 0x0005);
        assert_eq!(got, chain);
    }

    #[tokio::test]
    async fn test_raw_certificate_exchange_rejects_mismatched_response() {
        // TLS 1.1 请求、服务器却回应 TLS 1.2：版本不符不算
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = read_record(&mut server).await;
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0x0005));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &certificate_message(&[b"leaf".to_vec()]),
                ))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                ))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        assert!(
            raw_certificate_exchange("example.com", PROBE_TLS11, &mut client)
                .await
                .is_none()
        );

        // 服务器选了候选表之外的套件 / 没发 Certificate → None
        for (cipher, with_certificate) in [(0xFFFE, true), (0x0005, false)] {
            let (mut client, mut server) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let _ = read_record(&mut server).await;
                let server_hello =
                    handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], cipher));
                server
                    .write_all(&record(REC_HANDSHAKE, &server_hello))
                    .await
                    .unwrap();
                if with_certificate {
                    server
                        .write_all(&record(
                            REC_HANDSHAKE,
                            &certificate_message(&[b"leaf".to_vec()]),
                        ))
                        .await
                        .unwrap();
                }
                server
                    .write_all(&record(
                        REC_HANDSHAKE,
                        &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                    ))
                    .await
                    .unwrap();
                std::future::pending::<()>().await;
            });
            assert!(
                raw_certificate_exchange("example.com", PROBE_TLS12, &mut client)
                    .await
                    .is_none(),
                "cipher={cipher:#06x}"
            );
        }
    }

    #[test]
    fn test_session_from_raw_chain_runs_offline_validation() {
        let chain = vec![pem_to_der(LEAF_PEM), pem_to_der(INTER_PEM)];
        let session = session_from_raw_chain("example.test", &chain, 0x0005, "TLS 1.2").unwrap();
        assert_eq!(session.cert_der, chain[0]);
        assert_eq!(session.cert_chain_ders, chain);
        assert_eq!(
            session.negotiated_suites[0].name,
            "TLS_RSA_WITH_RC4_128_SHA"
        );
        assert_eq!(session.negotiated_suites[0].strength, "WEAK");
        assert_eq!(session.negotiated_suites[0].versions, vec!["TLS 1.2"]);
        // 原始握手观测不到 OCSP 装订
        assert_eq!(session.ocsp_stapled, None);
        // 自建 CA 的链离线验证同样报告问题，不会因为走回退路径就"通过"
        assert!(
            session.issues.iter().any(|i| matches!(
                i.kind,
                VerifyIssueKind::UntrustedIssuer | VerifyIssueKind::Expired
            )),
            "实际: {:?}",
            session.issues
        );

        // 候选表之外的套件代码保留数值表示
        let session = session_from_raw_chain("example.test", &chain, 0xABCD, "TLS 1.0").unwrap();
        assert_eq!(session.negotiated_suites[0].name, "UNKNOWN_0xABCD");

        // 空链 → None
        assert!(session_from_raw_chain("example.test", &[], 0x0005, "TLS 1.2").is_none());
    }

    // ===== 探测重试策略 =====

    /// 按脚本逐次给出结论的探测：记录调用次数
    fn scripted(
        outcomes: Vec<ProbeOutcome<u8>>,
    ) -> (
        impl FnMut(usize) -> std::future::Ready<ProbeOutcome<u8>>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_in = calls.clone();
        let mut outcomes = outcomes.into_iter();
        let probe = move |_index: usize| {
            calls_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(outcomes.next().unwrap_or(ProbeOutcome::Rejected))
        };
        (probe, calls)
    }

    #[tokio::test]
    async fn test_probe_until_concluded_retries_only_inconclusive() {
        use ProbeOutcome::{Completed, Rejected, Silent, Unreachable};
        let count = |calls: &std::sync::atomic::AtomicUsize| {
            calls.load(std::sync::atomic::Ordering::SeqCst)
        };

        // 连不上：丢包的典型表现，持续重试直到拿到结论
        let (probe, calls) = scripted(vec![Unreachable, Unreachable, Completed(7)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, Some(7));
        assert_eq!(count(&calls), PROBE_ATTEMPTS);

        // 「明确拒绝」是结论：不重试
        let (probe, calls) = scripted(vec![Unreachable, Rejected, Completed(9)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, None);
        assert_eq!(count(&calls), 2);

        // 连不上的重试耗尽：视为未通过，且不多于 PROBE_ATTEMPTS 次
        let (probe, calls) = scripted(vec![Unreachable, Unreachable, Unreachable, Completed(1)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, None);
        assert_eq!(count(&calls), PROBE_ATTEMPTS);

        // 服务器静默：只重试一次以排除丢包，再静默即视为不支持
        let (probe, calls) = scripted(vec![Silent, Silent, Completed(1)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, None);
        assert_eq!(count(&calls), SILENT_ATTEMPTS);
        // 静默后一次成功 = 上次是丢包
        let (probe, calls) = scripted(vec![Silent, Completed(5)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, Some(5));
        assert_eq!(count(&calls), 2);
        // 连不上与静默交替：按各自预算计
        let (probe, calls) = scripted(vec![Unreachable, Silent, Unreachable, Silent, Completed(2)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, None);
        assert_eq!(count(&calls), 4);

        // 一次成功：只调用一次
        let (probe, calls) = scripted(vec![Completed(3)]);
        assert_eq!(probe_until_concluded(probe, Duration::ZERO).await, Some(3));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// 起一个回环地址上的假服务器，对每个连接执行 `respond`（写入的字节）后按 `close` 处理
    async fn fake_server(
        respond: Vec<u8>,
        close: bool,
    ) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = connections.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let response = respond.clone();
                tokio::spawn(async move {
                    // 读完整个 ClientHello 再回应/关闭：接收缓冲区留有未读数据时关闭会发出
                    // RST 而不是 FIN，那就不是「干净地拒绝」了
                    let mut header = [0u8; 5];
                    if socket.read_exact(&mut header).await.is_err() {
                        return;
                    }
                    let mut hello = vec![0u8; u16::from_be_bytes([header[3], header[4]]) as usize];
                    if socket.read_exact(&mut hello).await.is_err() {
                        return;
                    }
                    if !response.is_empty() {
                        let _ = socket.write_all(&response).await;
                    }
                    if close {
                        return; // drop → 关闭连接
                    }
                    std::future::pending::<()>().await;
                });
            }
        });
        (port, connections)
    }

    #[tokio::test]
    async fn test_raw_probe_classifies_server_behavior() {
        // 回环地址上的假服务器，不访问外部网络
        let hello_record = record(
            REC_HANDSHAKE,
            &handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F)),
        );
        let opts = ClientHelloOptions {
            probe: PROBE_TLS12,
            cipher_codes: vec![0xC02F],
            ..Default::default()
        };
        let hello = build_client_hello("localhost", &opts);

        // 正常回应 → Completed，且只需一次连接
        let (port, connections) = fake_server(hello_record.clone(), false).await;
        let outcome = probe_tls_handshake_once(&ScanTarget::new("127.0.0.1"), port, &hello).await;
        assert!(matches!(outcome, ProbeOutcome::Completed(_)));
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);

        // alert → 明确拒绝：不重试，只有一次连接
        let (port, connections) = fake_server(record(REC_ALERT, &[0x02, 0x28]), false).await;
        assert_eq!(
            probe_tls_handshake(&ScanTarget::new("127.0.0.1"), port, &hello).await,
            None
        );
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 未发一字节就关闭连接 → 明确拒绝：同样不重试
        let (port, connections) = fake_server(Vec::new(), true).await;
        assert_eq!(
            probe_tls_handshake(&ScanTarget::new("127.0.0.1"), port, &hello).await,
            None
        );
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_override_ip_bypasses_dns() {
        // 域名故意选保留 TLD（.invalid 保证无法解析）：能拿到应答只能说明
        // 连接走了指定 IP——证明覆盖在连接层替换了系统解析（curl --resolve 语义）
        let hello_record = record(
            REC_HANDSHAKE,
            &handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F)),
        );
        let opts = ClientHelloOptions {
            probe: PROBE_TLS12,
            cipher_codes: vec![0xC02F],
            ..Default::default()
        };
        let hello = build_client_hello("does-not-resolve.invalid", &opts);
        let (port, _connections) = fake_server(hello_record, false).await;

        let target = ScanTarget {
            domain: "does-not-resolve.invalid".to_string(),
            ip: Some(IpAddr::from([127, 0, 0, 1])),
        };
        let outcome = probe_tls_handshake_once(&target, port, &hello).await;
        assert!(
            matches!(outcome, ProbeOutcome::Completed(_)),
            "指定 IP 应直连回环假服务器并完成探测"
        );
    }

    // ===== Heartbleed 探测 =====

    #[tokio::test]
    async fn test_heartbleed_exchange_detects_oversized_echo() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let hello = read_record(&mut server).await;
            assert_eq!(hello[0], REC_HANDSHAKE);
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                ))
                .await
                .unwrap();
            let request = read_record(&mut server).await;
            assert_eq!(request[0], REC_HEARTBEAT);
            // 声明 0x4000 字节载荷却只发 0 字节
            assert_eq!(&request[5..], &[0x01, 0x40, 0x00]);
            // 漏洞实现：按声明长度回显。探测方只读记录头，无需写出 16 KiB 内容
            server
                .write_all(&[REC_HEARTBEAT, 0x03, 0x03, 0x40, 0x13])
                .await
                .unwrap();
        });

        let status = heartbleed_exchange_with(
            "example.com",
            PROBE_TLS12,
            &mut client,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(status, HeartbleedStatus::Vulnerable(0x4013));
    }

    #[tokio::test]
    async fn test_heartbleed_exchange_not_vulnerable_without_oversized_echo() {
        // 静默丢弃（超时）、alert 拒绝、合法的小回显：都说明未按声明长度回显
        let responses: [Option<Vec<u8>>; 3] = [
            None,
            Some(vec![REC_ALERT, 0x03, 0x03, 0x00, 0x02, 0x02, 0x0A]),
            Some(vec![REC_HEARTBEAT, 0x03, 0x03, 0x00, 0x13]),
        ];
        for response in responses {
            let label = format!("{response:?}");
            let (mut client, mut server) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let _ = read_record(&mut server).await;
                let server_hello =
                    handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F));
                server
                    .write_all(&record(REC_HANDSHAKE, &server_hello))
                    .await
                    .unwrap();
                server
                    .write_all(&record(
                        REC_HANDSHAKE,
                        &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                    ))
                    .await
                    .unwrap();
                let _ = read_record(&mut server).await;
                if let Some(bytes) = response {
                    server.write_all(&bytes).await.unwrap();
                }
                std::future::pending::<()>().await;
            });

            let status = heartbleed_exchange_with(
                "example.com",
                PROBE_TLS12,
                &mut client,
                Duration::from_millis(80),
            )
            .await;
            assert_eq!(status, HeartbleedStatus::NotVulnerable, "{label}");
        }
    }

    #[tokio::test]
    async fn test_heartbleed_exchange_unknown_when_handshake_refused() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = read_record(&mut server).await;
            server
                .write_all(&record(REC_ALERT, &[0x02, 0x28]))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        let status = heartbleed_exchange_with(
            "example.com",
            PROBE_TLS12,
            &mut client,
            Duration::from_secs(5),
        )
        .await;
        // 握手都没完成：不能下"未受影响"的结论
        assert_eq!(status, HeartbleedStatus::Unknown);
    }

    // ===== DH 参数探测 =====

    #[test]
    fn test_parse_dh_param_bits() {
        assert_eq!(parse_dh_param_bits(&dh_ske_body(512)), Some(512));
        assert_eq!(parse_dh_param_bits(&dh_ske_body(1024)), Some(1024));
        assert_eq!(parse_dh_param_bits(&dh_ske_body(2048)), Some(2048));

        // 最高位为 0 的素数：有效位长不计前导零位
        let mut body = Vec::new();
        body.extend_from_slice(&3u16.to_be_bytes());
        body.extend_from_slice(&[0x00, 0x7F, 0xFF]);
        assert_eq!(parse_dh_param_bits(&body), Some(15));

        // 全零 / 截断 / 空 → None
        assert_eq!(parse_dh_param_bits(&[0x00, 0x02, 0x00, 0x00]), None);
        assert_eq!(parse_dh_param_bits(&[0x00]), None);
        assert_eq!(parse_dh_param_bits(&[]), None);
        assert_eq!(unsigned_bit_len(&[0x00, 0x00, 0x01]), Some(1));
    }

    #[test]
    fn test_dh_probe_targets_prefer_strongest_and_export() {
        let per_version = vec![
            (
                "TLS 1.2".to_string(),
                vec![
                    suite("TLS_DHE_RSA_WITH_AES_128_GCM_SHA256", &["TLS 1.2"], "HIGH"),
                    suite(
                        "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
                        &["TLS 1.2"],
                        "HIGH",
                    ),
                ],
            ),
            (
                "TLS 1.0".to_string(),
                vec![
                    suite(
                        "TLS_DHE_RSA_EXPORT_WITH_DES40_CBC_SHA",
                        &["TLS 1.0"],
                        "WEAK",
                    ),
                    suite("TLS_DHE_RSA_WITH_AES_128_CBC_SHA", &["TLS 1.0"], "MEDIUM"),
                ],
            ),
        ];
        // 非出口级取 TLS 1.2 的 GCM 套件；出口级取 TLS 1.0 的 EXPORT 套件
        assert_eq!(
            dh_probe_targets(&per_version),
            vec![(PROBE_TLS12, 0x009E), (PROBE_TLS10, 0x0014)]
        );

        // 没有出口级 DHE 时只探测一个目标
        let only_strong = vec![per_version[0].clone()];
        assert_eq!(dh_probe_targets(&only_strong), vec![(PROBE_TLS12, 0x009E)]);

        // 没有 DHE → 没有目标
        let no_dhe = vec![(
            "TLS 1.2".to_string(),
            vec![suite(
                "TLS_RSA_WITH_AES_128_GCM_SHA256",
                &["TLS 1.2"],
                "HIGH",
            )],
        )];
        assert!(dh_probe_targets(&no_dhe).is_empty());
    }

    #[tokio::test]
    async fn test_dh_exchange_reads_prime_size() {
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = read_record(&mut server).await;
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0x009E));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            let ske = handshake_message(HS_SERVER_KEY_EXCHANGE, &dh_ske_body(2048));
            server
                .write_all(&record(REC_HANDSHAKE, &ske))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                ))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        assert_eq!(
            dh_exchange("example.com", PROBE_TLS12, 0x009E, &mut client).await,
            Some(2048)
        );
    }

    #[tokio::test]
    async fn test_dh_exchange_requires_selected_dhe_suite() {
        // 服务器选了别的套件（ECDHE）：ServerKeyExchange 不是 DH 格式，不得误读
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = read_record(&mut server).await;
            let server_hello =
                handshake_message(HS_SERVER_HELLO, &server_hello_body([3, 3], 0xC02F));
            server
                .write_all(&record(REC_HANDSHAKE, &server_hello))
                .await
                .unwrap();
            let ske = handshake_message(HS_SERVER_KEY_EXCHANGE, &dh_ske_body(512));
            server
                .write_all(&record(REC_HANDSHAKE, &ske))
                .await
                .unwrap();
            server
                .write_all(&record(
                    REC_HANDSHAKE,
                    &handshake_message(HS_SERVER_HELLO_DONE, &[]),
                ))
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        assert_eq!(
            dh_exchange("example.com", PROBE_TLS12, 0x009E, &mut client).await,
            None
        );
    }

    // ===== HSTS 解析 =====

    #[test]
    fn test_parse_hsts_header() {
        let info = parse_hsts_header("max-age=31536000; includeSubDomains; preload");
        assert!(info.present && info.is_valid() && info.qualifies_for_a_plus());
        assert_eq!(info.max_age, Some(31536000));
        assert!(info.include_sub_domains && info.preload);

        // 大小写与引号不敏感，未知指令忽略；恰好 6 个月满足 A+ 门槛
        let info = parse_hsts_header("Max-Age=\"15552000\"; includeSubDomains; unknown");
        assert_eq!(info.max_age, Some(15552000));
        assert!(info.include_sub_domains && !info.preload);
        assert!(info.qualifies_for_a_plus());

        // 头存在但 max-age 缺失 / 非法 / 差 1 秒不足 6 个月
        assert!(!parse_hsts_header("includeSubDomains").is_valid());
        assert!(!parse_hsts_header("max-age=abc").is_valid());
        assert!(!parse_hsts_header("max-age=15551999").qualifies_for_a_plus());

        // 未返回该头
        let absent = HstsInfo::absent();
        assert!(!absent.present && !absent.is_valid());
    }

    // ===== ClientHello 构造 =====

    /// 解析 ClientHello 的扩展，返回 (类型, 扩展体) 列表（随机数不参与比较，断言是确定性的）
    fn client_hello_extensions(hello: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let body = &hello[9..];
        let mut p = 34; // client_version(2) + random(32)
        p += 1 + body[p] as usize; // session_id
        let suites_len = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
        p += 2 + suites_len;
        let compression_len = body[p] as usize;
        p += 1 + compression_len;
        let ext_len = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
        p += 2;
        assert_eq!(p + ext_len, body.len(), "扩展块长度应与消息体一致");
        let mut extensions = Vec::new();
        while p + 4 <= body.len() {
            let ext_type = u16::from_be_bytes([body[p], body[p + 1]]);
            let len = u16::from_be_bytes([body[p + 2], body[p + 3]]) as usize;
            p += 4;
            extensions.push((ext_type, body[p..p + len].to_vec()));
            p += len;
        }
        extensions
    }

    fn client_hello_extension_types(hello: &[u8]) -> Vec<u16> {
        client_hello_extensions(hello)
            .into_iter()
            .map(|(ext_type, _)| ext_type)
            .collect()
    }

    #[test]
    fn test_build_client_hello_structure() {
        let opts = ClientHelloOptions {
            probe: PROBE_TLS12,
            cipher_codes: vec![0xC02F],
            include_sni: true,
            include_sig_algs: true,
            ..Default::default()
        };
        let hello = build_client_hello("example.com", &opts);
        assert_eq!(hello[0], 0x16); // handshake 记录
        assert_eq!(&hello[1..3], &[0x03, 0x01]); // 记录版本 3.1
        assert_eq!(hello[5], 0x01); // ClientHello
        assert_eq!(&hello[9..11], &[0x03, 0x03]); // client_version 3.3
                                                  // SNI 扩展应包含域名
        let text = hello.windows(11).any(|w| w == b"example.com");
        assert!(text, "ClientHello 应包含 SNI 域名");
        assert_eq!(
            client_hello_extension_types(&hello),
            vec![0x0000, 0x000a, 0x000b, 0x000d]
        );
    }

    #[test]
    fn test_build_client_hello_ssl30_has_no_extensions() {
        let opts = ClientHelloOptions {
            probe: PROBE_SSL30,
            cipher_codes: vec![0x002F],
            include_sni: true,
            include_renegotiation_info: true,
            include_heartbeat: true,
            ..Default::default()
        };
        let hello = build_client_hello("example.com", &opts);
        assert_eq!(&hello[1..3], &[0x03, 0x00]); // 记录版本 3.0
        assert!(
            !hello.windows(11).any(|w| w == b"example.com"),
            "SSL 3.0 不应携带 SNI 扩展"
        );
        // SSL 3.0 没有扩展块：compression_methods 之后即结束
        let body = &hello[9..];
        let compression_at = 34 + 1 + 2 + 2;
        let compression_len = body[compression_at] as usize;
        assert_eq!(body.len(), compression_at + 1 + compression_len);
    }

    #[test]
    fn test_build_client_hello_optional_extensions() {
        let types = |options: ClientHelloOptions| {
            client_hello_extension_types(&build_client_hello("example.com", &options))
        };

        // TLS 1.0 探测也必须声明曲线，否则部分实现不选 ECC 套件
        let tls10 = types(ClientHelloOptions {
            probe: PROBE_TLS10,
            cipher_codes: vec![0xC013],
            include_sni: true,
            ..Default::default()
        });
        assert_eq!(tls10, vec![0x0000, 0x000a, 0x000b]);

        // 专项探测按需追加 renegotiation_info（0xff01）与 heartbeat（0x000f）
        let probing = types(ClientHelloOptions {
            probe: PROBE_TLS10,
            cipher_codes: vec![0xC013],
            include_sni: true,
            include_renegotiation_info: true,
            include_heartbeat: true,
            ..Default::default()
        });
        assert_eq!(probing, vec![0x0000, 0x000a, 0x000b, 0xff01, 0x000f]);

        // 各扩展体逐字节校验：扩展"存在"不够，编码畸形会被服务器直接拒绝握手
        // （ec_point_formats 曾被误写成 [0x02, 0x00]——声明 2 个格式却只有 1 字节）
        let hello = build_client_hello(
            "example.com",
            &ClientHelloOptions {
                probe: PROBE_TLS12,
                cipher_codes: vec![0xC02F],
                include_sni: true,
                include_sig_algs: true,
                include_renegotiation_info: true,
                include_heartbeat: true,
                ..Default::default()
            },
        );
        let body_of = |ext_type: u16| -> Vec<u8> {
            client_hello_extensions(&hello)
                .into_iter()
                .find(|(t, _)| *t == ext_type)
                .map(|(_, body)| body)
                .unwrap_or_else(|| panic!("缺少扩展 {ext_type:#06x}"))
        };
        // supported_groups：4 条曲线，列表长度 8
        assert_eq!(
            body_of(0x000a),
            vec![0x00, 0x08, 0x00, 0x1d, 0x00, 0x17, 0x00, 0x18, 0x00, 0x19]
        );
        // ec_point_formats：1 个格式（uncompressed）
        assert_eq!(body_of(0x000b), vec![0x01, 0x00]);
        // signature_algorithms：13 个算法，列表长度 26
        assert_eq!(
            body_of(0x000d),
            [
                &[0x00, 0x1a][..],
                &[0x04, 0x03, 0x05, 0x03, 0x06, 0x03, 0x08, 0x04, 0x08, 0x05, 0x08, 0x06][..],
                &[
                    0x04, 0x01, 0x05, 0x01, 0x06, 0x01, 0x04, 0x02, 0x02, 0x01, 0x02, 0x03, 0x02,
                    0x02
                ][..],
            ]
            .concat()
        );
        // renegotiation_info：空 renegotiated_connection 向量（仅长度字节）
        assert_eq!(body_of(0xff01), vec![0x00]);
        // heartbeat：peer_allowed_to_send(1)
        assert_eq!(body_of(0x000f), vec![0x01]);
        // SNI：host_name 列表（类型 0 + 名称长度 2 + 名称 11 = 列表长度 14）
        assert_eq!(
            body_of(0x0000),
            [&[0x00, 0x0e][..], &[0x00, 0x00, 0x0b][..], b"example.com"].concat()
        );
    }

    #[test]
    fn test_iana_suite_name_normalizes_rustls_debug_names() {
        // rustls 的 TLS 1.3 Debug 名带 TLS13_ 前缀，必须归一到 IANA 名，
        // 否则会与逐套件探测结果在聚合列表里重复
        assert_eq!(
            iana_suite_name(rustls::CipherSuite::TLS13_AES_128_GCM_SHA256),
            "TLS_AES_128_GCM_SHA256"
        );
        assert_eq!(
            iana_suite_name(rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256),
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"
        );
        // 候选表没有的套件沿用 rustls 的 Debug 表示（未收录的套件形如 CipherSuite(0x….）
        assert_eq!(
            iana_suite_name(rustls::CipherSuite::TLS_DHE_RSA_WITH_AES_128_CCM_8),
            format!("{:?}", rustls::CipherSuite::TLS_DHE_RSA_WITH_AES_128_CCM_8)
        );
    }

    // ===== 套件聚合 =====

    #[test]
    fn test_aggregate_cipher_suites_merges_versions() {
        let per_version = vec![
            (
                "TLS 1.0".to_string(),
                vec![suite(
                    "TLS_RSA_WITH_AES_128_CBC_SHA",
                    &["TLS 1.0"],
                    "MEDIUM",
                )],
            ),
            (
                "TLS 1.2".to_string(),
                vec![suite(
                    "TLS_RSA_WITH_AES_128_CBC_SHA",
                    &["TLS 1.2"],
                    "MEDIUM",
                )],
            ),
        ];
        let negotiated = suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH");
        let merged = aggregate_cipher_suites(per_version, Some(negotiated));
        assert_eq!(merged.len(), 2);
        let cbc = merged.iter().find(|s| s.name.contains("CBC")).unwrap();
        assert_eq!(cbc.versions, vec!["TLS 1.0", "TLS 1.2"]);
    }

    // ===== 发现项规则（仅证据判定）=====

    #[test]
    fn test_detect_no_findings_for_modern_config() {
        let cert = sample_cert();
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        assert!(
            detect_cve_vulnerabilities(&cert, &ev).is_empty(),
            "现代配置不应产生发现项，实际: {:?}",
            finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
        );
    }

    #[test]
    fn test_detect_no_heartbleed_false_positive() {
        // 旧逻辑：支持 TLS 1.2 而无 1.3 会被误判为 Heartbleed 受影响（CRITICAL）
        // 新逻辑：只有实际观测到心跳回显才报告
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        for status in [HeartbleedStatus::NotVulnerable, HeartbleedStatus::Unknown] {
            ev.heartbleed = status;
            assert!(
                finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
                    .iter()
                    .all(|id| *id != "HEARTBLEED"),
                "未观测到回显不得报告 Heartbleed"
            );
        }
    }

    #[test]
    fn test_detect_heartbleed_requires_observed_echo() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        ev.heartbleed = HeartbleedStatus::Vulnerable(16403);
        let heartbleed = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "HEARTBLEED");
        assert_eq!(heartbleed.severity, "CRITICAL");
        assert_eq!(heartbleed.grade_cap, "F");
        assert_eq!(heartbleed.cve_ids, vec!["CVE-2014-0160"]);
        assert_eq!(heartbleed.category, "handshake");
        // 证据带实际回显字节数
        assert!(heartbleed.evidence.contains("16403"));
    }

    #[test]
    fn test_detect_renegotiation_requires_missing_extension() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        for status in [RenegotiationStatus::Secure, RenegotiationStatus::Unknown] {
            ev.renegotiation = status;
            assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
                .iter()
                .all(|id| *id != "RENEGOTIATION"));
        }
        ev.renegotiation = RenegotiationStatus::NotSupported;
        let renegotiation = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "RENEGOTIATION");
        assert_eq!(renegotiation.severity, "MEDIUM");
        assert_eq!(renegotiation.grade_cap, "B");
        assert_eq!(renegotiation.cve_ids, vec!["CVE-2009-3555"]);
    }

    #[test]
    fn test_detect_weak_dh_tiers() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let dhe = "TLS_DHE_RSA_WITH_AES_128_GCM_SHA256".to_string();

        // ≥ 2048 位：无发现
        ev.dh_param_bits = Some(2048);
        ev.dh_suite = Some(dhe.clone());
        assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
            .iter()
            .all(|id| *id != "WEAK-DH"));

        // 1024 ~ 2047 位：弱 DH，封顶 B
        ev.dh_param_bits = Some(1024);
        let weak = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "WEAK-DH");
        assert_eq!(
            (weak.severity.as_str(), weak.grade_cap.as_str()),
            ("MEDIUM", "B")
        );
        assert_eq!(weak.cve_ids, vec!["CVE-2015-4000"]);
        assert!(weak.evidence.contains(dhe.as_str()));

        // < 1024 位：不安全，封顶 F
        ev.dh_param_bits = Some(768);
        let insecure = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "WEAK-DH");
        assert_eq!(
            (insecure.severity.as_str(), insecure.grade_cap.as_str()),
            ("HIGH", "F")
        );

        // 出口级 DHE 套件的 512 位参数由 EXPORT-CIPHER（封顶 F）报告，不重复
        ev.dh_param_bits = Some(512);
        ev.dh_suite = Some("TLS_DHE_RSA_EXPORT_WITH_DES40_CBC_SHA".to_string());
        ev.cipher_suites.push(suite(
            "TLS_DHE_RSA_EXPORT_WITH_DES40_CBC_SHA",
            &["TLS 1.0"],
            "WEAK",
        ));
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        assert!(finding_ids(&findings).iter().all(|id| *id != "WEAK-DH"));
        assert!(finding_ids(&findings).contains(&"EXPORT-CIPHER"));
    }

    #[test]
    fn test_detect_tls10_with_cbc_evidence() {
        let cert = sample_cert();
        let ev = evidence(
            &["TLS 1.0", "TLS 1.2", "TLS 1.3"],
            vec![
                suite(
                    "TLS_RSA_WITH_AES_128_CBC_SHA",
                    &["TLS 1.0", "TLS 1.2"],
                    "MEDIUM",
                ),
                suite(
                    "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
                    &["TLS 1.2"],
                    "HIGH",
                ),
                suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH"),
            ],
        );
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        let tls10 = finding_by_id(&findings, "TLS-1.0");
        assert_eq!(tls10.severity, "MEDIUM");
        assert_eq!(tls10.grade_cap, "B");
        assert!(tls10.cve_ids.contains(&"CVE-2011-3389".to_string()));
        // CBC 套件同时是 Lucky13 时序攻击的前提
        assert!(tls10.cve_ids.contains(&"CVE-2013-0169".to_string()));
        assert!(tls10.evidence.contains("CBC"), "证据应注明 CBC 套件");
        // 无 RC4 套件时不应产生 RC4 发现
        assert!(findings.iter().all(|f| f.id != "RC4-CIPHER"));
        // 静态 RSA 密钥交换由专门的发现项覆盖
        assert!(finding_ids(&findings).contains(&"STATIC-KEY-EXCHANGE"));
    }

    #[test]
    fn test_detect_tls11_cbc_adds_lucky13() {
        let cert = sample_cert();
        let cbc = vec![suite(
            "TLS_RSA_WITH_AES_128_CBC_SHA",
            &["TLS 1.1"],
            "MEDIUM",
        )];
        let mut ev = evidence(&["TLS 1.1", "TLS 1.3"], cbc);
        let tls11 = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "TLS-1.1");
        assert_eq!(tls11.cve_ids, vec!["CVE-2013-0169"]);
        assert!(tls11.evidence.contains("CBC"));

        // 仅确认协议、未枚举到 CBC 套件：不带 Lucky13
        ev.cipher_suites = vec![suite("TLS_RSA_WITH_RC4_128_SHA", &["TLS 1.1"], "WEAK")];
        let tls11 = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "TLS-1.1");
        assert!(tls11.cve_ids.is_empty());
    }

    #[test]
    fn test_detect_weak_suite_findings() {
        let cert = sample_cert();
        let ev = evidence(
            &["TLS 1.2", "TLS 1.3"],
            vec![
                suite("TLS_RSA_WITH_RC4_128_SHA", &["TLS 1.2"], "WEAK"),
                suite("TLS_RSA_WITH_3DES_EDE_CBC_SHA", &["TLS 1.2"], "MEDIUM"),
                suite("TLS_RSA_EXPORT_WITH_RC4_40_MD5", &["TLS 1.0"], "WEAK"),
                suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH"),
            ],
        );
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        let ids = finding_ids(&findings);
        assert!(ids.contains(&"RC4-CIPHER"));
        assert!(ids.contains(&"3DES-CIPHER"));
        assert!(ids.contains(&"EXPORT-CIPHER"));
        assert!(
            ids.contains(&"STATIC-KEY-EXCHANGE"),
            "TLS_RSA_ 开头套件应触发无前向保密发现"
        );
        let rc4 = finding_by_id(&findings, "RC4-CIPHER");
        assert_eq!(rc4.grade_cap, "F");
        assert!(!rc4.evidence.is_empty());
        // 证据文本带套件与协议版本
        assert!(rc4.evidence.contains("TLS_RSA_WITH_RC4_128_SHA（TLS 1.2）"));
    }

    #[test]
    fn test_detect_des_idea_and_anonymous_ecdhe_suites() {
        let cert = sample_cert();
        let ev = evidence(
            &["TLS 1.0", "TLS 1.2", "TLS 1.3"],
            vec![
                suite("TLS_RSA_WITH_DES_CBC_SHA", &["TLS 1.0"], "WEAK"),
                suite("TLS_RSA_WITH_IDEA_CBC_SHA", &["TLS 1.0"], "WEAK"),
                suite("TLS_ECDH_anon_WITH_AES_128_CBC_SHA", &["TLS 1.0"], "WEAK"),
                suite("TLS_DH_anon_WITH_AES_256_CBC_SHA256", &["TLS 1.2"], "WEAK"),
                suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH"),
            ],
        );
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        // 单重 DES 独立成项，且不再混入 3DES 发现
        let des = finding_by_id(&findings, "DES-CIPHER");
        assert_eq!(
            (des.severity.as_str(), des.grade_cap.as_str()),
            ("HIGH", "F")
        );
        assert!(des.evidence.contains("DES_CBC_SHA"));
        assert!(!des.evidence.contains("3DES"));
        let block64 = finding_by_id(&findings, "3DES-CIPHER");
        assert!(block64.evidence.contains("IDEA"));
        assert!(!block64.evidence.contains("DES_CBC_SHA（TLS 1.0）"));
        // 匿名 ECDHE / DH 套件（含曾被漏报的 0x006D）归入 NULL/匿名发现
        let anonymous = finding_by_id(&findings, "NULL-CIPHER");
        assert_eq!(anonymous.severity, "CRITICAL");
        assert!(anonymous.evidence.contains("ECDH_anon"));
        assert!(anonymous
            .evidence
            .contains("DH_anon_WITH_AES_256_CBC_SHA256"));
    }

    #[test]
    fn test_detect_no_aead_and_static_ecdh_key_exchange() {
        let cert = sample_cert();
        let ev = evidence(
            &["TLS 1.2", "TLS 1.3"],
            vec![suite(
                "TLS_ECDH_ECDSA_WITH_AES_128_GCM_SHA256",
                &["TLS 1.2"],
                "HIGH",
            )],
        );
        // 静态 ECDH 即使是 AEAD 也无前向保密
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        let static_kx = finding_by_id(&findings, "STATIC-KEY-EXCHANGE");
        assert!(static_kx.evidence.contains("ECDH_ECDSA"));
        assert!(
            finding_ids(&findings).iter().all(|id| *id != "NO-AEAD"),
            "有 AEAD 套件时不应报告 NO-AEAD"
        );

        let ev = evidence(
            &["TLS 1.2", "TLS 1.3"],
            vec![suite(
                "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA256",
                &["TLS 1.2"],
                "MEDIUM",
            )],
        );
        let no_aead = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "NO-AEAD");
        assert_eq!(
            (no_aead.severity.as_str(), no_aead.grade_cap.as_str()),
            ("MEDIUM", "B")
        );

        // 未枚举到任何套件：不下"无 AEAD"的结论
        let ev = evidence(&["TLS 1.3"], vec![]);
        assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
            .iter()
            .all(|id| *id != "NO-AEAD"));
    }

    #[test]
    fn test_detect_tls13_missing_is_low_grade_cap() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2"], modern_suites());
        let missing = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "TLS-1.3-MISSING");
        assert_eq!(
            (missing.severity.as_str(), missing.grade_cap.as_str()),
            ("LOW", "A-")
        );
        // 评级随之封顶到 A-
        let assessment = assess_security(&cert, &ev, &[missing]);
        assert_eq!(assessment.grade, "A-");

        ev.supported_versions = vec!["TLS 1.2".to_string(), "TLS 1.3".to_string()];
        assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
            .iter()
            .all(|id| *id != "TLS-1.3-MISSING"));
    }

    #[test]
    fn test_detect_weak_certificate_findings() {
        let mut cert = sample_cert();
        cert.key_size = Some(1024);
        cert.signature_algorithm = "SHA1withRSA".to_string();
        cert.valid_to = days_from_now(-400);
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let findings = detect_cve_vulnerabilities(&cert, &ev);
        let ids = finding_ids(&findings);
        assert!(ids.contains(&"EXPIRED-CERT"));
        assert!(ids.contains(&"SHA1-SIG"));
        assert!(ids.contains(&"WEAK-KEY"));
        let expired = finding_by_id(&findings, "EXPIRED-CERT");
        assert_eq!(expired.grade_cap, "F");
        // 1024 位 RSA 是弱密钥但尚未到可被直接分解的程度
        let weak = finding_by_id(&findings, "WEAK-KEY");
        assert_eq!(
            (weak.severity.as_str(), weak.grade_cap.as_str()),
            ("HIGH", "C")
        );
    }

    #[test]
    fn test_detect_certificates_that_fail_validation_get_capped() {
        let mut cert = sample_cert();
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());

        // 尚未生效：与过期同样致命
        cert.valid_from = days_from_now(10);
        let not_yet_valid =
            finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "NOT-YET-VALID-CERT");
        assert_eq!(
            (
                not_yet_valid.severity.as_str(),
                not_yet_valid.grade_cap.as_str()
            ),
            ("CRITICAL", "F")
        );

        // 512 位 RSA 可被直接分解
        cert.valid_from = days_from_now(-30);
        cert.key_size = Some(512);
        let cracked = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "WEAK-KEY");
        assert_eq!(
            (cracked.severity.as_str(), cracked.grade_cap.as_str()),
            ("CRITICAL", "F")
        );

        // MD2 / MD4 / MD5 签名
        for algorithm in ["MD2withRSA", "MD4withRSA", "MD5withRSA"] {
            cert.key_size = Some(2048);
            cert.signature_algorithm = algorithm.to_string();
            let broken = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "MD5-SIG");
            assert_eq!(
                (broken.severity.as_str(), broken.grade_cap.as_str()),
                ("CRITICAL", "F")
            );
        }
    }

    #[test]
    fn test_detect_expiring_cert_within_30_days() {
        let mut cert = sample_cert();
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        cert.valid_to = days_from_now(31);
        assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
            .iter()
            .all(|id| *id != "EXPIRING-CERT"));
        cert.valid_to = days_from_now(10);
        let expiring = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "EXPIRING-CERT");
        assert_eq!(expiring.severity, "MEDIUM");
        assert_eq!(expiring.grade_cap, "", "即将过期只提醒、不封顶");
    }

    #[test]
    fn test_detect_crime_requires_observed_compression() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        // 未观测到压缩：不报告
        assert!(finding_ids(&detect_cve_vulnerabilities(&cert, &ev))
            .iter()
            .all(|id| *id != "TLS-COMPRESSION"));
        // 观测到 zlib：报告并封顶 C
        ev.compression_supported = true;
        let crime = finding_by_id(detect_cve_vulnerabilities(&cert, &ev), "TLS-COMPRESSION");
        assert_eq!(crime.grade_cap, "C");
    }

    #[test]
    fn test_detect_findings_sorted_by_severity() {
        let cert = sample_cert();
        let mut ev = evidence(&["TLS 1.2", "TLS 1.1"], modern_suites());
        ev.hsts = Some(HstsInfo::absent());
        ev.cipher_suites.push(suite(
            "TLS_RSA_WITH_3DES_EDE_CBC_SHA",
            &["TLS 1.1"],
            "MEDIUM",
        ));
        let issues = vec![VerifyIssue {
            kind: VerifyIssueKind::UntrustedIssuer,
            message: "untrusted".to_string(),
        }];
        let findings = detect_findings(&cert, &[], &issues, &ev);
        // CRITICAL（证书链不受信任）→ MEDIUM（TLS 1.1 / 3DES）→ LOW（TLS 1.3 / HSTS）
        let ranks: Vec<u8> = findings
            .iter()
            .map(|f| severity_rank(&f.severity))
            .collect();
        assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]), "{ranks:?}");
        assert_eq!(finding_ids(&findings)[0], "CERT-UNTRUSTED");
        assert!(finding_ids(&findings).contains(&"HSTS-MISSING"));
    }

    #[test]
    fn test_signature_algorithm_mapping_covers_weak_hashes() {
        let name = |oid: &[u64]| get_signature_algorithm_name(&Oid::from(oid).expect("合法 OID"));
        // MD5withRSA 此前没有映射（展示为 Unknown），MD5 签名规则因此永不触发
        assert_eq!(name(&[1, 2, 840, 113549, 1, 1, 4]), "MD5withRSA");
        assert_eq!(name(&[1, 2, 840, 113549, 1, 1, 2]), "MD2withRSA");
        assert_eq!(name(&[1, 2, 840, 113549, 1, 1, 5]), "SHA1withRSA");
        assert_eq!(name(&[1, 3, 101, 112]), "Ed25519");
        assert_eq!(name(&[1, 2, 840, 113549, 1, 1, 10]), "RSASSA-PSS");
        assert!(uses_broken_signature_hash(&name(&[
            1, 2, 840, 113549, 1, 1, 4
        ])));
        assert!(!uses_broken_signature_hash(&name(&[
            1, 2, 840, 113549, 1, 1, 11
        ])));
        assert!(uses_sha1_signature("SHA1withRSA"));
        assert!(!uses_sha1_signature("SHA256withRSA"));
    }

    #[test]
    fn test_certificate_defects_drive_chain_messages_and_findings() {
        let mut cert = sample_cert();
        assert!(certificate_defects(&cert).is_empty());

        cert.key_size = Some(512);
        assert_eq!(certificate_defects(&cert), vec![CertDefect::WeakKey(512)]);
        assert_eq!(
            CertDefect::WeakKey(1024).validation_message(&cert),
            Some(tf("RSA密钥长度过短: {} 位", &["1024"]))
        );

        cert.key_size = Some(2048);
        cert.signature_algorithm = "MD5withRSA".to_string();
        assert_eq!(
            certificate_defects(&cert),
            vec![CertDefect::BrokenSignature]
        );
        assert_eq!(
            CertDefect::BrokenSignature.validation_message(&cert),
            Some(t("使用已破解的 MD5 签名算法").to_string())
        );

        cert.signature_algorithm = "SHA1withRSA".to_string();
        assert_eq!(certificate_defects(&cert), vec![CertDefect::Sha1Signature]);

        cert.signature_algorithm = "SHA256withRSA".to_string();
        cert.valid_from = days_from_now(10);
        assert_eq!(certificate_defects(&cert), vec![CertDefect::NotYetValid]);

        // Ed25519 / Ed448 没有模长概念，不属于弱密钥
        assert!(!is_weak_key("Ed25519", 0));
        assert!(is_weak_key("EC", 224));
        assert!(!is_weak_key("EC", 256));
    }

    // ===== 握手验证补充发现项 =====

    fn issue(kind: VerifyIssueKind) -> VerifyIssue {
        VerifyIssue {
            kind,
            message: format!("msg {kind:?}"),
        }
    }

    #[test]
    fn test_cert_trust_findings_cover_every_failure_kind() {
        let leaf = sample_cert();
        let issues = vec![
            issue(VerifyIssueKind::UntrustedIssuer),
            issue(VerifyIssueKind::NameMismatch),
            issue(VerifyIssueKind::Revoked),
            issue(VerifyIssueKind::BadSignature),
            issue(VerifyIssueKind::InvalidPurpose),
            issue(VerifyIssueKind::HandshakeSignature),
            issue(VerifyIssueKind::Other),
        ];
        let findings = cert_trust_findings(&issues, &leaf, &[]);
        assert_eq!(
            finding_ids(&findings),
            [
                "CERT-UNTRUSTED",
                "CERT-NAME-MISMATCH",
                "CERT-REVOKED",
                "CERT-BAD-SIGNATURE",
                "CERT-INVALID-PURPOSE",
                "HANDSHAKE-SIGNATURE",
                "CERT-VALIDATION-FAILED",
            ]
        );
        // 验证失败 = 浏览器拒绝连接：全部封顶 F
        assert!(findings
            .iter()
            .all(|f| f.grade_cap == "F" && f.category == "certificate"));
        assert_eq!(
            finding_by_id(&findings, "CERT-UNTRUSTED").severity,
            "CRITICAL"
        );
        assert_eq!(
            finding_by_id(&findings, "CERT-NAME-MISMATCH").severity,
            "HIGH"
        );
        // 证据保留标准验证给出的原因
        assert_eq!(
            finding_by_id(&findings, "CERT-REVOKED").evidence,
            "msg Revoked"
        );
    }

    #[test]
    fn test_cert_trust_findings_skip_leaf_time_defects_and_dedupe() {
        // 终端证书过期已由 EXPIRED-CERT 覆盖，不重复报告；同一问题只报一次
        let mut leaf = sample_cert();
        leaf.valid_to = days_from_now(-5);
        let issues = vec![
            issue(VerifyIssueKind::Expired),
            issue(VerifyIssueKind::Expired),
            issue(VerifyIssueKind::UntrustedIssuer),
            issue(VerifyIssueKind::UntrustedIssuer),
        ];
        let findings = cert_trust_findings(&issues, &leaf, &[]);
        assert_eq!(finding_ids(&findings), ["CERT-UNTRUSTED"]);

        // 终端证书有效但链上 CA 过期：指明是哪张证书
        let mut expired_ca = sample_cert();
        expired_ca.subject = "CN=Expired Intermediate".to_string();
        expired_ca.valid_to = days_from_now(-40);
        let findings = cert_trust_findings(
            &[issue(VerifyIssueKind::Expired)],
            &sample_cert(),
            &[expired_ca],
        );
        let chain_expired = &findings[0];
        assert_eq!(chain_expired.id, "CHAIN-EXPIRED-CERT");
        assert_eq!(
            (
                chain_expired.severity.as_str(),
                chain_expired.grade_cap.as_str()
            ),
            ("CRITICAL", "F")
        );
        assert!(chain_expired.evidence.contains("CN=Expired Intermediate"));

        // 验证器报告过期但证书内容复核不出来：仍按验证结论报告
        let findings = cert_trust_findings(&[issue(VerifyIssueKind::Expired)], &sample_cert(), &[]);
        assert_eq!(finding_ids(&findings), ["CHAIN-EXPIRED-CERT"]);
        assert_eq!(findings[0].evidence, "msg Expired");

        // 尚未生效同理
        let mut future_ca = sample_cert();
        future_ca.subject = "CN=Future CA".to_string();
        future_ca.valid_from = days_from_now(3);
        let findings = cert_trust_findings(
            &[issue(VerifyIssueKind::NotValidYet)],
            &sample_cert(),
            &[future_ca],
        );
        let chain_pending = &findings[0];
        assert_eq!(chain_pending.id, "CHAIN-NOT-YET-VALID");
        assert!(chain_pending.evidence.contains("CN=Future CA"));
    }

    #[test]
    fn test_cert_trust_findings_name_weak_signature_ca() {
        // 验证器只报"签名算法不受支持"，证书内容能指出是哪张 CA 用了 SHA-1
        let mut legacy_ca = sample_cert();
        legacy_ca.subject = "CN=Legacy CA".to_string();
        legacy_ca.signature_algorithm = "SHA1withRSA".to_string();
        let findings = cert_trust_findings(
            &[issue(VerifyIssueKind::UnsupportedSignature)],
            &sample_cert(),
            &[legacy_ca],
        );
        let weak = &findings[0];
        assert_eq!(weak.id, "CHAIN-WEAK-SIGNATURE");
        assert_eq!(
            (weak.severity.as_str(), weak.grade_cap.as_str()),
            ("CRITICAL", "F")
        );
        assert!(weak.evidence.contains("CN=Legacy CA"));
        assert!(weak.evidence.contains("SHA1withRSA"));
        assert!(weak.evidence.contains("msg UnsupportedSignature"));

        // 无弱签名 CA 可对应时退回通用验证失败
        let findings = cert_trust_findings(
            &[issue(VerifyIssueKind::UnsupportedSignature)],
            &sample_cert(),
            &[],
        );
        assert_eq!(finding_ids(&findings), ["CERT-VALIDATION-FAILED"]);
    }

    #[test]
    fn test_classify_certificate_error_mapping() {
        use rustls::Error as RustlsError;
        let (kind, msg) =
            classify_certificate_error(&RustlsError::InvalidCertificate(CertificateError::Expired));
        assert_eq!(kind, VerifyIssueKind::Expired);
        assert!(msg.contains("证书已过期"));
        assert!(msg.contains("标准验证错误"), "应附带原始错误详情: {}", msg);

        let (kind, msg) = classify_certificate_error(&RustlsError::InvalidCertificate(
            CertificateError::UnknownIssuer,
        ));
        assert_eq!(kind, VerifyIssueKind::UntrustedIssuer);
        assert!(msg.contains("根 CA"));

        let (kind, _) = classify_certificate_error(&RustlsError::InvalidCertificate(
            CertificateError::NotValidForName,
        ));
        assert_eq!(kind, VerifyIssueKind::NameMismatch);

        let (kind, _) =
            classify_certificate_error(&RustlsError::InvalidCertificate(CertificateError::Revoked));
        assert_eq!(kind, VerifyIssueKind::Revoked);

        let (kind, _) = classify_certificate_error(&RustlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ));
        assert_eq!(kind, VerifyIssueKind::BadSignature);

        // SHA-1 链在 rustls/webpki 中表现为"签名算法不受支持"
        let (kind, _) = classify_certificate_error(&RustlsError::InvalidCertificate(
            CertificateError::UnsupportedSignatureAlgorithmContext {
                signature_algorithm_id: vec![0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05],
                supported_algorithms: Vec::new(),
            },
        ));
        assert_eq!(kind, VerifyIssueKind::UnsupportedSignature);

        let (kind, _) = classify_certificate_error(&RustlsError::InvalidCertificate(
            CertificateError::InvalidPurpose,
        ));
        assert_eq!(kind, VerifyIssueKind::InvalidPurpose);

        let (kind, _) = classify_certificate_error(&RustlsError::General("boom".to_string()));
        assert_eq!(kind, VerifyIssueKind::Other);
    }

    // ===== 策略检查清单 =====

    fn check_status<'a>(checks: &'a [SecurityCheck], id: &str) -> &'a str {
        &checks
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("缺少检查项 {id}"))
            .status
    }

    fn check_detail<'a>(checks: &'a [SecurityCheck], id: &str) -> &'a str {
        &checks
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("缺少检查项 {id}"))
            .detail
    }

    #[test]
    fn test_security_checks_reflect_evidence() {
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let checks = build_security_checks(&ev);
        assert_eq!(checks.len(), 7);
        for id in [
            "HEARTBLEED",
            "RENEGOTIATION",
            "TLS13",
            "FORWARD-SECRECY",
            "AEAD",
            "HSTS",
        ] {
            assert_eq!(check_status(&checks, id), CHECK_PASS, "{id}");
        }
        assert_eq!(check_status(&checks, "DH-PARAMS"), CHECK_NOT_APPLICABLE);

        let mut ev = evidence(
            &["TLS 1.0"],
            vec![
                suite("TLS_RSA_WITH_AES_128_CBC_SHA", &["TLS 1.0"], "MEDIUM"),
                suite("TLS_DHE_RSA_WITH_AES_128_CBC_SHA", &["TLS 1.0"], "MEDIUM"),
            ],
        );
        ev.heartbleed = HeartbleedStatus::Vulnerable(16403);
        ev.renegotiation = RenegotiationStatus::NotSupported;
        ev.hsts = Some(HstsInfo::absent());
        ev.dh_param_bits = Some(1024);
        ev.dh_suite = Some("TLS_DHE_RSA_WITH_AES_128_CBC_SHA".to_string());
        let checks = build_security_checks(&ev);
        assert_eq!(check_status(&checks, "HEARTBLEED"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "RENEGOTIATION"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "TLS13"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "FORWARD-SECRECY"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "AEAD"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "HSTS"), CHECK_FAIL);
        assert_eq!(check_status(&checks, "DH-PARAMS"), CHECK_FAIL);
        assert!(check_detail(&checks, "DH-PARAMS").contains("1024"));
        assert!(check_detail(&checks, "FORWARD-SECRECY").contains("TLS_RSA_WITH_AES_128_CBC_SHA"));

        // 仅 TLS 1.3：心跳 / 重协商不适用；HSTS 取不到响应 → 未能判定
        let mut ev = evidence(
            &["TLS 1.3"],
            vec![suite("TLS_AES_128_GCM_SHA256", &["TLS 1.3"], "HIGH")],
        );
        ev.heartbleed = HeartbleedStatus::Unknown;
        ev.renegotiation = RenegotiationStatus::Unknown;
        ev.hsts = None;
        let checks = build_security_checks(&ev);
        assert_eq!(check_status(&checks, "HEARTBLEED"), CHECK_NOT_APPLICABLE);
        assert_eq!(check_status(&checks, "RENEGOTIATION"), CHECK_NOT_APPLICABLE);
        assert_eq!(check_status(&checks, "FORWARD-SECRECY"), CHECK_PASS);
        assert_eq!(check_status(&checks, "HSTS"), CHECK_UNKNOWN);

        // 什么都没探测到：不装作通过
        let checks = build_security_checks(&ScanEvidence::default());
        for id in ["HEARTBLEED", "FORWARD-SECRECY", "AEAD", "HSTS"] {
            assert_eq!(check_status(&checks, id), CHECK_UNKNOWN, "{id}");
        }
        // 没有 DHE 套件时 DH 检查不适用
        assert_eq!(check_status(&checks, "DH-PARAMS"), CHECK_NOT_APPLICABLE);

        // 支持 DHE 却没解析到参数：未能判定而不是不适用
        let mut ev = evidence(
            &["TLS 1.2"],
            vec![suite(
                "TLS_DHE_RSA_WITH_AES_128_GCM_SHA256",
                &["TLS 1.2"],
                "HIGH",
            )],
        );
        ev.dh_param_bits = None;
        assert_eq!(
            check_status(&build_security_checks(&ev), "DH-PARAMS"),
            CHECK_UNKNOWN
        );

        // 匿名密钥交换：前向保密不达标
        ev.cipher_suites = vec![suite(
            "TLS_DH_anon_WITH_AES_128_GCM_SHA256",
            &["TLS 1.2"],
            "WEAK",
        )];
        assert_eq!(
            check_status(&build_security_checks(&ev), "FORWARD-SECRECY"),
            CHECK_FAIL
        );
    }

    #[test]
    fn test_security_checks_hsts_detail() {
        let mut ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        ev.hsts = Some(HstsInfo {
            present: true,
            max_age: Some(63072000),
            include_sub_domains: true,
            preload: true,
        });
        let checks = build_security_checks(&ev);
        assert_eq!(check_status(&checks, "HSTS"), CHECK_PASS);
        assert_eq!(
            check_detail(&checks, "HSTS"),
            "max-age=63072000; includeSubDomains; preload"
        );

        ev.hsts = Some(hsts(true, None));
        assert_eq!(
            check_status(&build_security_checks(&ev), "HSTS"),
            CHECK_FAIL
        );
    }

    // ===== 修复建议 =====

    #[test]
    fn test_recommendations_follow_observed_gaps_only() {
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let (vulns, recs) = derive_security_lists(&[], 100, &ev);
        assert!(vulns.is_empty());
        // HSTS 已达标、无 CBC：不应再泛泛建议启用 HSTS / OCSP 装订 / 调整协议
        assert_eq!(recs.len(), 1, "{recs:?}");
        assert!(recs[0].contains("SSL/TLS"));

        // HSTS 有效但 max-age 不足 6 个月：只差 A+ 门槛的建议
        let mut short = ev.clone();
        short.hsts = Some(hsts(true, Some(86400)));
        let (_, recs) = derive_security_lists(&[], 100, &short);
        assert!(recs.iter().any(|r| r.contains("15552000")), "{recs:?}");

        // CBC 与 AEAD 并存：加固建议；只有 CBC 时由 NO-AEAD 发现项给出建议
        let mut mixed = ev.clone();
        mixed.cipher_suites.push(suite(
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            &["TLS 1.2"],
            "MEDIUM",
        ));
        let (_, recs) = derive_security_lists(&[], 95, &mixed);
        assert!(recs.iter().any(|r| r.contains("Lucky13")), "{recs:?}");
        let mut only_cbc = ev.clone();
        only_cbc.cipher_suites = vec![suite(
            "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
            &["TLS 1.2"],
            "MEDIUM",
        )];
        let findings = detect_cve_vulnerabilities(&sample_cert(), &only_cbc);
        let (_, recs) = derive_security_lists(&findings, 80, &only_cbc);
        assert!(!recs.iter().any(|r| r.contains("Lucky13")));
        assert!(recs.iter().any(|r| r.contains("AES_128_GCM")));

        // 发现项的修复建议原样进入列表，漏洞文案 = 名称 + 证据
        let mut legacy = ev.clone();
        legacy.supported_versions = vec![
            "SSL 3.0".to_string(),
            "TLS 1.2".to_string(),
            "TLS 1.3".to_string(),
        ];
        let findings = detect_cve_vulnerabilities(&sample_cert(), &legacy);
        let (vulns, recs) = derive_security_lists(&findings, 60, &legacy);
        let ssl3 = finding_by_id(&findings, "SSL-3.0");
        assert_eq!(
            vulns[0],
            format!("{}{}{}", ssl3.name, t("："), ssl3.evidence)
        );
        assert!(recs.contains(&ssl3.remediation.clone()));
    }

    // ===== 诊断验证器 =====

    #[test]
    fn test_diagnostics_verifier_records_and_proceeds() {
        // 用未加入信任库的测试证书探测：webpki 标准验证必然失败，
        // 诊断验证器应记录问题并放行（这是证书问题可诊断的前提）
        let leaf_der = pem_to_der(LEAF_PEM);
        let observations = Arc::new(HandshakeObservations::default());
        let verifier = DiagnosticsCertVerifier::new(observations.clone());
        let result = verifier.verify_server_cert(
            &CertificateDer::from(leaf_der),
            &[],
            &ServerName::try_from("example.test").unwrap(),
            &[],
            UnixTime::now(),
        );
        assert!(result.is_ok(), "诊断验证器必须放行握手");
        let recorded = observations.issues();
        assert!(!recorded.is_empty(), "应记录验证问题");
        assert!(
            recorded.iter().any(|i| matches!(
                i.kind,
                VerifyIssueKind::UntrustedIssuer | VerifyIssueKind::Expired
            )),
            "自建 CA 的证书应报告信任锚缺失或过期，实际: {:?}",
            recorded.iter().map(|i| i.kind).collect::<Vec<_>>()
        );
        // 本次握手里服务器没有装订 OCSP 响应
        assert!(!observations.ocsp_stapled());
    }

    #[test]
    fn test_diagnostics_verifier_records_ocsp_stapling() {
        let observations = Arc::new(HandshakeObservations::default());
        let verifier = DiagnosticsCertVerifier::new(observations.clone());
        let leaf_der = pem_to_der(LEAF_PEM);
        let _ = verifier.verify_server_cert(
            &CertificateDer::from(leaf_der),
            &[],
            &ServerName::try_from("example.test").unwrap(),
            &[0x30, 0x82, 0x01, 0x00], // 非空 OCSP 响应
            UnixTime::now(),
        );
        assert!(observations.ocsp_stapled());
    }

    #[test]
    fn test_diagnostics_client_config_verifier_wired() {
        let (_config, observations) = diagnostics_client_config();
        assert!(observations.issues().is_empty());
        assert!(!observations.ocsp_stapled());
    }

    // ===== 端到端冒烟测试（需真实网络，默认忽略）=====
    // 运行：cargo test --lib ssl_checker -- --ignored --nocapture
    // 默认检测 github.com；`SSL_CHECK_DOMAIN=<host>` 指定其他目标（只打印结果，
    // 不做站点断言），用于对公开的已知问题测试站点人工核对规则命中情况
    #[test]
    fn test_normalize_domain_input_accepts_url_forms() {
        assert_eq!(normalize_domain_input("example.com"), "example.com");
        assert_eq!(normalize_domain_input("  Example.COM  "), "example.com");
        assert_eq!(normalize_domain_input("https://example.com"), "example.com");
        assert_eq!(
            normalize_domain_input("https://example.com/path/to?q=1#frag"),
            "example.com"
        );
        assert_eq!(
            normalize_domain_input("http://example.com:8443/path"),
            "example.com"
        );
        assert_eq!(
            normalize_domain_input("user:pass@example.com:443/path"),
            "example.com"
        );
        assert_eq!(normalize_domain_input("example.com."), "example.com");
        assert_eq!(
            normalize_domain_input("https://example.com./x"),
            "example.com"
        );
        assert_eq!(normalize_domain_input("example.com/path"), "example.com");
        assert_eq!(normalize_domain_input("/path"), "");
        assert_eq!(normalize_domain_input("https://"), "");
        // 非数字端口与 IPv6 字面量不剥离，交由域名校验拒绝
        assert_eq!(normalize_domain_input("example.com:abc"), "example.com:abc");
        assert_eq!(normalize_domain_input("[::1]:443"), "[::1]:443");
    }

    #[test]
    fn test_is_valid_domain_accepts_normalized_url_input() {
        for input in [
            "example.com",
            "https://example.com/path",
            "https://sub.example.co.uk:8443/a?b=c",
            "HTTPS://TEST.EXAMPLE.COM./",
        ] {
            assert!(
                is_valid_domain(&normalize_domain_input(input)),
                "应接受: {input}"
            );
        }
        for input in [
            "",
            "localhost",
            "https://",
            "exam ple.com",
            "-bad.com",
            "bad-.com",
            "a..b",
        ] {
            assert!(
                !is_valid_domain(&normalize_domain_input(input)),
                "应拒绝: {input}"
            );
        }
    }

    #[tokio::test]
    #[ignore]
    async fn smoke_client_compatibility_real_domain() {
        // 实网验证：各客户端画像的握手结论要与服务器的协议/套件支持一致
        let domain = std::env::var("SSL_CHECK_DOMAIN").unwrap_or_else(|_| "github.com".to_string());
        let info = match check_ssl_info(domain.clone(), None).await {
            Ok(info) => info,
            Err(e) => {
                eprintln!("=== {domain}: 检测失败: {e}");
                return;
            }
        };
        let clients = info.client_compatibility.expect("应返回客户端兼容性矩阵");
        assert_eq!(clients.len(), CLIENT_PROFILES.len());
        let supported_versions = info.ssl_versions.unwrap_or_default();
        for client in &clients {
            eprintln!(
                "=== {}: {} {}",
                client.client,
                if client.supported {
                    "支持"
                } else {
                    "不支持"
                },
                client.reason
            );
            if client.supported {
                let protocol = client.protocol.as_ref().expect("支持时应带协议版本");
                assert!(
                    supported_versions.contains(protocol),
                    "{} 协商的 {protocol} 应在服务器支持列表中",
                    client.client
                );
            }
        }
        // 现代浏览器至少 TLS 1.2 应能连上（除非服务器配置异常极端）
        let modern = clients
            .iter()
            .find(|c| c.client.contains("现代浏览器"))
            .expect("应包含现代浏览器画像");
        assert!(modern.supported, "现代浏览器握手失败：{}", modern.reason);
    }

    #[tokio::test]
    #[ignore]
    async fn smoke_check_real_domain() {
        let target = std::env::var("SSL_CHECK_DOMAIN").unwrap_or_else(|_| "github.com".to_string());
        let started = std::time::Instant::now();
        let info = match check_ssl_info(target.clone(), None).await {
            Ok(info) => info,
            Err(e) => {
                eprintln!(
                    "=== {target}: 检测失败: {e}（耗时 {:?}）",
                    started.elapsed()
                );
                return;
            }
        };
        eprintln!("=== {}（耗时 {:?}）===", info.domain, started.elapsed());
        eprintln!("协议: {:?}", info.ssl_versions);
        eprintln!(
            "评级: {:?}",
            info.ssl_labs_rating
                .as_ref()
                .map(|r| (&r.grade, r.score, &r.details))
        );
        eprintln!("HSTS: {:?}", info.hsts);
        eprintln!("服务器版本: {:?}", info.server_info);
        eprintln!("OCSP 装订: {:?}", info.ocsp_stapling);
        eprintln!("hosts 绑定: {:?}", info.hosts_binding);
        eprintln!(
            "套件数: {}",
            info.cipher_suites.as_ref().map(|s| s.len()).unwrap_or(0)
        );
        eprintln!(
            "套件样例: {:?}",
            info.cipher_suites.as_ref().map(|s| {
                s.iter()
                    .take(5)
                    .map(|c| (c.name.clone(), c.versions.clone()))
                    .collect::<Vec<_>>()
            })
        );
        if let Some(chain) = &info.certificate_chain {
            eprintln!(
                "链: {} 张, complete={}, root_in_chain={}, anchor={:?}, status={}",
                chain.chain_length,
                chain.is_complete,
                chain.root_in_chain,
                chain.trust_anchor_info,
                chain.chain_validation_status
            );
            for n in &chain.certificates {
                eprintln!(
                    "  L{} {:?} {}",
                    n.chain_level, n.trust_status, n.certificate.subject
                );
            }
        }
        eprintln!(
            "发现: {:?}",
            info.cve_vulnerabilities.as_ref().map(|f| {
                f.iter()
                    .map(|v| (v.id.clone(), v.severity.clone(), v.grade_cap.clone()))
                    .collect::<Vec<_>>()
            })
        );
        eprintln!(
            "封顶: {:?}",
            info.ssl_labs_rating
                .as_ref()
                .map(|r| r.applied_caps.clone())
        );
        eprintln!(
            "策略检查: {:?}",
            info.security_checks.as_ref().map(|checks| checks
                .iter()
                .map(|c| (c.id.clone(), c.status.clone(), c.detail.clone()))
                .collect::<Vec<_>>())
        );
        eprintln!("建议: {:?}", info.recommendations);
        if let Some(suites) = &info.cipher_suites {
            eprintln!(
                "全部套件: {:?}",
                suites.iter().map(|s| &s.name).collect::<Vec<_>>()
            );
        }
        if target != "github.com" {
            return;
        }
        assert!(info.certificate_chain.is_some(), "应能构建证书链");
        assert!(
            info.hosts_binding
                .as_ref()
                .is_some_and(|h| h.hosts_readable),
            "应采集到 hosts 绑定观测且 hosts 文件可读"
        );
        let chain = info.certificate_chain.unwrap();
        assert!(chain.is_complete, "github.com 的链应可锚定到受信任根");
        assert!(chain.trust_anchor_info.is_some(), "应匹配到 webpki 信任锚");
        // 现代站点不得被误报：没有 Heartbleed / 重协商 / 弱 DH 发现
        let ids = finding_ids(info.cve_vulnerabilities.as_deref().unwrap_or(&[]));
        for false_positive in [
            "HEARTBLEED",
            "RENEGOTIATION",
            "WEAK-DH",
            "NULL-CIPHER",
            "EXPORT-CIPHER",
        ] {
            assert!(
                !ids.contains(&false_positive),
                "github.com 被误报 {false_positive}: {ids:?}"
            );
        }
        let checks = info.security_checks.unwrap();
        assert_eq!(check_status(&checks, "HEARTBLEED"), CHECK_PASS);
        assert_eq!(check_status(&checks, "RENEGOTIATION"), CHECK_PASS);
    }

    #[tokio::test]
    #[ignore]
    async fn smoke_check_with_ip_override_keeps_sni() {
        // 指定 IP 检测：连接走该 IP，SNI / 证书校验仍按域名——
        // server_ip 应为指定值，证书主题仍匹配目标域名
        let target = std::env::var("SSL_CHECK_DOMAIN").unwrap_or_else(|_| "github.com".to_string());
        let ip = match resolve_domain_ip(&target) {
            Ok(ip) => ip,
            Err(e) => {
                eprintln!("=== {target}: 解析失败跳过: {e}");
                return;
            }
        };
        let started = std::time::Instant::now();
        let info = match check_ssl_info(target.clone(), Some(ip)).await {
            Ok(info) => info,
            Err(e) => {
                eprintln!(
                    "=== {target} @{ip}: 检测失败: {e}（耗时 {:?}）",
                    started.elapsed()
                );
                return;
            }
        };
        eprintln!(
            "=== {} @{ip}（耗时 {:?}）===",
            info.domain,
            started.elapsed()
        );
        eprintln!("hosts 绑定: {:?}", info.hosts_binding);

        assert_eq!(
            info.server_ip,
            Some(ip.to_string()),
            "server_ip 应为指定 IP"
        );
        assert_eq!(
            info.hosts_binding.as_ref().map(|h| h.connected_via),
            Some(ConnectedVia::Specified),
            "连接来源应标记为指定 IP"
        );
        // SNI 按域名：证书必须匹配目标域名（主题或 SAN 精确/同域通配）
        let cert = info.certificate.expect("应拿到证书");
        let wildcard = format!("*.{target}");
        let matches_domain = cert.subject.to_lowercase().contains(&target)
            || cert.san_domains.unwrap_or_default().iter().any(|san| {
                san.eq_ignore_ascii_case(&target) || san.eq_ignore_ascii_case(&wildcard)
            });
        assert!(
            matches_domain,
            "指定 IP 检测的证书应匹配域名（SNI 保持）: {}",
            cert.subject
        );
    }

    // ===== 证书链分析 =====

    fn pem_to_der(pem: &str) -> Vec<u8> {
        let (_, p) = x509_parser::pem::parse_x509_pem(pem.as_bytes())
            .map_err(|e| panic!("PEM 解析失败: {:?}", e))
            .unwrap();
        p.contents
    }

    fn chain_from_pems(pems: &[&str]) -> CertificateChain {
        let ders: Vec<Vec<u8>> = pems.iter().map(|p| pem_to_der(p)).collect();
        build_certificate_chain(&ders).expect("链构建失败")
    }

    // 以下证书由 OpenSSL 生成（见 tests/fixtures/ssl_chain/README.md）：
    // root（自签名 CA）→ inter（pathlen:0）→ leaf；
    // cross_g2（subject 同 root_g2，由 root 交叉签发，无 pathlen）→ inter_g2（pathlen:0）→ leaf_g2；
    // root_g2（自签名根，与 cross_g2 同 subject DN）构成多路径场景
    const ROOT_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/root.pem");
    const INTER_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/inter.pem");
    const LEAF_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/leaf.pem");
    const CROSS_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/cross_g2.pem");
    const INTER_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/inter_g2.pem");
    const LEAF_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/leaf_g2.pem");
    const ROOT_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/root_g2.pem");

    #[test]
    fn test_complete_chain_levels_and_roles() {
        let chain = chain_from_pems(&[LEAF_PEM, INTER_PEM, ROOT_PEM]);
        assert_eq!(chain.certificates.len(), 3);
        // 排序后：叶子 → 中间 → 根
        let levels: Vec<u32> = chain.certificates.iter().map(|n| n.chain_level).collect();
        assert_eq!(levels, vec![0, 1, 2]);
        assert_eq!(chain.certificates[0].trust_status, "end-entity");
        assert_eq!(chain.certificates[1].trust_status, "intermediate");
        assert_eq!(chain.certificates[2].trust_status, "self-signed");
        assert!(chain.certificates[0].is_leaf && !chain.certificates[0].is_root);
        assert!(chain.certificates[2].is_root && !chain.certificates[2].is_leaf);
        assert!(chain.is_complete, "含自签名根的链应完整");
        assert!(chain.root_in_chain);
        assert!(
            chain.trust_anchor_info.is_none(),
            "自建测试 CA 不在 webpki 信任库中"
        );
    }

    #[test]
    fn test_chain_order_is_normalized() {
        // 服务器乱序发送 [根, 中间, 叶子] 时应被纠正
        let chain = chain_from_pems(&[ROOT_PEM, INTER_PEM, LEAF_PEM]);
        assert_eq!(chain.certificates[0].chain_level, 0);
        assert_eq!(chain.certificates[2].chain_level, 2);
        assert!(chain.is_complete);
        assert!(chain.chain_errors.is_empty());
    }

    #[test]
    fn test_missing_root_detected() {
        // 标准服务器链 [叶子, 中间]：中间 CA 的 issuer（root）不在链内且有 pathlen
        // → 判为中间 CA，链不完整（缺少根）
        let chain = chain_from_pems(&[LEAF_PEM, INTER_PEM]);
        assert_eq!(chain.certificates[1].chain_level, 1);
        assert_eq!(chain.certificates[1].trust_status, "intermediate");
        assert!(!chain.is_complete, "缺少根时链不应判完整");
        assert!(!chain.root_in_chain);
        let info = chain.root_ca_info.unwrap();
        assert!(
            info.contains("未能匹配到受信任的根 CA"),
            "root_ca_info 应说明未匹配信任锚: {}",
            info
        );
    }

    #[test]
    fn test_cross_signed_root_chain_is_complete() {
        // [叶子, G2中间CA, 交叉签名根]：cross_g2 非自签名、无 pathlen、issuer 不在链内
        // → 按 CertificateViewer 同样的逻辑判为根 CA（level 2），链完整
        let chain = chain_from_pems(&[LEAF_G2_PEM, INTER_G2_PEM, CROSS_G2_PEM]);
        let levels: Vec<u32> = chain.certificates.iter().map(|n| n.chain_level).collect();
        assert_eq!(levels, vec![0, 1, 2]);
        assert_eq!(chain.certificates[2].trust_status, "root-ca");
        assert!(chain.is_complete, "链顶交叉签名形式的根应视为链完整");
        assert!(chain.chain_errors.is_empty(), "不应有链错误");
    }

    #[test]
    fn test_dual_root_uses_single_chain() {
        // 五证书集合：leaf_g2 → inter_g2 → { cross_g2 → root, root_g2 }
        // 单链构建只走自签名根 root_g2 的分支，其余证书缀后，不产生路径分支
        let chain = chain_from_pems(&[
            LEAF_G2_PEM,
            INTER_G2_PEM,
            CROSS_G2_PEM,
            ROOT_G2_PEM,
            ROOT_PEM,
        ]);

        assert!(chain.is_complete);
        assert_eq!(chain.certificates.len(), 5);
        // 链：叶子 → 中间 → 自签名根，其余（cross_g2、root）缀后
        assert_eq!(chain.certificates[0].chain_level, 0);
        assert_eq!(chain.certificates[2].chain_level, 2);
        assert_eq!(chain.certificates[2].trust_status, "self-signed");
    }

    #[test]
    fn test_out_of_order_multi_intermediate_no_false_break() {
        // 服务器乱序发送 [终端, 根, 中间]：应按颁发关系重建且不误报链中断
        let chain = chain_from_pems(&[LEAF_PEM, ROOT_PEM, INTER_PEM]);
        assert!(chain.chain_errors.is_empty(), "{:?}", chain.chain_errors);
        assert!(chain.is_complete);
        assert_eq!(chain.certificates[0].chain_level, 0);
        assert_eq!(chain.certificates[1].chain_level, 1);
        assert_eq!(chain.certificates[2].chain_level, 2);
    }

    #[test]
    fn test_duplicate_certs_are_deduplicated() {
        // 服务器重复发送同一证书不应产生路径噪音
        let chain = chain_from_pems(&[LEAF_PEM, INTER_PEM, ROOT_PEM, INTER_PEM, LEAF_PEM]);
        assert_eq!(chain.certificates.len(), 3);
        assert_eq!(chain.chain_length, 3);
    }

    // ===== 模拟客户端兼容性 =====

    #[test]
    fn test_client_attempts_ordered_newest_first_and_filtered() {
        // Windows XP / IE8：只支持 TLS 1.0，套件均为 RSA/DHE 老套件
        let xp = CLIENT_PROFILES
            .iter()
            .find(|profile| profile.name.contains("Windows XP"))
            .expect("应存在 Windows XP 画像");
        let attempts = client_attempts(xp);
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].version, "TLS 1.0");
        assert!(attempts[0].codes.contains(&0x002F)); // AES128-SHA
        assert!(!attempts[0].codes.contains(&0xC02F)); // 无 ECDHE-GCM

        // 现代浏览器：TLS 1.3 在前、TLS 1.2 在后，TLS 1.3 尝试只带 1.3 套件
        let modern = CLIENT_PROFILES
            .iter()
            .find(|profile| profile.versions.contains(&"TLS 1.3"))
            .expect("应存在 TLS 1.3 画像");
        let attempts = client_attempts(modern);
        assert_eq!(attempts[0].version, "TLS 1.3");
        assert_eq!(attempts[1].version, "TLS 1.2");
        assert!(attempts[0]
            .codes
            .iter()
            .all(|code| (0x1301..=0x1305).contains(code)));
    }

    #[test]
    fn test_client_compatibility_supported_and_rejected() {
        let xp = CLIENT_PROFILES
            .iter()
            .find(|profile| profile.name.contains("Windows XP"))
            .expect("应存在 Windows XP 画像");
        let attempts = client_attempts(xp);

        let supported = client_compatibility_from(
            xp,
            Some((
                "TLS 1.0".to_string(),
                "TLS_RSA_WITH_AES_128_CBC_SHA".to_string(),
            )),
            &attempts,
        );
        assert!(supported.supported);
        assert_eq!(supported.protocol.as_deref(), Some("TLS 1.0"));
        assert_eq!(
            supported.cipher.as_deref(),
            Some("TLS_RSA_WITH_AES_128_CBC_SHA")
        );

        let rejected = client_compatibility_from(xp, None, &attempts);
        assert!(!rejected.supported);
        assert!(rejected.reason.contains("握手失败"));
        assert!(rejected.protocol.is_none() && rejected.cipher.is_none());
    }

    #[test]
    fn test_all_client_profile_suites_exist_in_candidate_table() {
        // 画像中的套件名必须都能在候选表找到，否则对应握手尝试会被静默跳过
        for profile in CLIENT_PROFILES {
            for suite in profile.suites {
                assert!(
                    CANDIDATE_SUITES.iter().any(|(_, name, _)| name == suite),
                    "{} 的套件 {} 不在候选表中",
                    profile.name,
                    suite
                );
            }
            assert!(
                !client_attempts(profile).is_empty(),
                "{} 没有任何可探测组合",
                profile.name
            );
        }
    }

    #[test]
    fn test_expired_chain_certificates_surface_in_findings() {
        // 用真实链验证证书缺陷能进入发现项
        let chain = chain_from_pems(&[LEAF_PEM, INTER_PEM, ROOT_PEM]);
        let leaf = &chain.certificates[0].certificate;
        let ca_certs: Vec<SslCertificate> = chain.certificates[1..]
            .iter()
            .map(|n| n.certificate.clone())
            .collect();
        let ev = evidence(&["TLS 1.2", "TLS 1.3"], modern_suites());
        let findings = detect_findings(
            leaf,
            &ca_certs,
            &[issue(VerifyIssueKind::UntrustedIssuer)],
            &ev,
        );
        // 夹具 CA 不在信任库：必须出现封顶 F 的发现项，不能因为"链完整"而拿高分
        assert_eq!(finding_by_id(&findings, "CERT-UNTRUSTED").grade_cap, "F");
        let assessment = assess_security(leaf, &ev, &findings);
        assert_eq!(assessment.grade, "F");
    }
}
