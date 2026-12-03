//! Unicode 编解码。
//!
//! 手动触发：将文本转义为 `\uXXXX` 序列，或将 `\uXXXX` 序列还原为文本。

use devtools::i18n::t;
use gpui::{div, AppContext as _, IntoElement, ParentElement as _, Render, Styled as _, Window};
use gpui_component::input::TextareaState;
use gpui_component::ActiveTheme as _;

use crate::components::ui;

pub struct Unicode {
    input: gpui::Entity<TextareaState>,
    output: gpui::Entity<TextareaState>,
}

impl Unicode {
    pub fn create_view(window: &mut Window, cx: &mut gpui::App) -> gpui::AnyView {
        cx.new(|cx| Self::new(window, cx)).into()
    }

    pub fn new(window: &mut Window, cx: &mut gpui::Context<Self>) -> Self {
        Self {
            input: ui::new_textarea(window, cx),
            output: ui::new_textarea(window, cx),
        }
    }

    fn process(&mut self, encoded: bool, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let result = if encoded {
            devtools::text_tools::unicode::encode(&text)
        } else {
            devtools::text_tools::unicode::decode(&text)
        };
        self.output
            .update(cx, |state, cx| state.set_value(result.as_str(), window, cx));
        cx.notify();
    }
}

impl Render for Unicode {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        ui::tool_page("unicode")
            // 输入区
            .child(ui::card(cx).child(ui::field(t("输入:"), ui::edit_area(&self.input, 128.), cx)))
            // 居中操作按钮（手动触发）
            .child(
                div()
                    .flex()
                    .justify_center()
                    .gap_2()
                    .child(ui::primary_button(
                        "encode",
                        t("编码"),
                        cx.listener(|this, _ev, window, cx| this.process(true, window, cx)),
                    ))
                    .child(ui::secondary_button(
                        "decode",
                        t("解码"),
                        cx.listener(|this, _ev, window, cx| this.process(false, window, cx)),
                    )),
            )
            // 输出区（只读）
            .child(ui::card(cx).child(ui::field(
                t("输出:"),
                ui::result_area(&self.output, 128.),
                cx,
            )))
            // 固定说明
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_size(gpui::px(13.))
                    .text_color(theme.colors.muted_foreground)
                    .child(div().child(t("说明:")))
                    .child(div().child(t(
                        "编码: 将文本转义为 \\uXXXX Unicode 转义序列（如 > → \\u003E）",
                    )))
                    .child(div().child(t(
                        "解码: 将文本中的 \\uXXXX 转义序列还原为字符，非法序列原样保留",
                    ))),
            )
    }
}
