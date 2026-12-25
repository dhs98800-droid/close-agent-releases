//! 自然语言工具检索 —— 让模型「描述想做什么」而不是背工具名。
//!
//! 对齐 the reference implementation 的 `tool_search`：模型手里只有一张很窄的暴露面
//! （见 `tools::MODEL_EXPOSED_TOOLS`），而历史会话、文档、用户话语里出现的
//! 往往是能力描述（「读取文件」「跑一下测试」）或早已隐藏的旧工具名。本模块
//! 把这两种输入都翻成一份可排序的候选列表，避免模型因为记不住名字而空转。
//!
//! 纯函数、零 IO：工具元数据由调用方传入（因为注册表活在 `tool.rs` 里，且
//! 隐藏工具与别名表在 `tools/mod.rs`），本模块不读全局状态，也就不存在缓存
//! 失效或多线程写竞争。
//!
//! # 打分
//!
//! 每个查询词（token）在四个维度上命中，分数按**字典序**加权后相加，因此
//! 「名字精确 > 名字前缀 > 名字子串 > tag > 描述」永远不会被下级信号堆叠翻盘：
//!
//! | 维度 | 单次命中权重 | 计次上限 |
//! |---|---|---|
//! | 名字整体精确匹配 | [`W_NAME_EXACT`] = 10000 | 1 次 |
//! | 名字前缀 | [`W_NAME_PREFIX`] = 1000 | 9 次 |
//! | 名字子串 | [`W_NAME_SUBSTR`] = 100 | 9 次 |
//! | tag 命中 | [`W_TAG`] = 10 | 9 次 |
//! | 描述命中 | [`W_DESC`] = 1 | 9 次 |
//!
//! 上限把每一级的总和压在上一级的单次权重之下（9x1000 < 10000、
//! 9x100 < 1000、9x10 < 100、9x1 < 10），这就是权重的全部秘密：排序等价于
//! 按 `(exact, prefix, substr, tag, desc)` 逐位比较。
//!
//! **稳定性**：同分按工具名升序（`str` 逐字节比较，与 locale 无关），所以同一
//! 份输入在任何进程、任何平台都给出同一份结果——测试可以直接断言顺序。
//!
//! # 隐藏工具策略
//!
//! 默认结果只由 exposed 工具构成。隐藏工具（例如 `edit_file` 已被
//! `apply_patch` 取代）**永远不抢** exposed 的槽位：它们只在 exposed 结果
//! 之后、还有剩余 limit 时追加，且必须达到前缀级强度
//! （`score >= W_NAME_PREFIX`）。追加时打上 [`Hit::hidden`] 并附
//! [`Hit::replacement`]（来自调用方传入的别名表），让模型看到的是「这个能力
//! 现在叫 X」，而不是一个已经不存在的名字。只被描述弱命中的隐藏工具不会出现
//! ——那只是聊到了某个概念，不该诱导模型去调一个不可用的工具。
//!
//! # 分词
//!
//! * ASCII 字母/数字按空白与标点切分，整体转小写；单个 ASCII 字母（`a`、
//!   `i`）当噪声丢弃。
//! * CJK 汉字按字符 bigram 切分（「读取文件」→ `读取` / `取文` / `文件`），
//!   单个汉字保留为单字 token。
//! * 其它非 ASCII 字符（emoji 等）各成一个单字符 token，这样 `🚀` 这种描述
//!   里的符号也能被搜到；全角标点按 [`is_punct_like`] 排除，不产生噪声。
//! * token 去重后最多保留 [`MAX_TOKENS`] 个，检索成本有上界。

/// 名字整体精确匹配的权重。
pub const W_NAME_EXACT: u32 = 10_000;
/// 名字前缀命中的单次权重。
pub const W_NAME_PREFIX: u32 = 1_000;
/// 名字子串命中的单次权重。
pub const W_NAME_SUBSTR: u32 = 100;
/// tag 命中的单次权重。
pub const W_TAG: u32 = 10;
/// 描述命中的单次权重。
pub const W_DESC: u32 = 1;

/// 单维度的计次上限，保证 9x 下级 < 1x 上级。
const DIM_CAP: u32 = 9;

/// 一次查询最多切出的 token 数（去重后）。
pub const MAX_TOKENS: usize = 24;

/// [`format_hits`] 的总长上限，单位是 **字符**（不是字节），中英混排都按
/// 视觉宽度的一阶近似算，避免把多字节字符切一半。
pub const MAX_FORMAT_CHARS: usize = 1200;

/// One hit line's purpose is the tool's complete first sentence. This constant
/// is the soft budget those sentences are kept inside by contract; a longer
/// sentence is still shown WHOLE — v4.0.1 never cuts a purpose into a fragment.
pub const MAX_DESCRIPTION_CHARS: usize = 96;

/// Hint shown to the model when nothing matches. It deliberately suggests
/// capability phrases rather than repeating tool names: not remembering the
/// name is why this module exists.
pub const NO_MATCH_HINT: &str = "No matching tools. Try describing the capability: \
read a file, edit code, run tests, search the web, commit changes.";

/// 一个已注册工具的可检索元数据。
///
/// 由调用方从 `ToolSpec` + tag 表 + 暴露面拼出来；本模块不持有注册表，也不
/// 关心工具怎么执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    /// 注册名，例如 `read_file`。大小写不敏感地参与匹配。
    pub name: String,
    /// 工具自述。只做子串命中，不参与分词，所以长描述不会拖慢检索。
    pub description: String,
    /// 能力标签，例如 `read` / `test` / `web`。命中优先级高于描述。
    pub tags: Vec<String>,
    /// 是否在模型的暴露面里（`tools::MODEL_EXPOSED_TOOLS`）。
    pub exposed: bool,
}

/// 一条检索结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// 工具名。
    pub name: String,
    /// 原始描述（未截断；截断只发生在 [`format_hits`]）。
    pub description: String,
    /// 见模块文档的权重表；越大越靠前。
    pub score: u32,
    /// 该工具不在暴露面上：可以理解、不应调用。
    pub hidden: bool,
    /// 隐藏工具的建议替代（来自调用方别名表）；`None` 表示别名表里没有，
    /// 此时应建议走 `tool_help` 显式查询。
    pub replacement: Option<String>,
}

/// 在 `tools` 里按自然语言 `query` 检索，返回最多 `limit` 条结果。
///
/// * 空查询（含只有标点、只有空白）返回空 `Vec`，**不会**退化成「全量列表」：
///   全量列表是系统提示里那张索引该干的事，这里退化成全量只会浪费窗口。
/// * 只返回 exposed 工具；隐藏工具按模块文档的规则追加（带 `hidden` 与
///   `replacement`），且不会挤掉任何 exposed 结果。
/// * `limit == 0` 返回空。
/// * 同分按名字升序，结果可复现。
/// * 无匹配时返回空 `Vec`，由 [`format_hits`] 给出 [`NO_MATCH_HINT`]。
///
/// `aliases` 是 `(旧名, 新名)` 的别名表（与 `tools::TOOL_ALIASES` 同形），
/// 只用来给隐藏命中填 `replacement`，不参与打分。
pub fn search(query: &str, tools: &[ToolMeta], aliases: &[(&str, &str)], limit: usize) -> Vec<Hit> {
    if limit == 0 {
        return Vec::new();
    }
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let normalized = normalize_query(query);

    let mut exposed: Vec<Hit> = Vec::new();
    let mut hidden: Vec<Hit> = Vec::new();

    for tool in tools {
        if tool.name.trim().is_empty() {
            continue;
        }
        let score = score_tool(&tokens, &normalized, tool);
        if score == 0 {
            continue;
        }
        if tool.exposed {
            exposed.push(Hit {
                name: tool.name.clone(),
                description: tool.description.clone(),
                score,
                hidden: false,
                replacement: None,
            });
        } else {
            hidden.push(Hit {
                name: tool.name.clone(),
                description: tool.description.clone(),
                score,
                hidden: true,
                replacement: replacement_for(&tool.name, aliases),
            });
        }
    }

    sort_hits(&mut exposed);
    sort_hits(&mut hidden);

    let mut out: Vec<Hit> = exposed.into_iter().take(limit).collect();
    for hit in hidden {
        if out.len() >= limit {
            break;
        }
        // 弱命中不算数：聊到某个概念不该诱导模型去调一个隐藏工具。
        if hit.score < W_NAME_PREFIX {
            continue;
        }
        if out.iter().any(|taken| taken.name == hit.name) {
            continue;
        }
        out.push(hit);
    }
    out
}

/// 把命中列表渲染成给模型看的多行文本：一行一个工具，形如
/// `name — description`，描述压到 [`MAX_DESCRIPTION_CHARS`] 字符以内，整体
/// 不超过 [`MAX_FORMAT_CHARS`] 字符。
///
/// 空列表返回 [`NO_MATCH_HINT`] 而不是空字符串——调用方可以直接把返回值塞进
/// 工具结果，模型总能看到下一步该怎么说。长度按字符数计，Unicode 与 emoji
/// 不会被截成半个码点；放不下的整行直接省略，不存在半行。
pub fn format_hits(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return NO_MATCH_HINT.to_string();
    }
    let mut body = String::new();
    let mut used = 0usize;
    for hit in hits {
        let line = render_line(hit);
        let line_chars = line.chars().count();
        let projected = used + line_chars + usize::from(!body.is_empty());
        if projected > MAX_FORMAT_CHARS {
            // v4.0.1: never cut a line mid-sentence. When even the first line
            // is over the soft cap it is still returned whole so the model
            // keeps one complete purpose sentence; later lines are omitted.
            if body.is_empty() {
                body.push_str(&line);
            }
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&line);
        used = projected;
    }
    body
}

/// 单条命中的一行渲染。
fn render_line(hit: &Hit) -> String {
    let desc = clean_description(&hit.description);
    let mut line = String::with_capacity(hit.name.len() + desc.len() + 24);
    line.push_str(&hit.name);
    line.push_str(" — ");
    line.push_str(&desc);
    if hit.hidden {
        match &hit.replacement {
            Some(target) => {
                line.push_str(" (hidden; use ");
                line.push_str(target);
                line.push_str(" instead)");
            }
            None => line.push_str(" (hidden; call tool_help for the current list)"),
        }
    }
    line
}

/// 打分：把 `tokens` 在名字/tag/描述上的命中数按模块文档的权重相加。
fn score_tool(tokens: &[String], normalized: &str, tool: &ToolMeta) -> u32 {
    let name = tool.name.to_ascii_lowercase();
    let name_key = normalize_query(&tool.name);
    let desc = tool.description.to_lowercase();
    let tags: Vec<String> = tool.tags.iter().map(|t| t.to_lowercase()).collect();

    let exact = u32::from(!normalized.is_empty() && name_key == normalized);
    let mut prefix = 0u32;
    let mut substr = 0u32;
    let mut tag_hits = 0u32;
    let mut desc_hits = 0u32;

    for token in tokens {
        if name.starts_with(token.as_str()) {
            prefix += 1;
        } else if name.contains(token.as_str()) {
            substr += 1;
        }
        if tags
            .iter()
            .any(|tag| tag == token || tag.contains(token.as_str()))
        {
            tag_hits += 1;
        }
        if desc.contains(token.as_str()) {
            desc_hits += 1;
        }
    }

    W_NAME_EXACT * exact
        + W_NAME_PREFIX * prefix.min(DIM_CAP)
        + W_NAME_SUBSTR * substr.min(DIM_CAP)
        + W_TAG * tag_hits.min(DIM_CAP)
        + W_DESC * desc_hits.min(DIM_CAP)
}

/// 同分按名字升序：排序结果不依赖输入顺序，也不依赖 `sort_by` 的稳定性。
fn sort_hits(hits: &mut [Hit]) {
    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
}

/// 别名表里给隐藏工具找替代；`eq_ignore_ascii_case` 让大小写写错的旧名也能
/// 指到正确的新名。
fn replacement_for(name: &str, aliases: &[(&str, &str)]) -> Option<String> {
    aliases
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
        .map(|(_, new)| (*new).to_string())
}

/// 查询的「整体」形式：只保留字母/数字与汉字并转小写。这样 `read_file`、
/// `read file`、`READ-FILE` 都会归一成 `readfile`，精确命中不会因为分隔符
/// 写法不同而漏掉。
fn normalize_query(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Description cleaning: collapse newlines and repeated whitespace (one tool
/// per line), then keep the COMPLETE first sentence. v4.0.1: never cut a
/// sentence into a fragment — the model must read what the tool does.
fn clean_description(raw: &str) -> String {
    crate::tool_docs::first_sentence(raw)
}

/// 按字符（不是字节）截断，避免切坏多字节码点。
fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// 是否 CJK 汉字（含扩展 A/B 与兼容区）。只对这些字符做 bigram：它们没有
/// 空格，二元组是零依赖下最有用的切法。
fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2A6DF}'
    )
}

/// 标点类字符：ASCII 标点 + 常见全角标点。它们不承载检索语义，混进 token
/// 只会在描述里误命中（例如查询里的「，」命中任何一句中文）。
fn is_punct_like(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '「'
                | '」'
                | '『'
                | '』'
                | '…'
                | '—'
                | '–'
                | '·'
                | '～'
                | '－'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '　'
        )
}

/// 分词，规则见模块文档。返回去重后的 token，顺序即出现顺序。
fn tokenize(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut buf: Vec<char> = Vec::new();
    let mut kind: Option<BufKind> = None;

    for c in query.chars() {
        let next = if is_cjk(c) {
            Some(BufKind::Cjk)
        } else if c.is_alphanumeric() {
            Some(BufKind::Word)
        } else {
            None
        };

        match next {
            Some(next_kind) => {
                if kind != Some(next_kind) {
                    if let Some(prev) = kind {
                        flush_buf(&mut buf, prev, &mut out);
                    }
                    kind = Some(next_kind);
                }
                buf.push(c);
            }
            None => {
                if let Some(prev) = kind {
                    flush_buf(&mut buf, prev, &mut out);
                    kind = None;
                }
                // 非 ASCII 的符号（emoji）自成一个 token：描述里出现的符号也
                // 应该能搜到，而不是被标点规则静默吞掉。
                if !c.is_ascii() && !c.is_whitespace() && !is_punct_like(c) {
                    push_unique(&mut out, c.to_string());
                }
            }
        }
        if out.len() >= MAX_TOKENS {
            return out;
        }
    }
    if let Some(k) = kind {
        flush_buf(&mut buf, k, &mut out);
    }
    out.truncate(MAX_TOKENS);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BufKind {
    Word,
    Cjk,
}

/// 把缓冲成词/成段的内容落成 token。
fn flush_buf(buf: &mut Vec<char>, kind: BufKind, out: &mut Vec<String>) {
    match kind {
        BufKind::Word => {
            let word: String = buf.iter().collect::<String>().to_lowercase();
            // 单个 ASCII 字母是噪声（a、i 会命中一切）。
            if word.chars().count() >= 2 {
                push_unique(out, word);
            }
        }
        BufKind::Cjk => {
            if buf.len() == 1 {
                push_unique(out, buf[0].to_string());
            } else {
                // len 已确认 >= 2，windows(2) 不会空切片。
                for pair in buf.windows(2) {
                    push_unique(out, pair.iter().collect::<String>());
                }
            }
        }
    }
    buf.clear();
}

fn push_unique(out: &mut Vec<String>, token: String) {
    if token.is_empty() || out.len() >= MAX_TOKENS {
        return;
    }
    if !out.iter().any(|seen| *seen == token) {
        out.push(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, desc: &str, tags: &[&str], exposed: bool) -> ToolMeta {
        ToolMeta {
            name: name.to_string(),
            description: desc.to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            exposed,
        }
    }

    fn corpus() -> Vec<ToolMeta> {
        vec![
            tool(
                "read_file",
                "读取文件内容，按行返回",
                &["read", "file", "io"],
                true,
            ),
            tool(
                "grep_files",
                "在仓库中搜索文本或正则",
                &["search", "grep"],
                true,
            ),
            tool(
                "run_shell",
                "运行 shell 命令与测试",
                &["run", "shell", "test"],
                true,
            ),
            tool(
                "apply_patch",
                "写入或编辑文件，多文件多块补丁",
                &["write", "edit", "patch"],
                true,
            ),
            tool("write_file", "创建文件并写入内容", &["write", "file"], true),
            tool("fetch_page", "读取网页并抽取正文", &["web", "http"], true),
            // 隐藏：旧名，靠别名指向新工具。
            tool("edit_file", "编辑文件（旧名）", &["edit"], false),
            tool("smart_test", "智能运行测试", &["test"], false),
            tool("legacy_scan", "旧版扫描器，已被移除", &["scan"], false),
        ]
    }

    fn aliases() -> Vec<(&'static str, &'static str)> {
        vec![("edit_file", "apply_patch"), ("smart_test", "run_shell")]
    }

    fn names(hits: &[Hit]) -> Vec<String> {
        hits.iter().map(|h| h.name.clone()).collect()
    }

    #[test]
    fn exact_name_ranks_first() {
        let hits = search("read_file", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("read_file"));
    }

    #[test]
    fn name_prefix_beats_description() {
        // run 前缀命中 run_shell；别的工具只在描述/标签里擦到边。
        let hits = search("run", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn tag_match_is_found() {
        let hits = search("io", &corpus(), &aliases(), 10);
        assert_eq!(names(&hits), vec!["read_file".to_string()]);
    }

    #[test]
    fn description_match_is_found() {
        let hits = search("正则", &corpus(), &aliases(), 10);
        assert_eq!(names(&hits), vec!["grep_files".to_string()]);
    }

    #[test]
    fn chinese_bigram_matches_description() {
        // 读取/取文/文件 三个 bigram 都在 read_file 的描述里。
        let hits = search("读取文件", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("read_file"));
        assert!(
            hits.iter().any(|h| h.name == "apply_patch"),
            "文件 也应弱命中: {:?}",
            names(&hits)
        );
    }

    #[test]
    fn mixed_chinese_and_english() {
        let hits = search("运行 test", &corpus(), &aliases(), 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        let upper = search("RUN_SHELL", &corpus(), &aliases(), 10);
        let lower = search("run_shell", &corpus(), &aliases(), 10);
        assert_eq!(names(&upper), names(&lower));
        assert_eq!(upper.first().map(|h| h.name.as_str()), Some("run_shell"));
    }

    #[test]
    fn equal_scores_are_sorted_by_name() {
        let tools = vec![
            tool("b_alpha", "alpha beta", &[], true),
            tool("a_alpha", "alpha beta", &[], true),
            tool("c_alpha", "alpha beta", &[], true),
        ];
        let hits = search("beta", &tools, &[], 10);
        assert_eq!(
            names(&hits),
            vec![
                "a_alpha".to_string(),
                "b_alpha".to_string(),
                "c_alpha".to_string()
            ]
        );
    }

    #[test]
    fn limit_truncates_results() {
        let hits = search("文件", &corpus(), &aliases(), 2);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn zero_limit_returns_nothing() {
        assert!(search("read_file", &corpus(), &aliases(), 0).is_empty());
    }

    #[test]
    fn empty_query_never_returns_everything() {
        assert!(search("", &corpus(), &aliases(), 50).is_empty());
        assert!(search("   ", &corpus(), &aliases(), 50).is_empty());
        assert!(search("!!! ，。", &corpus(), &aliases(), 50).is_empty());
    }

    #[test]
    fn no_match_returns_empty_and_hint_text() {
        let hits = search("zzzz-nothing-here", &corpus(), &aliases(), 10);
        assert!(hits.is_empty());
        let text = format_hits(&hits);
        assert_eq!(text, NO_MATCH_HINT);
        assert!(text.contains("read a file"), "the hint must give capability examples: {text}");
    }

    #[test]
    fn hidden_hit_is_flagged_with_replacement() {
        let hits = search("edit_file", &corpus(), &aliases(), 10);
        let hidden = hits
            .iter()
            .find(|h| h.name == "edit_file")
            .expect("旧名应被搜出来");
        assert!(hidden.hidden, "隐藏工具必须打标记");
        assert_eq!(hidden.replacement.as_deref(), Some("apply_patch"));
        let text = format_hits(&hits);
        assert!(text.contains("hidden"), "{text}");
        assert!(text.contains("apply_patch"), "{text}");
    }

    #[test]
    fn hidden_without_alias_points_at_tool_help() {
        let hits = search("legacy_scan", &corpus(), &aliases(), 10);
        let hidden = hits
            .iter()
            .find(|h| h.name == "legacy_scan")
            .expect("无别名的隐藏工具也应被搜到");
        assert!(hidden.hidden);
        assert_eq!(hidden.replacement, None);
        let text = format_hits(&hits);
        assert!(text.contains("tool_help"), "{text}");
    }

    #[test]
    fn hidden_never_displaces_an_exposed_hit() {
        let hits = search("edit_file", &corpus(), &aliases(), 1);
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].hidden, "隐藏工具不能占用 exposed 的槽位");
    }

    #[test]
    fn weak_hidden_match_is_not_appended() {
        // smart_test 只在描述里命中「智能」，达不到前缀级强度。
        let hits = search("智能", &corpus(), &aliases(), 10);
        assert!(
            !hits.iter().any(|h| h.name == "smart_test"),
            "弱命中的隐藏工具不该出现: {:?}",
            names(&hits)
        );
    }

    #[test]
    fn format_is_one_line_per_hit() {
        let hits = search("文件", &corpus(), &aliases(), 10);
        assert!(!hits.is_empty());
        let text = format_hits(&hits);
        assert_eq!(text.lines().count(), hits.len());
        for hit in &hits {
            assert!(
                text.contains(&format!("{} — ", hit.name)),
                "每行应当以「名字 — 」开头"
            );
        }
    }

    #[test]
    fn format_respects_total_char_budget() {
        let hits: Vec<Hit> = (0..40)
            .map(|i| Hit {
                name: format!("very_long_tool_name_number_{i}_padding_padding"),
                description: "描述".repeat(120),
                score: 10,
                hidden: false,
                replacement: None,
            })
            .collect();
        let text = format_hits(&hits);
        assert!(
            text.chars().count() <= MAX_FORMAT_CHARS,
            "总长 {} 超过上限",
            text.chars().count()
        );
        assert!(!text.is_empty(), "至少保留第一条完整行");
    }

    #[test]
    fn description_keeps_the_complete_first_sentence() {
        // v4.0.1: a hit line carries the tool's first complete sentence. The
        // old behaviour cut at 60 chars with an ellipsis, leaving fragments
        // that did not say what the tool does.
        let hits = vec![Hit {
            name: "read_file".to_string(),
            description: "Read a local file and return its contents. Supports line ranges and binary mode."
                .to_string(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        let desc = text.split(" — ").nth(1).expect("every line has a ` — ` separator");
        assert_eq!(desc, "Read a local file and return its contents.");
        assert!(!desc.ends_with('…'), "never an ellipsis fragment: {desc}");

        // A sentence longer than the soft budget is still returned WHOLE:
        // one complete description beats a cut that tells the model nothing.
        let long = "x".repeat(200) + ".";
        let hits = vec![Hit {
            name: "big_desc".to_string(),
            description: long.clone(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        let desc = text.split(" — ").nth(1).expect("separator");
        assert_eq!(desc, long, "a long first sentence must stay whole: {desc}");
    }

    #[test]
    fn description_newlines_are_flattened() {
        let hits = vec![Hit {
            name: "multi".to_string(),
            description: "第一行\n第二行\t第三行".to_string(),
            score: 1,
            hidden: false,
            replacement: None,
        }];
        let text = format_hits(&hits);
        assert_eq!(text.lines().count(), 1, "换行必须被压平: {text}");
    }

    #[test]
    fn unicode_descriptions_match() {
        let tools = vec![tool("cafe_tool", "读取 café 配置", &["unicode"], true)];
        let hits = search("CAFÉ", &tools, &[], 10);
        assert_eq!(hits.len(), 1, "重音字母应大小写不敏感地命中");
    }

    #[test]
    fn emoji_in_description_is_searchable() {
        let tools = vec![tool("rocket", "🚀 deploy 发布构建", &["deploy"], true)];
        let hits = search("🚀", &tools, &[], 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "rocket");
        assert!(format_hits(&hits).contains("🚀"));
    }

    #[test]
    fn exact_beats_prefix_for_aliased_names() {
        let tools = vec![
            tool("write_file", "创建文件", &["write"], true),
            tool("write_many", "批量创建文件", &["write"], true),
        ];
        let hits = search("write_file", &tools, &[], 10);
        assert_eq!(hits.first().map(|h| h.name.as_str()), Some("write_file"));
        assert_eq!(
            names(&hits),
            vec!["write_file".to_string(), "write_many".to_string()]
        );
    }

    #[test]
    fn tokenizer_bigrams_dedup_and_caps() {
        let tokens = tokenize("读取文件，读取文件");
        assert!(tokens.contains(&"读取".to_string()));
        assert!(tokens.contains(&"文件".to_string()));
        let mut unique = tokens.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), tokens.len(), "token 必须去重: {tokens:?}");

        let long = "a b c d e f g h i j k l m n o p q r s t u v w x y z alpha";
        assert!(tokenize(long).len() <= MAX_TOKENS);
    }
}
