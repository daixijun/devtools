//! Unicode 转义编解码（`\uXXXX` 形式）。
//!
//! 编码将文本全部转义为 `\uXXXX`（BMP 外字符按 UTF-16 代理对拆分，
//! 与 JS `JSON.stringify`/Java 字符串字面量一致）；
//! 解码替换文本中的 `\uXXXX` 序列（大小写不敏感、代理对合并），
//! 其余文本原样保留，非法序列不视为错误。

/// 编码：每个字符（按 UTF-16 码元）转义为 `\uXXXX`，十六进制大写。
pub fn encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 6 + 8);
    for unit in input.encode_utf16() {
        out.push_str(&format!("\\u{unit:04X}"));
    }
    out
}

/// 解码：将文本中的 `\uXXXX`（大小写不敏感）还原为字符；
/// 代理对合并为 BMP 外码点，孤立代理以 U+FFFD 占位（Rust String
/// 不允许孤立代理，行为对齐 WHATWG UTF-16 解码）；其余文本原样保留。
pub fn decode(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut pending_high: Option<u16> = None;
    let mut i = 0usize;
    while i < chars.len() {
        // \uXXXX 序列（含大小写 u 与十六进制；固定 4 位，多余的十六进制
        // 字符属于后续文本，如 A1 → "A1"，与 JS 字符串字面量一致）
        let is_escape = chars.len() >= i + 6
            && matches!(chars.get(i), Some('\\'))
            && matches!(chars.get(i + 1), Some('u') | Some('U'))
            && chars[i + 2..].iter().take(4).all(|c| c.is_ascii_hexdigit());
        if is_escape {
            let unit = chars[i + 2..i + 6]
                .iter()
                .fold(0u16, |acc, c| (acc << 4) | c.to_digit(16).unwrap() as u16);
            match (pending_high.take(), unit) {
                // 低位代理紧跟高位代理：合并为码点
                (Some(high), low)
                    if (0xD800..0xDC00).contains(&high) && (0xDC00..0xE000).contains(&low) =>
                {
                    let cp = 0x10000 + ((high as u32 - 0xD800) << 10) + (low as u32 - 0xDC00);
                    out.push(char::from_u32(cp).expect("合法代理对必为有效码点"));
                }
                // 两个高位代理相连：前一个孤立落 U+FFFD，新缓存继续等待
                (Some(_high), low) if (0xD800..0xDC00).contains(&low) => {
                    out.push('\u{FFFD}');
                    pending_high = Some(low);
                }
                // 无缓存：高位代理缓存等待低位代理，其余直接转字符
                (None, unit) if (0xD800..0xDC00).contains(&unit) => {
                    pending_high = Some(unit);
                }
                // 孤立低位代理（或缓存高位后跟非代理）：落 U+FFFD / 正常字符
                (Some(_high), unit) => {
                    out.push('\u{FFFD}');
                    push_unit(unit, &mut out);
                }
                (None, unit) => push_unit(unit, &mut out),
            }
            i += 6;
        } else {
            // 普通字符出现会中断代理对配对
            if pending_high.take().is_some() {
                out.push('\u{FFFD}');
            }
            out.push(chars[i]);
            i += 1;
        }
    }
    if pending_high.is_some() {
        out.push('\u{FFFD}');
    }
    out
}

/// 单个 UTF-16 码元转字符；孤立代理以 U+FFFD 占位。
fn push_unit(unit: u16, out: &mut String) {
    match char::from_u32(unit as u32) {
        Some(c) => out.push(c),
        None => out.push('\u{FFFD}'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_ascii() {
        // 用户示例：> → >
        assert_eq!(encode(">"), "\\u003E");
        assert_eq!(encode("a"), "\\u0061");
        assert_eq!(encode(""), "");
    }

    #[test]
    fn encode_cjk_and_astral() {
        assert_eq!(encode("中"), "\\u4E2D");
        // 😀 U+1F600 → 代理对 D83D DE00（与 JSON.stringify("😀") 一致）
        assert_eq!(encode("\u{1F600}"), "\\uD83D\\uDE00");
        assert_eq!(encode("a中"), "\\u0061\\u4E2D");
    }

    #[test]
    fn decode_basic() {
        assert_eq!(decode("\\u003e"), ">");
        assert_eq!(decode("\\u003E"), ">");
        assert_eq!(decode("\\u4E2D\\u6587"), "中文");
        // 小写 u 同样识别
        assert_eq!(decode("\\u0041"), "A");
    }

    #[test]
    fn decode_surrogate_pair() {
        assert_eq!(decode("\\uD83D\\uDE00"), "\u{1F600}");
        assert_eq!(decode("x\\uD83D\\uDE00y"), "x\u{1F600}y");
    }

    #[test]
    fn decode_keeps_plain_text_and_invalid() {
        // 普通文本原样保留
        assert_eq!(decode("hello 世界"), "hello 世界");
        // 位数不足不是转义序列
        assert_eq!(decode("\\u12"), "\\u12");
        // 固定 4 位，多余的十六进制字符保留
        assert_eq!(decode("\\u00411"), "A1");
        // 非十六进制字符不是转义序列
        assert_eq!(decode("\\uZZZZ"), "\\uZZZZ");
        // 非法 UTF-16 孤立代理落 U+FFFD
        assert_eq!(decode("\\uD83Dx"), "\u{FFFD}x");
        assert_eq!(decode("\\uDC00\\uDC00"), "\u{FFFD}\u{FFFD}");
    }

    #[test]
    fn decode_mixed() {
        assert_eq!(decode("a\\u003eb\\u4e2dc"), "a>b中c");
    }

    #[test]
    fn roundtrip() {
        let cases = [">", "中文 & emoji 😀 mixed", "\n\t\"'"];
        for case in cases {
            assert_eq!(decode(&encode(case)), case);
        }
    }
}
