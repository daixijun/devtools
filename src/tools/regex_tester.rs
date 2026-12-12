//! 正则表达式测试/替换逻辑。
//!
//! 五个引擎全部纯 Rust 实现（零 C 依赖）：`rust` / `re2` / `golang` 基于
//! `regex` crate，`pcre` / `javascript` 基于 `fancy-regex`（支持前后行环视、
//! 反向引用、原子组与回溯上限防护）。三条入口 `validate_regex` /
//! `test_regex` / `replace_regex` 共用同一套引擎编译函数，保证「校验通过 =
//! 测试/替换能编译」以及 flags 语义在测试与替换间一致。

use std::collections::HashMap;

use fancy_regex::RegexBuilder as FancyRegexBuilder;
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
    /// false = 模式合法但匹配过程失败（如回溯超出限制）。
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

/// Unicode 开关是否对该引擎生效。RE2 / Golang / JavaScript 均按 UTF-8/Unicode 处理，
/// PCRE 使用的纯 Rust `fancy-regex` 同样不支持非 Unicode 模式（`(?-u)`），因此仅 Rust 暴露该开关。
pub fn engine_supports_unicode(engine: &str) -> bool {
    matches!(engine, "rust")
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

/// RE2 / Golang 的近似实现：按目标引擎支持的标志拼内联标志。
/// `unicode` 不参与（均按 Unicode 处理），非贪婪由调用方决定是否支持。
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

/// `fancy-regex` 回溯引擎编译（供 `pcre` 与 `javascript` 共用，支持环视与反向引用，始终按 Unicode 处理）。
fn build_fancy_regex(
    pattern: &str,
    flags: &RegexFlags,
    include_swap_greed: bool,
) -> Result<fancy_regex::Regex, Box<fancy_regex::Error>> {
    let effective_pattern = if include_swap_greed && flags.swap_greed {
        format!("(?U){pattern}")
    } else {
        pattern.to_string()
    };

    let mut builder = FancyRegexBuilder::new(&effective_pattern);
    builder
        .case_insensitive(flags.case_insensitive)
        .multi_line(flags.multiline)
        .dot_matches_new_line(flags.dot_matches_new_line)
        .unicode_mode(true);
    builder.build().map_err(Box::new)
}

fn build_pcre_regex(
    pattern: &str,
    flags: &RegexFlags,
) -> Result<fancy_regex::Regex, Box<fancy_regex::Error>> {
    // PCRE 兼容模式：支持 i/m/s/U、前后行断言、反向引用、原子组与回溯上限，始终按 Unicode 处理。
    build_fancy_regex(pattern, flags, true)
}

fn build_javascript_regex(
    pattern: &str,
    flags: &RegexFlags,
) -> Result<fancy_regex::Regex, Box<fancy_regex::Error>> {
    // JavaScript 支持 i/m/s、环视与反向引用，始终按 Unicode 处理且没有 U 标志。
    build_fancy_regex(pattern, flags, false)
}

/// 收集 regex crate 引擎（rust/re2/golang）的全部匹配，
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

/// 收集 fancy-regex 引擎（pcre/javascript）的全部匹配，最多 `limit` 条；
/// 运行期错误（如回溯超限）显式上报。
fn collect_fancy_matches(
    re: &fancy_regex::Regex,
    text: &str,
    limit: usize,
) -> Result<(Vec<RegexMatch>, bool), String> {
    let names: Vec<String> = re.capture_names().flatten().map(str::to_string).collect();
    let mut matches = Vec::new();
    let mut truncated = false;

    for next in re.captures_iter(text) {
        if matches.len() >= limit {
            truncated = true;
            break;
        }

        let captures =
            next.map_err(|e| format!("正则匹配失败: {}（常见原因：回溯超出匹配限制）", e))?;

        let whole = captures.get(0).expect("captures 的第 0 组总是存在");
        let mut groups = Vec::with_capacity(captures.len().saturating_sub(1));
        for i in 1..captures.len() {
            groups.push(captures.get(i).map(|g| g.as_str().to_string()));
        }

        let mut named_groups = HashMap::with_capacity(names.len());
        for name in &names {
            named_groups.insert(
                name.clone(),
                captures.name(name).map(|g| g.as_str().to_string()),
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

fn run_fancy_test(
    compiled: Result<fancy_regex::Regex, Box<fancy_regex::Error>>,
    text: &str,
    engine_label: &str,
) -> RegexTestResult {
    match compiled {
        Ok(re) => match collect_fancy_matches(&re, text, MAX_TEST_MATCHES) {
            Ok((matches, truncated)) => valid_test_result(matches, truncated),
            Err(message) => test_runtime_error(message),
        },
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
    Ok(run_fancy_test(
        build_javascript_regex(&request.pattern, &request.flags),
        &request.text,
        "JavaScript",
    ))
}

async fn test_pcre_regex(request: RegexTestRequest) -> Result<RegexTestResult, String> {
    Ok(run_fancy_test(
        build_pcre_regex(&request.pattern, &request.flags),
        &request.text,
        "PCRE",
    ))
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

/// regex crate 系的替换实现（rust/re2/golang 共用）。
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

/// 计数包装器：复用 `fancy-regex` 原生 `&str` 替换展开（与 `regex` crate 完全同语义），
/// 单次遍历同时统计实际替换次数并透传运行期错误。
struct CountingReplacer<'a> {
    replacement: &'a str,
    count: usize,
}

impl fancy_regex::Replacer for &mut CountingReplacer<'_> {
    fn replace_append(&mut self, caps: &fancy_regex::Captures<'_, str>, dst: &mut String) {
        self.count += 1;
        self.replacement.replace_append(caps, dst);
    }
}

/// fancy-regex 系的替换实现（pcre/javascript 共用）。
fn replace_with_fancy_regex(
    re: &fancy_regex::Regex,
    request: &RegexReplaceRequest,
) -> RegexReplaceResult {
    let text = request.text.as_str();
    let replacement = request.replacement.as_str();

    if request.replace_all {
        let mut replacer = CountingReplacer {
            replacement,
            count: 0,
        };
        match re.try_replacen(text, 0, &mut replacer) {
            Ok(replaced) => valid_replace_result(replaced.into_owned(), replacer.count),
            Err(e) => {
                replace_runtime_error(format!("正则匹配失败: {}（常见原因：回溯超出匹配限制）", e))
            }
        }
    } else {
        // 单次替换直接走 captures()：fancy-regex 的 try_replacen(text, 1, ...) 在迭代循环中会
        // 继续求值第二处匹配后才 break，若后文触发回溯上限会误报失败。
        match re.captures(text) {
            Ok(Some(caps)) => {
                let whole = caps.get(0).expect("captures 的第 0 组总是存在");
                let mut out = String::with_capacity(text.len());
                out.push_str(&text[..whole.start()]);
                let mut rep = replacement;
                fancy_regex::Replacer::replace_append(&mut rep, &caps, &mut out);
                out.push_str(&text[whole.end()..]);
                valid_replace_result(out, 1)
            }
            Ok(None) => valid_replace_result(text.to_string(), 0),
            Err(e) => {
                replace_runtime_error(format!("正则匹配失败: {}（常见原因：回溯超出匹配限制）", e))
            }
        }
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

fn run_fancy_replace(
    compiled: Result<fancy_regex::Regex, Box<fancy_regex::Error>>,
    request: &RegexReplaceRequest,
    engine_label: &str,
) -> RegexReplaceResult {
    match compiled {
        Ok(re) => replace_with_fancy_regex(&re, request),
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
    Ok(run_fancy_replace(
        build_javascript_regex(&request.pattern, &request.flags),
        &request,
        "JavaScript",
    ))
}

async fn replace_pcre_regex(request: RegexReplaceRequest) -> Result<RegexReplaceResult, String> {
    Ok(run_fancy_replace(
        build_pcre_regex(&request.pattern, &request.flags),
        &request,
        "PCRE",
    ))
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
    /// `\u{4e2d}` 应通过校验并准确匹配中文。
    #[tokio::test]
    async fn validate_matches_test_for_pcre_utf_pattern() {
        let pattern = r"\u{4e2d}".to_string();
        let flags = default_flags();

        let is_valid = validate_regex(pattern.clone(), flags.clone(), "pcre".to_string())
            .await
            .unwrap();
        assert!(is_valid, "PCRE UTF 模式下 \\u{{4e2d}} 应通过校验");

        let result = test_regex(pattern, "中".to_string(), flags, "pcre".to_string())
            .await
            .unwrap();
        assert!(result.is_valid);
        assert_eq!(result.match_count, 1);
        assert_eq!(result.matches[0].full_match, "中");
    }

    /// PCRE 与 JavaScript 引擎均支持环视断言与反向引用。
    #[tokio::test]
    async fn pcre_and_javascript_support_lookaround_and_backreference() {
        for engine in ["pcre", "javascript"] {
            // 先行 + 后行断言
            let look = test_regex(
                r"(?<=\$)\d+(?=\.00)".to_string(),
                "$12.00 $34.50 $99.00".to_string(),
                default_flags(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(look.is_valid, "{engine} 应支持环视断言");
            assert_eq!(look.match_count, 2, "{engine}");
            assert_eq!(look.matches[0].full_match, "12", "{engine}");
            assert_eq!(look.matches[1].full_match, "99", "{engine}");

            // 反向引用
            let backref = test_regex(
                r"(\w+)\s+\1".to_string(),
                "hello hello world".to_string(),
                default_flags(),
                engine.to_string(),
            )
            .await
            .unwrap();
            assert!(backref.is_valid, "{engine} 应支持反向引用");
            assert_eq!(backref.match_count, 1, "{engine}");
            assert_eq!(backref.matches[0].full_match, "hello hello", "{engine}");
        }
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

    /// PCRE 替换展开要与 regex crate 的语义逐项一致。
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

    /// 模式合法但匹配超出回溯限制时，应报运行期错误而非「语法错误」。
    #[tokio::test]
    async fn pcre_match_limit_is_reported_as_runtime_error() {
        // fancy-regex 0.21 默认启用 seek 预过滤，原 `^(a+)+(?=\w)b$` 指数
        // 回溯输入被引擎快速短路、不再触发上限。改用官方测试同款模式：
        // `(a|b|ab)*(?>c)` 对不含 'c' 的长输入稳定驱动回溯 VM 撞上
        // 默认 1_000_000 回溯上限（实测 0.21.0 触发）
        let result = test_regex(
            r"(?i)(a|b|ab)*(?>c)".to_string(),
            "ab".repeat(29),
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

    /// PCRE 始终按 Unicode 处理：即使请求带 unicode=false，简单模式与环视模式行为也保持一致。
    #[tokio::test]
    async fn pcre_always_uses_unicode_consistently() {
        assert!(!engine_supports_unicode("pcre"));
        assert!(engine_supports_unicode("rust"));

        let mut flags = default_flags();
        flags.unicode = false;

        for pattern in [r"\w+", r"(?=\w)\w+", "."] {
            let res = test_regex(
                pattern.to_string(),
                "中".to_string(),
                flags.clone(),
                "pcre".to_string(),
            )
            .await
            .unwrap();
            assert!(res.is_valid, "PCRE 模式 {pattern} 应按 Unicode 合法编译");
            assert_eq!(res.match_count, 1, "PCRE 模式 {pattern}");
            assert_eq!(res.matches[0].full_match, "中", "PCRE 模式 {pattern}");
        }
    }

    /// 关闭「替换所有」时仅匹配首处，后文即使会触发回溯超限也不应扫描并报错。
    #[tokio::test]
    async fn pcre_single_replace_does_not_scan_after_first_match() {
        let tail = format!("{}!", "a".repeat(30));
        let text = format!("ab {tail}");
        let res = replace_regex(
            r"(a+)+(?=\w)b".to_string(),
            text.clone(),
            "[$1]".to_string(),
            default_flags(),
            "pcre".to_string(),
            false,
        )
        .await
        .unwrap();

        assert!(
            res.is_valid,
            "单次替换不应扫描后文触发回溯失败: {:?}",
            res.error_message
        );
        assert_eq!(res.replacement_count, 1);
        assert_eq!(res.result.as_deref(), Some(format!("[a] {tail}").as_str()));
    }
}
