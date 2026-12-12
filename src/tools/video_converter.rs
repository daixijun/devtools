use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoConversionRequest {
    pub input_path: String,
    pub output_path: String,
    pub delete_source_file: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoConversionResponse {
    pub success: bool,
    pub output_path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoInfo {
    pub name: String,
    pub size: String,
    pub format: String,
    pub duration: String,
    pub resolution: String,
    pub path: String,
}

/// FFmpeg 可用来源：优先复用系统 PATH，缺失时回退应用托管副本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfmpegSource {
    /// 系统 PATH 中的 FFmpeg
    System,
    /// DevTools 应用数据目录下按需下载管理的独立 FFmpeg
    Managed(PathBuf),
    /// 未检测到可用 FFmpeg
    Missing,
}

impl FfmpegSource {
    pub fn is_available(&self) -> bool {
        !matches!(self, Self::Missing)
    }
}

/// 托管 FFmpeg 下载安装事件流（与 `utils::updater::UpdateEvent` 同构）。
#[derive(Debug, Clone)]
pub enum FfmpegDownloadEvent {
    /// 下载进度（0.0..=1.0）
    Progress(f32),
    /// 下载完成，正在校验 SHA-256
    Verifying,
    /// 校验通过，正在解压并验证可执行文件
    Installing,
    /// 安装完成（托管 `ffmpeg` 路径）
    Finished(PathBuf),
    /// 任一环节失败
    Failed(String),
}

/// 托管 FFmpeg 下载取消句柄（支持即时唤醒并中断在途网络请求）。
#[derive(Clone, Default)]
pub struct DownloadCancel {
    cancelled: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl DownloadCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// 等待直到取消标志置位（先注册 waiter 再检查标志，避免丢失唤醒）。
    async fn wait_cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// 防止同一时间并发触发多次 FFmpeg 下载写入同一目录。
static FFMPEG_DOWNLOAD_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// 下载互斥与临时目录清理守卫：无论正常结束、取消、报错还是 panic，
/// 均先清理 `download_work_dir()`，再释放静态标志，避免与后续新任务争抢临时目录或永久锁死。
struct DownloadLockGuard;

impl DownloadLockGuard {
    fn try_acquire() -> Option<Self> {
        FFMPEG_DOWNLOAD_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for DownloadLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(download_work_dir());
        FFMPEG_DOWNLOAD_IN_PROGRESS.store(false, Ordering::Release);
    }
}

enum DownloadOutcome {
    Finished(PathBuf),
    Cancelled,
    Failed(String),
}

async fn race_cancel<T>(
    cancel: &DownloadCancel,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = cancel.wait_cancelled() => None,
        val = fut => Some(val),
    }
}

const FFMPEG_BIN_NAME: &str = if cfg!(target_os = "windows") {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};

const FFPROBE_BIN_NAME: &str = if cfg!(target_os = "windows") {
    "ffprobe.exe"
} else {
    "ffprobe"
};

/// 托管 FFmpeg 存放目录（`dirs::data_dir()/devtools/bin`）。
pub fn managed_ffmpeg_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("devtools")
        .join("bin")
}

/// 托管 FFmpeg 下载解压的临时工作目录。
fn download_work_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("devtools")
        .join("ffmpeg-download")
}

/// 构造静默子进程命令（Windows 上禁用控制台黑框闪烁）。
fn silent_command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW：GUI 进程拉起 ffmpeg/ffprobe 时不弹控制台窗口
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 验证给定可执行程序能否正常运行 `-version`。
fn probe_binary_works(program: impl AsRef<OsStr>) -> bool {
    silent_command(program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 检测当前 FFmpeg 来源（系统优先，缺失时检查应用托管目录）。
pub fn detect_ffmpeg_source() -> FfmpegSource {
    if probe_binary_works("ffmpeg") {
        return FfmpegSource::System;
    }
    let managed = managed_ffmpeg_dir().join(FFMPEG_BIN_NAME);
    if managed.is_file() && probe_binary_works(&managed) {
        return FfmpegSource::Managed(managed);
    }
    FfmpegSource::Missing
}

/// 解析可用的 `ffmpeg` 可执行路径（系统优先，否则返回托管路径）。
fn resolve_ffmpeg_bin() -> Option<OsString> {
    match detect_ffmpeg_source() {
        FfmpegSource::System => Some(OsString::from("ffmpeg")),
        FfmpegSource::Managed(path) => Some(path.into_os_string()),
        FfmpegSource::Missing => None,
    }
}

/// 解析可用的 `ffprobe` 可执行路径（系统优先，否则检查托管目录；缺失返回 None）。
fn resolve_ffprobe_bin() -> Option<OsString> {
    if probe_binary_works("ffprobe") {
        return Some(OsString::from("ffprobe"));
    }
    let managed = managed_ffmpeg_dir().join(FFPROBE_BIN_NAME);
    if managed.is_file() && probe_binary_works(&managed) {
        return Some(managed.into_os_string());
    }
    None
}

/// 当前平台托管 FFmpeg 静态构建 zip 候选下载 URL（按顺序回退，均为官方脚本重定向地址）。
///
/// 全部采用 `.zip` + 同路径 `.sha256` 校验，复用纯 Rust `zip`（miniz_oxide deflate）解压，
/// 三平台零新增 C 依赖。
pub fn platform_download_urls() -> &'static [&'static str] {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        &[
            "https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/release/ffmpeg.zip",
            "https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/snapshot/ffmpeg.zip",
        ]
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        &[
            "https://ffmpeg.martin-riedl.de/redirect/latest/macos/amd64/release/ffmpeg.zip",
            "https://ffmpeg.martin-riedl.de/redirect/latest/macos/amd64/snapshot/ffmpeg.zip",
        ]
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        &[
            "https://ffmpeg.martin-riedl.de/redirect/latest/linux/amd64/release/ffmpeg.zip",
            "https://ffmpeg.martin-riedl.de/redirect/latest/linux/amd64/snapshot/ffmpeg.zip",
        ]
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        &[
            "https://ffmpeg.martin-riedl.de/redirect/latest/linux/arm64/release/ffmpeg.zip",
            "https://ffmpeg.martin-riedl.de/redirect/latest/linux/arm64/snapshot/ffmpeg.zip",
        ]
    }
    #[cfg(all(
        target_os = "windows",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        &["https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"]
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(
            target_os = "windows",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
    )))]
    {
        &[]
    }
}

/// 下载并安装托管版 FFmpeg 到应用数据目录（进度经 `tx` 回流）。
///
/// 流程：候选 URL 探测 → 流式下载并累计 SHA-256 → 拉取 `.sha256` 校验 →
/// 解压 `ffmpeg`（及包内附带的 `ffprobe`）到 `managed_ffmpeg_dir()` → 冒烟校验 `-version`。
/// 若用户主动取消，静默结束且不发送 `Failed` 事件（UI 已自行切回未就绪态）。
pub async fn download_managed_ffmpeg(
    tx: UnboundedSender<FfmpegDownloadEvent>,
    cancel: DownloadCancel,
) {
    let Some(lock_guard) = DownloadLockGuard::try_acquire() else {
        let _ = tx.unbounded_send(FfmpegDownloadEvent::Failed(
            "已有 FFmpeg 下载任务进行中".into(),
        ));
        return;
    };

    let outcome = run_ffmpeg_download(&tx, &cancel).await;
    // 先清理临时目录并释放全局锁，再向 UI 发送终态事件，确保用户立即重试不会撞锁
    drop(lock_guard);

    match outcome {
        DownloadOutcome::Finished(bin_path) => {
            let _ = tx.unbounded_send(FfmpegDownloadEvent::Finished(bin_path));
        }
        DownloadOutcome::Cancelled => {}
        DownloadOutcome::Failed(msg) => {
            let _ = tx.unbounded_send(FfmpegDownloadEvent::Failed(msg));
        }
    }
}

async fn run_ffmpeg_download(
    tx: &UnboundedSender<FfmpegDownloadEvent>,
    cancel: &DownloadCancel,
) -> DownloadOutcome {
    let urls = platform_download_urls();
    if urls.is_empty() {
        return DownloadOutcome::Failed(
            "当前平台架构暂不支持自动下载 FFmpeg，请按下方指引手动安装".into(),
        );
    }

    let client = match reqwest::Client::builder()
        .user_agent(format!("DevTools/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
    {
        Ok(c) => c,
        Err(e) => return DownloadOutcome::Failed(format!("构建 HTTP 客户端失败: {e}")),
    };

    // 顺序尝试候选地址，取首个 HTTP 2xx 响应，并记录最终重定向 URL（供对应 .sha256 校验）
    let mut response = None;
    let mut last_err = String::new();
    for url in urls {
        if cancel.is_cancelled() {
            return DownloadOutcome::Cancelled;
        }
        let Some(send_res) = race_cancel(cancel, client.get(*url).send()).await else {
            return DownloadOutcome::Cancelled;
        };
        match send_res {
            Ok(resp) if resp.status().is_success() => {
                response = Some(resp);
                break;
            }
            Ok(resp) => {
                last_err = format!("HTTP {} ({url})", resp.status());
            }
            Err(e) => {
                last_err = format!("{e}");
            }
        }
    }
    let Some(resp) = response else {
        return DownloadOutcome::Failed(format!("连接 FFmpeg 下载源失败: {last_err}"));
    };
    let final_url = resp.url().to_string();
    let total = resp.content_length().unwrap_or(0);

    let work_dir = download_work_dir();
    let _ = std::fs::remove_dir_all(&work_dir);
    if let Err(e) = std::fs::create_dir_all(&work_dir) {
        return DownloadOutcome::Failed(format!("创建临时目录失败: {e}"));
    }
    let archive_path = work_dir.join("ffmpeg.zip");

    // 流式落盘并同步计算 SHA-256
    let mut file = match std::fs::File::create(&archive_path) {
        Ok(f) => f,
        Err(e) => return DownloadOutcome::Failed(format!("创建临时压缩包失败: {e}")),
    };
    let mut hasher = sha2::Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_pct: f32 = 0.0;
    let mut stream = resp;
    loop {
        let Some(chunk_res) = race_cancel(cancel, stream.chunk()).await else {
            return DownloadOutcome::Cancelled;
        };
        let bytes = match chunk_res {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => return DownloadOutcome::Failed(format!("下载 FFmpeg 中断: {e}")),
        };
        if let Err(e) = file.write_all(&bytes) {
            return DownloadOutcome::Failed(format!("写入临时文件失败: {e}"));
        }
        hasher.update(&bytes);
        downloaded += bytes.len() as u64;
        if total > 0 {
            let pct = (downloaded as f32 / total as f32).min(1.0);
            if pct - last_pct >= 0.005 {
                let _ = tx.unbounded_send(FfmpegDownloadEvent::Progress(pct));
                last_pct = pct;
            }
        }
    }
    if let Err(e) = file.flush() {
        return DownloadOutcome::Failed(format!("刷新临时文件失败: {e}"));
    }
    drop(file);
    let _ = tx.unbounded_send(FfmpegDownloadEvent::Progress(1.0));

    if cancel.is_cancelled() {
        return DownloadOutcome::Cancelled;
    }

    // 下载并比对同构建对应的 .sha256 文件
    let _ = tx.unbounded_send(FfmpegDownloadEvent::Verifying);
    let actual_sha256 = hex::encode(hasher.finalize());
    let sha_url = format!("{final_url}.sha256");
    let Some(sha_resp_res) = race_cancel(cancel, client.get(&sha_url).send()).await else {
        return DownloadOutcome::Cancelled;
    };
    let sha_resp = match sha_resp_res.and_then(|r| r.error_for_status()) {
        Ok(r) => r,
        Err(e) => return DownloadOutcome::Failed(format!("下载 SHA-256 校验文件失败: {e}")),
    };
    let Some(sha_text_res) = race_cancel(cancel, sha_resp.text()).await else {
        return DownloadOutcome::Cancelled;
    };
    let expected_text = match sha_text_res {
        Ok(t) => t,
        Err(e) => return DownloadOutcome::Failed(format!("读取 SHA-256 校验文件失败: {e}")),
    };
    let expected_sha256 = match parse_sha256_text(&expected_text) {
        Ok(h) => h,
        Err(e) => return DownloadOutcome::Failed(e),
    };
    if actual_sha256 != expected_sha256 {
        return DownloadOutcome::Failed(format!(
            "FFmpeg 安装包校验失败（期望 {expected_sha256}，实际 {actual_sha256}），请重试"
        ));
    }

    if cancel.is_cancelled() {
        return DownloadOutcome::Cancelled;
    }

    // 解压并验证可执行文件（放阻塞线程池避免阻塞 tokio worker）
    let _ = tx.unbounded_send(FfmpegDownloadEvent::Installing);
    let dest_dir = managed_ffmpeg_dir();
    let archive_for_extract = archive_path.clone();
    let dest_for_extract = dest_dir.clone();
    let extract_res = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        let (bin, probe_bin) = extract_ffmpeg_from_zip(&archive_for_extract, &dest_for_extract)?;
        if !probe_binary_works(&bin) {
            // 冒烟失败时清理刚落盘的不可执行文件，避免应用数据目录残留数十 MB 垃圾
            let _ = std::fs::remove_file(&bin);
            if let Some(p) = probe_bin {
                let _ = std::fs::remove_file(p);
            }
            return Err("解压后的 FFmpeg 无法执行，请检查系统安全设置或改为手动安装".into());
        }
        Ok(bin)
    })
    .await;

    match extract_res {
        Ok(Ok(bin)) => DownloadOutcome::Finished(bin),
        Ok(Err(e)) => DownloadOutcome::Failed(e),
        Err(e) => DownloadOutcome::Failed(format!("解压任务异常中断: {e}")),
    }
}

/// 解析 `.sha256` 文本，支持 `<64-hex>  <filename>` 或纯 `<64-hex>` 格式。
fn parse_sha256_text(content: &str) -> Result<String, String> {
    let hash = content
        .lines()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.split_whitespace().next())
        .ok_or_else(|| "SHA-256 校验文件为空".to_string())?;
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("SHA-256 校验文件格式异常: {hash}"));
    }
    Ok(hash.to_ascii_lowercase())
}

/// 从 zip 压缩包中安全提取 `ffmpeg`（以及可选的 `ffprobe`）到 `dest_dir`。
///
/// 仅匹配固定目标文件名，忽略目录层级（防止路径穿越），先写 `.new` 再原子替换。
/// 返回 `(ffmpeg_path, optional_ffprobe_path)`。
fn extract_ffmpeg_from_zip(
    archive_path: &Path,
    dest_dir: &Path,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("创建 FFmpeg 目录失败: {e}"))?;

    let file = std::fs::File::open(archive_path).map_err(|e| format!("打开压缩包失败: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("读取 zip 压缩包失败: {e}"))?;

    let mut ffmpeg_entry_idx = None;
    let mut ffprobe_entry_idx = None;

    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|e| format!("读取 zip 条目失败: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry
            .name()
            .map_err(|e| format!("解析 zip 条目名失败: {e}"))?;
        let base_name = raw_name.rsplit(['/', '\\']).next().unwrap_or("");
        if base_name.eq_ignore_ascii_case(FFMPEG_BIN_NAME) {
            ffmpeg_entry_idx = Some(i);
        } else if base_name.eq_ignore_ascii_case(FFPROBE_BIN_NAME) {
            ffprobe_entry_idx = Some(i);
        }
    }

    let ffmpeg_idx = ffmpeg_entry_idx.ok_or_else(|| format!("压缩包内未找到 {FFMPEG_BIN_NAME}"))?;

    let ffmpeg_dest =
        extract_single_zip_binary(&mut archive, ffmpeg_idx, dest_dir, FFMPEG_BIN_NAME)?;
    let ffprobe_dest = ffprobe_entry_idx.and_then(|probe_idx| {
        // ffprobe 为可选项（macOS/Linux 单文件包不含），解压失败不阻断 ffmpeg 安装
        extract_single_zip_binary(&mut archive, probe_idx, dest_dir, FFPROBE_BIN_NAME).ok()
    });

    Ok((ffmpeg_dest, ffprobe_dest))
}

fn extract_single_zip_binary(
    archive: &mut zip::ZipArchive<std::fs::File>,
    index: usize,
    dest_dir: &Path,
    target_name: &str,
) -> Result<PathBuf, String> {
    let mut entry = archive
        .by_index(index)
        .map_err(|e| format!("读取 {target_name} 条目失败: {e}"))?;
    let staged = dest_dir.join(format!("{target_name}.new"));
    let final_path = dest_dir.join(target_name);
    let _ = std::fs::remove_file(&staged);

    let mut out = std::fs::File::create(&staged).map_err(|e| format!("创建目标文件失败: {e}"))?;
    std::io::copy(&mut entry, &mut out).map_err(|e| format!("解压 {target_name} 失败: {e}"))?;
    out.flush()
        .map_err(|e| format!("刷新 {target_name} 失败: {e}"))?;
    drop(out);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("设置 {target_name} 执行权限失败: {e}"))?;
    }

    if let Err(e) = std::fs::rename(&staged, &final_path) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("安装 {target_name} 失败: {e}"));
    }

    Ok(final_path)
}

/// 验证输入文件是否存在且是有效的视频文件
fn validate_input_file(input_path: &str) -> Result<PathBuf, String> {
    let path = Path::new(input_path);

    if !path.exists() {
        return Err(format!("输入文件不存在: {}", input_path));
    }

    if !path.is_file() {
        return Err(format!("输入路径不是文件: {}", input_path));
    }

    // 检查文件扩展名
    if let Some(extension) = path.extension() {
        let ext = extension.to_string_lossy().to_lowercase();
        if ![
            "mov", "mp4", "avi", "mkv", "wmv", "flv", "webm", "m4v", "3gp", "mpeg", "mpg",
        ]
        .contains(&ext.as_str())
        {
            return Err(format!("不支持的文件格式: {}", ext));
        }
    } else {
        return Err("文件没有扩展名，无法确定格式".to_string());
    }

    Ok(path.to_path_buf())
}

/// 生成输出文件路径
fn generate_output_path(input_path: &Path, custom_output_path: &str) -> Result<PathBuf, String> {
    let output_path = if custom_output_path.is_empty() {
        // 如果没有指定输出路径，使用输入文件所在目录，并转换为 MP4
        let mut output = input_path.to_path_buf();
        if let Some(stem) = input_path.file_stem() {
            output.set_file_name(format!("{}_converted.mp4", stem.to_string_lossy()));
        } else {
            output.set_file_name("converted_video.mp4");
        }
        output
    } else {
        // 使用调用方提供的输出路径
        PathBuf::from(custom_output_path)
    };

    Ok(output_path)
}

/// 按目标容器扩展名匹配兼容的 FFmpeg 音视频编码参数。
///
/// 避免统一写死 `libx264 + aac + faststart` 导致 WebM / AVI / WMV / FLV / MPEG
/// 等容器封装失败或产出不兼容播放器（如 10-bit 像素格式导致 QuickTime 无法播放）。
fn codec_args_for_extension(ext: &str) -> &'static [&'static str] {
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" | "mov" => &[
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-preset",
            "medium",
            "-crf",
            "23",
            "-movflags",
            "+faststart",
        ],
        "mkv" => &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-preset", "medium", "-crf",
            "23",
        ],
        "webm" => &[
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "30",
            "-b:v",
            "0",
            "-c:a",
            "libopus",
        ],
        "avi" => &[
            "-c:v",
            "mpeg4",
            "-q:v",
            "5",
            "-c:a",
            "libmp3lame",
            "-q:a",
            "4",
        ],
        "flv" => &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "44100", "-preset",
            "medium", "-crf", "23",
        ],
        "wmv" => &["-c:v", "wmv2", "-q:v", "5", "-c:a", "wmav2"],
        "3gp" => &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "44100", "-ac", "2",
            "-preset", "medium", "-crf", "23",
        ],
        "mpeg" | "mpg" => &["-c:v", "mpeg2video", "-q:v", "5", "-c:a", "mp2"],
        _ => &[
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-preset", "medium", "-crf",
            "23",
        ],
    }
}

/// 组装 FFmpeg 转换命令参数。
fn build_ffmpeg_args(input_path: &Path, output_path: &Path) -> Vec<OsString> {
    let ext = output_path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut args = vec![OsString::from("-i"), input_path.as_os_str().to_os_string()];
    for arg in codec_args_for_extension(&ext) {
        args.push(OsString::from(arg));
    }
    args.push(OsString::from("-y"));
    args.push(output_path.as_os_str().to_os_string());
    args
}

/// 使用 FFmpeg 转换视频
fn convert_video_with_ffmpeg(
    ffmpeg_bin: &OsStr,
    input_path: &Path,
    output_path: &Path,
) -> Result<(), String> {
    // 检查输出目录是否存在，如果不存在则创建
    if let Some(parent) = output_path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败: {}", e))?;
        }
    }

    let args = build_ffmpeg_args(input_path, output_path);
    let mut command = silent_command(ffmpeg_bin);
    command.args(&args);

    // 执行转换
    let output = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 FFmpeg 进程失败: {}", e))?
        .wait_with_output()
        .map_err(|e| format!("等待 FFmpeg 进程完成失败: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let error_msg = String::from_utf8_lossy(&output.stderr);
        Err(format!("视频转换失败: {}", error_msg))
    }
}

/// 通过 `ffprobe` JSON 输出提取时长与分辨率。
fn probe_with_ffprobe(ffprobe_bin: &OsStr, input_path: &Path) -> Result<(String, String), String> {
    let output = silent_command(ffprobe_bin)
        .arg("-v")
        .arg("quiet")
        .arg("-print_format")
        .arg("json")
        .arg("-show_format")
        .arg("-show_streams")
        .arg(input_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("获取视频信息失败: {}", e))?;

    if !output.status.success() {
        return Err("无法读取视频文件信息".to_string());
    }

    let probe_output = String::from_utf8_lossy(&output.stdout);
    let probe_data: serde_json::Value =
        serde_json::from_str(&probe_output).map_err(|e| format!("解析视频信息失败: {}", e))?;

    let duration = probe_data
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .map(format_duration)
        .unwrap_or_else(|| "未知".to_string());

    let resolution = probe_data
        .get("streams")
        .and_then(|s| s.as_array())
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream.get("codec_type").and_then(|t| t.as_str()) == Some("video"))
        })
        .and_then(|video_stream| {
            let width = video_stream
                .get("width")
                .and_then(|w| w.as_u64())
                .unwrap_or(0);
            let height = video_stream
                .get("height")
                .and_then(|h| h.as_u64())
                .unwrap_or(0);
            if width > 0 && height > 0 {
                Some(format!("{}x{}", width, height))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "未知".to_string());

    Ok((duration, resolution))
}

/// 当环境仅有 `ffmpeg` 而无 `ffprobe` 时，通过 `ffmpeg -hide_banner -i` 解析 stderr 元信息。
fn probe_with_ffmpeg(ffmpeg_bin: &OsStr, input_path: &Path) -> Result<(String, String), String> {
    let output = silent_command(ffmpeg_bin)
        .arg("-hide_banner")
        .arg("-i")
        .arg(input_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("获取视频信息失败: {}", e))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_ffmpeg_probe_result(&stderr)
}

/// 解析 `ffmpeg -hide_banner -i` 的 stderr；若未出现有效媒体头（`Input #0`）
/// 且未提取到时长或分辨率，说明输入文件损坏或并非有效媒体，返回错误而非静默回填「未知」。
fn parse_ffmpeg_probe_result(stderr: &str) -> Result<(String, String), String> {
    let (duration, resolution) = parse_ffmpeg_probe_output(stderr);
    if duration.is_none() && resolution.is_none() && !stderr.contains("Input #0") {
        return Err("无法读取视频文件信息".to_string());
    }
    Ok((
        duration.unwrap_or_else(|| "未知".to_string()),
        resolution.unwrap_or_else(|| "未知".to_string()),
    ))
}

/// 从 `ffmpeg -i` 的 stderr 输出解析 `(时长, 分辨率)`。
fn parse_ffmpeg_probe_output(stderr: &str) -> (Option<String>, Option<String>) {
    let mut duration = None;
    let mut resolution = None;

    for line in stderr.lines() {
        let trimmed = line.trim();

        // 示例：Duration: 00:01:23.45, start: 0.000000, bitrate: 1500 kb/s
        if duration.is_none() {
            if let Some(rest) = trimmed.strip_prefix("Duration:") {
                let raw = rest.split(',').next().unwrap_or("").trim();
                if let Some(secs) = parse_hms_duration(raw) {
                    duration = Some(format_duration(secs));
                }
            }
        }

        // 示例：Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709), 1920x1080 [SAR 1:1 DAR 16:9], 1200 kb/s, 30 fps
        if resolution.is_none() && trimmed.starts_with("Stream #") && trimmed.contains("Video:") {
            if let Some(after_video) = trimmed.split_once("Video:").map(|(_, r)| r) {
                resolution = parse_video_stream_resolution(after_video);
            }
        }
    }

    (duration, resolution)
}

/// 解析 `HH:MM:SS.xx` 为总秒数（`N/A` 或非法格式返回 None）。
fn parse_hms_duration(raw: &str) -> Option<f64> {
    let mut parts = raw.split(':');
    let hours: f64 = parts.next()?.trim().parse().ok()?;
    let minutes: f64 = parts.next()?.trim().parse().ok()?;
    let seconds: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || hours < 0.0 || minutes < 0.0 || seconds < 0.0 {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// 从 FFmpeg `Video:` 流描述逗号分段中提取 `<width>x<height>` 分辨率。
fn parse_video_stream_resolution(video_desc: &str) -> Option<String> {
    for segment in video_desc.split(',') {
        // 去掉紧跟在分辨率后的 `[SAR ... DAR ...]` 等括号说明，取首个空白分词
        let token = segment.split_whitespace().next().unwrap_or("");
        let Some((w_str, h_str)) = token.split_once('x') else {
            continue;
        };
        if w_str.is_empty()
            || h_str.is_empty()
            || !w_str.bytes().all(|b| b.is_ascii_digit())
            || !h_str.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Ok(w) = w_str.parse::<u32>() else {
            continue;
        };
        let Ok(h) = h_str.parse::<u32>() else {
            continue;
        };
        // 过滤 `0x...` 十六进制标签等非分辨率字段（w 必须非 0）
        if w > 0 && h > 0 {
            return Some(format!("{w}x{h}"));
        }
    }
    None
}

/// 获取视频文件信息（内部函数：优先 `ffprobe`，不可用时自动回退 `ffmpeg -i`）。
fn extract_video_info(input_path: &Path) -> Result<VideoInfo, String> {
    let (duration, resolution) = if let Some(ffprobe) = resolve_ffprobe_bin() {
        match probe_with_ffprobe(&ffprobe, input_path) {
            Ok(pair) => pair,
            Err(_) => match resolve_ffmpeg_bin() {
                Some(ffmpeg) => probe_with_ffmpeg(&ffmpeg, input_path)?,
                None => return Err("无法读取视频文件信息".to_string()),
            },
        }
    } else if let Some(ffmpeg) = resolve_ffmpeg_bin() {
        probe_with_ffmpeg(&ffmpeg, input_path)?
    } else {
        return Err("FFmpeg 未安装，无法读取视频信息".to_string());
    };

    Ok(VideoInfo {
        name: input_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        size: std::fs::metadata(input_path)
            .map(|m| format!("{:.2} MB", m.len() as f64 / 1024.0 / 1024.0))
            .unwrap_or_else(|_| "未知".to_string()),
        format: input_path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_uppercase(),
        duration,
        resolution,
        path: input_path.to_string_lossy().to_string(),
    })
}

/// 将秒数格式化为 HH:MM:SS 格式
fn format_duration(seconds: f64) -> String {
    let total_seconds = seconds as i64;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        format!("{:02}:{:02}:{:02}", hours, minutes, seconds)
    } else {
        format!("{:02}:{:02}", minutes, seconds)
    }
}

/// 转换视频文件
pub async fn convert_video(
    request: VideoConversionRequest,
) -> Result<VideoConversionResponse, String> {
    let Some(ffmpeg_bin) = resolve_ffmpeg_bin() else {
        return Err(
            "FFmpeg 未安装。可点击页面上的「一键下载 FFmpeg」，或手动安装后重试：\n\nmacOS: brew install ffmpeg\nWindows: 下载 FFmpeg 并添加到 PATH\nLinux: sudo apt install ffmpeg (Ubuntu/Debian) 或 sudo dnf install ffmpeg (Fedora)"
                .to_string(),
        );
    };

    // 验证输入文件
    let input_path = validate_input_file(&request.input_path)?;

    // 生成输出路径
    let output_path = generate_output_path(&input_path, &request.output_path)?;

    // 输出守卫：同文件 / 已存在的输出一律拒绝（ffmpeg -y 会先截断输出；
    // 同路径输入输出会被 ffmpeg 拒绝，但给出的报错用户不可读）
    super::ensure_output_safe(
        input_path.to_string_lossy().as_ref(),
        output_path.to_string_lossy().as_ref(),
    )?;

    // 执行转换
    convert_video_with_ffmpeg(&ffmpeg_bin, &input_path, &output_path)?;

    // 删除源文件（如果用户选择删除）
    let mut deletion_message = String::new();
    if request.delete_source_file.unwrap_or(false) {
        match std::fs::remove_file(&input_path) {
            Ok(_) => {
                deletion_message = "，源文件已删除".to_string();
            }
            Err(e) => {
                eprintln!("删除源文件失败: {}", e);
                deletion_message = format!("，但删除源文件失败: {}", e);
            }
        }
    }

    let response = VideoConversionResponse {
        success: true,
        output_path: output_path.to_string_lossy().to_string(),
        message: format!("视频转换成功完成！{}", deletion_message),
    };

    Ok(response)
}

/// 获取视频文件信息
pub async fn get_video_info(input_path: String) -> Result<VideoInfo, String> {
    let path = validate_input_file(&input_path)?;
    let info = extract_video_info(&path)?;
    Ok(info)
}

/// 获取 FFmpeg 来源（系统 PATH / 应用托管 / 未安装）
pub async fn get_ffmpeg_source() -> FfmpegSource {
    tokio::task::spawn_blocking(detect_ffmpeg_source)
        .await
        .unwrap_or(FfmpegSource::Missing)
}

/// 检查 FFmpeg 是否可用（兼容既有调用点）
pub async fn check_ffmpeg_available() -> Result<bool, String> {
    Ok(get_ffmpeg_source().await.is_available())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_args_match_each_target_container() {
        let mp4 = codec_args_for_extension("mp4");
        assert!(mp4.contains(&"libx264"));
        assert!(mp4.contains(&"aac"));
        assert!(mp4.contains(&"+faststart"));
        assert!(mp4.contains(&"yuv420p"));

        let webm = codec_args_for_extension("webm");
        assert!(webm.contains(&"libvpx-vp9"));
        assert!(webm.contains(&"libopus"));
        assert!(!webm.contains(&"+faststart"));

        let mkv = codec_args_for_extension("mkv");
        assert!(mkv.contains(&"libx264"));
        assert!(!mkv.contains(&"+faststart"));

        let avi = codec_args_for_extension("avi");
        assert!(avi.contains(&"mpeg4"));
        assert!(avi.contains(&"libmp3lame"));

        let flv = codec_args_for_extension("flv");
        assert!(flv.contains(&"libx264"));
        assert!(flv.contains(&"44100"));

        let wmv = codec_args_for_extension("wmv");
        assert!(wmv.contains(&"wmv2"));
        assert!(wmv.contains(&"wmav2"));

        let mpeg = codec_args_for_extension("mpeg");
        assert!(mpeg.contains(&"mpeg2video"));
        assert!(mpeg.contains(&"mp2"));
    }

    #[test]
    fn parse_ffmpeg_probe_output_extracts_duration_and_resolution() {
        let sample = "\
Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'demo.mp4':
  Duration: 00:02:15.80, start: 0.000000, bitrate: 2410 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 2274 kb/s, 30 fps
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s
";
        let (dur, res) = parse_ffmpeg_probe_output(sample);
        assert_eq!(dur.as_deref(), Some("02:15"));
        assert_eq!(res.as_deref(), Some("1920x1080"));
    }

    #[test]
    fn parse_ffmpeg_probe_output_handles_hours_and_na() {
        let long_video = "\
  Duration: 01:05:09.12, start: 0.000000, bitrate: 5000 kb/s
  Stream #0:0: Video: hevc (Main 10), yuv420p10le(tv), 3840x2160, 60 fps
";
        let (dur, res) = parse_ffmpeg_probe_output(long_video);
        assert_eq!(dur.as_deref(), Some("01:05:09"));
        assert_eq!(res.as_deref(), Some("3840x2160"));

        let no_info = "  Duration: N/A, bitrate: N/A\n  Stream #0:0: Audio: mp3, 44100 Hz\n";
        assert_eq!(parse_ffmpeg_probe_output(no_info), (None, None));
    }

    #[test]
    fn parse_sha256_text_handles_both_gnu_and_bare_hex() {
        let hash = "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd";
        assert_eq!(
            parse_sha256_text(&format!("{hash}  ffmpeg.zip\n")).unwrap(),
            hash
        );
        assert_eq!(
            parse_sha256_text(&format!("{}\n", hash.to_uppercase())).unwrap(),
            hash
        );
        assert!(parse_sha256_text("").is_err());
        assert!(parse_sha256_text("not-a-hash  ffmpeg.zip").is_err());
    }

    #[test]
    fn extract_ffmpeg_from_zip_extracts_nested_binaries_safely() {
        let dir = std::env::temp_dir().join("devtools-ffmpeg-zip-extract-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let zip_path = dir.join("bundle.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            writer
                .start_file(format!("ffmpeg-9.1-build/bin/{FFMPEG_BIN_NAME}"), opts)
                .unwrap();
            writer.write_all(b"fake-ffmpeg-binary").unwrap();
            writer
                .start_file(format!("ffmpeg-9.1-build/bin/{FFPROBE_BIN_NAME}"), opts)
                .unwrap();
            writer.write_all(b"fake-ffprobe-binary").unwrap();
            writer
                .start_file("ffmpeg-9.1-build/README.txt", opts)
                .unwrap();
            writer.write_all(b"ignored").unwrap();
            writer.finish().unwrap();
        }

        let dest = dir.join("out-bin");
        let (extracted, extracted_probe) = extract_ffmpeg_from_zip(&zip_path, &dest).unwrap();
        assert_eq!(extracted, dest.join(FFMPEG_BIN_NAME));
        assert_eq!(extracted_probe, Some(dest.join(FFPROBE_BIN_NAME)));
        assert_eq!(std::fs::read(&extracted).unwrap(), b"fake-ffmpeg-binary");
        assert_eq!(
            std::fs::read(dest.join(FFPROBE_BIN_NAME)).unwrap(),
            b"fake-ffprobe-binary"
        );
        // 无关文件不会被解压出来
        assert!(!dest.join("README.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_ffmpeg_probe_result_rejects_corrupt_or_non_media_input() {
        let corrupt =
            "[in#0 @ 0x1] Error opening input: Invalid data found when processing input\n";
        assert!(parse_ffmpeg_probe_result(corrupt).is_err());
        assert!(parse_ffmpeg_probe_result("").is_err());

        // 有效媒体头但缺少时长/视频流时仍返回 Ok(("未知", "未知"))
        let audio_only = "Input #0, mp3, from 'a.mp3':\n  Duration: N/A\n";
        assert_eq!(
            parse_ffmpeg_probe_result(audio_only).unwrap(),
            ("未知".to_string(), "未知".to_string())
        );
    }

    #[tokio::test]
    async fn download_cancel_interrupts_pending_future_immediately() {
        let cancel = DownloadCancel::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            trigger.cancel();
        });
        let outcome = race_cancel(&cancel, std::future::pending::<()>()).await;
        assert!(outcome.is_none(), "取消信号应立即中断等待中的异步任务");
        assert!(cancel.is_cancelled());

        // 已取消状态下调用也应立刻返回 None，不挂死
        let already = race_cancel(&cancel, std::future::pending::<()>()).await;
        assert!(already.is_none());
    }

    #[test]
    fn platform_download_urls_non_empty_on_supported_targets() {
        let urls = platform_download_urls();
        if cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
            all(
                target_os = "windows",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ),
        )) {
            assert!(!urls.is_empty());
            for u in urls {
                assert!(u.starts_with("https://"));
                assert!(u.ends_with(".zip"));
            }
        }
    }
}
