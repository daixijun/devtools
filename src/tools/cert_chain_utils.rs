//! 证书链角色判定与多路径构建工具，由 CertificateViewer 与在线 SSL 检测工具共享。
//!
//! 角色判定分两层：
//! 1. 是否为 CA：BasicConstraints (2.5.29.19) 优先，缺失时用 KeyUsage (2.5.29.15) 的
//!    keyCertSign；两者都缺（如 v1 老证书）走启发式回退；
//! 2. 根 CA 还是中间 CA：完整 DN（DER 字节级）自签名为根；发行者存在于证书集合中为
//!    中间 CA；链顶非自签名 CA 按 pathlen 区分交叉签名根（无 pathlen）与中间 CA（有 pathlen）。
//!
//! 链构建：`build_chain` 以非 CA 证书（或未签发集合内任何证书的 CA）为起点，
//! 沿完整 DN 匹配的颁发关系向上走，只使用集合内的证书，构建一条链；终点按
//! 「自签名根 / 信任锚 / 交叉签名根 / 缺少上级」判定完整性。

use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::ParsedExtension;
use x509_parser::oid_registry::Oid;
use x509_parser::prelude::FromDer as _;
use x509_parser::x509::X509Name;

/// 链级别：0 = 终端证书，1 = 中间 CA，2 = 根 CA
pub fn determine_chain_level(cert: &X509Certificate, all_certs: &[X509Certificate]) -> usize {
    // 第一层：根据证书自身功能（Basic Constraints / Key Usage）判断是否为 CA
    // 第二层：根据在链中的位置（发行者是否在证书集合中）区分根 CA 与中间 CA
    let basic_constraints_oid = Oid::from(&[2, 5, 29, 19]).unwrap();

    if let Some(bc_ext) = cert
        .extensions()
        .iter()
        .find(|ext| ext.oid == basic_constraints_oid)
    {
        if let ParsedExtension::BasicConstraints(bc) = bc_ext.parsed_extension() {
            if !bc.ca {
                return 0; // 不是CA，终端证书
            }
            return determine_ca_chain_level(cert, all_certs, bc.path_len_constraint);
        }
    }

    // 没有 Basic Constraints 扩展时，用 Key Usage 的 keyCertSign 判断是否具有签发证书的功能
    if has_key_cert_sign(cert) {
        return determine_ca_chain_level(cert, all_certs, None);
    }

    // 既无 Basic Constraints 也无法确认 keyCertSign（如 v1 老证书），回退到启发式
    fallback_determine_chain_level(cert)
}

/// 已确认证书是 CA 后，结合链中位置与路径长度约束区分根 CA / 中间 CA
pub fn determine_ca_chain_level(
    cert: &X509Certificate,
    all_certs: &[X509Certificate],
    path_len_constraint: Option<u32>,
) -> usize {
    // 完整 DN 的 DER 字节级自签名为真根 CA
    if is_self_signed(cert) {
        return 2;
    }

    // 发行者存在于当前证书集合中，说明它上面还有签发者，是中间 CA
    if issuer_in_chain(cert, all_certs) {
        return 1;
    }

    // 位于链顶（发行者不在集合中）的非自签名 CA：
    // - 无路径长度约束：无法与交叉签名根证书区分（如 DigiCert Global Root G2 被旧根
    //   交叉签名的证书），按链顶信任锚的功能处理为根 CA
    // - 带路径长度约束：形态更接近中间 CA（根 CA 通常不设置 pathlen），
    //   保持中间 CA 并由链分析提示缺少上级证书
    match path_len_constraint {
        Some(_) => 1,
        None => 2,
    }
}

/// 提取 (是否为 CA, pathlen 约束)：BasicConstraints 优先，缺失时用 keyCertSign。
/// 两者都缺（如 v1 老证书）按非 CA 处理——自签名根在路径构建中不依赖 ca 标记。
pub fn ca_and_path_len(cert: &X509Certificate) -> (bool, Option<u32>) {
    let basic_constraints_oid = Oid::from(&[2, 5, 29, 19]).unwrap();
    if let Some(bc_ext) = cert
        .extensions()
        .iter()
        .find(|ext| ext.oid == basic_constraints_oid)
    {
        if let ParsedExtension::BasicConstraints(bc) = bc_ext.parsed_extension() {
            return (bc.ca, if bc.ca { bc.path_len_constraint } else { None });
        }
    }
    (has_key_cert_sign(cert), None)
}

/// 检查证书的发行者是否存在于当前证书集合中（完整 DN 的 DER 字节级比较）
pub fn issuer_in_chain(cert: &X509Certificate, all_certs: &[X509Certificate]) -> bool {
    let issuer_raw = cert.issuer().as_raw();
    all_certs
        .iter()
        .any(|other| other.subject().as_raw() == issuer_raw)
}

/// 检查 Key Usage 扩展中是否启用了 keyCertSign
pub fn has_key_cert_sign(cert: &X509Certificate) -> bool {
    let key_usage_oid = Oid::from(&[2, 5, 29, 15]).unwrap();
    cert.extensions()
        .iter()
        .find(|ext| ext.oid == key_usage_oid)
        .and_then(|ext| match ext.parsed_extension() {
            ParsedExtension::KeyUsage(ku) => Some(ku.key_cert_sign()),
            _ => None,
        })
        .unwrap_or(false)
}

/// 通过完整 DN 比较（DER 字节级）判断证书是否为自签名
pub fn is_self_signed(cert: &X509Certificate) -> bool {
    let subject_raw = cert.subject().as_raw();
    !subject_raw.is_empty() && subject_raw == cert.issuer().as_raw()
}

pub fn fallback_determine_chain_level(cert: &X509Certificate) -> usize {
    // v1 老证书等缺少扩展信息的回退判断
    if is_self_signed(cert) {
        return 2; // 自签名根CA
    }

    let issuer_cn = cert
        .issuer()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .unwrap_or("");

    // 简单的启发式判断
    if issuer_cn.contains("Root") || issuer_cn.contains("CA") {
        0 // 由CA颁发的证书，可能是终端证书
    } else {
        1 // 可能是中间CA
    }
}

// ---------------------------------------------------------------------------
// 单链构建
// ---------------------------------------------------------------------------

/// 单张证书参与链构建所需的最小信息（与具体证书类型解耦）。
/// subject/issuer 为带 0x30 头的完整 Name DER，做字节级比较。
#[derive(Debug, Clone, Copy)]
pub struct PathInput<'a> {
    pub subject: &'a [u8],
    pub issuer: &'a [u8],
    pub ca: bool,
    pub path_len: Option<u32>,
}

/// 链终点形态。MissingIssuer 表示链在此中断（缺少上级 CA）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathTerminal {
    /// 自签名根（完整）
    SelfSignedRoot,
    /// 发行者命中客户端信任库中的受信任根（完整）——携带锚名称
    TrustedRoot(String),
    /// 链顶非自签名 CA 且无 pathlen（按链顶信任锚的功能处理，视为完整）
    CrossSignedRoot,
    /// 缺少上级证书（不完整）
    MissingIssuer,
}

/// 一条证书链：nodes 为输入下标（终端在前），terminal 为终点形态。
#[derive(Debug, Clone)]
pub struct Chain {
    pub nodes: Vec<usize>,
    pub terminal: PathTerminal,
    pub complete: bool,
}

/// 链深度上限（防御异常构造的集合，远大于真实链深）
const MAX_DEPTH: usize = 9;

/// 构建单条证书链（只使用输入集合内的证书，不引入集合外的上级）。
///
/// 起点：非 CA 证书；集合中没有非 CA 证书时，取「未签发集合内任何证书」的 CA
/// （纯 CA 集合）。沿完整 DN 匹配的颁发关系向上走；同一 subject 存在多张证书
/// （交叉签名形态）时优先选择能走到完整性最好终点的分支。终点：
/// - 自签名 → `SelfSignedRoot`；
/// - 集合内无上级、发行者命中信任锚闭包 → `TrustedRoot`；
/// - 集合内无上级的 CA 且无 pathlen → `CrossSignedRoot`（视为完整）；
/// - 其余 → `MissingIssuer`（不完整）。
pub fn build_chain(
    inputs: &[PathInput],
    trust_anchor: impl Fn(&[u8]) -> Option<String>,
) -> Option<Chain> {
    if inputs.is_empty() {
        return None;
    }

    // 该 CA 的 subject 是否被集合内其他证书的 issuer 引用（签发过集合内证书）
    let signs_someone = |idx: usize| {
        inputs
            .iter()
            .enumerate()
            .any(|(other, input)| other != idx && input.issuer == inputs[idx].subject)
    };

    // 集合里有终端证书时，链必须从终端证书起步（缺口要如实暴露成「缺少上级」）；
    // 纯 CA 集合才从「未签发集合内任何证书」的 CA 起步
    let has_leaf = inputs.iter().any(|input| !input.ca);
    let starts: Vec<usize> = if has_leaf {
        (0..inputs.len()).filter(|&i| !inputs[i].ca).collect()
    } else {
        (0..inputs.len())
            .filter(|&i| inputs[i].ca && !signs_someone(i))
            .collect()
    };

    let mut best: Option<Chain> = None;
    for start in starts {
        let mut visited = vec![false; inputs.len()];
        visited[start] = true;
        let chain = walk(inputs, &trust_anchor, vec![start], visited);
        if best.as_ref().is_none_or(|b| rank(&chain) < rank(b)) {
            best = Some(chain);
        }
    }
    best
}

/// 从 nodes 末端继续向上走；visited 按节点下标防环
fn walk(
    inputs: &[PathInput],
    trust_anchor: &impl Fn(&[u8]) -> Option<String>,
    nodes: Vec<usize>,
    visited: Vec<bool>,
) -> Chain {
    let cur = *nodes.last().expect("链节点非空");
    let input = &inputs[cur];

    // 终点 1：自签名根
    if !input.subject.is_empty() && input.subject == input.issuer {
        return Chain {
            nodes,
            terminal: PathTerminal::SelfSignedRoot,
            complete: true,
        };
    }

    // 集合内上级（完整 DN 匹配）；同一 subject 可能有多张证书（交叉签名形态），
    // 逐个尝试并取完整性最好的分支
    let parents: Vec<usize> = (0..inputs.len())
        .filter(|&parent| {
            !visited[parent]
                && !inputs[parent].subject.is_empty()
                && inputs[parent].subject == input.issuer
        })
        .collect();
    if !parents.is_empty() && nodes.len() < MAX_DEPTH {
        let mut best: Option<Chain> = None;
        for parent in parents {
            let mut next_nodes = nodes.clone();
            next_nodes.push(parent);
            let mut next_visited = visited.clone();
            next_visited[parent] = true;
            let chain = walk(inputs, trust_anchor, next_nodes, next_visited);
            if best.as_ref().is_none_or(|b| rank(&chain) < rank(b)) {
                best = Some(chain);
            }
        }
        return best.expect("候选上级非空");
    }

    // 终点 2：集合内无上级，发行者命中信任锚
    if let Some(anchor) = trust_anchor(input.issuer) {
        return Chain {
            nodes,
            terminal: PathTerminal::TrustedRoot(anchor),
            complete: true,
        };
    }

    // 终点 3：链顶判定（与 determine_ca_chain_level 一致）
    if input.ca && input.path_len.is_none() {
        Chain {
            nodes,
            terminal: PathTerminal::CrossSignedRoot,
            complete: true,
        }
    } else {
        Chain {
            nodes,
            terminal: PathTerminal::MissingIssuer,
            complete: false,
        }
    }
}

/// 链优劣排序：完整在前；终点形态 自签名根 > 信任锚 > 交叉签名根 > 缺少上级；
/// 同形态短链在前
fn rank(chain: &Chain) -> (u8, u8, usize) {
    (
        u8::from(!chain.complete),
        match &chain.terminal {
            PathTerminal::SelfSignedRoot => 0,
            PathTerminal::TrustedRoot(_) => 1,
            PathTerminal::CrossSignedRoot => 2,
            PathTerminal::MissingIssuer => 3,
        },
        chain.nodes.len(),
    )
}

/// 在客户端信任库中按完整 DN（DER 字节级）查找匹配的受信任根 CA 名称。
/// 注意：webpki 信任锚的 subject 是 Name SEQUENCE 的内容（0x31 开头的 RDN 序列），
/// 而 x509-parser 的 as_raw() 返回带 0x30 序列头的完整 DER，比较前需剥去外层头。
pub fn find_trust_anchor(name_raw: &[u8]) -> Option<String> {
    if name_raw.is_empty() {
        return None;
    }
    let contents = der_sequence_contents(name_raw)?;
    for anchor in webpki_roots::TLS_SERVER_ROOTS {
        if anchor.subject.as_ref() == contents {
            // 信任锚数据缺少外层 SEQUENCE 头，补全后再解析出可读名称
            let full_der = wrap_in_sequence(anchor.subject.as_ref());
            return match X509Name::from_der(&full_der) {
                Ok((_, name)) => Some(name.to_string()),
                Err(_) => Some(crate::i18n::t("未知受信任根 CA").to_string()),
            };
        }
    }
    None
}

/// 取 DER SEQUENCE 的内容字节（剥去 tag + length 头）
fn der_sequence_contents(raw: &[u8]) -> Option<&[u8]> {
    if raw.len() < 2 || raw[0] != 0x30 {
        return None;
    }
    if raw[1] < 0x80 {
        raw.get(2..)
    } else {
        let len_bytes = (raw[1] & 0x7F) as usize;
        raw.get(2 + len_bytes..)
    }
}

/// 给内容字节补上 DER SEQUENCE 头（用于解析 webpki 信任锚的 subject）
fn wrap_in_sequence(contents: &[u8]) -> Vec<u8> {
    let len = contents.len();
    let mut out = if len < 0x80 {
        vec![0x30, len as u8]
    } else if len <= 0xFF {
        vec![0x30, 0x81, len as u8]
    } else {
        vec![0x30, 0x82, (len >> 8) as u8, (len & 0xFF) as u8]
    };
    out.extend_from_slice(contents);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 纯字节 PathInput 构造：subject_id 决定 subject DN 字节；
    // issuer_of = None 表示自签名（issuer = subject），Some(up) 表示 issuer DN 指向
    // subject_id 为 up 的证书（可指向集合外的编号）。同 subject DN 的多张证书
    // （交叉签名根形态）用相同 subject_id 构造
    fn pin(
        subject_id: u8,
        issuer_of: Option<u8>,
        ca: bool,
        path_len: Option<u32>,
    ) -> PathInput<'static> {
        let subject: &'static [u8] = Box::leak(vec![0xAA, subject_id].into_boxed_slice());
        let issuer: &'static [u8] = match issuer_of {
            Some(up) => Box::leak(vec![0xAA, up].into_boxed_slice()),
            None => subject,
        };
        PathInput {
            subject,
            issuer,
            ca,
            path_len,
        }
    }

    #[test]
    fn test_dual_root_prefers_self_signed_branch() {
        // leaf → inter → { cross(同 subject DN、由集合外根交叉签发), selfroot(自签名) }
        // 交叉证书为同一集合内的冗余分支：单链构建优先走到自签名根的分支
        let leaf = pin(1, Some(2), false, None);
        let inter = pin(2, Some(3), true, Some(0));
        let cross = pin(3, Some(4), true, None); // subject=RootG2, issuer=旧根（不在集合）
        let selfroot = pin(3, None, true, None); // subject=RootG2, 自签名
        let inputs = [leaf, inter, cross, selfroot];

        let chain = build_chain(&inputs, |_| None).expect("应构建出链");
        assert!(chain.complete);
        assert_eq!(chain.nodes, vec![0, 1, 3]);
        assert_eq!(chain.terminal, PathTerminal::SelfSignedRoot);
    }

    #[test]
    fn test_cross_signed_root_terminal() {
        // 链顶非自签名 CA 且无 pathlen → CrossSignedRoot（完整）
        let leaf = pin(1, Some(2), false, None);
        let inter = pin(2, Some(3), true, Some(0));
        let cross = pin(3, Some(9), true, None); // issuer 指向集合外
        let inputs = [leaf, inter, cross];

        let chain = build_chain(&inputs, |_| None).expect("应构建出链");
        assert!(chain.complete);
        assert_eq!(chain.nodes, vec![0, 1, 2]);
        assert_eq!(chain.terminal, PathTerminal::CrossSignedRoot);
    }

    #[test]
    fn test_missing_issuer_terminal() {
        // 链顶 CA 带 pathlen → MissingIssuer（不完整）
        let leaf = pin(1, Some(2), false, None);
        let inter = pin(2, Some(9), true, Some(0));
        let inputs = [leaf, inter];

        let chain = build_chain(&inputs, |_| None).expect("应构建出链");
        assert!(!chain.complete);
        assert_eq!(chain.nodes, vec![0, 1]);
        assert_eq!(chain.terminal, PathTerminal::MissingIssuer);
    }

    #[test]
    fn test_trust_anchor_terminal_without_parent() {
        // 集合内无上级、发行者命中信任锚 → TrustedRoot（完整）
        let leaf = pin(1, Some(2), false, None);
        let inter = pin(2, Some(9), true, Some(0));
        let inputs = [leaf, inter];

        let chain = build_chain(&inputs, |issuer| {
            (issuer == inputs[1].issuer).then(|| "Anchor".to_string())
        })
        .expect("应构建出链");
        assert!(chain.complete);
        assert_eq!(chain.nodes, vec![0, 1]);
        assert_eq!(
            chain.terminal,
            PathTerminal::TrustedRoot("Anchor".to_string())
        );
    }

    #[test]
    fn test_in_set_parent_preferred_over_trust_anchor() {
        // 集合内存在上级证书时优先沿集合内链走（只用服务器/文件提供的证书）
        let leaf = pin(1, Some(2), false, None);
        let inter = pin(2, Some(3), true, Some(0));
        let cross_root = pin(3, Some(9), true, None);
        let inputs = [leaf, inter, cross_root];

        let chain = build_chain(&inputs, |issuer| {
            (issuer == inputs[2].issuer).then(|| "Anchor".to_string())
        })
        .expect("应构建出链");
        // cross_root 无集合内上级，其 issuer 命中信任锚 → 终点 TrustedRoot
        assert_eq!(chain.nodes, vec![0, 1, 2]);
        assert_eq!(
            chain.terminal,
            PathTerminal::TrustedRoot("Anchor".to_string())
        );
    }

    #[test]
    fn test_dn_cycle_is_bounded() {
        // 两张互指 DN 的非 CA 证书：visited 防环，不 panic、链深度有限
        let a = pin(1, Some(2), false, None);
        let b = pin(2, Some(1), false, None);
        let inputs = [a, b];

        let chain = build_chain(&inputs, |_| None).expect("应构建出链");
        assert!(!chain.complete);
        assert_eq!(chain.nodes.len(), 2);
        assert!(chain.nodes.len() <= MAX_DEPTH);
    }

    #[test]
    fn test_ca_only_collection_starts_from_toplevel_ca() {
        // 纯 CA 集合（root 签发 inter）：起点为「未签发集合内任何证书」的 inter，
        // 沿颁发关系可达自签名根，链完整
        let root = pin(1, None, true, None);
        let inter = pin(2, Some(1), true, Some(0));
        let inputs = [root, inter];

        let chain = build_chain(&inputs, |_| None).expect("应构建出链");
        assert_eq!(chain.nodes, vec![1, 0]);
        assert!(chain.complete);
        assert_eq!(chain.terminal, PathTerminal::SelfSignedRoot);
    }

    #[test]
    fn test_find_trust_anchor_rejects_empty_and_garbage() {
        assert!(find_trust_anchor(&[]).is_none());
        assert!(find_trust_anchor(&[0xFF, 0x00]).is_none());
    }
}
