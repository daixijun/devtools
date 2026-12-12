//! 视频格式转换器。
//!
//! 功能：挂载检查 FFmpeg（系统 PATH 优先，缺失时支持应用内一键下载托管副本）、
//! 源/目标格式选择、指定输出目录 / 删除源文件（红字警告）、添加文件/目录（递归）、
//! 逐个 get_video_info 回填时长/分辨率、文件表格、逐个 convert_video 批量转换 + 进度条。
//!
//! 实现说明：
//! - 转换进度：core 的 convert_video 不回报 ffmpeg 单文件进度，进度条按
//!   「第 i 个 / 共 n 个」推进（与历史版本行为一致，单文件 progress 恒为 0）。
//! - 行内「删除」：无确认对话框，
//!   直接删除列表项（不会删除磁盘文件，仅移出待转换列表）。
//! - 「错误信息」列截断 30 字符（与历史版本一致），完整错误仍保留在行数据中。
//! - 转换期间禁用行删除（历史版本只禁用正在转换的行；避免批量循环中索引漂移）。
//! - Select 组件无 disabled 支持：FFmpeg 未就绪时仍可查看格式下拉，
//!   但所有动作按钮/复选框均禁用，动作入口全部收敛在按钮上。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use gpui::{div, prelude::*, px, App, Entity, FontWeight, IntoElement, SharedString, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    progress::Progress,
    select::{Select, SelectEvent, SelectState},
    ActiveTheme as _, Disableable as _,
};

use devtools::i18n::t;
use devtools::tools::video_converter::{
    convert_video, download_managed_ffmpeg, get_ffmpeg_source, get_video_info,
    platform_download_urls, DownloadCancel, FfmpegDownloadEvent, FfmpegSource,
    VideoConversionRequest,
};

use crate::components::select::{select_state, SimpleSelectDelegate};
use crate::components::{notify, ui};

/// 支持的视频格式（value / 显示 label）。
const VIDEO_FORMATS: [(&str, &str); 10] = [
    ("mp4", "MP4 (mp4)"),
    ("mov", "MOV (mov)"),
    ("avi", "AVI (avi)"),
    ("mkv", "MKV (mkv)"),
    ("wmv", "WMV (wmv)"),
    ("flv", "FLV (flv)"),
    ("webm", "WebM (webm)"),
    ("m4v", "M4V (m4v)"),
    ("3gp", "3GP (3gp)"),
    ("mpeg", "MPEG (mpeg)"),
];

const ALL_EXTS: [&str; 10] = [
    "mp4", "mov", "avi", "mkv", "wmv", "flv", "webm", "m4v", "3gp", "mpeg",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConvertStatus {
    Pending,
    Converting,
    Completed,
    Error,
}

/// 待转换文件行（名称可直接从 path 推得，不再单存）。
struct VideoItem {
    path: String,
    size: u64,
    duration: Option<String>,
    resolution: Option<String>,
    output_path: Option<String>,
    status: ConvertStatus,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadStage {
    Downloading,
    Verifying,
    Installing,
}

enum FfmpegState {
    Checking,
    Ready(FfmpegSource),
    Missing { last_error: Option<String> },
    Downloading { progress: f32, stage: DownloadStage },
}

pub struct VideoConverter {
    /// FFmpeg 就绪状态（系统安装 / 应用托管 / 缺失 / 下载中）
    ffmpeg: FfmpegState,
    /// 取消托管 FFmpeg 下载句柄（点取消或关闭视图时触发）
    download_cancel: DownloadCancel,
    /// 下载任务会话序号：取消或重开下载后递增，丢弃旧任务的过期事件
    download_seq: u64,
    /// 检测任务会话序号：避免过期检测覆盖新发起的下载或重新检测状态
    recheck_seq: u64,

    source_select: Entity<SelectState<SimpleSelectDelegate>>,
    target_select: Entity<SelectState<SimpleSelectDelegate>>,
    source_format: String,
    target_format: String,

    use_custom_dir: bool,
    custom_dir: Option<String>,
    delete_source: bool,

    files: Vec<VideoItem>,
    converting: bool,
    /// 当前正在转换的行下标（进度条）
    current: Option<usize>,
    /// 批量添加（选文件/目录）进行中
    batch_loading: bool,

    /// 批量转换完成横幅：(是否成功, 文案)
    banner: Option<(bool, String)>,
    error: Option<String>,
}

impl Drop for VideoConverter {
    fn drop(&mut self) {
        self.download_cancel.cancel();
    }
}

impl VideoConverter {
    pub fn create_view(window: &mut Window, cx: &mut App) -> gpui::AnyView {
        cx.new(|cx| Self::new(window, cx)).into()
    }

    fn new(window: &mut Window, cx: &mut gpui::Context<Self>) -> Self {
        let mut source_options: Vec<(&str, &str)> = vec![("auto", t("自动检测"))];
        source_options.extend(VIDEO_FORMATS);
        let source_select = select_state(window, cx, &source_options, 0);
        cx.subscribe(
            &source_select,
            |this, _, event: &SelectEvent<SimpleSelectDelegate>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.source_format = value.to_string();
                    cx.notify();
                }
            },
        )
        .detach();

        let target_select = select_state(window, cx, &VIDEO_FORMATS, 0);
        cx.subscribe(
            &target_select,
            |this, _, event: &SelectEvent<SimpleSelectDelegate>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.target_format = value.to_string();
                    cx.notify();
                }
            },
        )
        .detach();

        let mut this = Self {
            ffmpeg: FfmpegState::Checking,
            download_cancel: DownloadCancel::new(),
            download_seq: 0,
            recheck_seq: 0,
            source_select,
            target_select,
            source_format: "auto".into(),
            target_format: "mp4".into(),
            use_custom_dir: false,
            custom_dir: None,
            delete_source: false,
            files: Vec::new(),
            converting: false,
            current: None,
            batch_loading: false,
            banner: None,
            error: None,
        };
        this.recheck_ffmpeg(cx);
        this
    }

    /// 探测 FFmpeg 可用性（系统 PATH 优先，缺失时检查托管目录）。
    fn recheck_ffmpeg(&mut self, cx: &mut gpui::Context<Self>) {
        self.recheck_seq = self.recheck_seq.wrapping_add(1);
        let seq = self.recheck_seq;
        self.ffmpeg = FfmpegState::Checking;
        cx.notify();

        let mut rx = crate::core_rt::submit(cx, async move { get_ffmpeg_source().await });
        cx.spawn(async move |this, cx| {
            let Some(source) = rx.next().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.recheck_seq != seq {
                    return;
                }
                this.ffmpeg = if source.is_available() {
                    FfmpegState::Ready(source)
                } else {
                    FfmpegState::Missing { last_error: None }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// 一键下载并安装应用托管版 FFmpeg。
    fn start_download_ffmpeg(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        // 防御性中止任何在途下载与检测，并递增会话序号隔离旧事件流
        self.download_cancel.cancel();
        self.download_cancel = DownloadCancel::new();
        self.download_seq = self.download_seq.wrapping_add(1);
        self.recheck_seq = self.recheck_seq.wrapping_add(1);
        let seq = self.download_seq;
        let cancel = self.download_cancel.clone();
        self.ffmpeg = FfmpegState::Downloading {
            progress: 0.0,
            stage: DownloadStage::Downloading,
        };
        self.error = None;
        cx.notify();

        let mut rx = crate::core_rt::submit_multi(cx, move |tx| async move {
            download_managed_ffmpeg(tx, cancel).await
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = rx.next().await {
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        if this.download_seq != seq {
                            return;
                        }
                        match event {
                            FfmpegDownloadEvent::Progress(pct) => {
                                if let FfmpegState::Downloading { progress, .. } = &mut this.ffmpeg
                                {
                                    *progress = pct;
                                    cx.notify();
                                }
                            }
                            FfmpegDownloadEvent::Verifying => {
                                if let FfmpegState::Downloading { stage, .. } = &mut this.ffmpeg {
                                    *stage = DownloadStage::Verifying;
                                    cx.notify();
                                }
                            }
                            FfmpegDownloadEvent::Installing => {
                                if let FfmpegState::Downloading { stage, .. } = &mut this.ffmpeg {
                                    *stage = DownloadStage::Installing;
                                    cx.notify();
                                }
                            }
                            FfmpegDownloadEvent::Finished(path) => {
                                this.ffmpeg = FfmpegState::Ready(FfmpegSource::Managed(path));
                                this.error = None;
                                notify::toast_success(window, cx, t("FFmpeg 下载安装完成"));
                                cx.notify();
                            }
                            FfmpegDownloadEvent::Failed(msg) => {
                                this.ffmpeg = FfmpegState::Missing {
                                    last_error: Some(msg),
                                };
                                cx.notify();
                            }
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// 取消托管 FFmpeg 下载并回到未安装提示状态。
    fn cancel_download_ffmpeg(&mut self, cx: &mut gpui::Context<Self>) {
        self.download_seq = self.download_seq.wrapping_add(1);
        self.download_cancel.cancel();
        self.ffmpeg = FfmpegState::Missing { last_error: None };
        cx.notify();
    }

    // ------------------------------------------------------------------
    // 文件添加
    // ------------------------------------------------------------------

    /// 当前源格式对应的扩展名白名单。
    fn current_exts(&self) -> Vec<String> {
        if self.source_format == "auto" {
            ALL_EXTS.iter().map(|e| e.to_string()).collect()
        } else {
            vec![self.source_format.clone()]
        }
    }

    /// 「添加文件」：多选。
    fn add_files(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let exts = self.current_exts();
        let filter_name = if self.source_format == "auto" {
            t("视频文件").to_string()
        } else {
            format!("{} {}", self.source_format.to_uppercase(), t("视频文件"))
        };
        self.batch_loading = true;
        cx.notify();

        // None = 用户取消了对话框（区别于“选到 0 个文件”）
        let mut rx = crate::core_rt::submit(cx, async move {
            // rfd 必须在后台线程调用，避免阻塞 UI
            rfd::FileDialog::new()
                .add_filter(filter_name, &exts)
                .pick_files()
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.next().await.flatten();
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Some(paths) => this.collect_paths(paths, window, cx),
                None => {
                    this.batch_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 「添加目录」：递归收集视频文件。
    fn add_directory(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let exts = self.current_exts();
        self.batch_loading = true;
        cx.notify();

        let mut rx = crate::core_rt::submit(cx, async move {
            let dir = rfd::FileDialog::new().pick_folder()?;
            Some(walk_video_dir(&dir, &exts))
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.next().await.flatten();
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Some(paths) => this.collect_paths(paths, window, cx),
                None => {
                    this.batch_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 过滤、去重并入列表，随后逐个后台获取视频信息（时长/分辨率）。
    fn collect_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        self.batch_loading = false;
        let exts = self.current_exts();
        let valid: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|ext| exts.iter().any(|x| x.eq_ignore_ascii_case(ext)))
                    .unwrap_or(false)
            })
            .collect();

        if valid.is_empty() {
            let list = if self.source_format == "auto" {
                t("支持的视频格式").to_string()
            } else {
                format!("{} {}", self.source_format.to_uppercase(), t("格式"))
            };
            self.error = Some(format!("{} {} {}", t("没有找到"), list, t("的视频文件")));
            cx.notify();
            return;
        }

        let mut seen: HashSet<String> = self.files.iter().map(|f| f.path.clone()).collect();
        let mut jobs: Vec<(usize, String)> = Vec::new();
        for path in valid {
            let path_str = path.display().to_string();
            if !seen.insert(path_str.clone()) {
                continue; // 按 path 去重
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            self.files.push(VideoItem {
                path: path_str.clone(),
                size,
                duration: None,
                resolution: None,
                output_path: None,
                status: ConvertStatus::Pending,
                error: None,
            });
            jobs.push((self.files.len() - 1, path_str));
        }
        cx.notify();
        if jobs.is_empty() {
            return;
        }

        // 逐个 get_video_info 回填时长/分辨率（ffprobe 串行调用，放后台）
        let mut rx = crate::core_rt::submit(cx, async move {
            let mut results = Vec::new();
            for (index, path) in jobs {
                let info = get_video_info(path).await;
                results.push((index, info));
            }
            results
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = rx.next().await.unwrap_or_default();
            let _ = this.update_in(cx, |this, _window, cx| {
                for (index, info) in results {
                    if let Some(item) = this.files.get_mut(index) {
                        if let Ok(info) = info {
                            item.duration = Some(info.duration);
                            item.resolution = Some(info.resolution);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // 列表操作
    // ------------------------------------------------------------------

    fn remove_file(&mut self, index: usize, cx: &mut gpui::Context<Self>) {
        if self.converting {
            return;
        }
        self.files.remove(index);
        cx.notify();
    }

    fn clear_list(&mut self, cx: &mut gpui::Context<Self>) {
        self.files.clear();
        self.current = None;
        self.converting = false;
        self.banner = None;
        self.error = None;
        cx.notify();
    }

    fn copy_text(
        &mut self,
        text: Option<String>,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(text) = text {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            notify::toast_success(window, cx, t("已复制到剪贴板"));
        }
    }

    // ------------------------------------------------------------------
    // 批量转换
    // ------------------------------------------------------------------

    /// 计算输出路径：勾选自定义目录时写入该目录，否则写入源文件同目录
    /// （始终传绝对路径；相对文件名依赖进程 CWD，不可靠）。
    fn output_path_for(&self, item: &VideoItem) -> String {
        let stem = Path::new(&item.path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "output".into());
        let file_name = format!("{stem}.{}", self.target_format);
        if self.use_custom_dir {
            if let Some(dir) = &self.custom_dir {
                return Path::new(dir).join(file_name).display().to_string();
            }
        }
        Path::new(&item.path)
            .with_file_name(file_name)
            .display()
            .to_string()
    }

    fn start_conversion(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if self.files.is_empty() {
            self.error = Some(t("请先选择视频文件").into());
            cx.notify();
            return;
        }
        if !self.ffmpeg_ready() {
            self.error = Some(t("FFmpeg 未就绪，请先一键下载或手动安装 FFmpeg。").into());
            cx.notify();
            return;
        }
        let jobs: Vec<(String, String)> = self
            .files
            .iter()
            .map(|item| (item.path.clone(), self.output_path_for(item)))
            .collect();
        // 批内输出冲突预检：不同源文件映射到同一输出时会相互覆盖
        let mut seen_outputs = std::collections::HashSet::new();
        for (_, output) in &jobs {
            if !seen_outputs.insert(output.clone()) {
                self.error = Some(format!(
                    "{}: {}",
                    t("输出路径冲突：多个文件映射到同一输出"),
                    output
                ));
                cx.notify();
                return;
            }
        }
        let delete_source = self.delete_source;

        for item in self.files.iter_mut() {
            item.status = ConvertStatus::Pending;
            item.error = None;
            item.output_path = None;
        }
        self.converting = true;
        self.current = Some(0);
        self.banner = None;
        self.error = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            for (index, (input, output)) in jobs.into_iter().enumerate() {
                let alive = this
                    .update_in(cx, |this, _window, cx| {
                        this.current = Some(index);
                        if let Some(item) = this.files.get_mut(index) {
                            item.status = ConvertStatus::Converting;
                            item.error = None;
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }

                let request = VideoConversionRequest {
                    input_path: input,
                    output_path: output,
                    delete_source_file: Some(delete_source),
                };
                let mut rx = match cx.update(|_window, cx| {
                    crate::core_rt::submit(cx, async move { convert_video(request).await })
                }) {
                    Ok(rx) => rx,
                    Err(_) => return, // 窗口已关闭
                };
                let result = rx.next().await;

                let alive = this
                    .update_in(cx, |this, _window, cx| {
                        if let Some(item) = this.files.get_mut(index) {
                            match result {
                                Some(Ok(response)) => {
                                    item.status = ConvertStatus::Completed;
                                    item.output_path = Some(response.output_path);
                                    item.error = None;
                                }
                                Some(Err(message)) => {
                                    item.status = ConvertStatus::Error;
                                    item.error = Some(message);
                                }
                                None => {
                                    item.status = ConvertStatus::Error;
                                    item.error = Some(t("转换任务已中断").into());
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    return;
                }
            }

            // 全部完成：汇总横幅
            let _ = this.update_in(cx, |this, _window, cx| {
                this.converting = false;
                this.current = None;
                let success = this
                    .files
                    .iter()
                    .filter(|f| f.status == ConvertStatus::Completed)
                    .count();
                let failed = this
                    .files
                    .iter()
                    .filter(|f| f.status == ConvertStatus::Error)
                    .count();
                this.banner = Some(if failed == 0 {
                    (
                        true,
                        format!(
                            "✅ {} {} {}",
                            t("批量转换完成：成功转换"),
                            success,
                            t("个文件")
                        ),
                    )
                } else {
                    (
                        false,
                        format!(
                            "{} {} {}{} {}",
                            t("批量转换完成：成功转换"),
                            success,
                            t("个文件，"),
                            failed,
                            t("个文件转换失败")
                        ),
                    )
                });
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // 渲染
    // ------------------------------------------------------------------

    fn ffmpeg_ready(&self) -> bool {
        matches!(self.ffmpeg, FfmpegState::Ready(_))
    }

    fn ffmpeg_unavailable(&self) -> bool {
        !self.ffmpeg_ready()
    }

    fn settings_panel(&self, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let locked = self.converting || self.ffmpeg_unavailable();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex_col()
                            .gap_1()
                            .child(ui::field(t("源格式"), Select::new(&self.source_select), cx))
                            .child(ui::hint_text(
                                t("选择源视频文件格式，自动检测可支持所有格式"),
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex_col()
                            .gap_1()
                            .child(ui::field(
                                t("目标格式"),
                                Select::new(&self.target_select),
                                cx,
                            ))
                            .child(ui::hint_text(t("转换后的视频格式，MP4为通用格式"), cx)),
                    ),
            )
            .child(
                div().flex().flex_col().gap_2().child(
                    Checkbox::new("vc-use-dir")
                        .label(t("指定输出目录"))
                        .checked(self.use_custom_dir)
                        .disabled(locked)
                        .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                            this.use_custom_dir = *checked;
                            cx.notify();
                        })),
                ),
            )
            .when(self.use_custom_dir, |panel| {
                panel.child(self.output_dir_row(cx)).when_some(
                    self.custom_dir.clone(),
                    |panel, dir| {
                        panel.child(ui::hint_text(
                            &format!("{} {}", t("转换后的文件将保存到:"), dir),
                            cx,
                        ))
                    },
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        Checkbox::new("vc-del-src")
                            .label(t("删除源文件"))
                            .checked(self.delete_source)
                            .disabled(locked)
                            .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                this.delete_source = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().colors.danger)
                            .child(t("⚠️ 转换成功后自动删除源文件，此操作不可恢复，请谨慎使用")),
                    ),
            )
    }

    /// 自定义输出目录行（只读展示 + 选择/清除）。
    fn output_dir_row(&self, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let locked = self.converting || self.ffmpeg_unavailable();
        let dir_text = self
            .custom_dir
            .clone()
            .unwrap_or_else(|| t("选择输出目录...").into());
        let mut row = ui::file_row(&dir_text, cx).child(
            Button::new("vc-pick-dir")
                .label(t("选择目录"))
                .secondary()
                .disabled(locked)
                .on_click(cx.listener(|this, _ev, window, cx| {
                    this.pick_output_dir(window, cx);
                })),
        );
        if self.custom_dir.is_some() {
            row = row.child(
                Button::new("vc-clear-dir")
                    .label(t("清除"))
                    .secondary()
                    .disabled(locked)
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.custom_dir = None;
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn pick_output_dir(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let mut rx = crate::core_rt::submit(cx, async move {
            rfd::FileDialog::new()
                .pick_folder()
                .map(|p| p.display().to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let dir = rx.next().await.flatten();
            let _ = this.update_in(cx, |this, _window, cx| {
                this.custom_dir = dir;
                cx.notify();
            });
        })
        .detach();
    }

    fn table_header(&self, cx: &App) -> gpui::Div {
        ui::table_head(cx)
            .px_2()
            .pb_1()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::table_head_cell(t("路径信息"), cx)),
            )
            .child(
                ui::table_head_cell(t("大小"), cx)
                    .w(px(76.))
                    .flex_shrink_0(),
            )
            .child(
                ui::table_head_cell(t("时长"), cx)
                    .w(px(76.))
                    .flex_shrink_0(),
            )
            .child(
                ui::table_head_cell(t("分辨率"), cx)
                    .w(px(96.))
                    .flex_shrink_0(),
            )
            .child(
                ui::table_head_cell(t("状态"), cx)
                    .w(px(60.))
                    .flex_shrink_0(),
            )
            .child(
                ui::table_head_cell(t("错误信息"), cx)
                    .w(px(150.))
                    .flex_shrink_0(),
            )
            .child(
                ui::table_head_cell(t("操作"), cx)
                    .w(px(52.))
                    .flex_shrink_0(),
            )
    }

    fn table_row(&self, index: usize, item: &VideoItem, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let (status_text, status_color) = match item.status {
            ConvertStatus::Pending => (t("等待中"), theme.colors.warning),
            ConvertStatus::Converting => (t("转换中"), theme.colors.info),
            ConvertStatus::Completed => (t("已完成"), theme.colors.success),
            ConvertStatus::Error => (t("错误"), theme.colors.danger),
        };

        // 错误列截断 30 字符（完整错误保留在数据中）
        let error_text = item.error.as_ref().map(|e| {
            if e.chars().count() > 30 {
                format!("{}...", e.chars().take(30).collect::<String>())
            } else {
                e.clone()
            }
        });

        let src_path = item.path.clone();
        let out_path = if item.status == ConvertStatus::Completed {
            item.output_path.clone()
        } else {
            None
        };

        // 路径信息单元格：源路径（点击复制）+ 转换后路径（两行）
        let mut path_cell = div().flex_1().min_w_0().flex_col().gap_0p5().child(
            div()
                .id(("vc-src-path", index))
                .flex()
                .items_center()
                .min_w_0()
                .gap_1()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    let text = this.files.get(index).map(|f| f.path.clone());
                    this.copy_text(text, window, cx);
                }))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.colors.muted_foreground)
                        .child(t("源:")),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family("Menlo")
                        .text_color(theme.colors.foreground)
                        .child(src_path),
                ),
        );
        if let Some(path) = out_path {
            path_cell = path_cell.child(
                div()
                    .id(("vc-out-path", index))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_1()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        let text = this.files.get(index).and_then(|f| f.output_path.clone());
                        this.copy_text(text, window, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.colors.muted_foreground)
                            .child(t("转换后:")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family("Menlo")
                            .text_color(theme.colors.success)
                            .child(path),
                    ),
            );
        } else {
            path_cell = path_cell.child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.colors.muted_foreground)
                            .child(t("转换后:")),
                    )
                    .child(
                        div()
                            .text_color(theme.colors.muted_foreground)
                            .child(t("未转换")),
                    ),
            );
        }

        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .text_size(px(12.))
            .when(self.current == Some(index), |row| {
                row.bg(theme.colors.info.opacity(0.1))
            })
            .hover(|style| style.bg(theme.colors.muted))
            .child(path_cell)
            // 大小 / 时长 / 分辨率
            .child(list_cell(
                format_file_size(item.size),
                theme.colors.foreground,
                76.,
            ))
            .child(list_cell(
                item.duration.clone().unwrap_or_else(|| t("未知").into()),
                theme.colors.foreground,
                76.,
            ))
            .child(list_cell(
                item.resolution.clone().unwrap_or_else(|| t("未知").into()),
                theme.colors.foreground,
                96.,
            ))
            // 状态
            .child(
                div()
                    .w(px(60.))
                    .flex_shrink_0()
                    .child(ui::badge(status_text, status_color)),
            )
            // 错误信息
            .child(
                div()
                    .w(px(150.))
                    .flex_shrink_0()
                    .min_w_0()
                    .truncate()
                    .text_color(match &error_text {
                        Some(_) => theme.colors.danger,
                        None => theme.colors.muted_foreground,
                    })
                    .child(error_text.unwrap_or_else(|| "-".into())),
            )
            // 操作：删除（仅从列表移除，不删磁盘文件；转换中禁用）
            .child(
                div()
                    .w(px(52.))
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .child(
                        Button::new(("vc-remove", index))
                            .label(t("删除"))
                            .danger()
                            .disabled(self.converting || self.ffmpeg_unavailable())
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.remove_file(index, cx);
                            })),
                    ),
            )
    }
    fn render_ffmpeg_banner(&self, cx: &mut gpui::Context<Self>) -> Option<gpui::Div> {
        let theme = cx.theme().clone();
        match &self.ffmpeg {
            FfmpegState::Checking => Some(ui::loading_row(t("正在检查 FFmpeg 安装状态..."), cx)),
            FfmpegState::Ready(FfmpegSource::Managed(_)) => Some(ui::rich_banner(
                t("已启用应用内置管理的 FFmpeg 组件"),
                theme.colors.success,
                cx,
            )),
            FfmpegState::Ready(_) => None,
            FfmpegState::Downloading { progress, stage } => {
                let pct = (*progress * 100.0).round() as u32;
                let title = match stage {
                    DownloadStage::Downloading => {
                        format!("{} {pct}%", t("正在下载 FFmpeg 组件..."))
                    }
                    DownloadStage::Verifying => t("正在校验完整性（SHA-256）...").to_string(),
                    DownloadStage::Installing => t("正在解压并验证 FFmpeg...").to_string(),
                };
                let mut banner = ui::rich_banner(&title, theme.colors.info, cx)
                    .flex_col()
                    .items_stretch()
                    .gap_2();
                if *stage == DownloadStage::Downloading {
                    banner = banner
                        .child(Progress::new("vc-dl-progress").value(*progress * 100.0))
                        .child(div().flex().justify_end().child(ui::secondary_button(
                            "vc-dl-cancel",
                            t("取消"),
                            cx.listener(|this, _ev, _window, cx| {
                                this.cancel_download_ffmpeg(cx);
                            }),
                        )));
                }
                Some(banner)
            }
            FfmpegState::Missing { last_error } => {
                let can_auto_download = !platform_download_urls().is_empty();
                let mut actions = div().flex().items_center().gap_2();
                if can_auto_download {
                    actions = actions.child(ui::primary_button(
                        "vc-dl-ffmpeg",
                        t("一键下载 FFmpeg"),
                        cx.listener(|this, _ev, window, cx| {
                            this.start_download_ffmpeg(window, cx);
                        }),
                    ));
                }
                actions = actions.child(ui::secondary_button(
                    "vc-recheck-ffmpeg",
                    t("重新检测"),
                    cx.listener(|this, _ev, _window, cx| {
                        this.recheck_ffmpeg(cx);
                    }),
                ));

                let mut banner = ui::rich_banner(
                    t("未检测到 FFmpeg，下载组件后即可使用视频转换功能"),
                    theme.colors.warning,
                    cx,
                )
                .flex_col()
                .items_start()
                .gap_2()
                .child(actions);

                if let Some(err) = last_error {
                    banner = banner.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.colors.danger)
                            .child(err.clone()),
                    );
                }

                banner = banner.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .text_size(px(12.))
                        .text_color(theme.colors.muted_foreground)
                        .child(div().child(t("或手动安装后点击「重新检测」：")))
                        .child(
                            div()
                                .font_family("Menlo")
                                .child("• macOS: brew install ffmpeg"),
                        )
                        .child(div().child(t("• Windows: 下载 FFmpeg 并添加到 PATH")))
                        .child(
                            div()
                                .font_family("Menlo")
                                .child("• Linux: sudo apt install ffmpeg (Ubuntu/Debian)"),
                        )
                        .child(
                            div()
                                .font_family("Menlo")
                                .child("• Linux: sudo dnf install ffmpeg (Fedora)"),
                        ),
                );
                Some(banner)
            }
        }
    }
}

/// 固定宽度单元格（超长文本省略号截断）。
fn list_cell(text: impl Into<SharedString>, color: gpui::Hsla, width: f32) -> gpui::Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .min_w_0()
        .truncate()
        .text_color(color)
        .child(text.into())
}

impl gpui::Render for VideoConverter {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let unavailable = self.ffmpeg_unavailable();

        ui::tool_page("videoconverter")
            // FFmpeg 状态：检查中 / 未安装（含一键下载）/ 下载进度 / 托管就绪
            .children(self.render_ffmpeg_banner(cx))
            // 转换设置卡
            .child(
                ui::card(cx)
                    .child(ui::card_header(t("转换设置"), cx))
                    .child(self.settings_panel(cx)),
            )
            // 文件列表区
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.colors.foreground)
                                    .child(format!(
                                        "{} ({} {})",
                                        t("待转换文件列表"),
                                        self.files.len(),
                                        t("个文件")
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        ui::secondary_button(
                                            "vc-add-files",
                                            t("添加文件"),
                                            cx.listener(|this, _ev, window, cx| {
                                                this.add_files(window, cx);
                                            }),
                                        )
                                        .disabled(self.batch_loading || unavailable),
                                    )
                                    .child(
                                        ui::secondary_button(
                                            "vc-add-dir",
                                            t("添加目录"),
                                            cx.listener(|this, _ev, window, cx| {
                                                this.add_directory(window, cx);
                                            }),
                                        )
                                        .disabled(self.batch_loading || unavailable),
                                    ),
                            ),
                    )
                    .when(self.batch_loading, |list| {
                        list.child(ui::loading_row(t("正在读取文件信息..."), cx))
                    })
                    .when(!self.files.is_empty(), |list| {
                        let rows = (0..self.files.len())
                            .map(|i| self.table_row(i, &self.files[i], cx))
                            .collect::<Vec<gpui::Div>>();
                        list.child(
                            div()
                                .id("vc-table-scroll")
                                .max_h(px(300.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(self.table_header(cx))
                                .child(ui::table_rows(rows, cx)),
                        )
                    })
                    .when(self.files.is_empty() && !self.batch_loading, |list| {
                        list.child(ui::empty_hint(
                            t("暂无待转换文件，请点击右上角按钮添加文件或目录"),
                            cx,
                        ))
                    }),
            )
            // 转换控制（列表非空时显示）
            .when(!self.files.is_empty(), |page| {
                let total = self.files.len();
                let current = self.current.unwrap_or(0);
                let pct = if self.converting && total > 0 {
                    ((current + 1) as f32 / total as f32).min(1.)
                } else {
                    0.
                };
                page.child(
                    ui::card(cx)
                        .child(ui::card_header(t("转换控制"), cx))
                        .when(self.converting, |card| {
                            card.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .text_size(px(12.))
                                            .text_color(theme.colors.muted_foreground)
                                            .child(format!(
                                                "{} {} / {} {}",
                                                t("总体进度:"),
                                                current + 1,
                                                total,
                                                t("个文件")
                                            ))
                                            .child(format!("{:.0}%", pct * 100.)),
                                    )
                                    .child(Progress::new("vc-progress").value(pct * 100.)),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    ui::primary_button(
                                        "vc-start",
                                        if self.converting {
                                            t("转换中...")
                                        } else {
                                            t("开始转换")
                                        },
                                        cx.listener(|this, _ev, window, cx| {
                                            this.start_conversion(window, cx);
                                        }),
                                    )
                                    .flex_1()
                                    .loading(self.converting)
                                    .disabled(
                                        self.converting
                                            || unavailable
                                            || (self.use_custom_dir && self.custom_dir.is_none()),
                                    ),
                                )
                                .child(
                                    ui::secondary_button(
                                        "vc-clear",
                                        t("清空列表"),
                                        cx.listener(|this, _ev, _window, cx| {
                                            this.clear_list(cx);
                                        }),
                                    )
                                    .flex_1()
                                    .disabled(self.converting || unavailable),
                                ),
                        ),
                )
            })
            // 错误横条
            .when_some(self.error.clone(), |page, error| {
                page.child(ui::error_banner(&error, cx))
            })
            // 完成横幅
            .when_some(self.banner.clone(), |page, banner| {
                let (success, text) = banner;
                page.child(if success {
                    ui::success_banner(&text, cx)
                } else {
                    ui::error_banner(&text, cx)
                })
            })
    }
}

/// 递归收集目录下的视频文件。
fn walk_video_dir(dir: &Path, exts: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_video_dir(&path, exts));
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if exts.iter().any(|x| x.eq_ignore_ascii_case(ext)) {
                out.push(path);
            }
        }
    }
    out
}

fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["Bytes", "KB", "MB", "GB"];
    if bytes == 0 {
        return "0 Bytes".into();
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    format!("{:.2} {}", size, UNITS[unit])
}
