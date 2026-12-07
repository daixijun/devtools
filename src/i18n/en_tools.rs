//! EN 词条：业务层（tools/）产生的展示文案。
//!
//! 首批覆盖 ssl_checker：安全发现项（名称/描述/证据/修复建议）、证书链
//! 校验错误、握手验证问题、评分说明与连接错误。动态句子 key 带 `{}` 槽位，
//! 经 `tf()` 按顺序填充（槽位数须与实参数一致）。

/// 业务层文案词条表。
pub const EN_TOOLS: &[(&str, &str)] = &[
    // ---- 连接错误 ----
    ("域名不能为空", "Domain name cannot be empty"),
    ("无效的域名", "Invalid domain name"),
    ("TCP 连接失败: {}", "TCP connection failed: {}"),
    ("TCP 连接超时（10 秒）", "TCP connection timed out (10s)"),
    ("TLS 握手超时（10 秒）", "TLS handshake timed out (10s)"),
    ("TLS 连接失败: {}", "TLS connection failed: {}"),
    ("未找到证书", "No certificate found"),
    // ---- 握手验证问题（DiagnosticsCertVerifier）----
    ("证书已过期", "Certificate has expired"),
    ("证书尚未生效", "Certificate is not yet valid"),
    (
        "证书链无法锚定到受信任的根 CA（自签名或非公认 CA 签发）",
        "Certificate chain cannot be anchored to a trusted root CA (self-signed or issued by an untrusted CA)",
    ),
    (
        "证书不包含当前访问的域名（SAN 不匹配）",
        "Certificate does not cover the requested domain (SAN mismatch)",
    ),
    ("证书已被吊销", "Certificate has been revoked"),
    ("证书包含未被处理的 critical 扩展", "Certificate contains an unhandled critical extension"),
    (
        "证书链包含不受支持或已弃用的签名算法（如 SHA-1）",
        "Certificate chain contains an unsupported or deprecated signature algorithm (e.g. SHA-1)",
    ),
    (
        "证书用途（Extended Key Usage）不包含服务器认证",
        "Certificate purpose (Extended Key Usage) does not include server authentication",
    ),
    (
        "证书签名无法通过其颁发者公钥验证",
        "Certificate signature cannot be verified with its issuer's public key",
    ),
    ("证书验证失败", "Certificate verification failed"),
    ("{}；标准验证错误：{}", "{}; standard verification error: {}"),
    (
        "TLS 1.2 握手签名验证失败；标准验证错误：{}",
        "TLS 1.2 handshake signature verification failed; standard verification error: {}",
    ),
    (
        "TLS 1.3 握手签名验证失败；标准验证错误：{}",
        "TLS 1.3 handshake signature verification failed; standard verification error: {}",
    ),
    // ---- 证书链校验 ----
    ("解析证书 {} 时出错: {}", "Failed to parse certificate {}: {}"),
    (
        "证书链中断: {} 的颁发者与 {} 的主体不匹配",
        "Broken certificate chain: issuer of {} does not match subject of {}",
    ),
    ("使用已弃用的SHA-1签名算法", "Uses deprecated SHA-1 signature algorithm"),
    ("RSA密钥长度过短: {} 位", "RSA key too short: {} bits"),
    ("EC密钥长度过短: {} 位", "EC key too short: {} bits"),
    ("未知受信任根 CA", "Unknown trusted root CA"),
    ("{}（服务器已发送）", "{} (sent by the server)"),
    (
        "{}（服务器未发送根证书，由客户端信任库提供，属标准配置）",
        "{} (root certificate not sent by the server; provided by the client trust store, standard configuration)",
    ),
    ("{}（未能匹配到受信任的根 CA）", "{} (no trusted root CA matched)"),
    // ---- 证书类发现 ----
    (
        "过期的证书会导致所有现代浏览器直接拒绝连接。",
        "An expired certificate is rejected outright by all modern browsers.",
    ),
    ("证书已于 {} 过期（{} 天前）", "Certificate expired on {} ({} days ago)"),
    ("有效期至 {}", "Valid until {}"),
    ("立即更换证书。建议使用 Let's Encrypt certbot 等工具实现自动化续期。",
     "Replace the certificate immediately. Consider automated renewal with Let's Encrypt certbot or similar tools."),
    ("证书即将过期", "Certificate is about to expire"),
    ("证书将在 30 天内过期，需安排续期以避免服务中断。",
     "The certificate expires within 30 days; schedule renewal to avoid service disruption."),
    ("证书将于 {} 天后过期（{}）", "Certificate expires in {} days ({})"),
    ("尽快续期证书，并配置到期监控或自动续期。",
     "Renew the certificate soon and configure expiry monitoring or automatic renewal."),
    ("使用已破解的 MD5 签名算法", "Uses the broken MD5 signature algorithm"),
    (
        "MD5 签名可被伪造（已有选择前缀碰撞的实践案例），攻击者可制作假证书。",
        "MD5 signatures can be forged (chosen-prefix collisions have been demonstrated in practice), allowing attackers to craft fake certificates.",
    ),
    ("证书签名为 {}", "Certificate signature is {}"),
    ("立即更换为 SHA-256 或更强的签名算法。",
     "Replace immediately with SHA-256 or a stronger signature algorithm."),
    ("使用已弃用的 SHA-1 签名算法", "Uses the deprecated SHA-1 signature algorithm"),
    (
        "SHA-1 已可被构造碰撞，所有主流浏览器自 2017 年起拒绝 SHA-1 证书。",
        "SHA-1 collisions can now be constructed; all major browsers have rejected SHA-1 certificates since 2017.",
    ),
    ("更换为 SHA-256 或更强的签名算法。", "Replace with SHA-256 or a stronger signature algorithm."),
    ("证书密钥长度不足", "Certificate key size is too small"),
    (
        "{} 位{}密钥不符合当前安全标准（RSA 至少 2048 位 / EC 至少 256 位）。",
        "A {}-bit {} key does not meet current security standards (RSA at least 2048 bits / EC at least 256 bits).",
    ),
    ("证书使用 {} 密钥，长度 {} 位", "Certificate uses an {} key of {} bits"),
    ("{} 密钥 {} 位", "{} key, {} bits"),
    ("更换为至少 2048 位的 RSA 密钥，推荐 3072 位以上。",
     "Replace with an RSA key of at least 2048 bits; 3072+ recommended."),
    ("更换为至少 256 位的 ECC 密钥（如 P-256）。",
     "Replace with an ECC key of at least 256 bits (e.g. P-256)."),
    // ---- 握手验证补充发现项 ----
    ("证书链不受信任", "Certificate chain is not trusted"),
    (
        "证书链无法锚定到客户端信任库中的根 CA（自签名或非公认 CA 签发），现代浏览器会直接拒绝连接。",
        "The certificate chain cannot be anchored to a root CA in the client trust store (self-signed or issued by an untrusted CA); modern browsers reject the connection outright.",
    ),
    (
        "使用受信任 CA 签发的证书；内网/自建服务可改用企业受信 CA 签发，或将根证书分发安装到客户端信任库。",
        "Use a certificate issued by a trusted CA; for internal/self-hosted services, issue via an enterprise trusted CA or distribute and install the root certificate into client trust stores.",
    ),
    ("证书域名不匹配", "Certificate domain mismatch"),
    ("证书的 SAN 不包含当前访问的域名，浏览器会直接拒绝连接。",
     "The certificate SAN does not include the requested domain; browsers reject the connection outright."),
    ("更换为覆盖该域名（含通配符）的证书，或在证书中补充对应 SAN 条目。",
     "Replace with a certificate covering the domain (including wildcards) or add the corresponding SAN entry."),
    // ---- 协议类发现 ----
    ("支持已废止的 SSL 2.0 协议", "Supports the deprecated SSL 2.0 protocol"),
    (
        "SSL 2.0 存在多个根本性设计缺陷，是 DROWN 攻击的基础，RFC 6176 已于 2011 年废止该协议。",
        "SSL 2.0 has multiple fundamental design flaws and is the basis of the DROWN attack; RFC 6176 deprecated it in 2011.",
    ),
    (
        "向服务器发送 SSL 2.0 握手探测，服务器以 SSLv2 ServerHello 应答",
        "Sent an SSL 2.0 handshake probe; the server responded with an SSLv2 ServerHello",
    ),
    (
        "完全禁用 SSL 2.0。现代服务器软件默认已移除该协议，请检查是否使用了过旧的服务器软件或代理。",
        "Disable SSL 2.0 entirely. Modern server software has removed it by default; check whether the server or proxy software is outdated.",
    ),
    ("支持已废止的 SSL 3.0 协议", "Supports the deprecated SSL 3.0 protocol"),
    (
        "SSL 3.0 受 POODLE 填充预言攻击影响，RFC 7568 已于 2015 年废止该协议。",
        "SSL 3.0 is vulnerable to the POODLE padding-oracle attack; RFC 7568 deprecated it in 2015.",
    ),
    (
        "向服务器发送 SSL 3.0 握手探测，服务器精确协商 SSL 3.0",
        "Sent an SSL 3.0 handshake probe; the server negotiated exactly SSL 3.0",
    ),
    ("完全禁用 SSL 3.0，仅保留 TLS 1.2 及以上版本。",
     "Disable SSL 3.0 entirely and keep only TLS 1.2 and above."),
    ("支持已废弃的 TLS 1.0 协议", "Supports the deprecated TLS 1.0 protocol"),
    (
        "TLS 1.0 已于 2021 年被 RFC 8996 正式废弃，主流合规标准（PCI DSS 等）均要求禁用；配合 CBC 套件时受 BEAST 影响。",
        "TLS 1.0 was formally deprecated by RFC 8996 in 2021 and major compliance standards (PCI DSS, etc.) require disabling it; with CBC suites it is vulnerable to BEAST.",
    ),
    (
        "向服务器发送 TLS 1.0 握手探测，服务器精确协商 TLS 1.0",
        "Sent a TLS 1.0 handshake probe; the server negotiated exactly TLS 1.0",
    ),
    (
        "向服务器发送 TLS 1.0 握手探测，服务器精确协商 TLS 1.0，且接受 CBC 模式套件（BEAST 利用前提）：{}",
        "Sent a TLS 1.0 handshake probe; the server negotiated exactly TLS 1.0 and accepts CBC suites (BEAST prerequisite): {}",
    ),
    ("禁用 TLS 1.0，仅保留 TLS 1.2 及以上版本。",
     "Disable TLS 1.0 and keep only TLS 1.2 and above."),
    ("支持已废弃的 TLS 1.1 协议", "Supports the deprecated TLS 1.1 protocol"),
    (
        "TLS 1.1 已于 2021 年被 RFC 8996 正式废弃，应迁移到 TLS 1.2 及以上版本。",
        "TLS 1.1 was formally deprecated by RFC 8996 in 2021; migrate to TLS 1.2 and above.",
    ),
    (
        "向服务器发送 TLS 1.1 握手探测，服务器精确协商 TLS 1.1",
        "Sent a TLS 1.1 handshake probe; the server negotiated exactly TLS 1.1",
    ),
    ("禁用 TLS 1.1，仅保留 TLS 1.2 及以上版本。",
     "Disable TLS 1.1 and keep only TLS 1.2 and above."),
    ("启用 TLS 级压缩", "TLS-level compression is enabled"),
    (
        "TLS 压缩是 CRIME 信息泄露攻击的前提，攻击者可据此恢复会话 Cookie 等明文内容。",
        "TLS compression is a prerequisite of the CRIME information-leakage attack, letting an attacker recover plaintext such as session cookies.",
    ),
    (
        "握手探测中服务器在 ServerHello 中选择了 zlib 压缩方法",
        "During handshake probing the server selected the zlib compression method in the ServerHello",
    ),
    ("禁用 TLS 压缩。Apache：SSLCompression off；Nginx：ssl_compression off。",
     "Disable TLS compression. Apache: SSLCompression off; Nginx: ssl_compression off."),
    // ---- 套件类发现 ----
    ("接受出口级（EXPORT）加密套件", "Accepts export-grade (EXPORT) cipher suites"),
    ("握手探测确认服务器接受了出口级套件：{}",
     "Handshake probe confirmed the server accepts export-grade suites: {}"),
    ("从服务器配置中移除所有 EXPORT 级加密套件，并更新 OpenSSL 到已修补版本。",
     "Remove all EXPORT-grade cipher suites from the server configuration and update OpenSSL to a patched version."),
    ("接受 RC4 加密套件", "Accepts RC4 cipher suites"),
    (
        "RC4 流密码存在多个偏差攻击（如 RC4 NOMORE），IETF 已于 RFC 7465 禁止其用于 TLS。",
        "The RC4 stream cipher has multiple bias attacks (e.g. RC4 NOMORE); RFC 7465 prohibits its use in TLS.",
    ),
    ("握手探测确认服务器接受了 RC4 套件：{}",
     "Handshake probe confirmed the server accepts RC4 suites: {}"),
    ("禁用所有 RC4 加密套件，改用 AES-GCM 或 ChaCha20-Poly1305。",
     "Disable all RC4 cipher suites and use AES-GCM or ChaCha20-Poly1305 instead."),
    ("接受 NULL 加密或匿名协商套件", "Accepts NULL-encryption or anonymous cipher suites"),
    (
        "NULL 套件不加密流量，匿名（aNULL）套件不验证服务器身份，均等同于明文通信。",
        "NULL suites do not encrypt traffic and anonymous (aNULL) suites do not authenticate the server; both are equivalent to plaintext communication.",
    ),
    ("握手探测确认服务器接受了无加密/匿名套件：{}",
     "Handshake probe confirmed the server accepts NULL/anonymous suites: {}"),
    ("禁用所有 NULL 与匿名（aNULL/anon）加密套件。",
     "Disable all NULL and anonymous (aNULL/anon) cipher suites."),
    (
        "64 位分组密码受 Sweet32 生日攻击影响，长期会话可在数小时内泄露明文内容。",
        "64-bit block ciphers are vulnerable to the Sweet32 birthday attack; long-lived sessions can leak plaintext within hours.",
    ),
    ("握手探测确认服务器接受了 64 位分组密码套件：{}",
     "Handshake probe confirmed the server accepts 64-bit block cipher suites: {}"),
    // ---- 密钥交换类发现 ----
    ("仅保留 ECDHE/DHE 密钥交换套件以启用前向保密。",
     "Keep only ECDHE/DHE key-exchange suites to enable forward secrecy."),
    // ---- 评分与建议 ----
    ("未发现封顶级安全问题", "No grade-capping security issues found"),
    ("加权得分 {}，未触发等级封顶", "Weighted score {}, no grade cap triggered"),
    ("加权得分 {}，受 {} 项发现封顶至 {}", "Weighted score {}, {} findings cap the grade to {}"),
    ("：", ": "),
    ("SSL/TLS 配置优秀，建议定期复查。",
     "Excellent SSL/TLS configuration; recheck periodically."),
    ("SSL/TLS 配置良好，仍有优化空间。",
     "Good SSL/TLS configuration with room for improvement."),
    ("SSL/TLS 配置需要改进，存在安全风险。",
     "SSL/TLS configuration needs improvement; security risks present."),
    ("SSL/TLS 配置存在严重安全风险，需要立即修复。",
     "SSL/TLS configuration has serious security risks and needs immediate remediation."),
    ("存在 Heartbleed 心跳内存泄露漏洞", "Vulnerable to the Heartbleed heartbeat memory disclosure"),
    (
        "服务器的心跳（RFC 6520）实现未校验载荷长度：声明 16384 字节却只发送 0 字节时，会把进程内存原样回显，可泄露私钥、会话票据与明文请求。",
        "The server's heartbeat (RFC 6520) implementation does not validate the payload length: when 16384 bytes are declared but 0 are sent, it echoes process memory as-is, potentially leaking private keys, session tickets and plaintext requests.",
    ),
    (
        "心跳请求声明 {} 字节载荷但实际携带 0 字节，服务器回显了 {} 字节内存数据",
        "A heartbeat request declared a {}-byte payload but carried 0 bytes; the server echoed {} bytes of memory",
    ),
    ("TLS 心跳扩展实现", "TLS heartbeat extension implementation"),
    (
        "立即升级 OpenSSL 到 1.0.1g 及以上（或发行版的安全补丁版本）并重启服务；升级前应视同私钥已泄露，升级后轮换私钥并重新签发证书。",
        "Upgrade OpenSSL to 1.0.1g or later (or your distribution's patched build) immediately and restart the service; treat the private key as compromised until upgraded, then rotate it and reissue the certificate.",
    ),
    ("Heartbleed 心跳回显", "Heartbleed heartbeat echo"),
    ("服务器回显了 {} 字节内存数据", "The server echoed {} bytes of memory"),
    (
        "发送超长声明的心跳请求后，服务器未回显数据",
        "The server did not echo any data in response to an oversized-length heartbeat request",
    ),
    (
        "服务器未启用 TLS 1.2 及以下版本，不受该漏洞影响",
        "TLS 1.2 and below are not enabled, so the server is not affected by this vulnerability",
    ),
    ("不支持安全重协商（RFC 5746）", "Secure renegotiation not supported (RFC 5746)"),
    (
        "服务器未回应 renegotiation_info 扩展，表明其未实现 RFC 5746 的重协商绑定。中间人可借协议降级触发不安全的重协商，向 HTTPS 会话注入明文前缀。",
        "The server did not echo the renegotiation_info extension, indicating it does not implement the RFC 5746 renegotiation binding. A man-in-the-middle can trigger insecure renegotiation via protocol downgrade and inject a plaintext prefix into the HTTPS session.",
    ),
    (
        "ClientHello 携带空的 renegotiation_info 扩展，服务器 ServerHello 未回应该扩展",
        "ClientHello carried an empty renegotiation_info extension; the server's ServerHello did not echo it",
    ),
    ("TLS 重协商", "TLS renegotiation"),
    (
        "升级 TLS 库到支持 RFC 5746 的版本；无法升级时彻底禁用重协商（OpenSSL 1.1.1+ 默认禁止服务器侧重协商，旧版本可用 SSL_OP_NO_RENEGOTIATION 选项）。",
        "Upgrade the TLS library to a version that supports RFC 5746; if that is impossible, disable renegotiation entirely (OpenSSL 1.1.1+ forbids server-side renegotiation by default; older versions can use the SSL_OP_NO_RENEGOTIATION option).",
    ),
    ("安全重协商 (RFC 5746)", "Secure renegotiation (RFC 5746)"),
    (
        "ServerHello 回应了 renegotiation_info 扩展",
        "ServerHello echoed the renegotiation_info extension",
    ),
    (
        "ServerHello 未回应 renegotiation_info 扩展",
        "ServerHello did not echo the renegotiation_info extension",
    ),
    ("TLS 1.3 不存在重协商机制", "TLS 1.3 has no renegotiation mechanism"),
    ("未能获取 ServerHello，无法判定", "ServerHello could not be obtained; undetermined"),
    (
        "向服务器发送 TLS 1.1 握手探测，服务器精确协商 TLS 1.1，且接受 CBC 模式套件（Lucky13 时序攻击前提）：{}",
        "Sent a TLS 1.1 handshake probe; the server negotiated exactly TLS 1.1 and accepts CBC suites (Lucky13 timing-attack prerequisite): {}",
    ),
    ("未启用 TLS 1.3", "TLS 1.3 is not enabled"),
    (
        "TLS 1.3 提供更快的握手、强制前向保密，并移除了 CBC 与静态密钥交换等遗留特性；SSL Labs 自 2025 年 5 月起对不支持 TLS 1.3 的服务器给出警告，并把评级上限设为 A-。",
        "TLS 1.3 offers a faster handshake, mandates forward secrecy, and removes legacy features such as CBC and static key exchange; since May 2025 SSL Labs warns about servers without TLS 1.3 and caps the grade at A-.",
    ),
    ("握手探测确认服务器未协商 TLS 1.3", "Handshake probing confirmed the server does not negotiate TLS 1.3"),
    (
        "启用 TLS 1.3：OpenSSL ≥ 1.1.1 的服务器在协议列表中加入 TLSv1.3（Nginx：ssl_protocols TLSv1.2 TLSv1.3）。",
        "Enable TLS 1.3: add TLSv1.3 to the protocol list on servers with OpenSSL 1.1.1 or later (Nginx: ssl_protocols TLSv1.2 TLSv1.3).",
    ),
    ("TLS 1.3 支持", "TLS 1.3 support"),
    ("服务器支持 TLS 1.3", "The server supports TLS 1.3"),
    ("服务器不支持 TLS 1.3", "The server does not support TLS 1.3"),
    ("TLS 压缩", "TLS compression"),
    (
        "出口级套件使用 40/56 位对称密钥或 512 位 DH 参数，可被现代算力实时破解，是 FREAK 和 Logjam 攻击的前提。",
        "Export-grade suites use 40/56-bit symmetric keys or 512-bit DH parameters that can be broken in real time by modern hardware, enabling FREAK and Logjam attacks.",
    ),
    ("接受单重 DES 加密套件", "Accepts single-DES cipher suites"),
    (
        "单重 DES 仅 56 位有效密钥，可在数小时内被穷举破解，RFC 7525 要求禁止协商；64 位分组同样受 Sweet32 影响。",
        "Single DES has only a 56-bit effective key and can be brute-forced within hours; RFC 7525 forbids negotiating it, and its 64-bit block size is also exposed to Sweet32.",
    ),
    (
        "握手探测确认服务器接受了单重 DES 套件：{}",
        "Handshake probe confirmed the server accepts single-DES suites: {}",
    ),
    (
        "禁用所有单重 DES 套件，改用 AES-GCM 或 ChaCha20-Poly1305。",
        "Disable all single-DES suites and use AES-GCM or ChaCha20-Poly1305 instead.",
    ),
    ("接受 64 位分组密码（3DES/IDEA）", "Accepts 64-bit block ciphers (3DES/IDEA)"),
    (
        "禁用 3DES 和 IDEA 套件，改用 AES-GCM 或 ChaCha20-Poly1305。",
        "Disable 3DES and IDEA suites and use AES-GCM or ChaCha20-Poly1305 instead.",
    ),
    ("未提供 AEAD 认证加密套件", "No AEAD authenticated encryption suites offered"),
    (
        "服务器未启用任何 AEAD 套件（AES-GCM / ChaCha20-Poly1305 / AES-CCM），只能依赖 CBC 或流密码与 MAC 的组合，缺少认证加密保护。",
        "The server enables no AEAD suite (AES-GCM / ChaCha20-Poly1305 / AES-CCM) and relies only on CBC or stream ciphers combined with a MAC, lacking authenticated encryption.",
    ),
    ("握手探测到的全部套件均非 AEAD：{}", "Every suite found by handshake probing is non-AEAD: {}"),
    (
        "优先启用 TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256、TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 等 AEAD 套件。",
        "Enable AEAD suites such as TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 and TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256.",
    ),
    ("AEAD 认证加密套件", "AEAD authenticated encryption suites"),
    ("已提供 AEAD 认证加密套件", "AEAD authenticated encryption suites are offered"),
    ("未提供任何 AEAD 认证加密套件", "No AEAD authenticated encryption suites offered"),
    ("接受无前向保密的静态密钥交换", "Accepts static key exchange without forward secrecy"),
    (
        "静态密钥交换不具备前向保密性：服务器私钥一旦泄露，历史流量可被完整解密。",
        "Static key exchange has no forward secrecy: once the server private key leaks, historical traffic can be fully decrypted.",
    ),
    (
        "握手探测确认服务器接受了静态密钥交换套件：{}",
        "Handshake probe confirmed the server accepts static key-exchange suites: {}",
    ),
    ("前向保密", "Forward secrecy"),
    ("全部套件均使用临时密钥交换", "All suites use ephemeral key exchange"),
    ("接受静态密钥交换套件：", "Accepts static key-exchange suites: "),
    ("接受匿名密钥交换套件：", "Accepts anonymous key-exchange suites: "),
    ("未枚举到任何加密套件", "No cipher suites were enumerated"),
    ("使用不安全的 DH 参数（< 1024 位）", "Insecure DH parameters (< 1024 bits)"),
    ("使用弱 DH 参数（< 2048 位）", "Weak DH parameters (< 2048 bits)"),
    (
        "DHE 握手中服务器提供的 DH 素数 p 仅 {} 位，低于 RFC 7919 要求的 2048 位下限；Logjam 攻击可对被广泛复用的素数做预计算后解密会话。",
        "The DH prime p offered by the server in the DHE handshake is only {} bits, below the 2048-bit minimum required by RFC 7919; the Logjam attack can precompute against widely reused primes and decrypt sessions.",
    ),
    (
        "套件 {} 的 ServerKeyExchange 中 DH 素数 p 为 {} 位",
        "The ServerKeyExchange for suite {} carries a DH prime p of {} bits",
    ),
    ("DH 参数 {} 位", "DH parameters: {} bits"),
    (
        "把 dhparam 配置替换为 RFC 7919 的 ffdhe2048 及以上标准群组，或移除 DHE 套件、仅保留 ECDHE。",
        "Replace the dhparam configuration with a standard group of ffdhe2048 or stronger from RFC 7919, or remove DHE suites and keep only ECDHE.",
    ),
    ("DH 参数强度", "DH parameter strength"),
    ("DH 素数 {} 位", "DH prime: {} bits"),
    (
        "服务器支持 DHE，但未能解析 DH 参数",
        "The server supports DHE, but its DH parameters could not be parsed",
    ),
    ("未启用 DHE 密钥交换", "DHE key exchange is not enabled"),
    ("未启用 HSTS", "HSTS is not enabled"),
    (
        "HTTPS 响应未返回 Strict-Transport-Security 头，浏览器不会强制使用 HTTPS，用户误输 http:// 或首次访问时可被 SSL 剥离攻击降级；SSL Labs 自 2025 年 5 月起对此给出警告并把评级设为 A-。",
        "The HTTPS response returns no Strict-Transport-Security header, so browsers will not enforce HTTPS and users who type http:// or visit for the first time can be downgraded by SSL stripping attacks; since May 2025 SSL Labs warns about this and sets the grade to A-.",
    ),
    (
        "HTTPS 响应未包含 Strict-Transport-Security 头",
        "The HTTPS response contains no Strict-Transport-Security header",
    ),
    (
        "在 HTTPS 响应中启用 HSTS：Strict-Transport-Security: max-age=31536000; includeSubDomains; preload（确认全站支持 HTTPS 后再加 includeSubDomains 与 preload）。",
        "Enable HSTS in HTTPS responses: Strict-Transport-Security: max-age=31536000; includeSubDomains; preload (add includeSubDomains and preload only after confirming the whole site works over HTTPS).",
    ),
    ("HSTS 配置无效", "HSTS configuration is invalid"),
    (
        "Strict-Transport-Security 头缺少可解析的 max-age 指令，按 RFC 6797 该头无效，浏览器不会强制使用 HTTPS。",
        "The Strict-Transport-Security header has no parseable max-age directive; per RFC 6797 the header is invalid and browsers will not enforce HTTPS.",
    ),
    (
        "Strict-Transport-Security 头缺少可解析的 max-age 指令",
        "The Strict-Transport-Security header has no parseable max-age directive",
    ),
    (
        "在 Strict-Transport-Security 头中补充有效的 max-age 指令，建议 max-age=31536000。",
        "Add a valid max-age directive to the Strict-Transport-Security header; max-age=31536000 is recommended.",
    ),
    ("HSTS 策略", "HSTS policy"),
    ("未获取到 HTTPS 响应，无法判定", "No HTTPS response was obtained; undetermined"),
    (
        "HSTS 的 max-age 不足 6 个月，建议提高到 15552000 秒以上以满足 A+ 评级要求。",
        "The HSTS max-age is under 6 months; raise it to at least 15552000 seconds to meet the A+ rating requirement.",
    ),
    ("HSTS max-age 不足 6 个月，未获 A+", "HSTS max-age is under 6 months; A+ not awarded"),
    ("未能确认 HSTS 配置，未获 A+", "HSTS configuration could not be confirmed; A+ not awarded"),
    ("；", "; "),
    (
        "在兼容性允许的前提下移除 CBC 套件，消除 BEAST / Lucky13 类时序攻击面。",
        "Remove CBC suites where compatibility allows, eliminating the BEAST / Lucky13 timing-attack surface.",
    ),
    ("未能完成 TLS 握手探测，无法判定", "The TLS handshake probe could not be completed; undetermined"),
    ("证书解析失败: {}", "Certificate parsing failed: {}"),
    ("证书将于 {} 生效", "Certificate becomes valid on {}"),
    (
        "尚未生效的证书会导致所有现代浏览器直接拒绝连接。",
        "A certificate that is not yet valid is rejected outright by all modern browsers.",
    ),
    ("有效期自 {}", "Valid from {}"),
    (
        "检查服务器时间与证书有效期配置；如为误签发请更换为已生效的证书。",
        "Check the server clock and the certificate validity dates; if it was issued in error, replace it with a certificate that is already valid.",
    ),
    ("证书密钥可被破解", "Certificate key can be broken"),
    ("证书链中存在已过期的证书", "A certificate in the chain has expired"),
    (
        "链上任一证书过期都会使整条链的签名验证失败，浏览器将直接拒绝连接。",
        "An expired certificate anywhere in the chain breaks signature validation for the whole chain, and browsers reject the connection outright.",
    ),
    ("CA 证书 {} 已于 {} 过期", "CA certificate {} expired on {}"),
    (
        "更新中间证书为该 CA 的有效版本，并检查证书链是否被缓存或拼装出错；自建 CA 需重新签发。",
        "Replace the intermediate with a currently valid one from that CA, and check whether the chain is stale from caching or was assembled incorrectly; reissue if the CA is your own.",
    ),
    ("证书链中存在尚未生效的证书", "A certificate in the chain is not yet valid"),
    (
        "链上任一证书未生效都会使整条链的签名验证失败，浏览器将直接拒绝连接。",
        "A not-yet-valid certificate anywhere in the chain breaks signature validation for the whole chain, and browsers reject the connection outright.",
    ),
    ("CA 证书 {} 将于 {} 生效", "CA certificate {} becomes valid on {}"),
    (
        "检查服务器时间是否准确，并更换为已生效的中间证书。",
        "Check that the server clock is correct, and replace the intermediate with one that is already valid.",
    ),
    (
        "被吊销的证书已被签发机构宣告失效（私钥泄露或签发错误），浏览器会直接拒绝连接。",
        "A revoked certificate has been declared invalid by its issuer (compromised key or mis-issuance), and browsers reject the connection outright.",
    ),
    (
        "立即更换为未被吊销的新证书，并排查私钥是否泄露。",
        "Replace it immediately with a new, non-revoked certificate and investigate whether the private key was compromised.",
    ),
    ("证书签名无效", "Certificate signature is invalid"),
    (
        "证书的签名无法用其颁发者的公钥验证，说明证书被篡改、损坏或与链上证书不匹配，浏览器会直接拒绝连接。",
        "The certificate's signature cannot be verified with its issuer's public key, meaning it was tampered with, corrupted, or does not match the chain; browsers reject the connection outright.",
    ),
    (
        "重新签发证书，并确保服务器按「终端证书 → 中间证书」的顺序发送完整且未被改写的证书链。",
        "Reissue the certificate and make sure the server sends a complete, unmodified chain in leaf to intermediate order.",
    ),
    ("证书链中存在使用弱签名算法的 CA 证书", "A CA certificate in the chain uses a weak signature algorithm"),
    (
        "链上 CA 证书使用 MD5 或 SHA-1 签名，现代浏览器与验证库拒绝接受，会使整条链失去可信。",
        "A CA certificate in the chain is signed with MD5 or SHA-1, which modern browsers and validation libraries reject, making the whole chain untrusted.",
    ),
    ("CA 证书 {} 使用 {} 签名", "CA certificate {} is signed with {}"),
    (
        "更换为 CA 使用 SHA-256 及以上算法签发的中间证书，或改用其他受信任 CA。",
        "Replace the intermediate with one the CA signed using SHA-256 or stronger, or switch to another trusted CA.",
    ),
    (
        "标准证书验证未通过，浏览器会直接拒绝连接。",
        "Standard certificate validation failed, and browsers reject the connection outright.",
    ),
    (
        "根据验证错误信息排查证书链配置。",
        "Troubleshoot the certificate chain configuration based on the validation error.",
    ),
    ("证书用途不含服务器认证", "Certificate purpose does not include server authentication"),
    (
        "证书的 Extended Key Usage 扩展未声明 serverAuth，浏览器拒绝将其用于 TLS 服务器认证。",
        "The certificate's Extended Key Usage extension does not declare serverAuth, so browsers refuse to use it for TLS server authentication.",
    ),
    (
        "更换为包含 serverAuth 用途（或不带 EKU 扩展）的服务器证书。",
        "Replace it with a server certificate that includes the serverAuth purpose (or omits the EKU extension).",
    ),
    ("TLS 握手签名验证失败", "TLS handshake signature verification failed"),
    (
        "服务器对握手的签名无法用其证书公钥验证，连接可能被中间人劫持或服务器配置损坏。",
        "The server's handshake signature cannot be verified with its certificate's public key; the connection may be intercepted by a man-in-the-middle or the server configuration is broken.",
    ),
    (
        "检查服务器证书与私钥是否匹配、是否配置了错误的证书链；必要时重新签发并部署。",
        "Check that the server certificate and private key match and that the wrong chain is not configured; reissue and redeploy if necessary.",
    ),
    // ---- Web 服务披露版本发现（潜在风险，见 ssl_service_cves）----
    ("服务器头披露 {}，该版本命中 NVD 中此 CVE 的受影响区间",
        "The server header discloses {}; the version hits this CVE's affected range in NVD"),
    (
        "升级至对应产品的最新稳定版本；可参考 NVD 详情中的厂商公告确认修复版本与发行版安全公告。",
        "Upgrade to the latest stable release of the product; confirm the fixed version in the vendor advisory linked from the NVD entry and in your distro's security advisories.",
    ),
    ("服务器头披露 {}，披露版本落在该漏洞的已知受影响区间（发行版可能已回移植修复）",
        "The server header discloses {}; the disclosed version falls within the known affected range of this vulnerability (distro fixes may have been backported)"),
    ("Nginx DNS 解析器缓冲区越界写入",
        "Nginx DNS resolver out-of-bounds write"),
    (
        "nginx resolver 指令使用的 DNS 解析器存在 1 字节越界写入，可能导致内存破坏甚至远程代码执行。仅当配置了 resolver 指令（正向代理 / 动态解析场景）时受影响。",
        "The DNS resolver used by the nginx resolver directive has a 1-byte out-of-bounds write that may lead to memory corruption or even remote code execution. Only affected when a resolver directive is configured (forward proxy / dynamic resolution setups).",
    ),
    (
        "升级 nginx 至 1.20.1（稳定分支）或 1.21.0（主线）及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade nginx to 1.20.1 (stable branch) or 1.21.0 (mainline) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("Nginx HTTP/2 拒绝服务漏洞族",
        "Nginx HTTP/2 denial-of-service vulnerabilities"),
    (
        "HTTP/2 协议实现存在多种资源耗尽类缺陷（Data Dribble、Resource Loop 等），恶意客户端可用少量连接耗尽服务器内存或 CPU。",
        "The HTTP/2 implementation has several resource-exhaustion flaws (Data Dribble, Resource Loop, etc.); a malicious client can exhaust server memory or CPU with a few connections.",
    ),
    (
        "升级 nginx 至 1.16.1 或 1.17.3 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade nginx to 1.16.1 or 1.17.3 or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("Nginx Range 过滤模块整数溢出",
        "Nginx range filter integer overflow"),
    (
        "Range 过滤模块存在整数溢出，特制请求可读取响应缓冲区附近的内存内容（最多约 4KB），可能泄露敏感信息。",
        "The range filter module has an integer overflow; a crafted request can read memory near the response buffer (up to ~4KB), potentially leaking sensitive data.",
    ),
    (
        "升级 nginx 至 1.12.1 或 1.13.3 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade nginx to 1.12.1 or 1.13.3 or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("Apache HTTP Server 路径遍历与潜在远程代码执行",
        "Apache HTTP Server path traversal and potential remote code execution"),
    (
        "路径规范化缺陷可被用于映射到文档根目录之外的文件；启用 mod_cgi / mod_cgid 时可进一步导致远程代码执行。该漏洞曾被在野利用。",
        "A path normalization flaw allows mapping to files outside the document root; with mod_cgi / mod_cgid enabled it can lead to remote code execution. Exploited in the wild.",
    ),
    (
        "升级 Apache HTTP Server 至 2.4.51 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade Apache HTTP Server to 2.4.51 or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("Apache HTTP Server 内存泄露（Optionsbleed）",
        "Apache HTTP Server memory leak (Optionsbleed)"),
    (
        "受损的 .htaccess（Options / LimitRequestBody 配置于 <If> 段）可触发内存泄露，响应头中泄露服务器内存内容。",
        "A broken .htaccess (Options / LimitRequestBody inside <If> blocks) can trigger a memory leak that exposes server memory contents in response headers.",
    ),
    (
        "升级 Apache HTTP Server 至 2.4.28（或 2.2.35）及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade Apache HTTP Server to 2.4.28 (or 2.2.35) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("Apache HTTP Server mod_proxy HTTP 请求走私",
        "Apache HTTP Server mod_proxy HTTP request smuggling"),
    (
        "启用 mod_proxy 并配合 RewriteRule / ProxyPassMatch 的特定配置下，特制请求可造成 HTTP 请求走私，可能导致访问控制绕过或缓存投毒。",
        "With mod_proxy enabled in certain RewriteRule / ProxyPassMatch configurations, crafted requests can cause HTTP request smuggling, potentially bypassing access controls or poisoning caches.",
    ),
    (
        "升级 Apache HTTP Server 至 2.4.56 及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade Apache HTTP Server to 2.4.56 or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("PHP-FPM 远程代码执行", "PHP-FPM remote code execution"),
    (
        "PHP-FPM 在特定 nginx 配置（fastcgi_split_path_info 未防御空字节）下存在缓冲区下溢，特制请求可直接远程代码执行。该漏洞曾被批量在野利用。",
        "PHP-FPM has a buffer underflow under specific nginx configurations (fastcgi_split_path_info without null-byte guards); crafted requests achieve direct remote code execution. Mass-exploited in the wild.",
    ),
    (
        "升级 PHP 至 7.1.33 / 7.2.24 / 7.3.11 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade PHP to the fixed version of the corresponding branch (7.1.33 / 7.2.24 / 7.3.11) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("PHP CGI 参数注入远程代码执行",
        "PHP CGI argument injection remote code execution"),
    (
        "Windows 下以 CGI 模式运行 PHP 时，字符编码 best-fit 转换可把参数注入到 php-cgi 命令行，导致远程代码执行。该漏洞曾被批量在野利用。",
        "When PHP runs in CGI mode on Windows, best-fit character-encoding conversion can inject arguments into the php-cgi command line, leading to remote code execution. Mass-exploited in the wild.",
    ),
    (
        "升级 PHP 至 8.1.29 / 8.2.20 / 8.3.8 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade PHP to the fixed version of the corresponding branch (8.1.29 / 8.2.20 / 8.3.8) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("OpenSSL ChangeCipherSpec 中间人漏洞",
        "OpenSSL ChangeCipherSpec man-in-the-middle vulnerability"),
    (
        "处理 ChangeCipherSpec 消息的逻辑缺陷允许中间人降级连接并解密 / 篡改客户端与服务器之间的流量。",
        "A flaw in ChangeCipherSpec message handling lets a man-in-the-middle downgrade the connection and decrypt or tamper with traffic between client and server.",
    ),
    (
        "升级 OpenSSL 至 0.9.8za / 1.0.0m / 1.0.1i 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade OpenSSL to the fixed version of the corresponding branch (0.9.8za / 1.0.0m / 1.0.1i) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
    ("OpenSSL 大数运算无限循环拒绝服务",
        "OpenSSL bignum infinite-loop denial of service"),
    (
        "解析特制证书 / 密钥时 BN_mod 系列函数可能进入无限循环，恶意输入可挂死服务器进程（TLS 握手、证书校验路径均受影响）。",
        "BN_mod-family functions can enter an infinite loop when parsing crafted certificates/keys; malicious input can hang the server process (TLS handshake and certificate verification paths are affected).",
    ),
    (
        "升级 OpenSSL 至 1.0.2zd / 1.1.1n / 3.0.2 对应分支修复版及以上；发行版软件包请以发行版安全公告为准，确认已包含该修复。",
        "Upgrade OpenSSL to the fixed version of the corresponding branch (1.0.2zd / 1.1.1n / 3.0.2) or later; for distro packages, follow the distro security advisory and confirm the fix is included.",
    ),
];
