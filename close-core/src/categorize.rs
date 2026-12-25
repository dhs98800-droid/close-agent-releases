//! Auto-categorize conversations based on title/content keywords.
//!
//! Pure-function module — no side effects, no I/O. The GUI runtime calls
//! `categorize_session()` to assign a category tag, and the frontend filters
//! sessions by category.

/// Predefined conversation categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Code,
    Doc,
    Debug,
    Design,
    Data,
    Other,
}

impl Category {
    /// Canonical display label (English). The GUI localizes it via i18n keys.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Code => "Code",
            Self::Doc => "Doc",
            Self::Debug => "Debug",
            Self::Design => "Design",
            Self::Data => "Data",
            Self::Other => "Other",
        }
    }

    /// All categories for UI rendering.
    pub fn all() -> &'static [Category] {
        &[
            Category::Code,
            Category::Doc,
            Category::Debug,
            Category::Design,
            Category::Data,
            Category::Other,
        ]
    }
}

/// Keyword sets for each category. Matches against title + first 500 chars of
/// conversation content (lowercased).
struct KeywordGroup {
    zh: &'static [&'static str],
    en: &'static [&'static str],
}

// The `zh` lists below are input-matching data: they are compared with
// `text.contains(...)` against Chinese user titles/content, so they must stay
// in Chinese. Only the `en` lists are English matching data.
const CODE_KEYWORDS: KeywordGroup = KeywordGroup {
    zh: &[
        "\u{4ee3}\u{7801}", "\u{51fd}\u{6570}", "\u{7c7b}", "\u{6a21}\u{5757}", "\u{7f16}\u{8bd1}", "\u{8fd0}\u{884c}", "\u{6d4b}\u{8bd5}", "\u{91cd}\u{6784}",
        "\u{63a5}\u{53e3}", "api", "\u{6570}\u{636e}\u{5e93}", "sql", "\u{53d8}\u{91cf}", "\u{5faa}\u{73af}", "\u{6761}\u{4ef6}", "\u{9012}\u{5f52}",
        "\u{7b97}\u{6cd5}", "\u{6570}\u{636e}\u{7ed3}\u{6784}", "\u{5305}", "\u{4f9d}\u{8d56}", "\u{6784}\u{5efa}", "\u{90e8}\u{7f72}", "git", "\u{63d0}\u{4ea4}",
        "\u{5206}\u{652f}", "\u{5408}\u{5e76}", "\u{51b2}\u{7a81}", "\u{7248}\u{672c}", "\u{53d1}\u{5e03}",
    ],
    en: &[
        "code", "function", "class", "module", "compile", "run", "test",
        "refactor", "implement", "fix bug", "feature", "import", "export",
        "package", "cargo", "rust", "python", "javascript", "typescript",
        "html", "css", "sql", "api", "endpoint", "route", "middleware",
        "commit", "merge", "branch", "deploy", "build", "lint", "debug",
    ],
};

const DOC_KEYWORDS: KeywordGroup = KeywordGroup {
    zh: &[
        "\u{6587}\u{6863}", "\u{8bf4}\u{660e}", "\u{6559}\u{7a0b}", "\u{6307}\u{5357}", "\u{624b}\u{518c}", "\u{6ce8}\u{91ca}", "readme",
        "\u{89c4}\u{8303}", "\u{6807}\u{51c6}", "\u{8981}\u{6c42}", "\u{9700}\u{6c42}", "\u{89c4}\u{683c}", "\u{8bbe}\u{8ba1}\u{6587}\u{6863}",
    ],
    en: &[
        "document", "documentation", "readme", "tutorial", "guide",
        "manual", "spec", "requirement", "description", "comment",
        "docstring", "changelog", "license",
    ],
};

const DEBUG_KEYWORDS: KeywordGroup = KeywordGroup {
    zh: &[
        "\u{8c03}\u{8bd5}", "\u{62a5}\u{9519}", "\u{9519}\u{8bef}", "\u{5f02}\u{5e38}", "\u{5d29}\u{6e83}", "\u{5931}\u{8d25}", "\u{95ee}\u{9898}",
        "\u{4fee}\u{590d}", "\u{89e3}\u{51b3}", "\u{6392}\u{67e5}", "\u{8bca}\u{65ad}", "\u{65e5}\u{5fd7}", "\u{5806}\u{6808}", "\u{8ddf}\u{8e2a}",
        "panic", "\u{6b7b}\u{9501}", "\u{5185}\u{5b58}\u{6cc4}\u{6f0f}",
    ],
    en: &[
        "debug", "error", "exception", "crash", "fail", "bug", "issue",
        "fix", "resolve", "diagnose", "log", "stack", "trace", "panic",
        "deadlock", "memory leak", "regression", "broken",
    ],
};

const DESIGN_KEYWORDS: KeywordGroup = KeywordGroup {
    zh: &[
        "\u{8bbe}\u{8ba1}", "\u{754c}\u{9762}", "ui", "ux", "\u{5e03}\u{5c40}", "\u{6837}\u{5f0f}", "\u{4e3b}\u{9898}", "\u{989c}\u{8272}",
        "\u{5b57}\u{4f53}", "\u{56fe}\u{6807}", "\u{52a8}\u{753b}", "\u{4ea4}\u{4e92}", "\u{539f}\u{578b}", "\u{8349}\u{56fe}", "\u{89c6}\u{89c9}",
    ],
    en: &[
        "design", "ui", "ux", "layout", "style", "theme", "color",
        "font", "icon", "animation", "interaction", "prototype", "wireframe",
        "visual", "css", "responsive",
    ],
};

const DATA_KEYWORDS: KeywordGroup = KeywordGroup {
    zh: &[
        "\u{6570}\u{636e}", "\u{5206}\u{6790}", "\u{7edf}\u{8ba1}", "\u{56fe}\u{8868}", "\u{53ef}\u{89c6}\u{5316}", "\u{62a5}\u{544a}", "\u{62a5}\u{8868}",
        "\u{722c}\u{866b}", "\u{6293}\u{53d6}", "\u{89e3}\u{6790}", "\u{6e05}\u{6d17}", "\u{8f6c}\u{6362}", "\u{5bfc}\u{5165}", "\u{5bfc}\u{51fa}",
    ],
    en: &[
        "data", "analysis", "statistics", "chart", "visualize", "report",
        "scrape", "crawl", "parse", "clean", "transform", "import",
        "export", "csv", "json", "xml", "dataset",
    ],
};

/// Categorize a session based on its title and content preview.
///
/// `title` — the session title (user-editable or auto-generated).
/// `content_preview` — first ~500 chars of the conversation (optional).
///
/// Returns the best-matching `Category`.
pub fn categorize_session(title: &str, content_preview: Option<&str>) -> Category {
    let combined = match content_preview {
        Some(cp) => format!("{} {}", title.to_lowercase(), cp.to_lowercase()),
        None => title.to_lowercase(),
    };
    let text = combined.as_str();

    // Score each category by keyword hits.
    let scores = [
        (Category::Code, count_hits(text, &CODE_KEYWORDS)),
        (Category::Doc, count_hits(text, &DOC_KEYWORDS)),
        (Category::Debug, count_hits(text, &DEBUG_KEYWORDS)),
        (Category::Design, count_hits(text, &DESIGN_KEYWORDS)),
        (Category::Data, count_hits(text, &DATA_KEYWORDS)),
    ];

    // Find the highest score.
    let max_score = scores.iter().map(|(_, s)| *s).max().unwrap_or(0);
    if max_score == 0 {
        return Category::Other;
    }

    // Return the first category with the max score (deterministic).
    scores
        .iter()
        .find(|(_, s)| *s == max_score)
        .map(|(c, _)| *c)
        .unwrap_or(Category::Other)
}

fn count_hits(text: &str, group: &KeywordGroup) -> usize {
    let mut count = 0;
    for kw in group.zh {
        if text.contains(kw) {
            count += 1;
        }
    }
    for kw in group.en {
        if text.contains(kw) {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test fixtures below are Chinese on purpose: they exercise the `zh`
    // keyword matching path, so they must stay exactly as written.
    #[test]
    fn categorizes_code_session() {
        let cat = categorize_session("\u{4fee}\u{590d}\u{51fd}\u{6570}\u{7f16}\u{8bd1}\u{9519}\u{8bef}", None);
        assert_eq!(cat, Category::Code);
    }

    #[test]
    fn categorizes_debug_session() {
        let cat = categorize_session("\u{8c03}\u{8bd5}\u{5d29}\u{6e83}\u{95ee}\u{9898}", None);
        assert_eq!(cat, Category::Debug);
    }

    #[test]
    fn categorizes_doc_session() {
        let cat = categorize_session("\u{7f16}\u{5199} README \u{6587}\u{6863}", None);
        assert_eq!(cat, Category::Doc);
    }

    #[test]
    fn categorizes_design_session() {
        let cat = categorize_session("\u{8bbe}\u{8ba1}\u{754c}\u{9762}\u{5e03}\u{5c40}", None);
        assert_eq!(cat, Category::Design);
    }

    #[test]
    fn fallback_to_other() {
        let cat = categorize_session("hello world", None);
        assert_eq!(cat, Category::Other);
    }
}
