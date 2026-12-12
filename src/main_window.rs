//! 主窗口：左侧分类导航 + 右侧工具内容区。
//!
//! 侧栏布局（自上而下）：
//! - 搜索框（过滤工具）
//! - 按分类分组的工具列表（分类行带图标，搜索时显示扁平结果）
//! - 底部固定操作区：主题切换图标（循环浅色/深色/跟随系统）+ 设置图标（打开设置页）
//!
//! 「设置」不再作为侧栏工具项出现（registry 保留该分类供托盘/兜底分发），
//! 入口统一为底部齿轮图标打开的设置页（右侧内容区）。
//! 关闭按钮按 close_to_tray 配置隐藏到托盘；失焦不自动隐藏。

use crate::{components::ui, tool_window::ToolWindow, windows};
use devtools::config::{
    clamp_sidebar_width, ThemeMode, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH,
};
use devtools::i18n::{self, t, Language};
use devtools::registry::{self, ToolDefinition};
use gpui::{
    div, prelude::*, px, App, Axis, Context, CursorStyle, Div, DragMoveEvent, Empty, Entity,
    FocusHandle, Focusable, FontWeight, IntoElement, MouseButton, Render, SharedString, Window,
};
use gpui_component::{
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
    resizable::resize_handle,
    ActiveTheme as _, Icon, InteractiveElementExt as _, Sizable as _,
};
// 完整 Lucide 图标目录在 gpui-kit-assets（gpui_component::IconName 仅含组件子集）；
// 其 IconName 实现 IconNamed，可直接用于 Icon::new / Button::icon
use gpui_kit_assets::IconName;

/// 右侧内容区最小保护宽度（逻辑像素：防止侧栏拖太宽挤扁工具页）
const CONTENT_MIN_WIDTH: f32 = 480.;
/// 导航行高
const NAV_ROW_HEIGHT: f32 = 34.;

/// 侧栏分隔线拖拽负载（空视图，仅用于 GPUI 区分拖拽事件类型）。
#[derive(Clone)]
struct ResizeSidebar;

impl Render for ResizeSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub struct MainWindow {
    input: Entity<InputState>,
    input_focus: FocusHandle,
    query: String,
    /// 搜索命中（query 非空时显示扁平列表；设置走侧栏底部入口，不在结果中出现）
    results: Vec<&'static ToolDefinition>,
    /// 当前展示的工具（None = 欢迎页）
    selected_tool: Option<&'static ToolDefinition>,
    /// 待切换工具：open_tool 等无 window 上下文的入口只记录，
    /// 由 render（持有 window）创建工具页视图
    pending_tool: Option<&'static ToolDefinition>,
    /// 右侧内容区（选中工具后创建）
    content: Option<Entity<ToolWindow>>,
    /// 左侧菜单栏当前宽度（逻辑像素；支持拖动分隔线调整并持久化）
    sidebar_width: f32,
    /// 是否正处于分隔线拖动中（结束后统一持久化，避免拖拽中高频写盘）
    resizing_sidebar: bool,
    /// 上次渲染语言：语言切换是原地刷新（窗口不销毁），render 时检测
    /// 变化以更新烘焙进 InputState 的搜索框占位符（唯一非 render 现算文案）
    rendered_lang: Language,
}

impl MainWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(SharedString::from(t("搜索工具…"))));
        let input_focus = input.focus_handle(cx);

        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, _window, cx| match event {
                InputEvent::Change => {
                    let query = this.input.read(cx).value().to_string();
                    this.query = query.clone();
                    this.results = if query.is_empty() {
                        Vec::new()
                    } else {
                        registry::search_tools(&query)
                            .into_iter()
                            .filter(|tool| tool.category != "settings")
                            .collect()
                    };
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    // 搜索态 Enter：打开第一个命中工具（列表态 Enter 不抢行为）
                    if !this.query.is_empty() {
                        if let Some(tool) = this.results.first().copied() {
                            this.select_tool(tool, cx);
                        }
                    }
                }
                _ => {}
            },
        )
        .detach();

        Self {
            input,
            input_focus,
            query: String::new(),
            results: Vec::new(),
            selected_tool: None,
            pending_tool: None,
            content: None,
            sidebar_width: crate::config_state::get(cx).effective_sidebar_width(),
            resizing_sidebar: false,
            rendered_lang: i18n::current_language(),
        }
    }

    /// 按当前窗口总宽度计算侧栏允许的最大宽度，确保右侧内容区保留最小可用空间。
    fn max_sidebar_width(container_width: f32) -> f32 {
        if container_width <= 0. {
            return SIDEBAR_MAX_WIDTH;
        }
        SIDEBAR_MAX_WIDTH.min((container_width - CONTENT_MIN_WIDTH).max(SIDEBAR_MIN_WIDTH))
    }

    /// 处理分隔线拖动：实时更新侧栏宽度并保持左右调整光标。
    fn on_sidebar_drag_move(
        &mut self,
        ev: &DragMoveEvent<ResizeSidebar>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.resizing_sidebar {
            self.resizing_sidebar = true;
            cx.set_active_drag_cursor_style(CursorStyle::ResizeLeftRight, window);
        }
        let container_width: f32 = ev.bounds.size.width.into();
        let container_left: f32 = ev.bounds.left().into();
        let pointer_x: f32 = ev.event.position.x.into();
        let max_width = Self::max_sidebar_width(container_width);
        let next_width = clamp_sidebar_width((pointer_x - container_left).min(max_width));
        if (next_width - self.sidebar_width).abs() > f32::EPSILON {
            self.sidebar_width = next_width;
            cx.notify();
        }
    }

    /// 结束分隔线拖动并将宽度持久化到配置。
    fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if !self.resizing_sidebar {
            return;
        }
        self.resizing_sidebar = false;
        self.persist_sidebar_width(cx);
    }

    /// 双击分隔线恢复默认宽度并持久化。
    fn reset_sidebar_width(&mut self, cx: &mut Context<Self>) {
        self.resizing_sidebar = false;
        if (self.sidebar_width - SIDEBAR_DEFAULT_WIDTH).abs() > f32::EPSILON {
            self.sidebar_width = SIDEBAR_DEFAULT_WIDTH;
            self.persist_sidebar_width(cx);
            cx.notify();
        }
    }

    /// 将当前侧栏宽度写入应用配置（恢复默认时清空字段保持配置简洁；无变化则跳过写盘）。
    fn persist_sidebar_width(&self, cx: &mut Context<Self>) {
        let target = if (self.sidebar_width - SIDEBAR_DEFAULT_WIDTH).abs() <= f32::EPSILON {
            None
        } else {
            Some(self.sidebar_width)
        };
        if crate::config_state::get(cx).sidebar_width != target {
            crate::config_state::update(cx, |cfg| cfg.sidebar_width = target);
        }
    }

    /// 切换右侧内容区到指定工具（复用同一窗口，不再每工具开新窗）。
    ///
    /// 仅记录待切换工具并触发重渲染；工具页视图由 render 在持有 window
    /// 的上下文中创建（可在任意 App 上下文安全调用）。
    pub fn select_tool(&mut self, tool: &'static ToolDefinition, cx: &mut Context<Self>) {
        self.pending_tool = Some(tool);
        cx.notify();
    }

    /// 搜索框聚焦句柄（windows.rs 在持有 window 的上下文中直接 focus）。
    pub fn input_focus_handle(&self) -> &FocusHandle {
        &self.input_focus
    }

    /// 分类图标（壳层视觉映射；registry 分类 id 为权威来源）。
    fn category_icon(id: &str) -> IconName {
        match id {
            "encoding" => IconName::CodeXml,
            "certificate" => IconName::ShieldCheck,
            "network" => IconName::Globe,
            "dataformat" => IconName::Braces,
            "media" => IconName::Clapperboard,
            "developer" => IconName::SquareTerminal,
            "time" => IconName::Clock,
            _ => IconName::Settings,
        }
    }

    /// 当前主题模式对应的底部图标。
    fn theme_icon(mode: ThemeMode) -> IconName {
        match mode {
            ThemeMode::Light => IconName::Sun,
            ThemeMode::Dark => IconName::Moon,
            ThemeMode::System => IconName::Monitor,
        }
    }

    /// 侧栏一行工具导航。
    fn nav_row(
        &self,
        id: &str,
        label: &str,
        note: Option<&str>,
        selected: bool,
        on_click: impl Fn(&mut Window, &mut App) + Clone + 'static,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let theme = cx.theme().clone();
        let (row_bg, text_color) = if selected {
            (
                theme.colors.sidebar_accent,
                theme.colors.sidebar_accent_foreground,
            )
        } else {
            (gpui::transparent_black(), theme.colors.foreground)
        };
        let note_color = if selected {
            theme.colors.sidebar_accent_foreground.opacity(0.8)
        } else {
            theme.colors.muted_foreground
        };
        let id = SharedString::from(id.to_string());
        let label = label.to_string();
        let note = note.map(str::to_string);
        div()
            .id(id)
            .h(px(NAV_ROW_HEIGHT))
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .rounded(theme.radius)
            .bg(row_bg)
            .cursor_pointer()
            // hover 取 sidebar_accent 半透明（accent 在 light 下是近白灰，不可见）
            .hover(|style| style.bg(theme.colors.sidebar_accent.opacity(0.55)))
            .on_click(move |_, window, _cx| {
                // click 处于窗口事件 dispatch 中，此时同窗口 handle.update 会被
                // gpui 以重入为由拒绝（open_tool 内已与窗口操作解耦）：
                // 推迟到下一帧（dispatch 结束后）再打开工具
                let on_click = on_click.clone();
                window.on_next_frame(move |window, cx| on_click(window, cx))
            })
            .child(
                // 选中态只留底色 + 字重两种表达（原竖条指示冗余，已移除）
                div().flex_1().flex().items_center().min_w_0().child(
                    div()
                        .min_w_0()
                        .text_size(px(13.))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(text_color)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(label),
                ),
            )
            .children(note.map(|note| {
                div()
                    .flex_shrink_0()
                    .ml_2()
                    .text_size(px(11.))
                    .text_color(note_color)
                    .whitespace_nowrap()
                    .child(note)
            }))
    }

    /// 分类小标题（图标 + 名称；左缩进与工具行文本对齐）。
    fn category_header(&self, category: &registry::ToolCategory, cx: &App) -> Div {
        let theme = cx.theme().clone();
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .pl(px(11.))
            .pr_2()
            .pt_3()
            .pb_1()
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.colors.muted_foreground)
            .child(
                Icon::new(Self::category_icon(category.id))
                    .xsmall()
                    .flex_shrink_0()
                    .text_color(theme.colors.muted_foreground),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(t(category.name)),
            )
    }

    /// 侧栏工具列表（搜索态扁平结果 / 默认按分类分组）。
    fn sidebar_list(&self, cx: &App) -> Div {
        let theme = cx.theme().clone();
        let mut list = div().flex().flex_col().px_2().gap_0p5();

        if self.query.is_empty() {
            for category in registry::CATEGORIES {
                // 设置入口在侧栏底部（齿轮图标 → 设置页），不再列为工具项
                if category.id == "settings" {
                    continue;
                }
                let tools: Vec<_> = registry::tools_in_category(category.id).collect();
                if tools.is_empty() {
                    continue;
                }
                list = list.child(self.category_header(category, cx));
                for tool in tools {
                    let tool_id = tool.id;
                    let is_selected = self
                        .selected_tool
                        .is_some_and(|selected| selected.id == tool_id);
                    list = list.child(self.nav_row(
                        &format!("nav-{}", tool.id),
                        t(tool.name),
                        None,
                        is_selected,
                        move |_, cx| windows::open_tool(cx, tool_id),
                        cx,
                    ));
                }
            }
        } else {
            for tool in &self.results {
                let tool_id = tool.id;
                let category = t(registry::category_name(tool.category));
                let is_selected = self
                    .selected_tool
                    .is_some_and(|selected| selected.id == tool_id);
                list = list.child(self.nav_row(
                    &format!("nav-search-{}", tool.id),
                    t(tool.name),
                    Some(category),
                    is_selected,
                    move |_, cx| windows::open_tool(cx, tool_id),
                    cx,
                ));
            }
            if self.results.is_empty() {
                list = list.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(13.))
                        .text_color(theme.colors.muted_foreground)
                        .child(t("没有匹配的工具")),
                );
            }
        }
        list
    }

    /// 侧栏底部固定操作区：主题切换 + 设置页入口 + 工具数提示。
    fn sidebar_footer(&mut self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let theme_mode = crate::config_state::get(cx).theme;

        let theme_button = ui::icon_button("sidebar-theme", Self::theme_icon(theme_mode))
            .ghost()
            .small()
            .on_click(cx.listener(move |_, _, window, cx| {
                // 循环切换：浅色 → 深色 → 跟随系统（图标随当前模式变化）
                let next = match crate::config_state::get(cx).theme {
                    ThemeMode::Light => ThemeMode::Dark,
                    ThemeMode::Dark => ThemeMode::System,
                    ThemeMode::System => ThemeMode::Light,
                };
                crate::theme::set_mode(next, window, cx);
                cx.notify();
            }));

        let settings_button = ui::icon_button("sidebar-settings", IconName::Settings)
            .ghost()
            .small()
            .on_click(cx.listener(|this, _, _window, cx| {
                this.open_settings(cx);
            }));

        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1p5()
            .child(theme_button)
            .child(settings_button)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .text_color(theme.colors.muted_foreground)
                    .text_right()
                    .pr_1()
                    .child(format!("{} {}", registry::TOOLS.len(), t("个工具"))),
            )
    }

    /// 打开设置页（侧栏底部齿轮与欢迎页「偏好设置」卡共用）：
    /// 切换右侧内容区到 settings 工具页——设置的唯一页面形态。
    fn open_settings(&mut self, cx: &mut Context<Self>) {
        let Some(tool) = registry::get_tool_by_id("settings") else {
            return;
        };
        self.select_tool(tool, cx);
    }

    /// 欢迎页快捷工具（id 对应 registry；高频入口）。
    const QUICK_TOOL_IDS: &[&str] = &[
        "base64",
        "jsonformatter",
        "timestamp",
        "url",
        "md5crypto",
        "regextester",
    ];

    /// 右侧欢迎页（未选择工具时）：标题 + 分类卡片 + 常用工具 + 快捷键提示。
    fn welcome_page(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let theme = cx.theme().clone();
        let category_count = registry::CATEGORIES
            .iter()
            .filter(|c| c.id != "settings")
            .count();

        // 分类卡片网格（4×2：7 个分类 + 设置入口；点击卡片打开该分类第一个工具）
        let mut category_grid = div().grid().grid_cols(4).gap_2().w_full();
        for category in registry::CATEGORIES {
            if category.id == "settings" {
                continue;
            }
            let count = registry::tools_in_category(category.id).count();
            let first_tool = registry::tools_in_category(category.id).next();
            let icon = Self::category_icon(category.id);
            let card_id = SharedString::from(format!("home-cat-{}", category.id));
            category_grid = category_grid.child(
                div()
                    .id(card_id)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded(theme.radius_lg)
                    .bg(theme.colors.popover)
                    .cursor_pointer()
                    // hover 用 secondary（比卡片深一档、比页面更深）——muted 在
                    // light 下与页面背景同为 neutral-100，hover 等于「消失一块」
                    .hover(|style| style.bg(theme.colors.secondary))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        if let Some(tool) = first_tool {
                            this.select_tool(tool, cx);
                        }
                    }))
                    .child(
                        Icon::new(icon)
                            .small()
                            .text_color(theme.colors.muted_foreground),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.foreground)
                            .child(t(category.name)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.colors.muted_foreground)
                            .child(format!("{} {}", count, t("个工具"))),
                    ),
            );
        }
        // 设置入口卡（与分类卡同款样式，打开设置弹窗）
        category_grid = category_grid.child(
            div()
                .id("home-cat-settings")
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded(theme.radius_lg)
                .bg(theme.colors.popover)
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.secondary))
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.open_settings(cx);
                }))
                .child(
                    Icon::new(IconName::Settings)
                        .small()
                        .text_color(theme.colors.muted_foreground),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.foreground)
                        .child(t("偏好设置")),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.colors.muted_foreground)
                        .child(t("主题 · 托盘 · 自启")),
                ),
        );

        // 常用工具快捷入口（点击直接切换右侧内容区）：
        // 胶囊 chip（popover 底 + hover 抬升），ghost Button 无 hover 反馈
        let mut quick_row = div().flex().flex_wrap().gap_2();
        for &tool_id in Self::QUICK_TOOL_IDS {
            if let Some(tool) = registry::get_tool_by_id(tool_id) {
                quick_row = quick_row.child(
                    div()
                        .id(SharedString::from(format!("home-quick-{tool_id}")))
                        .px_3()
                        .py_1p5()
                        .rounded_full()
                        .bg(theme.colors.popover)
                        .text_size(px(13.))
                        .text_color(theme.colors.foreground)
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.colors.secondary))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.select_tool(tool, cx);
                        }))
                        .child(t(tool.name)),
                );
            }
        }

        div()
            .id("home-scroll")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .h_full()
            .overflow_y_scroll()
            .p_8()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .max_w(px(760.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground)
                                    .child(t("DevTools 开发者工具箱")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(theme.colors.muted_foreground)
                                    .child(format!(
                                        "{} {} · {} {} · {}",
                                        category_count,
                                        t("个分类"),
                                        registry::TOOLS.len(),
                                        t("个工具"),
                                        t("纯 Rust 原生渲染")
                                    )),
                            ),
                    )
                    .child(category_grid)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .w_full()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.muted_foreground)
                                    .child(t("常用工具")),
                            )
                            .child(quick_row),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.colors.muted_foreground)
                            .child(t(
                                "输入即搜索 · ↑↓ 选择 · Enter 打开 · 关闭窗口可隐藏到托盘",
                            )),
                    ),
            )
    }
}

impl Focusable for MainWindow {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.input_focus.clone()
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        // 语言原地刷新：占位符是唯一烘焙进 InputState 的文案，检测到语言
        // 变化时在此更新（render 上下文持有 window，set_placeholder 合法）
        let lang = i18n::current_language();
        if self.rendered_lang != lang {
            self.rendered_lang = lang;
            self.input.update(cx, |state, cx| {
                state.set_placeholder(t("搜索工具…"), window, cx);
            });
        }

        // 拖拽兜底收尾：若拖拽被窗口外移出/取消等路径终止而未触发 mouse_up，
        // 在下一次重绘时自动落盘并清理状态
        if self.resizing_sidebar && !cx.has_active_drag() {
            self.finish_sidebar_resize(cx);
        }

        // 消费待切换工具：创建工具页视图（需要 window，放这里统一处理）
        if let Some(tool) = self.pending_tool.take() {
            self.selected_tool = Some(tool);
            self.content = Some(cx.new(|cx| ToolWindow::new(tool, window, cx)));
        }

        // 动态保护渲染宽度：窗口缩窄时保证右侧内容区至少保留 CONTENT_MIN_WIDTH，
        // 同时不覆盖用户保存的偏好宽度，窗口拉大后可自然恢复
        let viewport_width: f32 = window.viewport_size().width.into();
        let effective_sidebar_width = self
            .sidebar_width
            .min(Self::max_sidebar_width(viewport_width));

        // 左侧导航栏（搜索框 / 工具列表 / 底部操作区）
        let sidebar = div()
            .w(px(effective_sidebar_width))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.colors.sidebar)
            // 搜索框：styled Input（前缀搜索图标 + 非空时显示清空按钮）
            .child(
                div().px_3().py_3().pb_2().child(
                    Input::new(&self.input)
                        .prefix(
                            Icon::new(IconName::Search)
                                .xsmall()
                                .text_color(theme.colors.muted_foreground),
                        )
                        .cleanable(true),
                ),
            )
            .child(
                div()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb_2()
                    .child(self.sidebar_list(cx)),
            )
            .child(self.sidebar_footer(cx));

        // 右侧内容区主体
        let content_body = match &self.content {
            Some(tool_view) => div()
                .size_full()
                .overflow_hidden()
                .child(tool_view.clone().into_any_element()),
            None => div().size_full().child(self.welcome_page(cx)),
        };

        // 右侧内容区容器：外层不设 overflow_hidden，保证挂在左边缘的
        // resize_handle（横跨边界左右各 4px 热区 + 悬浮药丸指示器）不被裁切
        let content = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(content_body)
            .child(
                resize_handle("sidebar-resize-handle", Axis::Horizontal)
                    .on_drag(ResizeSidebar, |drag, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| drag.clone())
                    })
                    .on_double_click(cx.listener(|this, _, _window, cx| {
                        this.reset_sidebar_width(cx);
                    })),
            );

        div()
            .id("main-window")
            .flex()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .on_drag_move(
                cx.listener(|this, ev: &DragMoveEvent<ResizeSidebar>, window, cx| {
                    this.on_sidebar_drag_move(ev, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    this.finish_sidebar_resize(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    this.finish_sidebar_resize(cx);
                }),
            )
            .child(sidebar)
            .child(content)
    }
}
