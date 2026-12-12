//! 开发者工具箱纯 Rust 业务逻辑库。
//!
//! 目标：承载与 UI 框架无关的全部业务能力（错误模型、配置持久化、工具注册表、
//! 各工具的核心逻辑），供同包 GPUI 壳（bin target，src/main.rs）复用。

pub mod config;
pub mod crypto;
pub mod error;
pub mod i18n;
pub mod registry;
pub mod text_tools;
pub mod tools;
pub mod utils;

/// 安装进程级默认 rustls crypto provider（ring）。
///
/// reqwest 0.13 的 `rustls-no-provider` 模式要求应用在构建 Client 前
/// `install_default`——未安装时 panic（reqwest 不再回退 aws-lc-rs，符合
/// 本项目「TLS 统一 ring、交叉编译零 C 依赖」策略）。幂等：ring 安装
/// 已存在时 `install_default` 返回 Err，忽略即可。
pub fn ensure_ring_tls_provider() {
    let _ = tools::ssl_checker::ring_provider().install_default();
}
