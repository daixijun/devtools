//! 正则表达式测试/替换逻辑。
//!
//! 五个引擎中 `rust` 用 regex crate、`pcre` 用 PCRE2；`re2` / `golang` /
//! `javascript` 是基于 Rust regex 的近似仿真（仅覆盖常用语法）。三条入口
//! `validate_regex` / `test_regex` / `replace_regex` 共用同一套引擎编译函数，
//! 保证「校验通过 = 测试/替换能编译」以及 flags 语义在测试与替换间一致。

use std::collections::HashMap;

use pcre2::bytes::RegexBuilder as Pcre2RegexBuilder;
use serde::{Deserialize, Serialize};

/// 单次「测试匹配」最多返回的匹配数。空匹配模式（如 `a*`）在长文本上会产生
/// 与文本长度同量级的结果，逐条渲染会拖垮 UI，因此测试路径截断并标记。
pub const MAX_TEST_MATCHES: usize = 10_000;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RegexFlags {
    pub case_insensitive: bool,
    pub multiline: bool,
    pub dot_matches_new_line: bool,
    pub swap_greed: bool,
    pub unicode: bool,
}

impl Default for RegexFlags {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            multiline: false,
            dot_matches_new_line: false,
            swap_greed: false,
            unicode: true,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegexTestRequest {
    pub pattern: String,
    pub text: String,
    pub flags: RegexFlags,
    /// "rust" | "re2" | "pcre" | "golang" | "javascript"
    pub engine: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegexReplaceRequest {
    pub pattern: String,
    pub text: String,
    pub replacement: String,
    pub flags: RegexFlags,
    pub engine: String,
    pub replace_all: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegexMatch {
    pub full_match: String,
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<String>>,
    pub named_groups: HashMap<String, Option<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegexTestResult {
    pub is_valid: bool,
    /// `is_valid == false` 时区分错误来源：true = 模式语法错误，
    /// false = 模式合法但匹配过程失败（如 PCRE2 回溯超出限制）。
    pub syntax_error: bool,
    pub error_message: Option<String>,
    pub matches: Vec<RegexMatch>,
    pub match_count: usize,
    /// 命中 [`MAX_TEST_MATCHES`] 上限，`matches` 仅包含前 N 条。
    pub truncated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegexReplaceResult {
    pub is_valid: bool,
    /// 同 [`RegexTestResult::syntax_error`]。
    pub syntax_error: bool,
    pub error_message: Option<String>,
    pub result: Option<String>,
    pub replacement_count: usize,
}

/// Unicode 开关是否对该引擎生效。RE2 / Golang 始终按 UTF-8 处理、
/// JavaScript 也没有字节模式，因此这三个引擎不暴露该开关。
pub fn engine_supports_unicode(engine: &str) -> bool {
    matches!(engine, "rust" | "pcre")
}

/// 非贪婪（U）开关是否对该引擎生效。JavaScript 没有 U 标志。
pub fn engine_supports_swap_greed(engine: &str) -> bool {
    matches!(engine, "rust" | "re2" | "pcre" | "golang")
}

/// 统一的模式编译入口：test / replace / validate 都必须经由此处，
/// 避免「校验用一套配置、执行用另一套」导致结论互相矛盾。
fn build_rust_regex(pattern: &str, flags: &RegexFlags) -> Result<regex::Regex, regex::Error> {
    let mut regex_pattern = String::new();

    // 添加标志
    if flags.case_insensitive
        || flags.multiline
        || flags.dot_matches_new_line
        || flags.swap_greed
        || !flags.unicode
    {
        regex_pattern.push_str("(?");
        if flags.case_insensitive {
            regex_pattern.push('i');
        }
        if flags.multiline {
            regex_pattern.push('m');
        }
        if flags.dot_matches_new_line {
            regex_pattern.push('s');
        }
        if flags.swap_greed {
            regex_pattern.push('U');
        }
        if !flags.unicode {
            regex_pattern.push_str("-u");
        }
        regex_pattern.push(')');
    }

    regex_pattern.push_str(pattern);
    regex::Regex::new(&regex_pattern)
}

/// RE2 / Golang / JavaScript 的近似实现：按目标引擎支持的标志拼内联标志。
/// `unicode` 不参与（三者都按 Unicode 处理），非贪婪由调用方决定是否支持。
fn build_emulated_regex(
    pattern: &str,
    flags: &RegexFlags,
    include_swap_greed: bool,
) -> Result<regex::Regex, regex::Error> {
    let mut inline = String::new();
    if flags.case_insensitive {
        inline.push('i');
    }
    if flags.multiline {
        inline.push('m');
    }
    if flags.dot_matches_new_line {
        inline.push('s');
    }
    if include_swap_greed && flags.swap_greed {
        inline.push('U');
    }

    if inline.is_empty() {
        regex::Regex::new(pattern)
    } else {
        regex::Regex::new(&format!("(?{inline}){pattern}"))
    }
}

fn build_re2_regex(pattern: &str, flags: &RegexFlags) -> Result<regex::Regex, regex::Error> {
    // RE2 支持 i/m/s/U 标志。
    build_emulated_regex(pattern, flags, true)
}

fn build_golang_regex(pattern: &str, flags: &RegexFlags) -> Result<regex::Regex, regex::Error> {
    // Go 的 regexp 支持 i/m/s/U 标志。
    build_emulated_regex(pattern, flags, true)
}

fn build_javascript_regex(pattern: &str, flags: &RegexFlags) -> Result<regex::Regex, regex::Error> {
    // JavaScript 支持 i/m/s，没有非贪婪标志 U。
    build_emulated_regex(pattern, flags, false)
}

fn build_pcre_regex(
    pattern: &str,
    flags: &RegexFlags,
) -> Result<pcre2::bytes::Regex, pcre2::Error> {
    let mut builder = Pcre2RegexBuilder::new();
    builder
        .caseless(flags.case_insensitive)
        .multi_line(flags.multiline)
        .dotall(flags.dot_matches_new_line)
        // PCRE2 默认按非 UTF 编码编译（`.` 等按单字节匹配中文会产生碎片，
        // 替换时还可能在多字节字符内部 panic）。显式跟随开关，
        // ucp 让 \w \d 等具备 Unicode 语义，与 Rust 引擎的行为一致。
        .utf(flags.unicode)
        .ucp(flags.unicode);

    if flags.swap_greed {
        builder.build(&with_pcre_ungreedy(pattern))
    } else {
        builder.build(pattern)
    }
}

/// 把 `(?U)` 插到模式最前；`(*UTF)` / `(*UCP)` 等起始项必须保持在最前面，
/// 需要插在它们之后。
fn with_pcre_ungreedy(pattern: &str) -> String {
    let mut start = 0usize;
    while pattern[start..].starts_with("(*") {
        let Some(end) = pattern[start..].find(')') else {
            break;
        };
        start += end + 1;
    }

    let mut out = String::with_capacity(pattern.len() + 4);
    out.push_str(&pattern[..start]);
    out.push_str("(?U)");
    out.push_str(&pattern[start..]);
    out
}

/// 收集 regex crate 引擎（rust/re2/golang/javascript）的全部匹配，
/// 最多 `limit` 条；返回 `(matches, truncated)`。
fn collect_rust_matches(re: &regex::Regex, text: &str, limit: usize) -> (Vec<RegexMatch>, bool) {
    let names: Vec<String> = re.capture_names().flatten().map(str::to_string).collect();
    let mut matches = Vec::new();
    let mut truncated = false;

    for caps in re.captures_iter(text) {
        if matches.len() >= limit {
            truncated = true;
            break;
        }

        let whole = caps.get(0).expect("captures 的第 0 组总是存在");
        let mut groups = Vec::with_capacity(caps.len().saturating_sub(1));
        for i in 1..caps.len() {
            groups.push(caps.get(i).map(|g| g.as_str().to_string()));
        }

        let mut named_groups = HashMap::with_capacity(names.len());
        for name in &names {
            named_groups.insert(
                name.clone(),
                caps.name(name).map(|g| g.as_str().to_string()),
            );
        }

        matches.push(RegexMatch {
            full_match: whole.as_str().to_string(),
            start: whole.start(),
            end: whole.end(),
            groups,
            named_groups,
        });
    }

    (matches, truncated)
}

/// 收集 PCRE2 引擎的匹配，最多 `limit` 条；迭代器错误显式上报。
fn collect_pcre_matches(
    re: &pcre2::bytes::Regex,
    text: &[u8],
    limit: usize,
) -> Result<(Vec<RegexMatch>, bool), String> {
    let names: Vec<String> = re
        .capture_names()
        .iter()
        .flatten()
        .map(|name| name.to_string())
        .collect();
    let mut matches = Vec::new();
    let mut truncated = false;
    let mut iter = re.captures_iter(text);

    loop {
        let Some(next) = iter.next() else {
            break;
        };
        if matches.len() >= limit {
            truncated = true;
            break;
        }

        let captures =
            next.map_err(|e| format!("正则匹配失败: {}（常见原因：回溯超出 PCRE2 匹配限制）", e))?;

        let whole = captures.get(0).expect("captures 的第 0 组总是存在");
        let mut groups = Vec::with_capacity(captures.len().saturating_sub(1));
        for i in 1..captures.len() {
            groups.push(
                captures
                    .get(i)
                    .map(|g| String::from_utf8_lossy(g.as_bytes()).to_string()),
            );
        }

        let mut named_groups = HashMap::with_capacity(names.len());
        for name in &names {
            named_groups.insert(
                name.clone(),
                captures
                    .name(name)
                    .map(|g| String::from_utf8_lossy(g.as_bytes()).to_string()),
            );
        }

        matches.push(RegexMatch {
            full_match: String::from_utf8_lossy(whole.as_bytes()).to_string(),
            start: whole.start(),
            end: whole.end(),
            groups,
            named_groups,
        });
    }

    Ok((matches, truncated))
}

fn valid_test_result(matches: Vec<RegexMatch>, truncated: bool) -> RegexTestResult {
    RegexTestResult {
        is_valid: true,
        syntax_error: false,
        error_message: None,
        match_count: matches.len(),
        matches,
        truncated,
    }
}

fn test_syntax_error(message: String) -> RegexTestResult {
    RegexTestResult {
        is_valid: false,
        syntax_error: true,
        error_message: Some(message),
        matches: Vec::new(),
        match_count: 0,
        truncated: false,
    }
}

fn test_runtime_error(message: String) -> RegexTestResult {
    RegexTestResult {
        is_valid: false,
        syntax_error: false,
        error_message: Some(message),
        matches: Vec::new(),
        match_count: 0,
        truncated: false,
    }
}

fn valid_replace_result(result: String, replacement_count: usize) -> RegexReplaceResult {
    RegexReplaceResult {
        is_valid: true,
        syntax_error: false,
        error_message: None,
        result: Some(result),
        replacement_count,
    }
}

fn replace_syntax_error(message: String) -> RegexReplaceResult {
    RegexReplaceResult {
        is_valid: false,
        syntax_error: true,
        error_message: Some(message),
        result: None,
        replacement_count: 0,
    }
}

fn replace_runtime_error(message: String) -> RegexReplaceResult {
    RegexReplaceResult {
        is_valid: false,
        syntax_error: false,
        error_message: Some(message),
        result: None,
        replacement_count: 0,
    }
}

pub async fn test_regex(
    pattern: String,
    text: String,
    flags: RegexFlags,
    engine: String,
) -> Result<RegexTestResult, String> {
    if pattern.is_empty() {
        return Err("正则表达式不能为空".to_string());
    }

    let request = RegexTestRequest {
        pattern,
        text,
        flags,
        engine,
    };

    match request.engine.as_str() {
        "rust" => test_rust_regex(request).await,
        "re2" => test_re2_regex(request).await,
        "pcre" => test_pcre_regex(request).await,
        "golang" => test_golang_regex(request).await,
        "javascript" => test_javascript_regex(request).await,
        _ => Err("不支持的正则表达式引擎".to_string()),
    }
}

fn run_emulated_test(
    compiled: Result<regex::Regex, regex::Error>,
    text: &str,
    engine_label: &str,
) -> RegexTestResult {
    match compiled {
        Ok(re) => {
            let (matches, truncated) = collect_rust_matches(&re, text, MAX_TEST_MATCHES);
            valid_test_result(matches, truncated)
        }
        Err(e) => test_syntax_error(format!("{}正则表达式语法错误: {}", engine_label, e)),
    }
}

async fn test_rust_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    Ok(run_emulated_test(
        build_rust_regex(&request.pattern, &request.flags),
        &request.text,
        "",
    ))
}

async fn test_re2_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    Ok(run_emulated_test(
        build_re2_regex(&request.pattern, &request.flags),
        &request.text,
        "RE2",
    ))
}

async fn test_golang_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    Ok(run_emulated_test(
        build_golang_regex(&request.pattern, &request.flags),
        &request.text,
        "Golang",
    ))
}

async fn test_javascript_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    Ok(run_emulated_test(
        build_javascript_regex(&request.pattern, &request.flags),
        &request.text,
        "JavaScript",
    ))
}

async fn test_pcre_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    match build_pcre_regex(&request.pattern, &request.flags) {
        Ok(re) => match collect_pcre_matches(&re, request.text.as_bytes(), MAX_TEST_MATCHES) {
            Ok((matches, truncated)) => Ok(valid_test_result(matches, truncated)),
            Err(message) => Ok(test_runtime_error(message)),
        },
        Err(e) => Ok(test_syntax_error(format!("PCRE2正则表达式语法错误: {}", e))),
    }
}

pub async fn replace_regex(
    pattern: String,
    text: String,
    replacement: String,
    flags: RegexFlags,
    engine: String,
    replace_all: bool,
) -> Result<RegexReplaceResult, String> {
    if pattern.is_empty() {
        return Err("正则表达式不能为空".to_string());
    }

    let request = RegexReplaceRequest {
        pattern,
        text,
        replacement,
        flags,
        engine,
        replace_all,
    };

    match request.engine.as_str() {
        "rust" => replace_rust_regex(request).await,
        "re2" => replace_re2_regex(request).await,
        "pcre" => replace_pcre_regex(request).await,
        "golang" => replace_golang_regex(request).await,
        "javascript" => replace_javascript_regex(request).await,
        _ => Err("不支持的正则表达式引擎".to_string()),
    }
}

/// regex crate 系的替换实现（rust/re2/golang/javascript 共用）。
/// 替换串按 regex crate 的语义展开 `$1` / `${name}` / `$name` / `$$`。
fn replace_with_rust_regex(re: &regex::Regex, request: &RegexReplaceRequest) -> RegexReplaceResult {
    let text = request.text.as_str();
    let replacement = request.replacement.as_str();

    if request.replace_all {
        let replacement_count = re.find_iter(text).count();
        valid_replace_result(
            re.replace_all(text, replacement).into_owned(),
            replacement_count,
        )
    } else {
        let replacement_count = usize::from(re.is_match(text));
        valid_replace_result(
            re.replace(text, replacement).into_owned(),
            replacement_count,
        )
    }
}

fn run_emulated_replace(
    compiled: Result<regex::Regex, regex::Error>,
    request: &RegexReplaceRequest,
    engine_label: &str,
) -> RegexReplaceResult {
    match compiled {
        Ok(re) => replace_with_rust_regex(&re, request),
        Err(e) => replace_syntax_error(format!("{}正则表达式语法错误: {}", engine_label, e)),
    }
}

async fn replace_rust_regex(request: RegexReplaceRequest) -> Result<RegexReplaceResult, String> {
    Ok(run_emulated_replace(
        build_rust_regex(&request.pattern, &request.flags),
        &request,
        "",
    ))
}

async fn replace_re2_regex(request: RegexReplaceRequest) -> Result<RegexReplaceResult, String> {
    Ok(run_emulated_replace(
        build_re2_regex(&request.pattern, &request.flags),
        &request,
        "RE2",
    ))
}

async fn replace_golang_regex(request: RegexReplaceRequest) -> Result<RegexReplaceResult, String> {
    Ok(run_emulated_replace(
        build_golang_regex(&request.pattern, &request.flags),
        &request,
        "Golang",
    ))
}

async fn replace_javascript_regex(
    request: RegexReplaceRequest,
) -> Result<RegexReplaceResult, String> {
    Ok(run_emulated_replace(
        build_javascript_regex(&request.pattern, &request.flags),
        &request,
        "JavaScript",
    ))
}

enum CaptureRef<'a> {
    Number(usize),
    Named(&'a str),
}

/// 解析 `$ref` / `${ref}`，返回引用与引用结束位置；语义与 regex crate
/// 的 `Captures::expand` 保持一致。
fn find_capture_ref(replacement: &[u8]) -> Option<(CaptureRef<'_>, usize)> {
    if replacement.len() <= 1 || replacement[0] != b'$' {
        return None;
    }

    if replacement[1] == b'{' {
        let start = 2;
        let mut end = start;
        while end < replacement.len() && replacement[end] != b'}' {
            end += 1;
        }
        if end >= replacement.len() {
            return None;
        }
        let name = std::str::from_utf8(&replacement[start..end]).ok()?;
        let cap = match name.parse::<usize>() {
            Ok(index) => CaptureRef::Number(index),
            Err(_) => CaptureRef::Named(name),
        };
        return Some((cap, end + 1));
    }

    let mut end = 1;
    while replacement
        .get(end)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        end += 1;
    }
    if end == 1 {
        return None;
    }

    let name = std::str::from_utf8(&replacement[1..end]).ok()?;
    let cap = match name.parse::<usize>() {
        Ok(index) => CaptureRef::Number(index),
        Err(_) => CaptureRef::Named(name),
    };
    Some((cap, end))
}

/// PCRE2 的替换展开：与 regex crate 相同的 `$ref` / `${ref}` / `$$` 语义，
/// 保证五个引擎的替换结果一致。
fn expand_pcre_replacement(
    replacement: &str,
    captures: &pcre2::bytes::Captures<'_>,
    dst: &mut Vec<u8>,
) {
    let mut rest = replacement;

    while let Some(dollar) = rest.find('$') {
        dst.extend_from_slice(&rest.as_bytes()[..dollar]);
        rest = &rest[dollar..];

        if rest.as_bytes().get(1) == Some(&b'$') {
            dst.push(b'$');
            rest = &rest[2..];
            continue;
        }

        match find_capture_ref(rest.as_bytes()) {
            Some((cap, end)) => {
                let matched = match cap {
                    CaptureRef::Number(index) => captures.get(index),
                    CaptureRef::Named(name) => captures.name(name),
                };
                if let Some(m) = matched {
                    dst.extend_from_slice(m.as_bytes());
                }
                rest = &rest[end..];
            }
            None => {
                dst.push(b'$');
                rest = &rest[1..];
            }
        }
    }

    dst.extend_from_slice(rest.as_bytes());
}

async fn replace_pcre_regex(request: RegexReplaceRequest) -> Result<RegexReplaceResult, String> {
    match build_pcre_regex(&request.pattern, &request.flags) {
        Ok(re) => {
            let text_bytes = request.text.as_bytes();
            let mut out = Vec::with_capacity(text_bytes.len());
            let mut last = 0usize;
            let mut replacement_count = 0usize;
            let mut iter = re.captures_iter(text_bytes);

            loop {
                if !request.replace_all && replacement_count > 0 {
                    break;
                }
                let Some(next) = iter.next() else {
                    break;
                };
                let captures = match next {
                    Ok(captures) => captures,
                    Err(e) => {
                        return Ok(replace_runtime_error(format!(
                            "正则匹配失败: {}（常见原因：回溯超出 PCRE2 匹配限制）",
                            e
                        )));
                    }
                };

                let whole = captures.get(0).expect("captures 的第 0 组总是存在");
                out.extend_from_slice(&text_bytes[last..whole.start()]);
                expand_pcre_replacement(&request.replacement, &captures, &mut out);
                last = whole.end();
                replacement_count += 1;
            }

            out.extend_from_slice(&text_bytes[last..]);
            Ok(valid_replace_result(
                String::from_utf8_lossy(&out).into_owned(),
                replacement_count,
            ))
        }
        Err(e) => Ok(replace_syntax_error(format!(
            "PCRE2正则表达式语法错误: {}",
            e
        ))),
    }
}

pub async fn validate_regex(
    pattern: String,
    flags: RegexFlags,
    engine: String,
) -> Result<bool, String> {
    if pattern.is_empty() {
        return Err("正则表达式不能为空".to_string());
    }

    let is_valid = match engine.as_str() {
        "rust" => build_rust_regex(&pattern, &flags).is_ok(),
        "re2" => build_re2_regex(&pattern, &flags).is_ok(),
        "pcre" => build_pcre_regex(&pattern, &flags).is_ok(),
        "golang" => build_golang_regex(&pattern, &flags).is_ok(),
        "javascript" => build_javascript_regex(&pattern, &flags).is_ok(),
        _ => false,
    };

    Ok(is_valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_flags() -> RegexFlags {
        RegexFlags::default()
    }

    #[tokio::test]
    async fn test_all_regex_engines() {
        let test_pattern = r"\d+".to_string();
        let test_text = "abc123def456".to_string();

        // Test all engines
        let engines = vec!["rust", "re2", "pcre", "golang", "javascript"];

        for engine in engines {
            let result = test_regex(
                test_pattern.clone(),
                test_text.clone(),
                default_flags(),
                engine.to_string(),
            )
            .await;

            assert!(result.is_ok(), "Engine {} should succeed", engine);
            let response = result.unwrap();
            assert!(
                response.is_valid,
                "Engine {} should have valid pattern",
                engine
            );
            assert!(
                !response.syntax_error,
                "Engine {} should not report syntax error",
                engine
            );
            assert_eq!(
                response.match_count, 2,
                "Engine {} should find 2 matches",
                engine
            );
            assert_eq!(
                response.matches[0].full_match, "123",
                "First match should be '123' for engine {}",
                engine
            );
            assert_eq!(
                response.matches[1].full_match, "456",
                "Second match should be '456' for engine {}",
                engine
            );
        }
    }

    #[tokio::test]
    async fn test_regex_validation() {
        let engines = vec!["rust", "re2", "pcre", "golang", "javascript"];

        for engine in engines {
            // Valid pattern
            let result =
                validate_regex(r"\d+".to_string(), default_flags(), engine.to_string()).await;
            assert!(
                result.is_ok(),
                "Validation should succeed for engine {}",
                engine
            );
            let is_valid = result.unwrap();
            assert!(is_valid, "Pattern should be valid for engine {}", engine);

            // Invalid pattern
            let result =
                validate_regex(r"[".to_string(), default_flags(), engine.to_string()).await;
            assert!(
                result.is_ok(),
                "Validation should succeed for engine {}",
                engine
            );
            let is_valid = result.unwrap();
            assert!(
                !is_valid,
                "Invalid pattern should be rejected for engine {}",
                engine
            );
        }
    }

    fn replace_request(
        pattern: &str,
        text: &str,
        replacement: &str,
        engine: &str,
    ) -> RegexReplaceRequest {
        RegexReplaceRequest {
            pattern: pattern.to_string(),
            text: text.to_string(),
            replacement: replacement.to_string(),
            flags: default_flags(),
            engine: engine.to_string(),
            replace_all: true,
        }
    }

    /// 替换文本本身可被模式匹配（a→aa）时不重扫已替换文本：见下两个用例

    #[tokio::test]
    async fn re2_replace_with_self_matching_replacement_is_single_pass() {
        let req = replace_request("a", "a b a", "aa", "re2");
        let result = replace_re2_regex(req).await.unwrap();
        assert!(result.is_valid);
        assert_eq!(result.result.as_deref(), Some("aa b aa"));
        assert_eq!(result.replacement_count, 2);
    }

    #[tokio::test]
    async fn pcre_replace_with_self_matching_replacement_is_single_pass() {
        let req = replace_request("a", "a b a", "aa", "pcre");
        let result = replace_pcre_regex(req).await.unwrap();
        assert!(result.is_valid);
        assert_eq!(result.result.as_deref(), Some("aa b aa"));
        assert_eq!(result.replacement_count, 2);
    }

    /// 空匹配 + 非 ASCII 文本：旧 RE2 实现的 start+1 会切进多字节字符内部 panic
    #[tokio::test]
    async fn re2_test_empty_match_with_multibyte_text() {
        let request = RegexTestRequest {
            pattern: r"\d*".to_string(),
            text: "a中1".to_string(),
            flags: default_flags(),
            engine: "re2".to_string(),
        };
        let result = test_re2_regex(request).await.unwrap();
        assert!(result.is_valid);
        let full: Vec<&str> = result
            .matches
            .iter()
            .map(|m| m.full_match.as_str())
            .collect();
        // regex crate 语义：位置 0 空、位置 1（「中」前）空、位置 2 匹配 "1"；
        // 非空匹配结束后的同一位置不再产出空匹配
        assert_eq!(full, vec!["", "", "1"]);
    }

    /// PCRE 的空匹配推进同样不能踩进多字节字符内部
    #[tokio::test]
    async fn pcre_test_empty_match_with_multibyte_text() {
        let request = RegexTestRequest {
            pattern: r"\d*".to_string(),
            text: "a中1".to_string(),
            flags: default_flags(),
            engine: "pcre".to_string(),
        };
        let result = test_pcre_regex(request).await.unwrap();
        assert!(result.is_valid);
        let full: Vec<&str> = result
            .matches
            .iter()
            .map(|m| m.full_match.as_str())
            .collect();
        assert_eq!(full, vec!["", "", "1"]);
    }

    /// unicode 开关必须生效：`.` 应按字符匹配中文而非字节碎片
    #[tokio::test]
    async fn pcre_test_unicode_flag_takes_effect() {
        let request = RegexTestRequest {
            pattern: ".".to_string(),
            text: "中文".to_string(),
            flags: default_flags(), // unicode: true
            engine: "pcre".to_string(),
        };
        let result = test_pcre_regex(request).await.unwrap();
        assert!(result.is_valid);
        assert_eq!(result.match_count, 2);
        assert_eq!(result.matches[0].full_match, "中");
        assert_eq!(result.matches[1].full_match, "文");
    }

    /// 第二处匹配的分组取自该匹配本身（旧实现固定从头 captures，第二处沿用第一处的分组）
    #[tokio::test]
    async fn pcre_test_groups_follow_each_match() {
        let request = RegexTestRequest {
            pattern: r"(\d)-(\d)".to_string(),
            text: "1-2 3-4".to_string(),
            flags: default_flags(),
            engine: "pcre".to_string(),
        };
        let result = test_pcre_regex(request).await.unwrap();
        assert_eq!(result.match_count, 2);
        assert_eq!(
            result.matches[0]
                .groups
                .iter()
                .map(|g| g.as_deref().unwrap_or(""))
                .collect::<Vec<_>>(),
            vec!["1", "2"]
        );
        assert_eq!(
            result.matches[1]
                .groups
                .iter()
                .map(|g| g.as_deref().unwrap_or(""))
                .collect::<Vec<_>>(),
            vec!["3", "4"]
        );
    }

    /// 校验必须与实际执行使用同一套编译配置：PCRE 默认 unicode=true 时
    /// `\x{4e2d}` 应通过校验（旧实现校验用非 UTF builder，误报语法错误）。
    #[tokio::test]
    async fn validate_matches_test_for_pcre_utf_pattern() {
        let pattern = r"\x{4e2d}".to_string();
        let flags = default_flags();

        let is_valid = validate_regex(pattern.clone(), flags.clone(), "pcre".to_string())
            .await
            .unwrap();
        assert!(is_valid, "PCRE UTF 模式下 \\x{{4e2d}} 应通过校验");

        let result = test_regex(pattern, "中".to_string(), flags, "pcre".to_string())
            .await
            .unwrap();
        assert!(result.is_valid);
        assert_eq!(result.match_count, 1);
        assert_eq!(result.matches[0].full_match, "中");
    }

    /// 校验必须跟随 flags：关闭 Unicode 后 Rust 引擎的 `.` 无法编译。
    #[tokio::test]
    async fn validate_follows_unicode_flag_for_rust() {
        let mut flags = default_flags();
        flags.unicode = false;

        let is_valid = validate_regex(".".to_string(), flags.clone(), "rust".to_string())
            .await
            .unwrap();
        assert!(!is_valid, "关闭 Unicode 后 `.` 应校验失败");

        let result = test_regex(".".to_string(), "中".to_string(), flags, "rust".to_string())
            .await
            .unwrap();
        assert!(!result.is_valid);
        assert!(result.syntax_error);
    }

    /// JavaScript 没有 U 标志：测试与替换都必须忽略它，不能各走一套。
    #[tokio::test]
    async fn javascript_test_and_replace_share_flag_semantics() {
        let mut flags = default_flags();
        flags.swap_greed = true;

        let tested = test_regex(
            "a+".to_string(),
            "aaa".to_string(),
            flags.clone(),
            "javascript".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(tested.match_count, 1, "JS 不支持 U，a+ 应整体匹配");
        assert_eq!(tested.matches[0].full_match, "aaa");

        let replaced = replace_regex(
            "a+".to_string(),
            "aaa".to_string(),
            "X".to_string(),
            flags,
            "javascript".to_string(),
            true,
        )
        .await
        .unwrap();
        assert_eq!(replaced.replacement_count, 1);
        assert_eq!(replaced.result.as_deref(), Some("X"));
    }

    /// U 标志在支持它的引擎上必须生效（旧实现 PCRE/RE2 静默忽略）。
    #[tokio::test]
    async fn swap_greed_applies_to_re2_pcre_and_golang() {
        let mut flags = default_flags();
        flags.swap_greed = true;

        for engine in ["re2", "pcre", "golang"] {
            let result = test_regex(
                "a+".to_string(),
                "aaa".to_string(),
                flags.clone(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(result.is_valid, "{engine}");
            assert_eq!(result.match_count, 3, "{engine} 应把 a+ 当作非贪婪");
            assert!(
                result.matches.iter().all(|m| m.full_match == "a"),
                "{engine} 每处应只匹配一个 a"
            );
        }
    }

    /// 替换展开语义跨引擎一致：`$1` 在五个引擎上都应展开。
    #[tokio::test]
    async fn replacement_expands_groups_for_all_engines() {
        for engine in ["rust", "re2", "pcre", "golang", "javascript"] {
            let result = replace_regex(
                r"(\d+)".to_string(),
                "a12b34".to_string(),
                "[$1]".to_string(),
                default_flags(),
                engine.to_string(),
                true,
            )
            .await
            .unwrap();
            assert!(result.is_valid, "{engine}");
            assert_eq!(result.result.as_deref(), Some("a[12]b[34]"), "{engine}");
            assert_eq!(result.replacement_count, 2, "{engine}");
        }
    }

    /// PCRE 自实现的展开器要与 regex crate 的语义逐项一致。
    #[tokio::test]
    async fn pcre_replacement_expansion_matches_regex_semantics() {
        let cases = [
            (r"(\d+)", "[$1]", "a[12]"),
            (r"(?<year>\d+)", "${year}-$year", "a12-12"),
            (r"(\d+)", "$$$1", "a$12"),
            (r"(\d+)", "$9", "a"),
            (r"(\d+)", "$1a", "a"),
            (r"(\d+)", "$", "a$"),
        ];

        for (pattern, replacement, expected) in cases {
            for engine in ["rust", "pcre"] {
                let result = replace_regex(
                    pattern.to_string(),
                    "a12".to_string(),
                    replacement.to_string(),
                    default_flags(),
                    engine.to_string(),
                    true,
                )
                .await
                .unwrap();
                assert!(result.is_valid, "{engine}");
                assert_eq!(
                    result.result.as_deref(),
                    Some(expected),
                    "{engine} pattern={pattern} replacement={replacement}"
                );
            }
        }
    }

    /// 关闭「替换所有」时只替换第一处，且不再扫描后续匹配。
    #[tokio::test]
    async fn replace_without_replace_all_keeps_later_matches() {
        for engine in ["rust", "re2", "pcre", "golang", "javascript"] {
            let result = replace_regex(
                "a".to_string(),
                "a a a".to_string(),
                "X".to_string(),
                default_flags(),
                engine.to_string(),
                false,
            )
            .await
            .unwrap();
            assert!(result.is_valid, "{engine}");
            assert_eq!(result.result.as_deref(), Some("X a a"), "{engine}");
            assert_eq!(result.replacement_count, 1, "{engine}");
        }
    }

    /// 命名捕获组在五个引擎上都应能取到。
    #[tokio::test]
    async fn named_groups_are_reported_for_all_engines() {
        for engine in ["rust", "re2", "pcre", "golang", "javascript"] {
            let result = test_regex(
                r"(?<year>\d{4})-(?<month>\d{2})".to_string(),
                "2026-11".to_string(),
                default_flags(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(result.is_valid, "{engine}");
            assert_eq!(
                result.matches[0]
                    .named_groups
                    .get("year")
                    .and_then(|value| value.as_deref()),
                Some("2026"),
                "{engine}"
            );
            assert_eq!(
                result.matches[0]
                    .named_groups
                    .get("month")
                    .and_then(|value| value.as_deref()),
                Some("11"),
                "{engine}"
            );
        }
    }

    /// 测试结果必须有上限，避免空匹配在长文本上生成海量结果。
    #[tokio::test]
    async fn test_matches_are_capped() {
        let text = "b".repeat(MAX_TEST_MATCHES + 10);

        for engine in ["rust", "pcre"] {
            let result = test_regex(
                "a*".to_string(),
                text.clone(),
                default_flags(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(result.is_valid, "{engine}");
            assert!(result.truncated, "{engine} 应标记截断");
            assert_eq!(result.match_count, MAX_TEST_MATCHES, "{engine}");
            assert_eq!(result.matches.len(), MAX_TEST_MATCHES, "{engine}");
        }
    }

    /// 语法错误必须与运行期错误区分，UI 才能给出正确提示。
    #[tokio::test]
    async fn invalid_patterns_are_reported_as_syntax_errors() {
        for engine in ["rust", "re2", "pcre", "golang", "javascript"] {
            let result = test_regex(
                "[".to_string(),
                "abc".to_string(),
                default_flags(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(!result.is_valid, "{engine}");
            assert!(result.syntax_error, "{engine}");
            assert!(result.error_message.is_some(), "{engine}");
        }
    }

    /// PCRE 模式合法但匹配超出回溯限制时，应报运行期错误而非「语法错误」。
    #[tokio::test]
    async fn pcre_match_limit_is_reported_as_runtime_error() {
        let result = test_regex(
            "(*LIMIT_MATCH=1)(a+)+$".to_string(),
            "a".repeat(100),
            default_flags(),
            "pcre".to_string(),
        )
        .await
        .unwrap();

        assert!(!result.is_valid);
        assert!(!result.syntax_error, "模式本身合法，不应报语法错误");
        assert!(
            result
                .error_message
                .as_deref()
                .unwrap_or_default()
                .contains("正则匹配失败"),
            "错误信息应说明匹配失败: {:?}",
            result.error_message
        );
    }
}
