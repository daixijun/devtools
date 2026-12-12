use crate::tools::cert_chain_utils::{
    build_chain, ca_and_path_len, determine_chain_level, Chain, PathInput, PathTerminal,
};
use ::time::OffsetDateTime;
use base64::{engine::general_purpose, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::ParsedExtension;
use x509_parser::oid_registry::Oid;
use x509_parser::pem::Pem;
use x509_parser::prelude::*;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CertificateInfo {
    pub subject: HashMap<String, String>,
    pub issuer: HashMap<String, String>,
    pub validity: ValidityInfo,
    pub serial_number: String,
    pub signature_algorithm: String,
    pub public_key_info: PublicKeyInfo,
    pub extensions: Vec<ExtensionInfo>,
    pub sans: Vec<String>,
    pub chain_level: usize,
    pub certificate_type: Option<String>,
    pub brand: Option<String>,
    pub sha1_fingerprint: Option<String>,
    pub sha256_fingerprint: Option<String>,
    // ---- 多路径构建所需的原生字段（不参与序列化展示）----
    /// 完整 Name DER（带 0x30 头），路径构建做字节级 DN 比较
    #[serde(default, skip_serializing)]
    pub subject_raw: Vec<u8>,
    #[serde(default, skip_serializing)]
    pub issuer_raw: Vec<u8>,
    /// BasicConstraints / keyCertSign 判定的 CA 标记
    #[serde(default, skip_serializing)]
    pub is_ca: bool,
    /// BasicConstraints 的 pathlen 约束
    #[serde(default, skip_serializing)]
    pub path_len: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CertificateChainInfo {
    pub certificates: Vec<CertificateInfo>,
    pub missing_certificates: Vec<MissingCertificateInfo>,
    pub is_full_chain: bool,
    pub chain_status: String,
    pub ca_download_urls: Vec<String>,
    pub missing_ca_info: Option<String>,
    /// 单链顺序检测结果（终端 → 根）
    pub order_check: Option<ChainOrderCheck>,
}

/// 用户输入的证书段落顺序检测结果。
/// 部署规范顺序为：终端证书 → 中间CA → 根CA（如 Nginx/Apache 的 fullchain 文件）
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChainOrderCheck {
    pub is_correct: bool,
    /// 按用户输入顺序排列
    pub actual_order: Vec<ChainOrderEntry>,
    /// 部署规范顺序（终端 → 根，链外证书按输入顺序附后）
    pub expected_order: Vec<ChainOrderEntry>,
    /// 中文提示信息
    pub message: String,
    /// 顺序错误时提供按规范序重排后的完整 PEM 内容
    pub corrected_pem: Option<String>,
}

/// 证书链顺序检测中的单个证书条目
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChainOrderEntry {
    /// 角色名称：终端证书 / 中间CA证书 / 根CA证书
    pub role: String,
    /// 主题 CN（缺省时为空），用于区分同角色的多张证书
    pub subject_cn: String,
    pub serial_number: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MissingCertificateInfo {
    pub subject_name: String,
    pub issuer_name: String,
    pub certificate_type: String,
    pub chain_level: usize,
    pub description: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ValidityInfo {
    pub not_before: String,
    pub not_after: String,
    pub days_until_expiry: i64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PublicKeyInfo {
    pub key_type: String,
    pub key_size: Option<u32>,
    pub algorithm: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ExtensionInfo {
    pub name: String,
    pub value: String,
    pub critical: bool,
}

/// 检查两个证书是否为同一个证书（通过序列号和指纹比较）
fn is_duplicate_certificate(cert1: &CertificateInfo, cert2: &CertificateInfo) -> bool {
    // 首先比较序列号
    if cert1.serial_number == cert2.serial_number {
        return true;
    }

    // 如果有SHA256指纹，比较指纹
    if let (Some(fp1), Some(fp2)) = (&cert1.sha256_fingerprint, &cert2.sha256_fingerprint) {
        if fp1 == fp2 {
            return true;
        }
    }

    // 如果有SHA1指纹，比较指纹
    if let (Some(fp1), Some(fp2)) = (&cert1.sha1_fingerprint, &cert2.sha1_fingerprint) {
        if fp1 == fp2 {
            return true;
        }
    }

    false
}

pub fn parse_pfx_certificate(
    pfx_data: Vec<u8>,
    password: Option<String>,
) -> Result<CertificateChainInfo, String> {
    use openssl::pkcs12::Pkcs12;

    if pfx_data.is_empty() {
        return Err("PFX文件内容不能为空".to_string());
    }

    let password_str = password.as_deref().unwrap_or("");

    // 解析PFX文件
    let pkcs12 = Pkcs12::from_der(&pfx_data).map_err(|e| format!("无效的PFX文件格式: {}", e))?;

    let parsed = pkcs12.parse2(password_str).map_err(|e| {
        if password.is_none() {
            // PKCS12 的 MAC 口令与加密口令一致：空密码解析失败基本可断定文件受密码保护
            // （无密码的 PFX 用空口令即可通过 MAC 校验）
            "该PFX文件受密码保护，请输入密码后重新解析".to_string()
        } else {
            format!("PFX文件解析失败: {}。可能原因：密码错误或PFX文件损坏", e)
        }
    })?;

    let mut cert_ders = Vec::new();

    // 处理主证书
    if let Some(cert) = parsed.cert {
        let cert_der = cert.to_der().map_err(|e| format!("证书转换失败: {}", e))?;
        cert_ders.push(cert_der);
    }

    // 处理CA证书链
    if let Some(ca_certs) = parsed.ca {
        for cert in ca_certs {
            let cert_der = cert
                .to_der()
                .map_err(|e| format!("CA证书转换失败: {}", e))?;
            cert_ders.push(cert_der);
        }
    }

    if cert_ders.is_empty() {
        return Err("未在PFX文件中找到任何证书".to_string());
    }

    // 先解析全部证书，链级别判定需要完整的证书集合作为上下文
    // （X509Certificate 借用 DER 数据，cert_ders 需在证书使用期间保活）
    let x509_certs: Vec<X509Certificate> = cert_ders
        .iter()
        .enumerate()
        .map(|(index, der)| {
            X509Certificate::from_der(der)
                .map(|(_, cert)| cert)
                .map_err(|e| format!("第{}个证书解析失败: {}", index + 1, e))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let certificates = x509_certs
        .iter()
        .map(|cert| parse_certificate(cert, &x509_certs))
        .collect::<Result<Vec<_>, String>>()?;

    // 去重、分析证书链，并检测输入的段落顺序（顺序错误时生成修正后的 PEM）
    Ok(finalize_certificate_chain(&certificates, &cert_ders))
}

pub fn parse_pem_certificate(pem_content: String) -> Result<CertificateChainInfo, String> {
    // 清理PEM内容
    let cleaned_content = pem_content
        .replace("\r\n", "\n")
        .replace("\r", "\n")
        .trim()
        .to_string();

    // 验证PEM格式 - 更严格的检查
    if !cleaned_content.contains("-----BEGIN CERTIFICATE-----")
        || !cleaned_content.contains("-----END CERTIFICATE-----")
    {
        return Err("无效的PEM证书格式：缺少正确的BEGIN/END标记".to_string());
    }

    // 检查是否包含有效的Base64内容
    let lines: Vec<&str> = cleaned_content.lines().collect();
    let mut in_cert = false;
    let mut has_valid_content = false;

    for line in &lines {
        let line = line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            in_cert = true;
            continue;
        }
        if line == "-----END CERTIFICATE-----" {
            in_cert = false;
            continue;
        }
        if in_cert && !line.is_empty() {
            has_valid_content = true;
            break;
        }
    }

    if !has_valid_content {
        return Err("PEM证书内容为空或格式错误".to_string());
    }

    // 使用x509-parser解析多个证书
    let mut pem_contents = Vec::new();

    for pem_result in Pem::iter_from_buffer(cleaned_content.as_bytes()) {
        let pem = match pem_result {
            Ok(pem) => pem,
            Err(e) => return Err(format!("PEM解析失败: {}", e)),
        };

        if pem.label == "CERTIFICATE" {
            // 克隆PEM内容以避免生命周期问题
            let contents = pem.contents.clone();
            pem_contents.push(contents);
        }
    }

    if pem_contents.is_empty() {
        return Err("未找到有效的证书".to_string());
    }

    // 先解析全部证书，链级别判定需要完整的证书集合作为上下文
    // （X509Certificate 借用 DER 数据，pem_contents 需在证书使用期间保活）
    let x509_certs: Vec<X509Certificate> = pem_contents
        .iter()
        .enumerate()
        .map(|(index, contents)| {
            X509Certificate::from_der(contents)
                .map(|(_, cert)| cert)
                .map_err(|e| format!("第{}个证书解析失败: {}", index + 1, e))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let certificates = x509_certs
        .iter()
        .map(|cert| parse_certificate(cert, &x509_certs))
        .collect::<Result<Vec<_>, String>>()?;

    // 去重、分析证书链，并检测输入的段落顺序（顺序错误时生成修正后的 PEM）
    Ok(finalize_certificate_chain(&certificates, &pem_contents))
}

fn parse_certificate(
    cert: &X509Certificate,
    all_certs: &[X509Certificate],
) -> Result<CertificateInfo, String> {
    // 解析主题
    let subject = parse_name(&cert.subject)?;

    // 解析颁发者
    let issuer = parse_name(&cert.issuer)?;

    // 获取有效期信息
    let not_before = cert.validity.not_before.to_datetime();
    let not_after = cert.validity.not_after.to_datetime();

    // 计算剩余天数
    let now = OffsetDateTime::now_utc();
    let duration = not_after - now;
    let days_until_expiry = duration.whole_days();

    let validity = ValidityInfo {
        not_before: not_before
            .format(&::time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| not_before.to_string()),
        not_after: not_after
            .format(&::time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| not_after.to_string()),
        days_until_expiry,
    };

    // 序列号 - 移除冒号分隔符
    let serial_bytes = cert.tbs_certificate.serial.to_bytes_be();
    let serial_number = hex::encode(&serial_bytes).to_uppercase();

    // 签名算法 - 显示用户友好的名称
    let signature_algorithm = match cert.signature_algorithm.algorithm.to_string().as_str() {
        "1.2.840.113549.1.1.11" => "SHA256WithRSA".to_string(),
        "1.2.840.113549.1.1.5" => "SHA1WithRSA".to_string(),
        "1.2.840.113549.1.1.4" => "MD5WithRSA".to_string(),
        "1.2.840.113549.1.1.13" => "SHA512WithRSA".to_string(),
        "1.2.840.113549.1.1.12" => "SHA384WithRSA".to_string(),
        "1.2.840.10045.4.3.2" => "ECDSAWithSHA256".to_string(),
        "1.2.840.10045.4.3.3" => "ECDSAWithSHA384".to_string(),
        "1.2.840.10045.4.3.4" => "ECDSAWithSHA512".to_string(),
        "1.2.840.10045.4.1" => "ECDSAWithSHA1".to_string(),
        "1.3.101.112" => "Ed25519".to_string(),
        "1.2.840.10040.4.3" => "DSAWithSHA1".to_string(),
        "2.16.840.1.101.3.4.3.1" => "DSAWithSHA224".to_string(),
        "2.16.840.1.101.3.4.3.2" => "DSAWithSHA256".to_string(),
        _ => cert.signature_algorithm.algorithm.to_id_string(),
    };

    // 公钥信息
    let public_key_info = parse_public_key(&cert.tbs_certificate.subject_pki)?;

    // 提取域名信息
    let sans = extract_sans(cert)?;

    // 扩展信息
    let extensions = parse_extensions(cert);

    // 确定证书链级别（需要完整的证书集合作为上下文）
    let chain_level = determine_chain_level(cert, all_certs);

    // 多路径构建所需的原生 DN / CA 标记
    let (is_ca, path_len) = ca_and_path_len(cert);
    let subject_raw = cert.subject().as_raw().to_vec();
    let issuer_raw = cert.issuer().as_raw().to_vec();

    // 计算指纹
    let sha1_fingerprint = Some(calculate_sha1_fingerprint(cert)?);
    let sha256_fingerprint = Some(calculate_sha256_fingerprint(cert)?);

    // 确定证书类型和品牌
    let certificate_type = determine_certificate_type(cert);
    let brand = determine_certificate_brand(cert);

    Ok(CertificateInfo {
        subject,
        issuer,
        validity,
        serial_number,
        signature_algorithm,
        public_key_info,
        extensions,
        sans,
        chain_level,
        certificate_type,
        brand,
        sha1_fingerprint,
        sha256_fingerprint,
        subject_raw,
        issuer_raw,
        is_ca,
        path_len,
    })
}

fn parse_name(name: &x509_parser::x509::X509Name) -> Result<HashMap<String, String>, String> {
    let mut result = HashMap::new();

    // Pre-define OIDs for comparison
    let cn_oid = Oid::from(&[2, 5, 4, 3]).unwrap();
    let o_oid = Oid::from(&[2, 5, 4, 10]).unwrap();
    let ou_oid = Oid::from(&[2, 5, 4, 11]).unwrap();
    let c_oid = Oid::from(&[2, 5, 4, 6]).unwrap();
    let st_oid = Oid::from(&[2, 5, 4, 8]).unwrap();
    let l_oid = Oid::from(&[2, 5, 4, 7]).unwrap();
    let email_oid = Oid::from(&[1, 2, 840, 113549, 1, 9, 1]).unwrap();

    for rdn in name.iter() {
        for attr in rdn.iter() {
            let key = if attr.attr_type() == &cn_oid {
                "通用名称 (CN)"
            } else if attr.attr_type() == &o_oid {
                "组织名称 (O)"
            } else if attr.attr_type() == &ou_oid {
                "组织单位 (OU)"
            } else if attr.attr_type() == &c_oid {
                "国家 (C)"
            } else if attr.attr_type() == &st_oid {
                "省份 (ST)"
            } else if attr.attr_type() == &l_oid {
                "城市 (L)"
            } else if attr.attr_type() == &email_oid {
                "邮箱地址"
            } else {
                continue;
            };

            let value = attr.as_str().unwrap_or("").to_string();

            result.insert(key.to_string(), value);
        }
    }

    Ok(result)
}

fn parse_public_key(
    public_key: &x509_parser::x509::SubjectPublicKeyInfo,
) -> Result<PublicKeyInfo, String> {
    let rsa_oid = Oid::from(&[1, 2, 840, 113549, 1, 1, 1]).unwrap();
    let ecc_oid = Oid::from(&[1, 2, 840, 10045, 2, 1]).unwrap();
    let dsa_oid = Oid::from(&[1, 2, 840, 10040, 4, 1]).unwrap();
    let ed25519_oid = Oid::from(&[1, 3, 101, 112]).unwrap();

    let key_type = if public_key.algorithm.algorithm == rsa_oid {
        "RSA"
    } else if public_key.algorithm.algorithm == ecc_oid {
        "ECC"
    } else if public_key.algorithm.algorithm == dsa_oid {
        "DSA"
    } else if public_key.algorithm.algorithm == ed25519_oid {
        "Ed25519"
    } else {
        "未知"
    }
    .to_string();

    let key_size = public_key.parsed().map(|pk| pk.key_size()).unwrap_or(0) as u32;

    // 算法名称 - 使用用户友好的名称而不是OID
    let algorithm = if public_key.algorithm.algorithm == rsa_oid {
        "RSA Encryption".to_string()
    } else if public_key.algorithm.algorithm == ecc_oid {
        "Elliptic Curve Public Key".to_string()
    } else if public_key.algorithm.algorithm == dsa_oid {
        "DSA Public Key".to_string()
    } else if public_key.algorithm.algorithm == ed25519_oid {
        "Ed25519 Public Key".to_string()
    } else {
        // 对于其他算法，尝试提供更友好的名称
        match public_key.algorithm.algorithm.to_string().as_str() {
            "1.2.840.113549.1.1.1" => "RSA Encryption".to_string(),
            "1.2.840.10045.2.1" => "Elliptic Curve Public Key".to_string(),
            "1.2.840.10040.4.1" => "DSA Public Key".to_string(),
            "1.3.101.112" => "Ed25519 Public Key".to_string(),
            "1.3.101.113" => "Ed448 Public Key".to_string(),
            _ => "Public Key Algorithm".to_string(),
        }
    };

    Ok(PublicKeyInfo {
        key_type,
        key_size: if key_size > 0 { Some(key_size) } else { None },
        algorithm,
    })
}

fn extract_sans(cert: &X509Certificate) -> Result<Vec<String>, String> {
    let mut sans = Vec::new();

    // 从Subject获取Common Name
    if let Some(cn) = cert.subject().iter_common_name().next() {
        if let Ok(cn_str) = cn.as_str() {
            sans.push(cn_str.to_string());
        }
    }

    // 从Subject Alternative Name扩展中提取
    let san_oid = Oid::from(&[2, 5, 29, 17]).unwrap();
    if let Some(san_extension) = cert.extensions().iter().find(|ext| {
        ext.oid == san_oid // SAN OID
    }) {
        if let ParsedExtension::SubjectAlternativeName(san) = san_extension.parsed_extension() {
            for name in &san.general_names {
                match name {
                    GeneralName::DNSName(dns) => {
                        if !dns.is_empty() {
                            sans.push(dns.to_string());
                        }
                    }
                    GeneralName::IPAddress(ip) if !ip.is_empty() => {
                        let ip_str = match ip.len() {
                            4 => {
                                // IPv4
                                format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
                            }
                            16 => {
                                // IPv6 - 改进格式化
                                let mut ip_str = String::new();
                                for i in (0..16).step_by(2) {
                                    if i > 0 {
                                        ip_str.push(':');
                                    }
                                    let part = ((ip[i] as u16) << 8) | (ip[i + 1] as u16);
                                    ip_str.push_str(&format!("{:x}", part));
                                }
                                ip_str
                            }
                            _ => format!("{:?}", ip),
                        };
                        sans.push(ip_str);
                    }
                    _ => {}
                }
            }
        }
    }

    // 去重
    sans.sort();
    sans.dedup();

    Ok(sans)
}

fn parse_extensions(cert: &X509Certificate) -> Vec<ExtensionInfo> {
    let mut extensions = Vec::new();

    // Pre-define OIDs for comparison
    let san_oid = Oid::from(&[2, 5, 29, 17]).unwrap();
    let key_usage_oid = Oid::from(&[2, 5, 29, 15]).unwrap();
    let ext_key_usage_oid = Oid::from(&[2, 5, 29, 37]).unwrap();
    let subject_key_id_oid = Oid::from(&[2, 5, 29, 14]).unwrap();
    let authority_key_id_oid = Oid::from(&[2, 5, 29, 35]).unwrap();
    let crl_dp_oid = Oid::from(&[2, 5, 29, 31]).unwrap();
    let cert_policies_oid = Oid::from(&[2, 5, 29, 32]).unwrap();
    let subject_info_access_oid = Oid::from(&[1, 3, 6, 1, 4, 1, 311, 21, 10]).unwrap();

    for ext in cert.extensions() {
        let name = if ext.oid == san_oid {
            "Subject Alternative Name"
        } else if ext.oid == key_usage_oid {
            "Key Usage"
        } else if ext.oid == ext_key_usage_oid {
            "Extended Key Usage"
        } else if ext.oid == subject_key_id_oid {
            "Subject Key Identifier"
        } else if ext.oid == authority_key_id_oid {
            "Authority Key Identifier"
        } else if ext.oid == crl_dp_oid {
            "CRL Distribution Points"
        } else if ext.oid == cert_policies_oid {
            "Certificate Policies"
        } else if ext.oid == subject_info_access_oid {
            "Subject Information Access"
        } else {
            "Unknown Extension"
        };

        let value = format!("{:?}", ext.parsed_extension());
        let critical = ext.critical;

        extensions.push(ExtensionInfo {
            name: name.to_string(),
            value,
            critical,
        });
    }

    extensions
}

// 证书链角色判定（determine_chain_level / determine_ca_chain_level / issuer_in_chain /
// has_key_cert_sign / is_self_signed / fallback_determine_chain_level）已迁移至共享模块
// tools::cert_chain_utils，由 CertificateViewer 与在线 SSL 检测工具共用同一套逻辑。

fn calculate_sha1_fingerprint(cert: &X509Certificate) -> Result<String, String> {
    // 使用CryptoUtils计算SHA1指纹
    let der_data = cert.as_ref();
    Ok(crate::utils::crypto::CryptoUtils::calculate_sha1_fingerprint(der_data))
}

fn calculate_sha256_fingerprint(cert: &X509Certificate) -> Result<String, String> {
    // 使用CryptoUtils计算SHA256指纹
    let der_data = cert.as_ref();
    Ok(crate::utils::crypto::CryptoUtils::calculate_sha256_fingerprint(der_data))
}

fn determine_certificate_type(cert: &X509Certificate) -> Option<String> {
    let issuer = cert.issuer();
    let subject = cert.subject();

    // 获取颁发者和主题信息
    let issuer_cn = issuer
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .unwrap_or("");

    let subject_o = subject
        .iter_organization()
        .next()
        .and_then(|o| o.as_str().ok())
        .unwrap_or("");

    // 基于颁发者和主题信息确定证书类型
    if issuer_cn.contains("EV") || issuer_cn.contains("Extended Validation") {
        return Some("EV".to_string());
    }

    if !subject_o.is_empty() && !subject_o.contains("Unknown") {
        return Some("OV".to_string());
    }

    // 基于常见CA的默认类型
    if issuer_cn.contains("Let's Encrypt") {
        return Some("DV".to_string());
    }

    Some("DV".to_string())
}

fn determine_certificate_brand(cert: &X509Certificate) -> Option<String> {
    let issuer = cert.issuer();

    // 获取颁发者通用名称和组织名称
    let issuer_cn = issuer
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .unwrap_or("")
        .to_lowercase();

    let issuer_o = issuer
        .iter_organization()
        .next()
        .and_then(|o| o.as_str().ok())
        .unwrap_or("")
        .to_lowercase();

    // 组合颁发者信息进行匹配
    let issuer_info = format!("{} {}", issuer_cn, issuer_o);

    // 基于颁发者确定证书品牌 - 更全面的品牌识别
    let brand = if issuer_info.contains("digicert") {
        "DigiCert"
    } else if issuer_info.contains("globalsign") {
        "GlobalSign"
    } else if issuer_info.contains("let's encrypt") || issuer_info.contains("letsencrypt") {
        "Let's Encrypt"
    } else if issuer_info.contains("sectigo") || issuer_info.contains("comodo") {
        "Sectigo"
    } else if issuer_info.contains("amazon") || issuer_info.contains("aws") {
        "Amazon Trust Services"
    } else if issuer_info.contains("google") || issuer_info.contains("gts") {
        "Google Trust Services"
    } else if issuer_info.contains("microsoft") {
        "Microsoft"
    } else if issuer_info.contains("apple") {
        "Apple"
    } else if issuer_info.contains("entrust") {
        "Entrust"
    } else if issuer_info.contains("godaddy") {
        "GoDaddy"
    } else if issuer_info.contains("rapidssl") {
        "RapidSSL"
    } else if issuer_info.contains("thawte") {
        "Thawte"
    } else if issuer_info.contains("verisign") {
        "VeriSign"
    } else if issuer_info.contains("symantec") {
        "Symantec"
    } else if issuer_info.contains("geotrust") {
        "GeoTrust"
    } else if issuer_info.contains("trustwave") {
        "Trustwave"
    } else if issuer_info.contains("ssl.com") {
        "SSL.com"
    } else if issuer_info.contains("buypass") {
        "Buypass"
    } else if issuer_info.contains("certum") {
        "Certum"
    } else if issuer_info.contains("startcom") || issuer_info.contains("startssl") {
        "StartCom"
    } else if issuer_info.contains("wosign") {
        "WoSign"
    } else if issuer_info.contains("cfca") {
        "CFCA"
    } else if issuer_info.contains("trustasia") {
        "TrustAsia"
    } else if issuer_info.contains("zerossl") {
        "ZeroSSL"
    } else if issuer_info.contains("cloudflare") {
        "Cloudflare"
    } else if issuer_info.contains("fastly") {
        "Fastly"
    } else if issuer_info.contains("baltimore") {
        "Baltimore CyberTrust"
    } else if issuer_info.contains("identrust") {
        "IdenTrust"
    } else {
        "Unknown"
    };

    Some(brand.to_string())
}

/// 输入证书集合（保持输入顺序）分析：构建单链 + 顺序检测 + 链完整性判定。
/// ders_in_input_order 与 cert_infos 同序，用于生成顺序修正 PEM
fn analyze_certificate_chain(
    cert_infos: &[CertificateInfo],
    ders_in_input_order: &[Vec<u8>],
) -> CertificateChainInfo {
    // 单链构建（证书查看器离线使用：只使用文件内的证书，不做信任库匹配）
    let inputs: Vec<PathInput> = cert_infos
        .iter()
        .map(|cert| PathInput {
            subject: &cert.subject_raw,
            issuer: &cert.issuer_raw,
            ca: cert.is_ca,
            path_len: cert.path_len,
        })
        .collect();
    let chain = build_chain(&inputs, |_| None);

    // 序列号 → DER（输入顺序全集，供修正 PEM 重排取材）
    let der_by_serial: HashMap<&str, &Vec<u8>> = cert_infos
        .iter()
        .zip(ders_in_input_order.iter())
        .map(|(cert, der)| (cert.serial_number.as_str(), der))
        .collect();

    // 部署规范②：输入中所有终端证书应排在所有 CA 证书之前
    let first_ca = cert_infos.iter().position(|cert| cert.is_ca);
    let leaf_before_ca = match first_ca {
        Some(first) => cert_infos[first..].iter().all(|cert| cert.is_ca),
        None => true,
    };

    // 顺序检测（单链）
    let order_check = chain
        .as_ref()
        .map(|chain| build_order_check(chain, cert_infos, &der_by_serial, leaf_before_ca));

    // 输出证书顺序：链（终端在前）+ 链外的其余证书（保持输入顺序）
    let chain_nodes: Vec<usize> = chain
        .as_ref()
        .map(|chain| chain.nodes.clone())
        .unwrap_or_default();
    let mut certificates: Vec<CertificateInfo> =
        chain_nodes.iter().map(|&i| cert_infos[i].clone()).collect();
    for (i, cert) in cert_infos.iter().enumerate() {
        if !chain_nodes.contains(&i) {
            certificates.push(cert.clone());
        }
    }

    // 链完整性判定与缺失证书信息
    let mut missing_certificates: Vec<MissingCertificateInfo> = Vec::new();
    let mut missing_ca_info = None;
    let mut ca_download_urls = Vec::new();
    if let Some(chain) = chain.as_ref().filter(|chain| !chain.complete) {
        let last = &cert_infos[*chain.nodes.last().expect("链节点非空")];
        let missing_name = display_name(&last.issuer).unwrap_or_else(|| "未知CA".to_string());
        let leaf_end = !last.is_ca;
        missing_certificates.push(MissingCertificateInfo {
            subject_name: missing_name.clone(),
            issuer_name: "未知".to_string(),
            certificate_type: if leaf_end {
                "中间CA或根CA".to_string()
            } else {
                "根CA或上级中间CA".to_string()
            },
            chain_level: if leaf_end { 1 } else { last.chain_level + 1 },
            description: if leaf_end {
                format!("缺少颁发终端证书的CA: {}", missing_name)
            } else {
                format!("缺少颁发证书的CA: {}", missing_name)
            },
        });
        missing_ca_info = Some(format!("证书链不完整：缺少上级CA证书（{}）", missing_name));
        ca_download_urls = suggest_ca_download_urls(last);
    }

    let is_full_chain = chain.as_ref().is_some_and(|chain| chain.complete);
    let chain_status = match chain.as_ref() {
        Some(chain) => single_path_status(chain, cert_infos),
        None => "未识别到证书链".to_string(),
    };

    CertificateChainInfo {
        certificates,
        missing_certificates,
        is_full_chain,
        chain_status,
        ca_download_urls,
        missing_ca_info,
        order_check,
    }
}

/// 单链的链状态文案（沿用历史措辞口径）
fn single_path_status(chain: &Chain, cert_infos: &[CertificateInfo]) -> String {
    let has_leaf = !cert_infos[chain.nodes[0]].is_ca;
    match &chain.terminal {
        PathTerminal::SelfSignedRoot => {
            if chain.nodes.len() == 1 {
                "完整证书链：自签名根证书".to_string()
            } else if has_leaf && chain.nodes.len() == 2 {
                "完整证书链：终端证书由根CA直接颁发".to_string()
            } else if has_leaf {
                "完整证书链：包含终端证书、中间CA和根证书".to_string()
            } else {
                "CA证书链：包含中间CA和根证书".to_string()
            }
        }
        PathTerminal::TrustedRoot(_) => "完整证书链：可验证至受信任的根 CA".to_string(),
        PathTerminal::CrossSignedRoot => {
            if chain.nodes.len() == 1 {
                "根证书：交叉签名形式的根CA证书".to_string()
            } else if has_leaf {
                "完整证书链：链顶根证书为交叉签名证书，其上级根未包含在文件中，通常不影响证书验证"
                    .to_string()
            } else {
                "CA证书链：链顶根证书为交叉签名证书".to_string()
            }
        }
        PathTerminal::MissingIssuer => {
            if has_leaf {
                "不完整证书链：缺少上级CA证书".to_string()
            } else {
                "不完整CA链：缺少根CA证书".to_string()
            }
        }
    }
}

/// 从 issuer 主题映射取展示名（CN 优先，其次 O）
fn display_name(map: &HashMap<String, String>) -> Option<String> {
    for key in ["通用名称 (CN)", "组织名称 (O)"] {
        if let Some(value) = map.get(key) {
            if !value.is_empty() {
                return Some(value.clone());
            }
        }
    }
    None
}

/// 单链顺序检测：① 链各节点在输入中的位置按 终端 → 根 递增；② 终端证书在 CA 之前
fn build_order_check(
    chain: &Chain,
    cert_infos: &[CertificateInfo],
    der_by_serial: &HashMap<&str, &Vec<u8>>,
    leaf_before_ca: bool,
) -> ChainOrderCheck {
    // 规范顺序：链节点（终端 → 根）+ 链外证书（保持输入顺序附后）
    let mut expected_indices: Vec<usize> = chain.nodes.clone();
    for i in 0..cert_infos.len() {
        if !chain.nodes.contains(&i) {
            expected_indices.push(i);
        }
    }
    let expected_order: Vec<ChainOrderEntry> = expected_indices
        .iter()
        .map(|&i| chain_order_entry(&cert_infos[i]))
        .collect();
    let actual_order: Vec<ChainOrderEntry> = cert_infos.iter().map(chain_order_entry).collect();

    let increasing = chain.nodes.windows(2).all(|w| w[1] > w[0]);
    let is_correct = increasing && leaf_before_ca;

    let message = if is_correct {
        format!(
            "证书顺序符合部署规范（{}）",
            format_order_entries(&expected_order)
        )
    } else if !leaf_before_ca {
        "终端证书应排在 CA 证书之前（部署规范：终端证书在最前、根CA证书在最后）".to_string()
    } else {
        format!(
            "证书在文件中的排列不符合部署规范，正确顺序应为「{}」\
（终端证书在前、根CA证书在最后，如 Nginx/Apache 的 fullchain 文件）",
            format_order_entries(&expected_order)
        )
    };

    let corrected_pem = if is_correct {
        None
    } else {
        assemble_corrected_pem(&expected_order, der_by_serial)
    };

    ChainOrderCheck {
        is_correct,
        actual_order,
        expected_order,
        message,
        corrected_pem,
    }
}

/// 去重并分析证书集合：构建单链 + 顺序检测，
/// 顺序错误时按部署规范序（终端证书在前、根CA在最后）生成修正 PEM。
/// ders_in_input_order 需与 certificates_in_input_order 同序（提供原始 DER 用于重排）
fn finalize_certificate_chain(
    certificates_in_input_order: &[CertificateInfo],
    ders_in_input_order: &[Vec<u8>],
) -> CertificateChainInfo {
    // 去重（保留首次出现位置，维持输入顺序；重复证书共享序列号，DER 映射不受影响）
    let mut kept_indices: Vec<usize> = Vec::new();
    for (i, cert) in certificates_in_input_order.iter().enumerate() {
        let is_dup = kept_indices
            .iter()
            .any(|&j| is_duplicate_certificate(&certificates_in_input_order[j], cert));
        if !is_dup {
            kept_indices.push(i);
        }
    }
    let kept: Vec<CertificateInfo> = kept_indices
        .iter()
        .map(|&i| certificates_in_input_order[i].clone())
        .collect();
    analyze_certificate_chain(&kept, ders_in_input_order)
}

/// 按部署规范顺序将各证书的 DER 重新组装为标准 PEM 文本
fn assemble_corrected_pem(
    expected_order: &[ChainOrderEntry],
    der_by_serial: &HashMap<&str, &Vec<u8>>,
) -> Option<String> {
    let mut blocks = Vec::with_capacity(expected_order.len());
    for entry in expected_order {
        let der = der_by_serial.get(entry.serial_number.as_str())?;
        blocks.push(der_to_pem(der));
    }
    Some(blocks.join("\n"))
}

/// DER 编码的证书转标准 PEM 文本（Base64 按 64 字符换行）
fn der_to_pem(der: &[u8]) -> String {
    let encoded = general_purpose::STANDARD.encode(der);
    let mut pem = String::with_capacity(encoded.len() + encoded.len() / 64 + 64);
    pem.push_str("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 输出必为 UTF-8"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----");
    pem
}

/// 证书链角色的中文名称
fn certificate_role_name(chain_level: usize) -> &'static str {
    match chain_level {
        0 => "终端证书",
        1 => "中间CA证书",
        2 => "根CA证书",
        _ => "未知类型",
    }
}

/// 从证书信息生成顺序检测条目
fn chain_order_entry(cert: &CertificateInfo) -> ChainOrderEntry {
    let empty = String::new();
    let subject_cn = cert
        .subject
        .get("通用名称 (CN)")
        .or_else(|| cert.subject.get("组织名称 (O)"))
        .unwrap_or(&empty)
        .clone();
    ChainOrderEntry {
        role: certificate_role_name(cert.chain_level).to_string(),
        subject_cn,
        serial_number: cert.serial_number.clone(),
    }
}

/// 顺序条目的展示文本
fn format_order_entry(entry: &ChainOrderEntry) -> String {
    if entry.subject_cn.is_empty() {
        entry.role.clone()
    } else {
        format!("{}（{}）", entry.role, entry.subject_cn)
    }
}

fn format_order_entries(entries: &[ChainOrderEntry]) -> String {
    entries
        .iter()
        .map(format_order_entry)
        .collect::<Vec<_>>()
        .join(" → ")
}

fn suggest_ca_download_urls(cert: &CertificateInfo) -> Vec<String> {
    let mut urls = Vec::new();

    // 根据证书颁发者信息提供CA下载建议 - 更新和优化URL
    // 同时检查通用名称和组织名称获得更好的匹配
    let issuer_cn = cert
        .issuer
        .get("通用名称 (CN)")
        .unwrap_or(&String::new())
        .to_lowercase();
    let issuer_o = cert
        .issuer
        .get("组织名称 (O)")
        .unwrap_or(&String::new())
        .to_lowercase();
    let issuer_info = format!("{} {}", issuer_cn, issuer_o);

    if issuer_info.contains("let's encrypt") || issuer_info.contains("letsencrypt") {
        urls.push("https://letsencrypt.org/certificates/".to_string());
        urls.push("https://cert.int-x3.letsencrypt.org/".to_string());
        urls.push("https://letsencrypt.org/certs/isrgrootx1.pem".to_string());
    } else if issuer_info.contains("digicert") {
        urls.push("https://www.digicert.com/kb/digicert-root-certificates.htm".to_string());
        urls.push("https://cacerts.digicert.com/DigiCertGlobalRootCA.crt".to_string());
        urls.push("https://cacerts.digicert.com/DigiCertHighAssuranceEVRootCA.crt".to_string());
        urls.push("https://cacerts.digicert.com/DigiCertAssuredIDRootCA.crt".to_string());
    } else if issuer_info.contains("globalsign") {
        urls.push("https://www.globalsign.com/en/repository/".to_string());
        urls.push("https://secure.globalsign.com/cacert/root-r1.crt".to_string());
        urls.push("https://secure.globalsign.com/cacert/root-r3.crt".to_string());
        urls.push("https://secure.globalsign.com/cacert/gsorganizationvalsha2g2r1.crt".to_string());
    } else if issuer_info.contains("sectigo") || issuer_info.contains("comodo") {
        urls.push("https://www.sectigo.com/knowledge-base/detail/Sectigo-Intermediate-Certificates/kA03l000000vBXH".to_string());
        urls.push(
            "https://crt.sectigo.com/SectigoRSADomainValidationSecureServerCA.crt".to_string(),
        );
        urls.push(
            "https://crt.sectigo.com/SectigoRSAOrganizationValidationSecureServerCA.crt"
                .to_string(),
        );
        urls.push(
            "https://crt.sectigo.com/SectigoRSAExtendedValidationSecureServerCA.crt".to_string(),
        );
    } else if issuer_info.contains("amazon") || issuer_info.contains("aws") {
        urls.push("https://www.amazontrust.com/repository/".to_string());
        urls.push("https://www.amazontrust.com/repository/AmazonRootCA1.pem".to_string());
        urls.push("https://www.amazontrust.com/repository/AmazonRootCA2.pem".to_string());
        urls.push("https://www.amazontrust.com/repository/AmazonRootCA3.pem".to_string());
        urls.push("https://www.amazontrust.com/repository/AmazonRootCA4.pem".to_string());
    } else if issuer_info.contains("google") || issuer_info.contains("gts") {
        urls.push("https://pki.goog/repository/".to_string());
        urls.push("https://pki.goog/roots.pem".to_string());
        urls.push("https://pki.goog/gsr2/GTS1O1.crt".to_string());
        urls.push("https://pki.goog/gsr4/GTS1C3.crt".to_string());
    } else if issuer_info.contains("microsoft") {
        urls.push("https://www.microsoft.com/pki/mscorp/cps/default.htm".to_string());
        urls.push("https://www.microsoft.com/pkiops/certs/Microsoft%20RSA%20Root%20Certificate%20Authority%202017.crt".to_string());
        urls.push(
            "https://www.microsoft.com/pkiops/certs/MicRooCerAut2011_2011_03_22.crt".to_string(),
        );
    } else if issuer_info.contains("apple") {
        urls.push("https://www.apple.com/certificateauthority/".to_string());
        urls.push("https://www.apple.com/appleca/AppleIncRootCertificate.cer".to_string());
        urls.push("https://developer.apple.com/certificationauthority/AppleWWDRCA.cer".to_string());
    } else if issuer_info.contains("entrust") {
        urls.push("https://www.entrust.com/root-certificates/".to_string());
        urls.push("https://web.entrust.com/root-certificates/entrust_l1k.cer".to_string());
        urls.push("https://web.entrust.com/root-certificates/entrust_2048.cer".to_string());
    } else if issuer_info.contains("godaddy") {
        urls.push("https://certs.godaddy.com/repository/".to_string());
        urls.push("https://certificates.godaddy.com/repository/gd_bundle-g2-g1.crt".to_string());
    } else if issuer_info.contains("rapidssl") {
        urls.push("https://www.digicert.com/kb/digicert-root-certificates.htm".to_string());
        urls.push("https://cacerts.digicert.com/DigiCertGlobalRootCA.crt".to_string());
    } else if issuer_info.contains("thawte") {
        urls.push("https://www.digicert.com/kb/digicert-root-certificates.htm".to_string());
        urls.push("https://cacerts.digicert.com/ThawteRSACA2018.crt".to_string());
    } else if issuer_info.contains("geotrust") {
        urls.push("https://www.digicert.com/kb/digicert-root-certificates.htm".to_string());
        urls.push("https://cacerts.digicert.com/GeoTrustRSACA2018.crt".to_string());
    } else if issuer_info.contains("ssl.com") {
        urls.push(
            "https://www.ssl.com/how-to/ssl-com-root-and-intermediate-ca-certificate-downloads/"
                .to_string(),
        );
    } else if issuer_info.contains("buypass") {
        urls.push("https://www.buypass.com/ssl/resources/downloads".to_string());
    } else if issuer_info.contains("certum") {
        urls.push("https://www.certum.eu/certum/cert,offer_en_open-source_ca.xml".to_string());
    } else if issuer_info.contains("trustasia") {
        urls.push(
            "https://www.trustasia.com/knowledge-center/root-intermediate-certificates".to_string(),
        );
    } else if issuer_info.contains("zerossl") {
        urls.push("https://zerossl.com/downloads/".to_string());
    } else if issuer_info.contains("cloudflare") {
        urls.push(
            "https://developers.cloudflare.com/ssl/origin-configuration/origin-ca/".to_string(),
        );
    } else if issuer_info.contains("baltimore") {
        urls.push("https://cacerts.digicert.com/BaltimoreCyberTrustRoot.crt".to_string());
    } else if issuer_info.contains("identrust") {
        urls.push("https://www.identrust.com/certificates/trustid/root-download-x3".to_string());
    } else if issuer_info.contains("cfca") {
        urls.push("http://www.cfca.com.cn/".to_string());
    } else {
        // 通用CA证书资源
        urls.push("https://curl.se/docs/caextract.html".to_string());
        urls.push("https://wiki.mozilla.org/CA".to_string());
        urls.push(
            "https://ccadb-public.secure.force.com/mozilla/IncludedCACertificateReport".to_string(),
        );
    }

    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    // ===== 测试夹具：openssl 生成的合成测试链，无敏感信息 =====
    // 生成方式与证书清单见 tests/fixtures/ssl_chain/README.md。
    // 多路径场景：leaf_g2 → inter_g2 → { cross_g2 → root, root_g2 }
    //   root（自签名根，CA:TRUE 无 pathlen）
    //   └─ cross_g2（subject=DevTools Test Root G2，由 root 交叉签发，CA:TRUE 无 pathlen）
    //       └─ inter_g2（G2 中间 CA，CA:TRUE pathlen:0）
    //           └─ leaf_g2（终端证书，CA:FALSE）
    //   root_g2（自签名根，与 cross_g2 同 subject DN，CA:TRUE 无 pathlen）
    // 另有 inter（由 root 直接签发的普通中间 CA，pathlen:0）与 leaf 用于单链 / 不完整链场景
    const ROOT_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/root.pem");
    const INTER_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/inter.pem");
    const LEAF_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/leaf.pem");
    const CROSS_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/cross_g2.pem");
    const INTER_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/inter_g2.pem");
    const LEAF_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/leaf_g2.pem");
    const ROOT_G2_PEM: &str = include_str!("../../tests/fixtures/ssl_chain/root_g2.pem");

    /// 解析单个 PEM 证书。DER 数据被故意泄漏（'static），
    /// 以绕过 X509Certificate 对 DER 缓冲区的借用约束，仅用于测试
    fn fixture_cert(pem_text: &str) -> X509Certificate<'static> {
        let (pem, _) = Pem::read(std::io::Cursor::new(pem_text)).expect("PEM 解析失败");
        let der: &'static [u8] = Box::leak(pem.contents.into_boxed_slice());
        X509Certificate::from_der(der).expect("证书解析失败").1
    }

    fn parse_chain(pems: &[&str]) -> CertificateChainInfo {
        let combined = pems.concat();
        parse_pem_certificate(combined).expect("证书链解析失败")
    }

    fn level_of_cn(chain: &CertificateChainInfo, cn: &str) -> usize {
        chain
            .certificates
            .iter()
            .find(|cert| {
                cert.subject
                    .get("通用名称 (CN)")
                    .map(|value| value == cn)
                    .unwrap_or(false)
            })
            .expect("证书链中未找到指定证书")
            .chain_level
    }

    fn order_check(chain: &CertificateChainInfo) -> &ChainOrderCheck {
        chain.order_check.as_ref().expect("应提供顺序检测结果")
    }

    #[test]
    fn test_cross_signed_root_chain_is_complete() {
        // leaf_g2 + G2中间CA + 交叉签名根：链顶无 pathlen 的非自签名 CA 视为交叉签名根
        let chain = parse_chain(&[LEAF_G2_PEM, INTER_G2_PEM, CROSS_G2_PEM]);

        assert_eq!(chain.certificates.len(), 3);
        assert_eq!(level_of_cn(&chain, "g2.example.test"), 0);
        assert_eq!(level_of_cn(&chain, "DevTools Test G2 TLS CA"), 1);
        assert_eq!(level_of_cn(&chain, "DevTools Test Root G2"), 2);

        assert!(chain.is_full_chain, "chain_status: {}", chain.chain_status);
        assert!(chain.chain_status.contains("完整证书链"));
        assert!(chain.chain_status.contains("交叉签名"));
        assert!(chain.missing_certificates.is_empty());
        // 输出顺序：链（终端在前）
        assert_eq!(chain.certificates[0].chain_level, 0);
        assert_eq!(chain.certificates[2].chain_level, 2);
        let check = order_check(&chain);
        assert!(check.is_correct, "{}", check.message);
    }

    #[test]
    fn test_dual_root_uses_single_chain_with_self_signed_branch() {
        // 五证书集合：leaf_g2 → inter_g2 → { cross_g2 → root, root_g2 }
        // 单链构建只走一条链：优先经自签名根 root_g2 的分支，cross_g2/root 附在链后
        let chain = parse_chain(&[
            LEAF_G2_PEM,
            INTER_G2_PEM,
            CROSS_G2_PEM,
            ROOT_G2_PEM,
            ROOT_PEM,
        ]);

        assert!(chain.is_full_chain, "chain_status: {}", chain.chain_status);
        assert!(
            !chain.chain_status.contains("条链路径"),
            "{}",
            chain.chain_status
        );

        // 链：leaf_g2 → inter_g2 → root_g2（自签名分支），其余证书按输入顺序附后
        assert_eq!(chain.certificates.len(), 5);
        let cns: Vec<String> = chain
            .certificates
            .iter()
            .map(|c| c.subject.get("通用名称 (CN)").cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            cns,
            vec![
                "g2.example.test".to_string(),
                "DevTools Test G2 TLS CA".to_string(),
                "DevTools Test Root G2".to_string(),
                "DevTools Test Root G2".to_string(),
                "DevTools Test Root CA".to_string(),
            ]
        );
        let check = order_check(&chain);
        assert!(check.is_correct, "{}", check.message);
        assert_eq!(check.expected_order.len(), 5);
        assert_eq!(check.expected_order[0].role, "终端证书");
    }

    #[test]
    fn test_swapped_cross_cert_order_reports_error_with_correction() {
        // 交叉证书交叉签发场景下把中间CA放到交叉根之后：链位置不递增 → 顺序错误
        let chain = parse_chain(&[LEAF_G2_PEM, CROSS_G2_PEM, INTER_G2_PEM]);

        let check = order_check(&chain);
        assert!(!check.is_correct, "{}", check.message);
        assert!(
            check.message.contains("不符合部署规范"),
            "{}",
            check.message
        );

        let corrected = check.corrected_pem.clone().expect("顺序错误应提供修正 PEM");
        assert_eq!(corrected.matches("-----BEGIN CERTIFICATE-----").count(), 3);

        // 修正后的 PEM 重新解析：顺序检测应通过
        let reparsed = parse_pem_certificate(corrected).expect("修正后的 PEM 应可解析");
        assert!(order_check(&reparsed).is_correct);
    }

    #[test]
    fn test_input_order_leaf_first_is_correct() {
        // 终端 → 中间 → 根：符合部署规范（Nginx/Apache fullchain 顺序）
        let chain = parse_chain(&[LEAF_PEM, INTER_PEM, ROOT_PEM]);

        let check = order_check(&chain);
        assert!(check.is_correct, "{}", check.message);
        assert!(check.corrected_pem.is_none());
        assert_eq!(check.expected_order[0].role, "终端证书");
        // 顺序检测不影响链完整性判定
        assert!(chain.is_full_chain, "chain_status: {}", chain.chain_status);
    }

    #[test]
    fn test_input_order_reversed_reports_error_and_correction() {
        // 根 → 中间 → 终端：三段位置全部放错，应提示并给出修正后的 PEM
        let chain = parse_chain(&[ROOT_PEM, INTER_PEM, LEAF_PEM]);

        let check = order_check(&chain);
        assert!(!check.is_correct);
        // 全反序输入同时违反「终端在 CA 之前」与「链位置递增」，命中前者文案
        assert!(check.message.contains("部署规范"), "{}", check.message);
        assert_eq!(check.expected_order[0].role, "终端证书");

        // 修正后的 PEM 应包含全部 3 张证书
        let corrected = check.corrected_pem.clone().expect("应提供修正后的 PEM");
        assert_eq!(corrected.matches("-----BEGIN CERTIFICATE-----").count(), 3);

        // 用修正后的 PEM 重新解析，顺序检测应通过
        let reparsed = parse_pem_certificate(corrected).expect("修正后的 PEM 应可解析");
        assert_eq!(reparsed.certificates.len(), 3);
        assert!(order_check(&reparsed).is_correct);
    }

    #[test]
    fn test_input_order_middle_swapped_reports_error() {
        // 终端 → 根 → 中间：根与中间CA位置放错
        let chain = parse_chain(&[LEAF_PEM, ROOT_PEM, INTER_PEM]);

        let check = order_check(&chain);
        assert!(!check.is_correct);
        assert!(check.corrected_pem.is_some());
    }

    #[test]
    fn test_cross_signed_chain_leaf_first_order_correct() {
        // 交叉签名根场景下 leaf-first 输入同样应判定为顺序正确
        let chain = parse_chain(&[LEAF_G2_PEM, INTER_G2_PEM, CROSS_G2_PEM]);

        let check = order_check(&chain);
        assert!(check.is_correct, "{}", check.message);
    }

    #[test]
    fn test_broken_chain_leaf_first_order_not_flagged() {
        // 链断裂（缺少中间CA）：leaf → root 输入满足「终端在 CA 之前」，不应误报顺序错误
        let chain = parse_chain(&[LEAF_PEM, ROOT_PEM]);

        assert!(order_check(&chain).is_correct);
        // 断裂链不完整：终端缺少上级
        assert!(!chain.is_full_chain, "chain_status: {}", chain.chain_status);
    }

    #[test]
    fn test_leaf_after_ca_flags_order_error() {
        // 根 → 终端：终端证书排在 CA 之后，顺序错误
        let chain = parse_chain(&[ROOT_PEM, LEAF_PEM]);

        let check = order_check(&chain);
        assert!(!check.is_correct);
        assert!(
            check.message.contains("终端证书应排在 CA 证书之前"),
            "{}",
            check.message
        );
    }

    #[test]
    fn test_incomplete_chain_with_pathlen_intermediate_still_warns() {
        // leaf + 带 pathlen 的中间CA（发行者不在链中）仍应提示缺少上级
        let chain = parse_chain(&[LEAF_PEM, INTER_PEM]);

        assert!(!chain.is_full_chain);
        assert!(
            chain.chain_status.contains("不完整证书链"),
            "{}",
            chain.chain_status
        );
        assert!(!chain.missing_certificates.is_empty());
        assert!(!chain.ca_download_urls.is_empty());
    }

    #[test]
    fn test_intermediate_only_chain_warns_missing_root() {
        let chain = parse_chain(&[INTER_PEM]);

        assert!(!chain.is_full_chain);
        assert!(
            chain.chain_status.contains("不完整CA链：缺少根CA证书"),
            "{}",
            chain.chain_status
        );
    }

    #[test]
    fn test_self_signed_root_single_cert() {
        let chain = parse_chain(&[ROOT_PEM]);

        assert_eq!(chain.certificates[0].chain_level, 2);
        assert!(chain.is_full_chain);
        assert!(
            chain.chain_status.contains("自签名根证书"),
            "{}",
            chain.chain_status
        );
    }

    #[test]
    fn test_cross_signed_root_alone_is_root() {
        let chain = parse_chain(&[CROSS_G2_PEM]);

        assert_eq!(chain.certificates[0].chain_level, 2);
        assert!(chain.is_full_chain);
        assert!(
            chain.chain_status.contains("交叉签名"),
            "{}",
            chain.chain_status
        );
    }

    #[test]
    fn test_determine_chain_level_depends_on_context() {
        let all = vec![
            fixture_cert(ROOT_PEM),
            fixture_cert(INTER_PEM),
            fixture_cert(CROSS_G2_PEM),
            fixture_cert(LEAF_PEM),
        ];
        let (root, inter, cross_g2, leaf) = (&all[0], &all[1], &all[2], &all[3]);

        // 单张证书的上下文
        assert_eq!(determine_chain_level(root, std::slice::from_ref(root)), 2);

        // 交叉签名根单独出现：链顶 + 无 pathlen => 根 CA
        assert_eq!(
            determine_chain_level(cross_g2, std::slice::from_ref(cross_g2)),
            2
        );

        // 带 pathlen 的链顶 CA => 中间 CA（提示缺少上级）
        assert_eq!(determine_chain_level(inter, std::slice::from_ref(inter)), 1);

        assert_eq!(determine_chain_level(leaf, std::slice::from_ref(leaf)), 0);

        // 完整上下文中：发行者存在时交叉签名根是"中间 CA"
        assert_eq!(determine_chain_level(root, &all), 2);
        assert_eq!(determine_chain_level(cross_g2, &all), 1);
        assert_eq!(determine_chain_level(inter, &all), 1);
        assert_eq!(determine_chain_level(leaf, &all), 0);
    }

    #[test]
    fn test_duplicate_certificates_are_deduplicated() {
        // 重复段落（同序列号）应被去重后再做链分析
        let chain = parse_chain(&[LEAF_PEM, INTER_PEM, ROOT_PEM, INTER_PEM, LEAF_PEM]);

        assert_eq!(chain.certificates.len(), 3);
        assert!(chain.is_full_chain);
        assert!(order_check(&chain).is_correct);
    }
}
