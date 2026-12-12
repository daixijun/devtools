//! 在线 SSL 检测。
//!
//! 两态视图：输入页（域名输入 + https:// 前缀装饰 + 最近记录 chips）→
//! 结果页（概览 / 证书信息 / 证书链 / 加密套件 / CVE 漏洞 / 安全评估 6 Tab，
//! ui::tab_bar 分段控件切换）。检测走业务层 `check_ssl_info`，
//! 经 core_rt tokio 桥异步执行、`update_in` 回填。
//!
//! 最近记录保存为会话内存（不落盘）；
//! 参考资料链接仅展示为文本。

use devtools::i18n::t;
use devtools::tools::ssl_checker::{
    is_valid_domain, normalize_domain_input, CertificateChainNode, ConnectedVia, HostsBindingInfo,
    HstsInfo, SecurityCheck, SecurityVulnerability, SslInfo,
};
use futures::StreamExt as _;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, AppContext as _, Context, Div, Entity,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    input::{Input, InputEvent, InputState},
    ActiveTheme as _, Disableable as _, Sizable as _,
};
use std::net::IpAddr;

use crate::components::{notify, ui};

// ---------------------------------------------------------------------------
// 语义色（主题色优先；橙/紫为主题缺失色，沿用历史视觉的固定 Hsla）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Success,
    Warning,
    Danger,
    Primary,
    Info,
    Orange,
    Purple,
    Foreground,
    Muted,
}

fn tone_color(tone: Tone, cx: &App) -> Hsla {
    let c = &cx.theme().colors;
    match tone {
        Tone::Success => c.success,
        Tone::Warning => c.warning,
        Tone::Danger => c.danger,
        Tone::Primary => c.primary,
        Tone::Info => c.info,
        // 橙 #f97316
        Tone::Orange => gpui::hsla(0.066, 0.95, 0.53, 1.0),
        // 紫 #9333ea
        Tone::Purple => gpui::hsla(0.753, 0.83, 0.56, 1.0),
        Tone::Foreground => c.foreground,
        Tone::Muted => c.muted_foreground,
    }
}

// ---------------------------------------------------------------------------
// Tab 与严重等级过滤
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultTab {
    Overview,
    Certificate,
    Chain,
    Cipher,
    Clients,
    Cve,
    Security,
}

impl ResultTab {
    const ALL: [ResultTab; 7] = [
        ResultTab::Overview,
        ResultTab::Certificate,
        ResultTab::Chain,
        ResultTab::Cipher,
        ResultTab::Clients,
        ResultTab::Cve,
        ResultTab::Security,
    ];

    fn label(self) -> &'static str {
        match self {
            ResultTab::Overview => t("概览"),
            ResultTab::Certificate => t("证书信息"),
            ResultTab::Chain => t("证书链"),
            ResultTab::Cipher => t("加密套件"),
            ResultTab::Clients => t("客户端兼容"),
            ResultTab::Cve => t("CVE 漏洞"),
            ResultTab::Security => t("安全评估"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeverityFilter {
    All,
    Critical,
    High,
    Medium,
    Low,
}

impl SeverityFilter {
    const ALL: [SeverityFilter; 5] = [
        SeverityFilter::All,
        SeverityFilter::Critical,
        SeverityFilter::High,
        SeverityFilter::Medium,
        SeverityFilter::Low,
    ];

    fn label(self) -> &'static str {
        match self {
            SeverityFilter::All => t("全部"),
            SeverityFilter::Critical => t("严重"),
            SeverityFilter::High => t("高危"),
            SeverityFilter::Medium => t("中危"),
            SeverityFilter::Low => t("低危"),
        }
    }

    fn slug(self) -> &'static str {
        match self {
            SeverityFilter::All => "all",
            SeverityFilter::Critical => "critical",
            SeverityFilter::High => "high",
            SeverityFilter::Medium => "medium",
            SeverityFilter::Low => "low",
        }
    }

    fn tone(self) -> Tone {
        match self {
            SeverityFilter::All => Tone::Foreground,
            SeverityFilter::Critical => Tone::Danger,
            SeverityFilter::High => Tone::Orange,
            SeverityFilter::Medium => Tone::Warning,
            SeverityFilter::Low => Tone::Primary,
        }
    }

    fn matches(self, severity: &str) -> bool {
        match self {
            SeverityFilter::All => true,
            SeverityFilter::Critical => severity == "CRITICAL",
            SeverityFilter::High => severity == "HIGH",
            SeverityFilter::Medium => severity == "MEDIUM",
            SeverityFilter::Low => severity == "LOW",
        }
    }
}

// ---------------------------------------------------------------------------
// 主视图
// ---------------------------------------------------------------------------

pub struct SslChecker {
    domain_input: Entity<InputState>,
    /// 可选直连 IP（curl --resolve 语义，模拟 hosts 绑定）：空 = 系统解析
    ip_input: Entity<InputState>,
    loading: bool,
    /// 检测代次：回填时序号不符即丢弃（检测期间 Enter / 最近记录可再次触发）
    check_seq: u64,
    error: Option<String>,
    info: Option<SslInfo>,
    show_results: bool,
    active_tab: ResultTab,
    severity_filter: SeverityFilter,
    /// 最近检测域名（会话内存，最多 10 个小写域名）
    recent_domains: Vec<String>,
}

impl SslChecker {
    pub fn create_view(window: &mut Window, cx: &mut App) -> gpui::AnyView {
        cx.new(|cx| Self::new(window, cx)).into()
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let domain_input = ui::new_input(window, cx);
        let ip_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("可选，留空按系统解析")));
        // Enter 触发检测（域名与指定 IP 两个输入框都可回车发起）
        for input in [&domain_input, &ip_input] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.start_check(window, cx);
                }
            })
            .detach();
        }
        Self {
            domain_input,
            ip_input,
            loading: false,
            check_seq: 0,
            error: None,
            info: None,
            show_results: false,
            active_tab: ResultTab::Overview,
            severity_filter: SeverityFilter::All,
            recent_domains: Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // 动作
    // -----------------------------------------------------------------------

    /// 从输入框读取域名并开始检测。
    fn start_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return; // 检测进行中：Enter / 最近记录不重复触发
        }
        let raw = self.domain_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.error = Some(t("请输入域名").to_string());
            cx.notify();
            return;
        }
        // 接受 URL 粘贴（https://host/path）：提取主机名后再校验，并把规范化
        // 结果回写输入框，让用户看到实际检测的目标
        let domain = normalize_domain_input(&raw);
        if !is_valid_domain(&domain) {
            self.error = Some(t("请输入有效的域名格式").to_string());
            cx.notify();
            return;
        }
        if domain != raw {
            self.domain_input
                .update(cx, |state, cx| state.set_value(domain.clone(), window, cx));
        }
        // 指定 IP（可选）：等价临时 hosts 绑定，SNI 与证书校验仍按域名；
        // 留空 = 系统解析（受本机 hosts 影响）
        let raw_ip = self.ip_input.read(cx).value().trim().to_string();
        let target_ip = if raw_ip.is_empty() {
            None
        } else {
            match raw_ip.parse::<IpAddr>() {
                Ok(ip) => Some(ip),
                Err(_) => {
                    self.error = Some(t("请输入有效的 IP 地址").to_string());
                    cx.notify();
                    return;
                }
            }
        };

        self.loading = true;
        self.check_seq += 1;
        let seq = self.check_seq;
        self.error = None;
        self.info = None;
        cx.notify();

        let mut rx = crate::core_rt::submit(cx, async move {
            devtools::tools::ssl_checker::check_ssl_info(domain, target_ip).await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(result) = rx.next().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.on_result(seq, result, window, cx)
                });
            }
        })
        .detach();
    }

    /// 点击最近记录 chip：填回输入框并立即检测。
    fn check_domain(&mut self, domain: String, window: &mut Window, cx: &mut Context<Self>) {
        self.domain_input
            .update(cx, |state, cx| state.set_value(domain.as_str(), window, cx));
        self.start_check(window, cx);
    }

    /// 检测结果回填（core_rt 异步完成）。
    fn on_result(
        &mut self,
        seq: u64,
        result: Result<SslInfo, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if seq != self.check_seq {
            return; // 过期任务：新检测已发起，丢弃旧结果
        }
        self.loading = false;
        match result {
            Ok(info) => {
                self.push_recent(info.domain.clone());
                self.severity_filter = SeverityFilter::All;
                self.active_tab = ResultTab::Overview;
                self.info = Some(info);
                self.show_results = true;
                notify::toast_success(window, cx, t("SSL 检测完成"));
            }
            Err(e) => {
                // 照规格：错误红条「检测失败: <msg>」（留在输入页）
                self.error = Some(format!("{} {}", t("检测失败:"), e));
            }
        }
        cx.notify();
    }

    fn push_recent(&mut self, domain: String) {
        let d = domain.trim().to_lowercase();
        if d.is_empty() {
            return;
        }
        self.recent_domains.retain(|x| *x != d);
        self.recent_domains.insert(0, d);
        self.recent_domains.truncate(10);
    }

    fn remove_recent(&mut self, domain: &str, cx: &mut Context<Self>) {
        self.recent_domains.retain(|x| x != domain);
        cx.notify();
    }

    fn clear_recent(&mut self, cx: &mut Context<Self>) {
        self.recent_domains.clear();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // 渲染
    // -----------------------------------------------------------------------

    fn render_input(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let theme = cx.theme().clone();

        let check_button = Button::new("ssl-check-btn")
            .label(if self.loading {
                t("检测中...")
            } else {
                t("开始检测")
            })
            .primary()
            .loading(self.loading)
            .disabled(self.loading)
            .on_click(cx.listener(|this, _ev, window, cx| this.start_check(window, cx)));

        // 「域名: | https:// | [输入框] | [开始检测]」一行；标签与前缀芯片定宽，
        // 让下方「指定 IP」行的输入框左缘与域名行对齐
        let input_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .w(px(80.))
                    .text_size(px(14.))
                    .text_color(theme.colors.foreground)
                    .child(t("域名:")),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(84.))
                    .flex()
                    .justify_center()
                    .px_2p5()
                    .py_2()
                    .text_size(px(13.))
                    .text_color(theme.colors.muted_foreground)
                    .bg(theme.colors.muted)
                    .rounded_l(theme.radius)
                    .child("https://"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .child(Input::new(&self.domain_input)),
            )
            .child(check_button);

        // 「指定 IP」行：留空 = 系统解析；填写后等价临时 hosts 绑定（curl --resolve）
        let ip_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .w(px(80.))
                    .text_size(px(14.))
                    .text_color(theme.colors.foreground)
                    .child(t("指定 IP:")),
            )
            .child(div().flex_none().w(px(84.)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .child(Input::new(&self.ip_input)),
            );

        let hint = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(ui::hint_text(
                t("检测域名的 SSL 证书信息、支持的协议版本、加密套件和安全配置，包括 HTTP/2 和 HTTP/3 支持性检测。"),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(ui::hint_text(t("格式示例:"), cx))
                    .child(self.example_chip("example.com", cx))
                    .child(t("、"))
                    .child(self.example_chip("www.example.com", cx))
                    .child(t("、"))
                    .child(self.example_chip("api.example.com", cx)),
            )
            .child(ui::hint_text(
                t("指定 IP 仅改变连接目标，SNI 与证书校验仍按域名进行（模拟 hosts 绑定）；点击最近记录检测时会保留此 IP"),
                cx,
            ));

        let mut input_card = ui::card(cx)
            .child(input_row)
            .child(ip_row)
            .child(hint)
            .when_some(self.error.clone(), |card, err| {
                card.child(ui::error_banner(&err, cx))
            })
            .when(self.loading, |card| {
                card.child(ui::loading_row(t("正在检测，请稍候…"), cx))
            });

        // 最近记录（会话内存 chips：点击直接检测、× 删除）
        if !self.recent_domains.is_empty() {
            let header = ui::card_header(t("最近检测的域名"), cx).child(ui::ghost_button(
                "ssl-clear-recent",
                t("清除历史"),
                cx.listener(|this, _ev, _window, cx| this.clear_recent(cx)),
            ));

            let accent_hover = theme.colors.accent;
            let danger_fg = theme.colors.danger;
            let mut chips = div().flex().flex_wrap().gap_2();
            for (i, d) in self.recent_domains.iter().enumerate() {
                let d_click = d.clone();
                let d_remove = d.clone();
                chips = chips.child(
                    div()
                        .flex()
                        .items_center()
                        .rounded(theme.radius)
                        .bg(theme.colors.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .id(SharedString::from(format!("ssl-recent-{i}")))
                                .flex()
                                .items_center()
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(theme.colors.foreground)
                                .hover(move |s| s.bg(accent_hover))
                                .on_click(cx.listener(move |this, _ev, window, cx| {
                                    this.check_domain(d_click.clone(), window, cx);
                                }))
                                .child(d.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("ssl-recent-del-{i}")))
                                .px_1p5()
                                .py_1()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(theme.colors.muted_foreground)
                                .hover(move |s| s.text_color(danger_fg))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.remove_recent(&d_remove, cx);
                                }))
                                .child("×"),
                        ),
                );
            }

            input_card = input_card.child(header).child(chips).child(ui::hint_text(
                t("💡 点击域名可直接检测，最多保存 10 个最近检测的域名（仅本次会话内有效）"),
                cx,
            ));
        }

        ui::tool_page("sslchecker-input").child(input_card)
    }

    fn render_result(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let theme = cx.theme().clone();
        let domain = self
            .info
            .as_ref()
            .map(|i| i.domain.clone())
            .unwrap_or_default();

        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .child(ui::ghost_button(
                "ssl-back",
                t("← 返回"),
                cx.listener(|this, _ev, _window, cx| {
                    this.show_results = false;
                    this.active_tab = ResultTab::Overview;
                    cx.notify();
                }),
            ))
            // 结果页标题是动态域名（数据而非页头重复），14px 中量级
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground)
                    .child(domain),
            );

        let content = match self.active_tab {
            ResultTab::Overview => self.render_overview(cx),
            ResultTab::Certificate => self.render_certificate(cx),
            ResultTab::Chain => self.render_chain(cx),
            ResultTab::Cipher => self.render_cipher(cx),
            ResultTab::Clients => self.render_clients(cx),
            ResultTab::Cve => self.render_cve(cx),
            ResultTab::Security => self.render_security(cx),
        };

        ui::tool_page("sslchecker-result")
            .child(header)
            .child(self.render_tab_bar(cx))
            .child(content)
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> gpui_component::tab::TabBar {
        let labels: Vec<&str> = ResultTab::ALL.iter().map(|t| t.label()).collect();
        let selected = ResultTab::ALL
            .iter()
            .position(|t| *t == self.active_tab)
            .unwrap_or(0);
        ui::tab_bar(
            "ssl-result-tabs",
            &labels,
            selected,
            cx.listener(move |this, ix: &usize, _window, cx| {
                this.active_tab = ResultTab::ALL[*ix];
                cx.notify();
            }),
        )
    }

    // -----------------------------------------------------------------------
    // Tab 1：概览
    // -----------------------------------------------------------------------

    fn render_overview(&self, cx: &mut Context<Self>) -> Div {
        let info = match self.info.as_ref() {
            Some(info) => info,
            None => return ui::card(cx).child(ui::empty_hint(t("暂无检测结果"), cx)),
        };
        let theme = cx.theme().clone();

        // ---- 左列：基本信息 ----
        let mut left_rows: Vec<Div> = vec![ui::info_row(t("域名"), info.domain.clone(), cx)
            .child(ui::copy_button("ssl-ov-domain", info.domain.clone()))];

        if let Some(ip) = &info.server_ip {
            // 来源徽章：指定 IP / hosts 绑定会改变「结果属于谁」，在 IP 旁显式标注
            let source =
                info.hosts_binding
                    .as_ref()
                    .and_then(|binding| match binding.connected_via {
                        ConnectedVia::Specified | ConnectedVia::Hosts => {
                            Some(source_badge(binding.connected_via, cx))
                        }
                        ConnectedVia::System | ConnectedVia::Unknown => None,
                    });
            left_rows.push(kv_row_value(
                t("服务器 IP"),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(13.))
                            .child(ip.clone()),
                    )
                    .children(source)
                    .child(ui::copy_button("ssl-ov-ip", ip.clone())),
                cx,
            ));
        }
        if let Some(server_info) = &info.server_info {
            left_rows.push(ui::info_row(t("服务器版本"), server_info.clone(), cx));
        }
        if let Some(score) = info.security_score {
            let color = tone_color(score_tone(score), cx);
            left_rows.push(kv_row_value(
                t("安全评分"),
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(format!("{score}/100")),
                    )
                    .child(div().text_size(px(12.)).text_color(color).child(format!(
                        "{}{}{}",
                        t("（"),
                        score_label(score),
                        t("）")
                    ))),
                cx,
            ));
        }
        if let Some(rating) = &info.ssl_labs_rating {
            let grade_color = tone_color(grade_tone(&rating.grade), cx);
            let state_text = if rating.has_errors {
                t("有错误")
            } else if rating.has_warnings {
                t("有警告")
            } else {
                t("无问题")
            };
            left_rows.push(kv_row_value(
                t("SSL Labs 评级"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(grade_color)
                            .child(rating.grade.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.colors.muted_foreground)
                                    .child(format!("{}/100", rating.score)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.colors.muted_foreground)
                                    .child(state_text),
                            ),
                    ),
                cx,
            ));
        }
        if let Some(vulns) = &info.cve_vulnerabilities {
            if !vulns.is_empty() {
                let tone = if vulns.iter().any(|v| v.severity == "CRITICAL") {
                    Tone::Danger
                } else if vulns.iter().any(|v| v.severity == "HIGH") {
                    Tone::Orange
                } else {
                    Tone::Warning
                };
                left_rows.push(kv_row_value(
                    t("安全发现"),
                    ui::badge(
                        &format!("{} {}", vulns.len(), t("项待处理")),
                        tone_color(tone, cx),
                    ),
                    cx,
                ));
            }
        }

        let left = ui::card(cx)
            .child(ui::card_header(t("基本信息"), cx))
            .child(ui::info_rows(left_rows, cx));

        // ---- 右列：协议与特性 ----
        let mut right_rows: Vec<Div> = Vec::new();

        if let Some(versions) = &info.ssl_versions {
            if !versions.is_empty() {
                let mut badges = div().flex().flex_wrap().justify_end().gap_1();
                for v in versions {
                    let deprecated = is_deprecated_version(v);
                    let text = if deprecated {
                        format!("{v} ⚠️")
                    } else {
                        v.clone()
                    };
                    badges = badges.child(ui::badge(
                        &text,
                        tone_color(
                            if deprecated {
                                Tone::Danger
                            } else {
                                Tone::Primary
                            },
                            cx,
                        ),
                    ));
                }
                right_rows.push(kv_row_value(t("支持的 SSL/TLS 版本"), badges, cx));
            }
        }

        right_rows.push(support_row(t("HTTP/2 支持"), info.http2_support, cx));
        right_rows.push(support_row(t("HTTP/3 支持"), info.http3_support, cx));
        right_rows.push(support_row(t("SPDY 支持"), info.spdy_support, cx));

        if let Some(alpn) = &info.alpn_protocols {
            if !alpn.is_empty() {
                let mut badges = div().flex().flex_wrap().justify_end().gap_1();
                for p in alpn {
                    badges = badges.child(ui::badge(p, tone_color(Tone::Purple, cx)));
                }
                right_rows.push(kv_row_value(t("ALPN 协议"), badges, cx));
            }
        }

        // 安全策略观测：HSTS 是评级项（缺失封顶 A-、A+ 准入门槛）；
        // OCSP 装订只作信息展示——未装订不是缺陷（部分 CA 已不再提供 OCSP）
        right_rows.push(kv_row_value(
            t("HSTS"),
            hsts_value(info.hsts.as_ref(), cx),
            cx,
        ));
        right_rows.push(kv_row_value(
            t("OCSP 装订"),
            observed_value(info.ocsp_stapling, t("已装订"), t("未装订"), cx),
            cx,
        ));

        if let Some(cert) = &info.certificate {
            right_rows.push(ui::info_row(
                t("证书有效期"),
                format_date(&cert.valid_to),
                cx,
            ));
            right_rows.push(ui::info_row(t("证书颁发者"), extract_cn(&cert.issuer), cx));
        }

        let right = ui::card(cx)
            .child(ui::card_header(t("协议与特性"), cx))
            .child(ui::info_rows(right_rows, cx));

        // 证书过期/自签名/域名不匹配等标准验证失败也会拿到完整诊断，
        // 失败原因必须显式呈现，不能让用户误以为是正常结果
        let mut overview = div().flex().flex_col().w_full().min_w_0().gap_3();
        // 连接来源横幅：指定 IP / hosts 绑定都会改变「这次检测连的谁」，
        // 放在最前面显式呈现，避免把本地覆盖的结果误读成公网状态
        if let Some(binding) = info.hosts_binding.as_ref() {
            match binding.connected_via {
                ConnectedVia::Specified => {
                    overview = overview.child(ui::info_banner(
                        &format!(
                            "{} {}{}{}",
                            t("已指定检测 IP"),
                            info.server_ip.as_deref().unwrap_or("-"),
                            t("："),
                            t("本次检测直接连接该地址，SNI 与证书校验仍按域名进行")
                        ),
                        cx,
                    ));
                }
                ConnectedVia::Hosts => {
                    let bound = binding.bound_ips.first().map(String::as_str).unwrap_or("-");
                    overview = overview.child(ui::warning_banner(
                        &format!(
                            "{}{}{}{}",
                            t("本机 hosts 已绑定该域名，本次检测实际连接的是 hosts 绑定的 IP"),
                            t("："),
                            bound,
                            t("，以下结果可能不代表该域名在公共网络上的服务")
                        ),
                        cx,
                    ));
                }
                ConnectedVia::System | ConnectedVia::Unknown => {}
            }
        }
        if let Some(errors) = &info.handshake_validation_errors {
            let mut warnings = ui::card(cx).child(ui::card_header(t("握手验证"), cx));
            for e in errors {
                warnings = warnings.child(ui::warning_banner(e, cx));
            }
            overview = overview.child(warnings);
        }
        overview = overview.child(
            div()
                .flex()
                .gap_3()
                .child(left.flex_1())
                .child(right.flex_1()),
        );
        // hosts 绑定与解析卡：说清「这次到底连的谁」
        overview = overview.when_some(info.hosts_binding.as_ref(), |overview, binding| {
            overview.child(render_hosts_binding(binding, info.server_ip.as_deref(), cx))
        });
        overview
    }

    // -----------------------------------------------------------------------
    // Tab 2：证书信息
    // -----------------------------------------------------------------------

    fn render_certificate(&self, cx: &mut Context<Self>) -> Div {
        let cert = match self.info.as_ref().and_then(|i| i.certificate.as_ref()) {
            Some(cert) => cert,
            None => {
                return ui::card(cx).child(ui::empty_hint(t("未获取到证书信息"), cx));
            }
        };

        let key_size_text = cert
            .key_size
            .map(|k| format!("{} {}", k, t("位")))
            .unwrap_or_else(|| "-".to_string());

        // 前 5 项可复制：主题 / 颁发者 / 有效期开始 / 有效期结束 / 序列号
        let rows = vec![
            kv_row(t("主题"), cert.subject.clone(), true, cx),
            kv_row(t("颁发者"), cert.issuer.clone(), true, cx),
            kv_row(t("有效期开始"), format_date(&cert.valid_from), true, cx),
            kv_row(t("有效期结束"), format_date(&cert.valid_to), true, cx),
            kv_row(t("序列号"), cert.serial_number.clone(), true, cx),
            kv_row(t("指纹"), cert.fingerprint.clone(), false, cx),
            kv_row(t("签名算法"), cert.signature_algorithm.clone(), false, cx),
            kv_row(t("公钥算法"), cert.public_key_algorithm.clone(), false, cx),
            kv_row(t("密钥长度"), key_size_text, false, cx),
        ];
        let mut card = ui::card(cx)
            .child(ui::card_header(t("证书信息"), cx))
            .child(ui::info_rows(rows, cx));

        if let Some(san) = &cert.san_domains {
            if !san.is_empty() {
                let mut badges = div().flex().flex_wrap().gap_2().py_1();
                for d in san {
                    badges = badges.child(ui::badge(d, tone_color(Tone::Info, cx)));
                }
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(ui::hint_text(t("SAN 域名"), cx))
                        .child(badges),
                );
            }
        }

        div().child(card)
    }

    // -----------------------------------------------------------------------
    // Tab 3：证书链
    // -----------------------------------------------------------------------

    fn render_chain(&self, cx: &mut Context<Self>) -> Div {
        let info = match self.info.as_ref() {
            Some(info) => info,
            None => return ui::card(cx).child(ui::empty_hint(t("未获取到证书链信息"), cx)),
        };
        let chain = match info.certificate_chain.as_ref() {
            Some(chain) => chain,
            None => {
                return ui::card(cx)
                    .child(ui::empty_hint(t("未获取到证书链信息"), cx))
                    .child(ui::hint_text(
                        t("请先运行 SSL 检测以获取完整的证书链信息"),
                        cx,
                    ));
            }
        };

        // ---- 状态卡 ----
        let status_tone = match chain.chain_validation_status.as_str() {
            "valid" => Tone::Success,
            "valid-with-warnings" => Tone::Warning,
            _ => Tone::Danger,
        };
        let status_text = match chain.chain_validation_status.as_str() {
            "valid" => t("有效"),
            "valid-with-warnings" => t("有效(有警告)"),
            _ => t("无效"),
        };
        let status_rows = vec![
            ui::info_row(t("证书链长度"), chain.chain_length.to_string(), cx),
            kv_row_value(
                t("链锚定"),
                ui::badge(
                    if chain.is_complete {
                        t("完整")
                    } else {
                        t("不完整")
                    },
                    tone_color(
                        if chain.is_complete {
                            Tone::Success
                        } else {
                            Tone::Danger
                        },
                        cx,
                    ),
                ),
                cx,
            ),
            ui::info_row(
                t("根CA"),
                chain
                    .root_ca_info
                    .clone()
                    .unwrap_or_else(|| t("未知").to_string()),
                cx,
            ),
        ];
        let mut status_card = ui::card(cx)
            .child(
                ui::card_header(t("证书链状态"), cx)
                    .child(ui::badge(status_text, tone_color(status_tone, cx))),
            )
            .child(ui::info_rows(status_rows, cx));

        if !chain.chain_errors.is_empty() {
            let mut errors = div().flex().flex_col().w_full().min_w_0().gap_0p5();
            for e in &chain.chain_errors {
                errors = errors.child(div().min_w_0().text_size(px(12.)).child(format!("• {e}")));
            }
            status_card = status_card.child(
                ui::rich_banner(t("链错误"), tone_color(Tone::Danger, cx), cx)
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(errors),
            );
        }

        // ---- 链关系图（垂直节点 + ↓ 箭头；只画服务器返回的链）----
        // 根在上：反转链顺序（终端在前 → 根最后）
        let reversed: Vec<usize> = (0..chain.certificates.len()).rev().collect();
        let mut diagram = div().flex().flex_col().gap_2();
        let last = reversed.len().saturating_sub(1);
        for (i, &idx) in reversed.iter().enumerate() {
            diagram = diagram.child(self.chain_node(idx, &chain.certificates[idx], cx));
            if i != last {
                diagram = diagram.child(
                    div()
                        .flex()
                        .justify_center()
                        .text_size(px(14.))
                        .text_color(cx.theme().colors.muted_foreground)
                        .child("↓"),
                );
            }
        }

        // 根证书由客户端信任库提供（服务器未发送）时，在完整链末端补一个信任锚节点
        if chain.is_complete && !chain.root_in_chain {
            if let Some(anchor) = chain.trust_anchor_info.as_deref() {
                diagram = diagram
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .text_size(px(14.))
                            .text_color(cx.theme().colors.muted_foreground)
                            .child("↓"),
                    )
                    .child(self.trust_anchor_node(anchor, cx));
            }
        }

        let mut legend = div().flex().flex_wrap().gap_3().py_1();
        for (label, tone) in [
            ("叶子证书 (服务器)", Tone::Primary),
            ("中间证书", Tone::Warning),
            ("根证书", Tone::Success),
        ] {
            legend = legend.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().size(px(10.)).rounded_full().bg(tone_color(tone, cx)))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().colors.muted_foreground)
                            .child(t(label)),
                    ),
            );
        }

        let mut diagram_card = ui::card(cx).child(ui::card_header(t("证书链关系图"), cx));

        diagram_card = diagram_card.child(diagram).child(legend);

        // ---- 分析总结 ----
        let anchor_line = chain.trust_anchor_info.as_ref().map(|anchor| {
            let detail = if chain.root_in_chain {
                t("服务器已发送")
            } else {
                t("由客户端信任库提供，属标准配置")
            };
            div().flex().gap_1().text_size(px(12.)).child(format!(
                "✓ {}{}{}{}{}{}",
                t("受信任根 CA"),
                t("："),
                anchor,
                t("（"),
                detail,
                t("）")
            ))
        });

        let summary_card = ui::card(cx)
            .child(ui::card_header(t("证书链分析总结"), cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .text_size(px(12.))
                    .text_color(cx.theme().colors.muted_foreground)
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .text_color(if chain.is_complete && chain.trust_anchor_info.is_some() {
                                tone_color(Tone::Success, cx)
                            } else if chain.is_complete {
                                // 链闭合但根不在客户端信任库（自签 / 私有 CA）：
                                // 不能断言「可验证至受信任的根」
                                tone_color(Tone::Warning, cx)
                            } else {
                                tone_color(Tone::Danger, cx)
                            })
                            .child(format!(
                                "{}{} {} {}",
                                if chain.is_complete && chain.trust_anchor_info.is_some() {
                                    t("✓ 证书链可验证至受信任的根 CA，")
                                } else if chain.is_complete {
                                    t("△ 证书链完整，但根 CA 不在客户端信任库，")
                                } else {
                                    t("✗ 证书链无法验证到受信任的根 CA，")
                                },
                                t("共包含"),
                                chain.chain_length,
                                t("个证书")
                            )),
                    )
                    .when_some(anchor_line, |col, line| col.child(line))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .text_color(match chain.chain_validation_status.as_str() {
                                "valid" => tone_color(Tone::Success, cx),
                                "valid-with-warnings" => tone_color(Tone::Warning, cx),
                                _ => tone_color(Tone::Danger, cx),
                            })
                            .child(format!(
                                "{} {}",
                                t("证书链验证状态:"),
                                match chain.chain_validation_status.as_str() {
                                    "valid" => t("有效"),
                                    "valid-with-warnings" => t("有效但有警告"),
                                    _ => t("无效"),
                                }
                            )),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().colors.muted_foreground)
                            .child(t("建议定期监控证书链完整性和各证书的有效期")),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(status_card)
            .child(diagram_card)
            .child(summary_card)
    }

    /// 链关系图单个节点卡片（主题/颁发者/有效期至/签名算法/密钥/验证错误）。
    fn chain_node(&self, index: usize, node: &CertificateChainNode, cx: &App) -> Div {
        let theme = cx.theme().clone();
        let cert = &node.certificate;

        let node_tone = if node.is_leaf {
            Tone::Primary
        } else if node.is_root {
            Tone::Success
        } else {
            Tone::Warning
        };

        // 类型徽章（叶子/中间/根/交叉签名根）
        let type_text = if node.chain_level == 0 {
            t("叶子证书 (服务器)")
        } else if node.chain_level == 2 {
            if node.trust_status == "root-ca" {
                t("根证书（交叉签名形式）")
            } else {
                t("根证书")
            }
        } else {
            t("中间CA证书")
        };

        // 信任状态徽章
        let (trust_text, trust_tone) = match node.trust_status.as_str() {
            "end-entity" => (t("服务器证书"), Tone::Primary),
            "self-signed" => (t("自签名"), Tone::Orange),
            "root-ca" => (t("根CA"), Tone::Success),
            "intermediate" => (t("中间CA"), Tone::Purple),
            other => (other, Tone::Muted),
        };

        let mut col = div().flex().flex_col().gap_1p5();

        // 类型 + 信任状态徽章
        col = col.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(ui::badge(type_text, tone_color(node_tone, cx)))
                .child(ui::badge(trust_text, tone_color(trust_tone, cx))),
        );

        // 主题（显示 CN，复制完整 DN）
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.colors.muted_foreground)
                        .child(t("主题")),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(extract_cn(&cert.subject)),
                ),
        );

        if node.trust_status != "self-signed" {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.colors.muted_foreground)
                            .child(t("颁发者")),
                    )
                    .child(div().text_size(px(13.)).child(extract_cn(&cert.issuer))),
            );
        }

        let mut details = div().flex().flex_wrap().gap_3();
        details = details.child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.colors.muted_foreground)
                        .child(t("有效期至")),
                )
                .child(div().text_size(px(12.)).child(format_date(&cert.valid_to))),
        );
        details = details.child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.colors.muted_foreground)
                        .child(t("签名算法")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .child(cert.signature_algorithm.clone()),
                ),
        );
        if let Some(key_size) = cert.key_size {
            details = details.child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.colors.muted_foreground)
                            .child(t("密钥")),
                    )
                    .child(div().text_size(px(12.)).child(format!(
                        "{} {} {}",
                        cert.public_key_algorithm,
                        key_size,
                        t("位")
                    ))),
            );
        }
        col = col.child(details);

        // 节点验证错误
        if !node.validation_errors.is_empty() {
            let mut errs = div().flex().flex_col().w_full().min_w_0().gap_0p5();
            for e in &node.validation_errors {
                errs = errs.child(div().min_w_0().text_size(px(11.)).child(format!("• {e}")));
            }
            col = col.child(
                ui::rich_banner(t("验证错误"), tone_color(Tone::Danger, cx), cx)
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(errs),
            );
        }

        // 主题 / 指纹复制
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Clipboard::new(SharedString::from(format!("ssl-chain-{index}-subject")))
                        .value(cert.subject.clone())
                        .label(t("复制主题"))
                        .small(),
                )
                .child(
                    Clipboard::new(SharedString::from(format!("ssl-chain-{index}-fp")))
                        .value(cert.fingerprint.clone())
                        .label(t("复制指纹"))
                        .small(),
                ),
        );

        ui::panel(cx).child(col)
    }

    /// 信任锚节点：路径终点为受信任根（服务器未发送、由客户端信任库提供）时展示
    fn trust_anchor_node(&self, anchor: &str, cx: &App) -> Div {
        let theme = cx.theme().clone();
        ui::panel(cx)
            .w_full()
            .max_w(px(680.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::badge(t("受信任根 CA"), tone_color(Tone::Success, cx)))
                    .child(ui::badge(t("客户端信任库"), tone_color(Tone::Muted, cx))),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(anchor.to_string()),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme.colors.muted_foreground)
                    .child(t(
                        "证书链锚定到此受信任根；根证书由客户端信任库提供，服务器无需发送",
                    )),
            )
    }

    // -----------------------------------------------------------------------
    // Tab 4：加密套件
    // -----------------------------------------------------------------------

    /// Tab 5：模拟低版本客户端握手兼容性（老系统 / 老浏览器能否连上）
    fn render_clients(&self, cx: &mut Context<Self>) -> Div {
        let info = match self.info.as_ref() {
            Some(info) => info,
            None => return ui::card(cx).child(ui::empty_hint(t("未获取到客户端兼容性信息"), cx)),
        };
        let clients = match info.client_compatibility.as_ref() {
            Some(clients) if !clients.is_empty() => clients,
            _ => {
                return ui::card(cx).child(ui::empty_hint(t("未获取到客户端兼容性信息"), cx));
            }
        };

        let supported_count = clients.iter().filter(|c| c.supported).count();
        let total = clients.len();
        let summary_tone = if supported_count == total {
            Tone::Success
        } else if supported_count == 0 {
            Tone::Danger
        } else {
            Tone::Warning
        };

        let mut card = ui::card(cx)
            .child(
                ui::card_header(t("客户端兼容性（模拟真实握手）"), cx).child(ui::badge(
                    &format!("{} / {} {}", supported_count, total, t("支持")),
                    tone_color(summary_tone, cx),
                )),
            )
            .child(ui::hint_text(
                t(
                    "按各系统的 TLS 版本与加密套件画像向服务器发起真实握手：若服务器拒绝了该客户端的全部组合，对应设备将无法连接此站点",
                ),
                cx,
            ));

        for client in clients {
            let (status_text, tone) = if client.supported {
                (t("支持"), Tone::Success)
            } else {
                (t("不支持"), Tone::Danger)
            };
            let mut meta = div().flex().flex_wrap().items_center().gap_2();
            meta = meta.child(ui::badge(status_text, tone_color(tone, cx)));
            if let Some(protocol) = &client.protocol {
                meta = meta.child(ui::badge(protocol, tone_color(Tone::Primary, cx)));
            }

            card = card.child(
                ui::panel(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(client.client.clone()),
                            )
                            .child(meta),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().colors.muted_foreground)
                            .child(match &client.cipher {
                                Some(cipher) => format!("{}: {}", t("协商套件"), cipher),
                                None => client.reason.clone(),
                            }),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(card)
    }

    fn render_cipher(&self, cx: &mut Context<Self>) -> Div {
        let info = match self.info.as_ref() {
            Some(info) => info,
            None => return ui::card(cx).child(ui::empty_hint(t("未获取到加密套件信息"), cx)),
        };
        let protocols = match info.protocol_support.as_ref() {
            Some(protocols) => protocols,
            None => {
                return ui::card(cx).child(ui::empty_hint(t("未获取到加密套件信息"), cx));
            }
        };

        let has_groups = protocols
            .iter()
            .any(|p| p.supported && !p.cipher_suites.is_empty());
        if !has_groups {
            return ui::card(cx).child(ui::empty_hint(t("未获取到加密套件信息"), cx));
        }

        let mut page = div().flex().flex_col().w_full().min_w_0().gap_3();

        // 服务器加密套件顺序偏好
        if let Some(server_order) = info.server_cipher_order {
            let tone = if server_order {
                Tone::Orange
            } else {
                Tone::Success
            };
            page = page.child(
                ui::card(cx)
                    .child(
                        ui::card_header(t("服务器加密套件顺序偏好"), cx).child(ui::badge(
                            if server_order {
                                t("服务器优先")
                            } else {
                                t("客户端优先")
                            },
                            tone_color(tone, cx),
                        )),
                    )
                    .child(ui::hint_text(
                        if server_order {
                            t("服务器按照自己的配置选择加密套件，忽略客户端的偏好。")
                        } else {
                            t("服务器会尊重客户端提供的加密套件顺序。")
                        },
                        cx,
                    )),
            );
        }

        // 按协议分组
        for (pi, protocol) in protocols
            .iter()
            .filter(|p| p.supported && !p.cipher_suites.is_empty())
            .enumerate()
        {
            let (proto_text, proto_tone) = if protocol.version.contains("1.3") {
                (t("推荐"), Tone::Success)
            } else if protocol.version.contains("1.2") {
                (t("安全"), Tone::Primary)
            } else if is_deprecated_version(&protocol.version) {
                (t("过时"), Tone::Warning)
            } else {
                (t("不安全"), Tone::Danger)
            };

            let mut header_badges = div().flex().flex_wrap().items_center().gap_1();
            header_badges = header_badges.child(ui::badge(proto_text, tone_color(proto_tone, cx)));
            if let Some(h2) = protocol.http2_support {
                header_badges = header_badges.child(ui::badge(
                    &format!("HTTP/2: {}", if h2 { "✓" } else { "✗" }),
                    tone_color(if h2 { Tone::Success } else { Tone::Muted }, cx),
                ));
            }
            if let Some(h3) = protocol.http3_support {
                header_badges = header_badges.child(ui::badge(
                    &format!("HTTP/3: {}", if h3 { "✓" } else { "✗" }),
                    tone_color(if h3 { Tone::Purple } else { Tone::Muted }, cx),
                ));
            }
            if let Some(spdy) = protocol.spdy_support {
                header_badges = header_badges.child(ui::badge(
                    &format!("SPDY: {}", if spdy { "✓" } else { "✗" }),
                    tone_color(if spdy { Tone::Success } else { Tone::Muted }, cx),
                ));
            }

            let mut section = ui::card(cx).child(ui::card_header(
                &format!(
                    "{} {} ({})",
                    protocol.version,
                    t("加密套件"),
                    protocol.cipher_suites.len()
                ),
                cx,
            ));

            if let Some(alpn) = &protocol.alpn_protocols {
                if !alpn.is_empty() {
                    let mut alpn_badges = div().flex().flex_wrap().items_center().gap_1();
                    for a in alpn {
                        alpn_badges = alpn_badges.child(ui::badge(a, tone_color(Tone::Purple, cx)));
                    }
                    section = section.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(ui::hint_text("ALPN:", cx))
                            .child(alpn_badges),
                    );
                }
            }

            for (ci, cipher) in protocol.cipher_suites.iter().enumerate() {
                let (strength_text, strength_tone) = match cipher.strength.as_str() {
                    "HIGH" => (t("高强度"), Tone::Success),
                    "MEDIUM" => (t("中等强度"), Tone::Warning),
                    "WEAK" => (t("弱加密"), Tone::Danger),
                    other => (other, Tone::Muted),
                };
                let mut cipher_meta = div().flex().flex_wrap().items_center().gap_2();
                cipher_meta =
                    cipher_meta.child(ui::badge(strength_text, tone_color(strength_tone, cx)));
                if cipher.server_order {
                    cipher_meta =
                        cipher_meta.child(ui::badge(t("服务器优先"), tone_color(Tone::Purple, cx)));
                }

                section = section.child(
                    ui::panel(cx).child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_family("Menlo")
                                            .child(cipher.name.clone()),
                                    )
                                    .child(cipher_meta),
                            )
                            .child(
                                Clipboard::new(SharedString::from(format!("ssl-cipher-{pi}-{ci}")))
                                    .value(cipher.name.clone())
                                    .label(t("复制"))
                                    .small(),
                            ),
                    ),
                );
            }

            page = page.child(section);
        }

        page
    }

    // -----------------------------------------------------------------------
    // Tab 5：CVE 漏洞
    // -----------------------------------------------------------------------

    fn render_cve(&mut self, cx: &mut Context<Self>) -> Div {
        let vulns = match self
            .info
            .as_ref()
            .and_then(|i| i.cve_vulnerabilities.as_ref())
        {
            Some(vulns) => vulns,
            None => {
                return ui::card(cx)
                    .child(ui::empty_hint(t("未进行漏洞检测"), cx))
                    .child(ui::hint_text(
                        t("请先运行 SSL 检测以获取完整的安全检测报告"),
                        cx,
                    ));
            }
        };
        if vulns.is_empty() {
            return ui::card(cx).child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_6()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tone_color(Tone::Success, cx))
                            .child(t("✓ 未发现可确认的安全问题")),
                    )
                    .child(ui::hint_text(
                        t("基于真实握手探测，未发现协议、加密套件或证书层面的安全问题"),
                        cx,
                    )),
            );
        }

        let count = |f: SeverityFilter| vulns.iter().filter(|v| f.matches(&v.severity)).count();

        // 严重等级过滤按钮组
        let muted_bg = cx.theme().colors.muted;
        let muted_fg = cx.theme().colors.muted_foreground;
        let mut filter_bar = ui::toolbar().child(ui::hint_text(t("严重等级过滤:"), cx));
        for f in SeverityFilter::ALL {
            let selected = self.severity_filter == f;
            let tone = f.tone();
            let (bg, fg) = if selected {
                (tone_color(tone, cx).opacity(0.12), tone_color(tone, cx))
            } else {
                (muted_bg, muted_fg)
            };
            filter_bar = filter_bar.child(
                div()
                    .id(SharedString::from(format!("ssl-sev-{}", f.slug())))
                    .px_2p5()
                    .py_1()
                    .rounded_full()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .bg(bg)
                    .text_color(fg)
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.severity_filter = f;
                        cx.notify();
                    }))
                    .child(format!("{} ({})", f.label(), count(f))),
            );
        }

        let mut list = div().flex().flex_col().w_full().min_w_0().gap_3();
        for v in vulns
            .iter()
            .filter(|v| self.severity_filter.matches(&v.severity))
        {
            list = list.child(self.vuln_card(v, cx));
        }

        let mut summary_grid = div().flex().flex_wrap().gap_4();
        for (label, f) in [
            ("严重", SeverityFilter::Critical),
            ("高危", SeverityFilter::High),
            ("中危", SeverityFilter::Medium),
        ] {
            summary_grid = summary_grid.child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone_color(f.tone(), cx))
                    .child(format!("{}: {}", t(label), count(f))),
            );
        }
        summary_grid = summary_grid.child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(tone_color(Tone::Primary, cx))
                .child(format!(
                    "{} {}",
                    t("当前显示:"),
                    count(self.severity_filter)
                )),
        );

        let summary_card = ui::card(cx)
            .child(ui::card_header(t("检测总结"), cx))
            .child(summary_grid)
            .child(ui::hint_text(
                t("ℹ️ 发现项分两类：一类由远程握手证据直接确认（协议、套件、证书、Heartbleed 回显、安全重协商与 DH 参数强度专项探测）；另一类基于服务器头披露的软件版本，在线匹配 NVD 的 CVE 受影响区间数据（Nginx/Apache/PHP/OpenSSL，类别标注「Web 服务」；在线不可用时回退内置快照）——仅代表披露版本落在受影响区间，发行版可能已回移植修复，请以发行版安全公告为准。依赖协议实现的漏洞（如各类 Padding Oracle）无法远程可靠判定，不在列表中。"),
                cx,
            ));

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(ui::hint_text(
                &format!(
                    "{} {} {}",
                    t("基于远程探测与版本披露匹配的安全发现共"),
                    vulns.len(),
                    t("项，每项均附观测证据")
                ),
                cx,
            ))
            .child(filter_bar)
            .child(list)
            .child(summary_card)
    }

    /// 单条安全发现卡片（severity 徽章 / category / grade_cap / 证据 / 建议 / 参考）。
    fn vuln_card(&self, v: &SecurityVulnerability, cx: &App) -> Div {
        let theme = cx.theme().clone();
        let sev_tone = severity_tone(&v.severity);

        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(ui::badge(&v.severity, tone_color(sev_tone, cx)))
            .child(ui::badge(
                &category_label(&v.category),
                tone_color(Tone::Purple, cx),
            ))
            .when(!v.grade_cap.is_empty(), |h| {
                h.child(ui::badge(
                    &format!("{} {}", t("等级封顶"), v.grade_cap),
                    tone_color(Tone::Foreground, cx),
                ))
            });

        let mut title_col = div().flex().flex_col().min_w_0().max_w_full().gap_0p5();
        title_col = title_col.child(
            div()
                .min_w_0()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(v.name.clone()),
        );
        if !v.cve_ids.is_empty() {
            title_col = title_col.child(
                div()
                    .min_w_0()
                    .text_size(px(11.))
                    .font_family("Menlo")
                    .text_color(theme.colors.muted_foreground)
                    .child(v.cve_ids.join(", ")),
            );
        }
        if !v.affected_components.is_empty() {
            title_col = title_col.child(
                div()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(theme.colors.muted_foreground)
                    .child(format!(
                        "{} {}",
                        t("影响组件:"),
                        v.affected_components.join(", ")
                    )),
            );
        }
        header = header.child(title_col);

        let mut card = ui::panel(cx)
            .w_full()
            .child(header)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(theme.colors.foreground)
                    .child(v.description.clone()),
            )
            .child(ui::warning_banner(
                &format!("🔍 {} {}", t("观测证据:"), v.evidence),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(t("修复建议")),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(theme.colors.muted_foreground)
                            .child(v.remediation.clone()),
                    ),
            );

        if !v.references.is_empty() {
            let mut refs = div().flex().flex_col().w_full().min_w_0().gap_0p5();
            for r in &v.references {
                // 链接仅展示为文本
                refs = refs.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.))
                        .font_family("Menlo")
                        .text_color(theme.colors.link)
                        .child(r.clone()),
                );
            }
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(t("参考资料")),
                    )
                    .child(refs),
            );
        }

        card
    }

    // -----------------------------------------------------------------------
    // Tab 6：安全评估
    // -----------------------------------------------------------------------

    fn render_security(&self, cx: &mut Context<Self>) -> Div {
        let info = match self.info.as_ref() {
            Some(info) => info,
            None => return ui::card(cx).child(ui::empty_hint(t("暂无安全评估信息"), cx)),
        };

        let mut page = div().flex().flex_col().w_full().min_w_0().gap_3();

        // 总分 + 四类分项（证书/协议/密钥交换/套件强度）+ 加权说明
        if let Some(score) = info.security_score {
            let grade_label = match &info.ssl_labs_rating {
                Some(rating) => format!("{} {} · {}", t("等级"), rating.grade, score_label(score)),
                None => score_label(score).to_string(),
            };
            let mut total = div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap_2()
                .py_2()
                .child(ui::stat_tile(&format!("{score}/100"), &grade_label, cx));

            if let Some(rating) = &info.ssl_labs_rating {
                let mut cells = div().flex().flex_wrap().gap_2();
                for (label, value) in [
                    ("证书", rating.certificate_score),
                    ("协议", rating.protocol_score),
                    ("密钥交换", rating.key_exchange_score),
                    ("套件强度", rating.cipher_strength_score),
                ] {
                    cells = cells.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .px_3()
                            .py_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().colors.muted)
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().colors.muted_foreground)
                                    .child(t(label)),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tone_color(score_tone(value), cx))
                                    .child(value.to_string()),
                            ),
                    );
                }
                total = total.child(cells);
                total = total.child(ui::hint_text(
                    t("加权权重：证书 30% / 协议 30% / 密钥交换 30% / 套件强度 10%；总分取各类别加权分与封顶上限中的较小值，每个问题只封顶一次。A+ 评级另需启用 HSTS 且 max-age 不少于 6 个月。"),
                    cx,
                ));
                total = total.child(ui::hint_text(
                    &format!("{} {}", t("评分说明:"), rating.details),
                    cx,
                ));
            }

            page = page.child(ui::card(cx).child(total));
        }

        // 安全策略检查清单：通过项同样展示——用户需要知道哪些已经检查、没有问题
        if let Some(checks) = info
            .security_checks
            .as_ref()
            .filter(|checks| !checks.is_empty())
        {
            let graded: Vec<&SecurityCheck> = checks
                .iter()
                .filter(|check| check.status == "pass" || check.status == "fail")
                .collect();
            let title = if graded.is_empty() {
                t("安全策略检查项").to_string()
            } else {
                format!(
                    "{} ({}/{})",
                    t("安全策略检查项"),
                    graded.iter().filter(|check| check.status == "pass").count(),
                    graded.len()
                )
            };
            let mut rows = div().flex().flex_col().min_w_0();
            for check in checks {
                rows = rows.child(check_row(check, cx));
            }
            page = page.child(
                ui::card(cx)
                    .child(ui::card_header(&title, cx))
                    .child(rows)
                    .child(ui::hint_text(
                        t("未能判定表示该项探测没有拿到结论（如握手被拒绝），不计入通过率；不适用表示服务器未启用对应机制。"),
                        cx,
                    )),
            );
        }

        // 等级封顶原因（applied_caps：finding → cap + reason）
        if let Some(rating) = &info.ssl_labs_rating {
            if !rating.applied_caps.is_empty() {
                let mut caps = div().flex().flex_col().w_full().min_w_0().gap_2();
                for cap in &rating.applied_caps {
                    caps = caps.child(
                        ui::rich_banner(
                            &format!("{} {} {}", cap.finding, t("→ 等级上限"), cap.cap),
                            tone_color(Tone::Orange, cx),
                            cx,
                        )
                        .flex_col()
                        .items_start()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .text_color(cx.theme().colors.muted_foreground)
                                .child(format!("{}{}", t("证据："), cap.reason)),
                        ),
                    );
                }
                page = page.child(
                    ui::card(cx)
                        .child(ui::card_header(
                            &format!("{} ({})", t("等级封顶原因"), rating.applied_caps.len()),
                            cx,
                        ))
                        .child(caps),
                );
            }
        }

        // 发现的安全问题
        if let Some(vulns) = &info.vulnerabilities {
            if !vulns.is_empty() {
                let mut items = div().flex().flex_col().w_full().min_w_0().gap_2();
                for v in vulns {
                    items = items.child(ui::error_banner(v, cx));
                }
                page = page.child(
                    ui::card(cx)
                        .child(ui::card_header(
                            &format!("{} ({})", t("发现的安全问题"), vulns.len()),
                            cx,
                        ))
                        .child(items),
                );
            }
        }

        // 安全配置建议
        if let Some(recs) = &info.recommendations {
            if !recs.is_empty() {
                let mut items = div().flex().flex_col().w_full().min_w_0().gap_2();
                for r in recs {
                    items = items.child(ui::rich_banner(r, tone_color(Tone::Primary, cx), cx));
                }
                page = page.child(
                    ui::card(cx)
                        .child(ui::card_header(
                            &format!("{} ({})", t("安全配置建议"), recs.len()),
                            cx,
                        ))
                        .child(items),
                );
            }
        }

        let has_content = info.security_score.is_some()
            || info.ssl_labs_rating.is_some()
            || info.vulnerabilities.as_ref().is_some_and(|v| !v.is_empty())
            || info.recommendations.as_ref().is_some_and(|r| !r.is_empty());
        if !has_content {
            return ui::card(cx).child(ui::empty_hint(t("暂无安全评估信息"), cx));
        }

        page
    }

    // -----------------------------------------------------------------------
    // 小部件
    // -----------------------------------------------------------------------

    fn example_chip(&self, text: &str, cx: &App) -> Div {
        ui::badge(text, cx.theme().colors.muted_foreground)
    }
}

impl Render for SslChecker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.show_results && self.info.is_some() {
            self.render_result(cx)
        } else {
            self.render_input(cx)
        }
    }
}

// ---------------------------------------------------------------------------
// 渲染辅助（模块级）
// ---------------------------------------------------------------------------

/// 键值行：label 左、等宽值右侧（可选复制按钮）。
fn kv_row(label: &str, value: String, copy: bool, cx: &App) -> Div {
    let mut row = ui::info_row(label, value.clone(), cx);
    if copy {
        row = row.child(
            Clipboard::new(SharedString::from(format!("ssl-kv-{label}")))
                .value(value)
                .label(t("复制"))
                .small(),
        );
    }
    row
}

/// 键值行：label 左、任意元素右（值区 flex_1，徽章组自带对齐）。
fn kv_row_value(label: &str, value: impl IntoElement, cx: &App) -> Div {
    let theme = cx.theme().clone();
    div()
        .flex()
        .items_start()
        .gap_3()
        .py_1()
        .child(
            div()
                .min_w(px(120.))
                .text_size(px(12.))
                .text_color(theme.colors.muted_foreground)
                .child(label.to_string()),
        )
        .child(div().flex_1().min_w(px(0.)).child(value))
}

/// 连接来源徽章：指定 IP / hosts 绑定 / 系统解析 / 未知。
fn source_badge(via: ConnectedVia, cx: &App) -> Div {
    let (text, tone) = match via {
        ConnectedVia::Specified => (t("指定 IP"), Tone::Primary),
        ConnectedVia::Hosts => (t("hosts 绑定"), Tone::Warning),
        ConnectedVia::System => (t("系统解析"), Tone::Muted),
        ConnectedVia::Unknown => (t("未知"), Tone::Muted),
    };
    ui::badge(text, tone_color(tone, cx))
}

/// hosts 绑定与解析卡：hosts 文件/绑定、本机解析、公共 DNS、一致性、本次连接来源。
/// 「一致」= 本机解析与公共 DNS 有交集；CDN / 内外网分离解析下不一致属正常，
/// 仅作提示不出警告。
fn render_hosts_binding(binding: &HostsBindingInfo, connected_ip: Option<&str>, cx: &App) -> Div {
    let muted = cx.theme().colors.muted_foreground;
    let mono_ips = |ips: &[String]| {
        div()
            .font_family("Menlo")
            .text_size(px(13.))
            .child(ips.join(", "))
    };
    let dash = || {
        div()
            .text_size(px(12.))
            .text_color(muted)
            .child("-")
            .into_any_element()
    };

    let rows = vec![
        kv_row_value(
            t("hosts 文件"),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(13.))
                        .child(binding.hosts_path.clone()),
                )
                .when(!binding.hosts_readable, |row| {
                    row.child(ui::badge(t("不可读"), tone_color(Tone::Warning, cx)))
                }),
            cx,
        ),
        kv_row_value(
            t("hosts 绑定"),
            if binding.bound_ips.is_empty() {
                ui::badge(t("未绑定"), tone_color(Tone::Muted, cx)).into_any_element()
            } else {
                mono_ips(&binding.bound_ips).into_any_element()
            },
            cx,
        ),
        kv_row_value(
            t("本机解析"),
            if binding.local_ips.is_empty() {
                dash()
            } else {
                mono_ips(&binding.local_ips).into_any_element()
            },
            cx,
        ),
        kv_row_value(
            t("公共 DNS"),
            match &binding.public_ips {
                None => ui::badge(t("未能查询"), tone_color(Tone::Warning, cx)).into_any_element(),
                Some(ips) if ips.is_empty() => {
                    ui::badge(t("无记录"), tone_color(Tone::Muted, cx)).into_any_element()
                }
                Some(ips) => div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(mono_ips(ips))
                    .when_some(binding.public_resolver.as_deref(), |row, server| {
                        row.child(div().text_size(px(11.)).text_color(muted).child(format!(
                            "{}{}{}",
                            t("（"),
                            server,
                            t("）")
                        )))
                    })
                    .into_any_element(),
            },
            cx,
        ),
        kv_row_value(
            t("一致性"),
            match binding.consistency() {
                Some(true) => {
                    ui::badge(t("一致"), tone_color(Tone::Success, cx)).into_any_element()
                }
                Some(false) => {
                    ui::badge(t("不一致"), tone_color(Tone::Warning, cx)).into_any_element()
                }
                None => dash(),
            },
            cx,
        ),
        kv_row_value(
            t("本次检测连接"),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(13.))
                        .child(connected_ip.unwrap_or("-").to_string()),
                )
                .child(source_badge(binding.connected_via, cx)),
            cx,
        ),
    ];

    ui::card(cx)
        .child(ui::card_header(t("hosts 绑定与解析"), cx))
        .child(ui::info_rows(rows, cx))
        .child(ui::hint_text(
            t("「不一致」常见于 CDN 智能解析、内外网分离解析或 DNS 劫持，请结合网络环境判断"),
            cx,
        ))
}

/// 支持/不支持 徽章行（None 显示 -）。
fn support_row(label: &str, supported: Option<bool>, cx: &App) -> Div {
    let theme = cx.theme().clone();
    let value = match supported {
        Some(ok) => ui::badge(
            if ok { t("支持") } else { t("不支持") },
            tone_color(if ok { Tone::Success } else { Tone::Danger }, cx),
        )
        .into_any_element(),
        None => div()
            .text_size(px(12.))
            .text_color(theme.colors.muted_foreground)
            .child("-")
            .into_any_element(),
    };
    div()
        .flex()
        .items_start()
        .gap_3()
        .py_1()
        .child(
            div()
                .min_w(px(120.))
                .text_size(px(12.))
                .text_color(theme.colors.muted_foreground)
                .child(label.to_string()),
        )
        .child(div().flex_1().child(value))
}

/// 观测值徽章（仅信息展示，不是缺陷判定）：true 绿色、false 灰色、None 显示 -。
fn observed_value(
    observed: Option<bool>,
    yes: &'static str,
    no: &'static str,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().colors.muted_foreground;
    let (text, tone) = match observed {
        Some(true) => (yes, Tone::Success),
        Some(false) => (no, Tone::Muted),
        None => {
            return div()
                .text_size(px(12.))
                .text_color(muted)
                .child("-")
                .into_any_element()
        }
    };
    ui::badge(text, tone_color(tone, cx)).into_any_element()
}

/// HSTS 观测：有效策略展示 max-age 与指令（绿）、未启用或无效为红、未取到响应显示 -。
fn hsts_value(hsts: Option<&HstsInfo>, cx: &App) -> AnyElement {
    let muted = cx.theme().colors.muted_foreground;
    let badge = |text: String, tone| ui::badge(&text, tone_color(tone, cx)).into_any_element();
    match hsts {
        Some(info) if info.is_valid() => {
            let mut text = format!("max-age={}", info.max_age.unwrap_or_default());
            if info.include_sub_domains {
                text.push_str("; includeSubDomains");
            }
            if info.preload {
                text.push_str("; preload");
            }
            badge(text, Tone::Success)
        }
        Some(info) if info.present => badge(t("配置无效").to_string(), Tone::Danger),
        Some(_) => badge(t("未启用").to_string(), Tone::Danger),
        None => div()
            .text_size(px(12.))
            .text_color(muted)
            .child("-")
            .into_any_element(),
    }
}

/// 安全策略检查项一行：状态标记 + 名称在左，观测细节（muted）在右。
fn check_row(check: &SecurityCheck, cx: &App) -> Div {
    let theme = cx.theme().clone();
    let (mark, tone) = match check.status.as_str() {
        "pass" => ("✓", Tone::Success),
        "fail" => ("✗", Tone::Danger),
        "na" => ("—", Tone::Muted),
        _ => ("?", Tone::Warning),
    };
    div()
        .flex()
        .items_start()
        .gap_3()
        .py_1()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .w(px(14.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone_color(tone, cx))
                        .child(mark.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.colors.foreground)
                        .child(check.name.clone()),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(theme.colors.muted_foreground)
                .child(check.detail.clone()),
        )
}

// ---------------------------------------------------------------------------
// 数据辅助
// ---------------------------------------------------------------------------

/// SSL 2.0 / 3.0（已废止）与 TLS 1.0 / 1.1（已弃用，含变体写法）视为不安全版本。
fn is_deprecated_version(version: &str) -> bool {
    version.starts_with("SSL ") || version.contains("1.0") || version.contains("1.1")
}

/// RFC3339 → 「YYYY-MM-DD HH:MM:SS +08:00」（无小数秒/解析不出时原样返回）。
fn format_date(raw: &str) -> String {
    let s = raw.replace('T', " ");
    match s.find('.') {
        Some(dot) => {
            let head = &s[..dot];
            let tz = s[dot..]
                .trim_start_matches('.')
                .trim_start_matches(|c: char| c.is_ascii_digit());
            if tz.is_empty() {
                head.to_string()
            } else {
                format!("{head}{tz}")
            }
        }
        None => s,
    }
}

/// 从 DN 中提取 CN；无 CN 时返回完整 DN。
fn extract_cn(dn: &str) -> String {
    for part in dn.split(',') {
        let t = part.trim();
        if t.to_lowercase().starts_with("cn=") {
            return t[3..].to_string();
        }
    }
    dn.to_string()
}

fn score_label(score: u32) -> &'static str {
    if score >= 90 {
        t("优秀")
    } else if score >= 70 {
        t("良好")
    } else if score >= 50 {
        t("一般")
    } else {
        t("较差")
    }
}

fn score_tone(score: u32) -> Tone {
    if score >= 90 {
        Tone::Success
    } else if score >= 70 {
        Tone::Warning
    } else if score >= 50 {
        Tone::Orange
    } else {
        Tone::Danger
    }
}

fn grade_tone(grade: &str) -> Tone {
    match grade {
        "A+" | "A" | "A-" => Tone::Success,
        "B" => Tone::Warning,
        "C" => Tone::Orange,
        "D" | "F" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn severity_tone(severity: &str) -> Tone {
    match severity {
        "CRITICAL" => Tone::Danger,
        "HIGH" => Tone::Orange,
        "MEDIUM" => Tone::Warning,
        "LOW" => Tone::Primary,
        _ => Tone::Muted,
    }
}

fn category_label(category: &str) -> String {
    match category {
        "protocol" => t("协议").to_string(),
        "cipher" => t("加密套件").to_string(),
        "certificate" => t("证书").to_string(),
        "key-exchange" => t("密钥交换").to_string(),
        "handshake" => t("握手").to_string(),
        "policy" => t("安全策略").to_string(),
        "web-service" => t("Web 服务").to_string(),
        other => other.to_string(),
    }
}
