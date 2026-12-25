//! v3.0.6 (3/5): the SEARCH surface.
//!
//! What these tests pin, and why each one fails on 3.0.5:
//!
//! * grep_files is a regex search (3.0.5 matched a literal substring);
//! * a query that cannot be a regex is still searched literally, so a user who
//!   typed `foo.bar(` does not get `.` and `(` turned into wildcards;
//! * .gitignore decides what is skipped, including a nested .gitignore, and a
//!   directory the repository does NOT ignore is searched - 3.0.5 dropped every
//!   directory named dist/ build/ target/ by name, so a user's own dist/ was
//!   invisible;
//! * the hit ceiling is reported (3.0.5 cut silently);
//! * the output shape and the parameter names are unchanged (I8).
//!
//! repo_map stops at a file ceiling that is a setting, and says how many files
//! that ceiling kept out; it honours .gitignore as well.

use std::fs;
use std::path::Path;

use close_core::repo_map;
use close_core::tool::Tool;
use close_core::tools::grep_files::GrepFilesTool;

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

fn tempdir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("close_v306_{tag}_"))
        .tempdir()
        .unwrap()
}

fn run_grep(dir: &Path, query: &str, context: u64, max: Option<u64>) -> String {
    let mut args = serde_json::json!({
        "dir": dir.to_string_lossy(),
        "query": query,
        "context": context,
    });
    if let Some(m) = max {
        args["max_results"] = serde_json::json!(m);
    }
    // The hit lines carry the path as the filesystem spells it: `\` on
    // Windows, and the verbatim `\\?\` prefix after a canonicalize. Normalising
    // to `/` keeps the assertions about WHICH file matched, not about the
    // separator the host happens to use.
    GrepFilesTool
        .run(args)
        .expect("grep_files must not fail")
        .replace('\\', "/")
}

// ---------------------------------------------------------------- regex -----

#[test]
fn a_regex_query_matches_what_a_literal_substring_could_not() {
    let dir = tempdir("regex");
    write(dir.path(), "src/a.rs", "fn parse_config() {}\n");
    write(dir.path(), "src/b.rs", "pub struct Config;\n");
    let out = run_grep(dir.path(), r"fn\s+parse_\w+\(", 0, None);
    assert!(out.starts_with("1 match(es) for"), "header first: {out}");
    assert!(out.contains("src/a.rs:1:"), "the regex must hit line 1: {out}");
    assert!(!out.contains("src/b.rs"), "struct Config is not a fn: {out}");
}

#[test]
fn a_regex_alternation_hits_both_branches() {
    let dir = tempdir("alternation");
    write(dir.path(), "lib.js", "const a = foo();\nconst b = bar();\n");
    let out = run_grep(dir.path(), r"foo\(\)|bar\(\)", 0, None);
    assert!(out.starts_with("2 match(es) for"), "both branches: {out}");
    assert!(out.contains("lib.js:1:") && out.contains("lib.js:2:"), "{out}");
}

// ------------------------------------------------------- literal fallback -----

/// The compat guarantee: `.` and `(` in a query the user typed as text must
/// stay characters. `foo.bar(` is not a valid regex, so it is searched as
/// plain text - and `fooXbar(` must NOT match.
#[test]
fn a_dot_and_a_paren_in_a_broken_regex_stay_characters() {
    let dir = tempdir("literal");
    write(dir.path(), "x.rs", "call foo.bar(1);\ncall fooXbar(2);\n");
    let out = run_grep(dir.path(), "foo.bar(", 0, None);
    assert!(out.starts_with("1 match(es) for"), "exactly one hit: {out}");
    assert!(out.contains("x.rs:1:"), "the literal line must be found: {out}");
    assert!(!out.contains("x.rs:2:"), "'.' must not become a wildcard: {out}");
    assert!(
        out.contains("searched as plain text"),
        "the result must say the query was taken literally: {out}"
    );
}

/// `arr[0]` is a character class to a regex engine but literal text to a
/// person. When the regex finds nothing, the query is retried as text.
#[test]
fn a_bracket_query_still_finds_the_literal_text() {
    let dir = tempdir("bracket");
    write(dir.path(), "y.rs", "arr[0] = 1;\n");
    let out = run_grep(dir.path(), "arr[0]", 0, None);
    assert!(out.starts_with("1 match(es) for"), "{out}");
    assert!(out.contains("y.rs:1:"), "the literal line must be found: {out}");
}

// --------------------------------------------------------------- ignore -----

#[test]
fn a_gitignored_directory_is_not_searched() {
    let dir = tempdir("ignore");
    write(dir.path(), ".gitignore", "dist/\n");
    write(dir.path(), "dist/app.js", "needle\n");
    write(dir.path(), "src/app.js", "needle\n");
    let out = run_grep(dir.path(), "needle", 0, None);
    assert!(out.contains("src/app.js"), "kept source must be searched: {out}");
    assert!(!out.contains("dist/app.js"), "an ignored dir must be skipped: {out}");
    assert!(out.starts_with("1 match(es) for"), "only the kept file: {out}");
}

#[test]
fn a_nested_gitignore_rule_applies_to_its_own_subtree() {
    let dir = tempdir("nested");
    write(dir.path(), "pkg/.gitignore", "gen/\n");
    write(dir.path(), "pkg/gen/x.rs", "needle\n");
    write(dir.path(), "pkg/src/x.rs", "needle\n");
    let out = run_grep(dir.path(), "needle", 0, None);
    assert!(out.contains("pkg/src/x.rs"), "{out}");
    assert!(!out.contains("pkg/gen/x.rs"), "nested .gitignore must apply: {out}");
}

/// The judgement this release makes about build output: it is skipped because
/// an ignore file says so, NOT because it is called dist. A dist/ the
/// repository does not ignore is the user's own directory and is searched.
#[test]
fn dist_is_decided_by_the_ignore_files_not_by_its_name() {
    // (a) no ignore rule: dist/ is searched.
    let open = tempdir("dist_open");
    write(open.path(), "dist/bundle.js", "needle\n");
    let out = run_grep(open.path(), "needle", 0, None);
    assert!(
        out.contains("dist/bundle.js"),
        "an un-ignored dist/ must be searched (3.0.5 skipped it by name): {out}"
    );

    // (b) the same directory, now ignored: skipped, and the rest still found.
    let ignored = tempdir("dist_ignored");
    write(ignored.path(), ".gitignore", "dist/\n");
    write(ignored.path(), "dist/bundle.js", "needle\n");
    write(ignored.path(), "keep/x.js", "needle\n");
    let out = run_grep(ignored.path(), "needle", 0, None);
    assert!(!out.contains("dist/bundle.js"), "ignored dist/ must be skipped: {out}");
    assert!(out.contains("keep/x.js"), "the rest is still searched: {out}");
}

/// The other half of "no name table": a dot directory that holds real source
/// (.github, .config) is searched. Only VCS metadata is refused by name.
#[test]
fn a_dot_directory_holding_source_is_still_searched() {
    let dir = tempdir("dotdir");
    write(dir.path(), ".github/workflows/ci.yml", "needle\n");
    write(dir.path(), ".config/app.toml", "needle\n");
    let out = run_grep(dir.path(), "needle", 0, None);
    assert!(out.contains("workflows/ci.yml"), "CI configuration is source: {out}");
    assert!(out.contains("app.toml"), "a dot directory is not skipped by name: {out}");
}

// --------------------------------------------------------------- limits -----

#[test]
fn hits_beyond_max_results_are_counted_and_announced() {
    let dir = tempdir("limits");
    for i in 0..5 {
        write(dir.path(), &format!("f{i}.txt"), "needle\n");
    }
    let out = run_grep(dir.path(), "needle", 0, Some(2));
    assert!(out.starts_with("2 match(es) for 'needle':"), "show the cap: {out}");
    assert!(
        out.contains("3 more match(es) not shown"),
        "the number left out must be stated: {out}"
    );
}

/// A tree with far more hits than the counting ceiling still reports the rest
/// rather than ending silently.
#[test]
fn a_scan_that_stops_counting_still_says_more_remain() {
    let dir = tempdir("many");
    let mut body = String::new();
    for _ in 0..2_500 {
        body.push_str("needle here\n");
    }
    write(dir.path(), "big.txt", &body);
    let out = run_grep(dir.path(), "needle", 0, Some(1));
    assert!(out.starts_with("1 match(es) for 'needle':"), "{out}");
    assert!(
        out.contains("more match(es) not shown"),
        "the tail must say how many were left out: {out}"
    );
}

// ---------------------------------------------------------------- shape -----

/// I8: the tool name, the parameter names, and the `path:line: text`
/// body are what external callers and the front end parse.
/// v3.0.6 (T-P1-9): `include` was added (a glob filter, so a re-routed
/// smart_grep no longer silently widens to the whole tree). Five names now,
/// still an exact set.
#[test]
fn the_parameters_and_the_output_shape_are_unchanged() {
    let tool = GrepFilesTool;
    let spec = tool.spec();
    assert_eq!(spec.name, "grep_files");
    let props = spec.parameters["properties"].as_object().unwrap();
    let mut names: Vec<&str> = props.keys().map(|k| k.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["context", "dir", "include", "max_results", "query"],
        "parameter names are part of the contract"
    );
    assert_eq!(
        spec.parameters["required"],
        serde_json::json!(["query"]),
        "query stays the only required argument"
    );

    let dir = tempdir("shape");
    write(dir.path(), "notes.txt", "first\nneedle here\nthird\n");
    let out = run_grep(dir.path(), "needle", 0, None);
    let mut lines = out.lines();
    let header = lines.next().unwrap();
    assert_eq!(header, "1 match(es) for 'needle':", "header shape: {out}");
    let body = lines.next().unwrap();
    assert!(
        body.ends_with("notes.txt:2: needle here"),
        "body must stay 'path:line: text': {body}"
    );
}

/// The context window shape is untouched: `path:line:` then the numbered
/// window with '>' on the matched line.
#[test]
fn the_context_window_shape_is_unchanged() {
    let dir = tempdir("context");
    write(dir.path(), "ctx.txt", "alpha\nneedle\nomega\n");
    let out = run_grep(dir.path(), "needle", 1, None);
    assert!(out.contains("ctx.txt:2:\n"), "header line form: {out}");
    assert!(out.contains(">    2 needle"), "matched line is marked: {out}");
    assert!(out.contains("     1 alpha"), "context above: {out}");
    assert!(out.contains("     3 omega"), "context below: {out}");
}

// ------------------------------------------------------------- repo_map -----

#[test]
fn repo_map_skips_a_gitignored_directory() {
    let dir = tempdir("map_ignore");
    write(dir.path(), ".gitignore", "generated/\n");
    write(dir.path(), "generated/x.rs", "pub fn generated_only() {}\n");
    write(dir.path(), "src/a.rs", "pub fn real_one() {}\n");
    let text = repo_map::render(dir.path(), 2_000);
    assert!(text.contains("src/a.rs"), "{text}");
    assert!(text.contains("real_one"), "{text}");
    assert!(!text.contains("generated_only"), "a gitignored tree must not be mapped: {text}");
}

#[test]
fn repo_map_states_how_many_files_the_ceiling_kept_out() {
    let dir = tempdir("map_cap");
    for i in 0..6 {
        write(dir.path(), &format!("src/f{i}.rs"), &format!("pub fn f{i}() {{}}\n"));
    }
    let report = repo_map::render_report_with_cap(dir.path(), 2_000, 4);
    assert_eq!(report.files, 4, "the ceiling is a hard cap: {}", report.text);
    assert_eq!(report.not_mapped, 2, "two files were left out: {}", report.text);
    assert!(
        report.text.contains("2 more code file(s) not mapped"),
        "the map must say what it left out: {}",
        report.text
    );
}

// ---------------------------------------------------------------- config -----

#[test]
fn the_search_ceilings_are_configuration_with_documented_defaults() {
    let d = close_core::config::Config::default().tools;
    assert_eq!(d.grep_max_results, 50);
    assert_eq!(d.grep_max_matches, 2_000);
    assert_eq!(d.grep_timeout_secs, 10);
    assert_eq!(d.repo_map_max_files, 10_000);

    let parsed: close_core::config::ToolConfig = toml::from_str(
        "grep_max_results = 7\ngrep_max_matches = 9\ngrep_timeout_secs = 2\nrepo_map_max_files = 11\n",
    )
    .expect("the keys parse in a [tools] table");
    assert_eq!(parsed.grep_max_results, 7);
    assert_eq!(parsed.grep_max_matches, 9);
    assert_eq!(parsed.grep_timeout_secs, 2);
    assert_eq!(parsed.repo_map_max_files, 11);
}

/// The reader the tools actually call: it takes the numbers out of the user's
/// file, and it does not require the file to be a complete config.
#[test]
fn the_tool_limits_reader_takes_only_the_tools_table() {
    let dir = tempdir("limits_cfg");
    let path = dir.path().join("config.toml");
    fs::write(&path, "[tools]\ngrep_max_matches = 123\nrepo_map_max_files = 456\n").unwrap();
    let t = close_core::config::Config::tool_limits_from(&path);
    assert_eq!(t.grep_max_matches, 123, "the user's ceiling must be read");
    assert_eq!(t.repo_map_max_files, 456);
    assert_eq!(t.grep_max_results, 50, "a missing key keeps its default");

    let missing = close_core::config::Config::tool_limits_from(&dir.path().join("nope.toml"));
    assert_eq!(missing.grep_max_matches, 2_000, "no file means the defaults");
}
