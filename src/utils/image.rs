//! 图片解码安全限制与通用纯 Rust 编解码辅助（HEIC 解码、WebP 有损/无损编码）。

use image::DynamicImage;
use std::io::Write;
use std::path::Path;

/// 像素总量上限（RGBA 约 400MB）：几 MB 的特制图片可声明
/// 100000×100000 尺寸，解码即占满内存（解压炸弹）
const MAX_PIXELS: u64 = 100_000_000;
/// 单边尺寸上限
const MAX_DIMENSION: u64 = 30_000;
/// WebP 无损（VP8L）单边最大像素（14-bit 存 width - 1）
const WEBP_MAX_LOSSLESS_DIM: u32 = 16_384;
/// WebP 有损（VP8）单边最大像素（14-bit 存 width；`image-webp 0.2.5` 有损路径未校验该上限，
/// 超限会按 `0x3FFF` 掩码静默截断尺寸写出损坏文件，必须在入口拦截）
const WEBP_MAX_LOSSY_DIM: u32 = 16_383;

/// 校验图像尺寸是否在支持范围内。
/// image crate 自带的 512MB 分配上限是解码阶段的兜底，这里把拒绝
/// 提前到解码前，并给出可操作的错误说明
pub fn validate_dimensions(width: u32, height: u32) -> Result<(), String> {
    let (w, h) = (u64::from(width), u64::from(height));
    if w == 0 || h == 0 {
        return Err(format!("图像尺寸无效: {}x{}", width, height));
    }
    if w > MAX_DIMENSION || h > MAX_DIMENSION {
        return Err(format!(
            "图像尺寸超出支持范围（{}x{}），单边最大 {} 像素",
            width, height, MAX_DIMENSION
        ));
    }
    if w * h > MAX_PIXELS {
        return Err(format!(
            "图像像素总量超出支持范围（{}x{}），最大 {} 百万像素",
            width,
            height,
            MAX_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

/// 打开并解码图片，解码前按文件头声明的尺寸做上限预检。
/// 替代直接 `image::open`：后者要到解码阶段才可能因分配上限失败，
/// 且错误信息对用户不可读
pub fn open_image_limited(path: &Path) -> Result<DynamicImage, String> {
    let (width, height) = image::ImageReader::open(path)
        .map_err(|e| format!("无法打开图片文件: {}", e))?
        .with_guessed_format()
        .map_err(|e| format!("无法读取图片文件: {}", e))?
        .into_dimensions()
        .map_err(|e| format!("无法读取图片文件: {}", e))?;
    validate_dimensions(width, height)?;
    // into_dimensions 消耗 reader，预检通过后重新打开解码
    image::ImageReader::open(path)
        .map_err(|e| format!("无法打开图片文件: {}", e))?
        .with_guessed_format()
        .map_err(|e| format!("无法读取图片文件: {}", e))?
        .decode()
        .map_err(|e| format!("无法解码图片文件: {}", e))
}

/// 读取 HEIC/HEIF 图像尺寸（仅解析容器头与参数集，不解码像素）。
pub fn probe_heic_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let file_data = std::fs::read(path).map_err(|e| format!("读取 HEIC 文件失败: {}", e))?;
    probe_heic_dimensions_from_bytes(&file_data)
}

/// 从内存字节读取 HEIC/HEIF 图像尺寸并执行尺寸上限校验。
pub fn probe_heic_dimensions_from_bytes(bytes: &[u8]) -> Result<(u32, u32), String> {
    let info = heic_decoder::probe(bytes).map_err(|e| format!("解析 HEIC 数据失败: {}", e))?;
    let w = u32::try_from(info.width).map_err(|_| "图像尺寸过大".to_string())?;
    let h = u32::try_from(info.height).map_err(|_| "图像尺寸过大".to_string())?;
    validate_dimensions(w, h)?;
    // 同时检查变换前（grid 拼接后）的编码尺寸，避免先分配超大缓冲再裁剪
    let coded_w = u32::try_from(info.coded_width).map_err(|_| "图像尺寸过大".to_string())?;
    let coded_h = u32::try_from(info.coded_height).map_err(|_| "图像尺寸过大".to_string())?;
    validate_dimensions(coded_w, coded_h)?;
    Ok((w, h))
}

/// 使用纯 Rust `heic-decoder` 解码 HEIC/HEIF 静态图（全平台通用，无 C 依赖）。
///
/// 解码前先通过 `probe` 校验最终尺寸与编码尺寸上限，防止特制文件触发超大内存分配；
/// 旋转、镜像与裁剪（`irot`/`imir`/`clap`）由解码器默认自动应用。
pub fn open_heic_limited(path: &Path) -> Result<DynamicImage, String> {
    let file_data = std::fs::read(path).map_err(|e| format!("读取 HEIC 文件失败: {}", e))?;
    decode_heic_from_bytes(&file_data)
}

/// 从内存字节解码 HEIC/HEIF 静态图。
pub fn decode_heic_from_bytes(bytes: &[u8]) -> Result<DynamicImage, String> {
    probe_heic_dimensions_from_bytes(bytes)?;
    let decoded = heic_decoder::decode(bytes).map_err(|e| format!("解码 HEIC 图像失败: {}", e))?;
    let w = u32::try_from(decoded.width).map_err(|_| "图像尺寸过大".to_string())?;
    let h = u32::try_from(decoded.height).map_err(|_| "图像尺寸过大".to_string())?;
    validate_dimensions(w, h)?;

    if decoded.alpha.is_some() {
        let mut rgba = decoded
            .to_rgba8()
            .map_err(|e| format!("转换 HEIC RGBA 像素失败: {}", e))?;
        if rgba.premultiplied {
            unpremultiply_rgba8(&mut rgba.data);
        }
        let rw = u32::try_from(rgba.width).map_err(|_| "图像尺寸过大".to_string())?;
        let rh = u32::try_from(rgba.height).map_err(|_| "图像尺寸过大".to_string())?;
        let buf = image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(rw, rh, rgba.data)
            .ok_or_else(|| "图像数据长度不匹配".to_string())?;
        Ok(DynamicImage::ImageRgba8(buf))
    } else {
        let rgb = decoded
            .to_rgb8()
            .map_err(|e| format!("转换 HEIC RGB 像素失败: {}", e))?;
        let rw = u32::try_from(rgb.width).map_err(|_| "图像尺寸过大".to_string())?;
        let rh = u32::try_from(rgb.height).map_err(|_| "图像尺寸过大".to_string())?;
        let buf = image::ImageBuffer::<image::Rgb<u8>, Vec<u8>>::from_raw(rw, rh, rgb.data)
            .ok_or_else(|| "图像数据长度不匹配".to_string())?;
        Ok(DynamicImage::ImageRgb8(buf))
    }
}

/// 将预乘 Alpha 的 RGBA8 像素还原为非预乘（straight alpha），
/// 避免交给 `image` crate 编码 PNG/WebP 时半透明边缘被二次乘以 alpha 而发暗。
fn unpremultiply_rgba8(data: &mut [u8]) {
    for px in data.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// 使用纯 Rust `image-webp` 编码 WebP 图像。
///
/// - `quality = None`：无损编码（VP8L，单边最大 16384 像素）
/// - `quality = Some(q)`：有损编码（VP8，单边最大 16383 像素，质量钳制在 1..=100；带透明通道自动附加无损 ALPH 块）
pub fn encode_webp<W: Write>(
    img: &DynamicImage,
    quality: Option<u8>,
    writer: W,
) -> Result<(), String> {
    let (width, height) = (img.width(), img.height());
    let max_dim = if quality.is_some() {
        WEBP_MAX_LOSSY_DIM
    } else {
        WEBP_MAX_LOSSLESS_DIM
    };
    if width == 0 || height == 0 || width > max_dim || height > max_dim {
        return Err(format!(
            "WebP 编码失败: 图像尺寸（{}x{}）超出 WebP 支持范围（单边最大 {} 像素）",
            width, height, max_dim
        ));
    }

    let mut encoder = image_webp::WebPEncoder::new(writer);
    let mut params = image_webp::EncoderParams::default();
    if let Some(q) = quality {
        params.use_lossy = true;
        params.lossy_quality = q.clamp(1, 100);
    }
    encoder.set_params(params);

    match img.color() {
        image::ColorType::L8 | image::ColorType::L16 => {
            let buf = img.to_luma8();
            encoder.encode(buf.as_raw(), width, height, image_webp::ColorType::L8)
        }
        image::ColorType::La8 | image::ColorType::La16 => {
            let buf = img.to_luma_alpha8();
            encoder.encode(buf.as_raw(), width, height, image_webp::ColorType::La8)
        }
        image::ColorType::Rgb8 | image::ColorType::Rgb16 | image::ColorType::Rgb32F => {
            let buf = img.to_rgb8();
            encoder.encode(buf.as_raw(), width, height, image_webp::ColorType::Rgb8)
        }
        _ => {
            let buf = img.to_rgba8();
            encoder.encode(buf.as_raw(), width, height, image_webp::ColorType::Rgba8)
        }
    }
    .map_err(|e| format!("WebP 编码失败: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_oversized_dimensions() {
        assert!(validate_dimensions(1, 1).is_ok());
        assert!(validate_dimensions(10000, 10000).is_ok()); // 100MP 边界内
        assert!(validate_dimensions(0, 100).is_err());
        assert!(validate_dimensions(30001, 1).is_err(), "单边超限");
        assert!(validate_dimensions(1, 30001).is_err(), "单边超限");
        assert!(validate_dimensions(20000, 6000).is_err(), "120MP 超总量");
        assert!(
            validate_dimensions(10001, 10000).is_err(),
            "100.01MP 超总量"
        );
    }

    #[test]
    fn open_image_limited_rejects_oversized_but_tiny_file() {
        // 真实编码一张 30001x1 的 PNG：文件极小但单边超限，
        // 必须在解码前被尺寸预检拒绝
        let dir = std::env::temp_dir().join("devtools-image-limit-test");
        std::fs::create_dir_all(&dir).unwrap();
        let huge = dir.join("huge.png");
        image::DynamicImage::new_rgb8(30001, 1).save(&huge).unwrap();
        assert!(
            open_image_limited(&huge).is_err(),
            "单边超限的图片应被拒绝解码"
        );

        let small = dir.join("ok.png");
        image::DynamicImage::new_rgb8(8, 8).save(&small).unwrap();
        assert!(open_image_limited(&small).is_ok(), "正常小图应可解码");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn encode_webp_supports_lossless_and_lossy_with_quality() {
        // 构造含渐变与噪点的 RGB 图像，便于体现有损压缩与质量档位差异
        let mut rgb = image::RgbImage::new(128, 128);
        for (x, y, px) in rgb.enumerate_pixels_mut() {
            let r = ((x * 2) ^ (y * 3)) as u8;
            let g = ((x * 5 + y * 7) % 256) as u8;
            let b = ((x.wrapping_mul(y) + 17) % 256) as u8;
            *px = image::Rgb([r, g, b]);
        }
        let img = DynamicImage::ImageRgb8(rgb);

        let mut lossless = Vec::new();
        encode_webp(&img, None, &mut lossless).expect("无损 WebP 编码应成功");
        let mut lossy_high = Vec::new();
        encode_webp(&img, Some(90), &mut lossy_high).expect("高质量有损 WebP 编码应成功");
        let mut lossy_low = Vec::new();
        encode_webp(&img, Some(30), &mut lossy_low).expect("低质量有损 WebP 编码应成功");

        // 有损应明显小于无损，低质量应小于高质量
        assert!(
            lossy_low.len() < lossy_high.len(),
            "低质量 ({}) 应小于高质量 ({})",
            lossy_low.len(),
            lossy_high.len()
        );
        assert!(
            lossy_high.len() < lossless.len(),
            "有损 ({}) 应小于无损 ({})",
            lossy_high.len(),
            lossless.len()
        );

        // 全部产物应可被 image crate 正常解码回原尺寸
        for bytes in [&lossless, &lossy_high, &lossy_low] {
            let decoded = image::load_from_memory(bytes).expect("WebP 产物应可解码");
            assert_eq!((decoded.width(), decoded.height()), (128, 128));
        }

        // 带透明通道的 RGBA 图像同样支持有损编码
        let mut rgba = image::RgbaImage::new(64, 64);
        for (x, y, px) in rgba.enumerate_pixels_mut() {
            *px = image::Rgba([(x * 4) as u8, (y * 4) as u8, 128, ((x + y) * 2) as u8]);
        }
        let mut lossy_alpha = Vec::new();
        encode_webp(&DynamicImage::ImageRgba8(rgba), Some(75), &mut lossy_alpha)
            .expect("带透明通道的有损 WebP 编码应成功");
        let decoded_alpha = image::load_from_memory(&lossy_alpha).expect("透明 WebP 应可解码");
        assert_eq!((decoded_alpha.width(), decoded_alpha.height()), (64, 64));
    }

    #[test]
    fn decode_heic_rejects_invalid_bytes_without_panic() {
        assert!(probe_heic_dimensions_from_bytes(b"").is_err());
        assert!(probe_heic_dimensions_from_bytes(b"not a valid heic file").is_err());
        assert!(decode_heic_from_bytes(b"not a valid heic file").is_err());
    }

    #[test]
    fn decode_heic_reads_synthetic_fixture_and_preserves_color() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny_sample.heic");
        let (w, h) = probe_heic_dimensions(&fixture).expect("probe 应解析 HEIC 尺寸");
        assert_eq!((w, h), (32, 32));

        let img = open_heic_limited(&fixture).expect("纯 Rust heic-decoder 应成功解码 HEIC");
        assert_eq!((img.width(), img.height()), (32, 32));
        // 源图为纯红 [220, 60, 40]，允许有损 HEVC 编码色差
        let px = img.to_rgb8().get_pixel(16, 16).0;
        assert!(
            px[0] > 180 && px[1] < 100 && px[2] < 80,
            "解码像素颜色异常: {:?}",
            px
        );
    }

    #[test]
    fn encode_webp_enforces_vp8_and_vp8l_dimension_limits() {
        // 16384 超过 VP8 有损 14-bit 上限（16383），必须拒绝而非静默截断为 0
        let dim_16384 = DynamicImage::new_rgb8(16_384, 1);
        let mut buf = Vec::new();
        assert!(
            encode_webp(&dim_16384, Some(80), &mut buf).is_err(),
            "有损 WebP 应拒绝 16384 宽度"
        );
        // 无损 VP8L 允许 16384
        buf.clear();
        encode_webp(&dim_16384, None, &mut buf).expect("无损 WebP 应允许 16384 宽度");
        let decoded_lossless = image::load_from_memory(&buf).expect("16384 无损 WebP 应可解码");
        assert_eq!(
            (decoded_lossless.width(), decoded_lossless.height()),
            (16_384, 1)
        );

        // 16385 超出无损上限也应拒绝
        let dim_16385 = DynamicImage::new_rgb8(16_385, 1);
        buf.clear();
        assert!(encode_webp(&dim_16385, None, &mut buf).is_err());

        // 16383 在有损上限边界内，应可编码且解码尺寸不被截断
        let dim_16383 = DynamicImage::new_rgb8(16_383, 1);
        buf.clear();
        encode_webp(&dim_16383, Some(80), &mut buf).expect("有损 WebP 应允许 16383 宽度");
        let decoded_lossy = image::load_from_memory(&buf).expect("16383 有损 WebP 应可解码");
        assert_eq!((decoded_lossy.width(), decoded_lossy.height()), (16_383, 1));
    }

    #[test]
    fn unpremultiply_rgba8_restores_straight_alpha() {
        let mut pixels = vec![
            0, 0, 0, 0, // 全透明保持不变
            100, 50, 25, 128, // 半透明反预乘：(100*255+64)/128 = 199, 100, 50
            200, 100, 50, 255, // 全不透明保持不变
            250, 250, 250, 10, // 超出直通范围的通道钳制到 255
        ];
        unpremultiply_rgba8(&mut pixels);
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        assert_eq!(&pixels[4..8], &[199, 100, 50, 128]);
        assert_eq!(&pixels[8..12], &[200, 100, 50, 255]);
        assert_eq!(&pixels[12..16], &[255, 255, 255, 10]);
    }
}
