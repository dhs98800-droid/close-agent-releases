//! `read_file` - read local files with path validation
//!
//! Any readable file on the machine is allowed EXCEPT system-critical areas
//! and secret files (.env / .env.*). The agent gets maximum freedom within
//! that safety line. Supports line-range reading and binary (base64) output.

use std::path::Path;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// T-P1-19: how many bytes of a TEXT file are read into memory at all.
///
/// A single 120 MB line used to be read, decoded and returned whole (measured
/// peak RSS 379 MB) — unreadable for the model and rejected by the provider.
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// Structured documents (PDF/DOCX/XLSX/PPTX/RTF) need the whole container to
/// be extracted, and they are binary: a higher ceiling applies to them.
const MAX_DOC_BYTES: u64 = 64 * 1024 * 1024;

/// Read at most `cap` bytes; the flag says whether the file was longer.
fn read_capped(path: &std::path::Path, cap: u64) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut buf = Vec::new();
    file.take(cap).read_to_end(&mut buf)?;
    let short = size > buf.len() as u64;
    Ok((buf, short))
}

pub struct ReadFileTool;

impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "Read text or attach a raster image. Reads any text file (.txt/.md/.csv/.json/.xml/source code) and extracts text from PDF, DOCX, XLSX, PPTX and RTF; supports start_line/end_line, keyword/pattern filters and binary=true for base64. For raster images (png/jpeg/gif/webp/bmp/avif) it returns metadata and the tool result states truthfully whether the image was attached to your request; with vision disabled the image is NOT attached. It cannot read audio/video as text: use read_media when it is listed in your tools, otherwise run_shell (file, ffprobe/ffmpeg). For archives/binaries use run_shell (file, head -c, xxd, unzip -l). Secret files (.env/.env.*) and system directories are refused."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path"],
                serde_json::json!({
                    "path": { "type": "string", "description": "Absolute or relative file path" },
                    "start_line": { "type": "integer", "description": "First line (1-based)" },
                    "end_line": { "type": "integer", "description": "Last line (inclusive)" },
                    "keyword": { "type": "string", "description": "Return only the lines containing this text (case-insensitive), with context_lines around each hit" },
                    "pattern": { "type": "string", "description": "Return only the lines matching this regex, with context_lines around each hit" },
                    "context_lines": { "type": "integer", "description": "Lines of context around each keyword/pattern hit (default 2)" },
                    "binary": { "type": "boolean", "description": "If true, return base64 of the raw bytes" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if raw_path.is_empty() {
            return Err(anyhow::anyhow!("read_file: missing 'path' argument"));
        }

        // P20 task 4: serve the embedded manual at the virtual path /manual.
        if crate::manual::is_manual_path(raw_path) {
            return Ok(format!("path: /manual (built-in read-only manual)\n---\n{}\n---", crate::manual::manual_rendered()));
        }
        // Serve the generated tool reference at the virtual path TOOL_REFERENCE.md.
        if crate::manual::is_tool_reference_path(raw_path) {
            return Ok(format!(
                "path: TOOL_REFERENCE.md (built-in read-only tool reference)\n---\n{}\n---",
                crate::tool_docs::tool_reference_or_default()
            ));
        }

        // Canonicalize & validate
        // P22 fix: resolve relative "plans/xxx.md" to the data dir's plans folder.
        // Same source as every writer (post-review P1): relative reads follow
        // the SESSION workspace, not the directory the app was launched in.
        let path = crate::sandbox::tool_path(&crate::journal::resolve_plans_path(raw_path));
        let canonical = path.canonicalize()
            .map_err(|_| anyhow::anyhow!("read_file: path not found: {raw_path}. Check the path with list_dir or run_shell (ls)."))?;
        if canonical.is_dir() {
            return Err(anyhow::anyhow!(
                "read_file reads files, not directories: {raw_path} is a directory. Use `list_dir` on it to list its entries."
            ));
        }

        let refusal = policy_refusal(&canonical);

        if refusal == Some(crate::path_policy::PathRefusal::SystemDirectory) {
            return Err(anyhow::anyhow!(
                "read_file: permission denied — path is in a system-critical area (Windows directory/system32, Unix /etc, /usr, /System, /Library, /dev)"
            ));
        }

        // P1.9 (doc 12.3): never hand secrets files to the model — .env and
        // .env.* hold credentials that must not leak into context or logs.
        if refusal == Some(crate::path_policy::PathRefusal::Credentials) {
            // P1-36: a refusal is a failed call. Returning Ok made the tool card
            // and success flag green for a credential read that never happened.
            return Err(anyhow::anyhow!(
                "path: {}\n(Refusing to read secret file {}.env / .env.* — credentials must never enter the model context or logs. If you need a config value, ask the user for the key name instead of reading the file content.)",
                canonical.display(),
                canonical.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()
            ));
        }

        let binary = args.get("binary").and_then(|v| v.as_bool()).unwrap_or(false);

        // Detect binary files and give a clear, actionable error so the model
        // stops trying to read images with read_file (dead-loop prevention).
        if !binary {
            // T-P1-19: the read itself is bounded. A 120 MB single-line file used
            // to be read whole, decoded whole and returned whole (measured peak
            // RSS 379 MB): the model cannot use it, the provider rejects it, and
            // the spike is what stalls the UI. Structured documents keep a larger
            // ceiling because extraction needs the whole container.
            let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
            let name_for_kind = canonical
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            let ext = name_for_kind.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            let structured = matches!(ext.as_str(), "pdf" | "docx" | "xlsx" | "pptx" | "rtf");
            let cap = if structured { MAX_DOC_BYTES } else { MAX_TEXT_BYTES };
            let (bytes, over_cap) = read_capped(&canonical, cap)
                .map_err(|e| anyhow::anyhow!("read_file: {e}"))?;
            let partial_note = if over_cap {
                format!(
                    "\nbytes_limited: true (the file is {} bytes; only the first {} bytes were read. The rest is NOT in this result — use start_line/end_line for a section, or a shell tool for the tail.)",
                    size, cap
                )
            } else {
                String::new()
            };
            // v1.0.59: structured documents (PDF / DOCX / XLSX / PPTX / RTF) are
            // binary on disk but carry extractable text; serve that text directly
            // so the model can read them without any extra tooling. Plain-text
            // kinds fall through to the normal line-range/outline path below.
            if let Some(doc) = crate::document::extract_structured_bytes(&name_for_kind, &bytes) {
                return Ok(format!(
                    "path: {}\ntype: {} (extracted text)\ntruncated: {}\n---\n{}\n---{}",
                    canonical.display(),
                    doc.kind,
                    doc.truncated,
                    doc.text,
                    partial_note
                ));
            }
            // v4.5.0: a raster image is a first-class read: return its metadata.
            // The agent's image bridge attaches the bytes to the next request
            // when vision is enabled and rewrites this result with the real
            // attachment outcome (attached vs NOT attached + reason). The text
            // never claims the model can see pixels by itself.
            if let Some(raster_mime) = crate::agent::raster_mime_for_bytes(&bytes) {
                let dims = crate::agent::image_dimensions_for(&canonical, &bytes);
                let mut out = format!(
                    "path: {}\nmedia_kind: image\nmedia_path: {}\nmedia_mime: {}\nsize_bytes: {}\n",
                    canonical.display(),
                    canonical.display(),
                    raster_mime,
                    bytes.len()
                );
                if let Some((w, h)) = dims {
                    out.push_str(&format!("image_width: {w}\nimage_height: {h}\n"));
                }
                out.push_str(
                    "note: raster image content is not text; the tool message states whether the image was attached to your request. Do not expect visual details in this text.\n",
                );
                return Ok(out);
            }
            if is_binary(&bytes) {
                let ext = ext.to_ascii_lowercase();
                let media_ext = matches!(
                    ext.as_str(),
                    "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" | "opus"
                        | "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v"
                );
                if media_ext {
                    let hint = if crate::tool_guidance::visible_now("read_media") {
                        "Use `read_media` (listed in your tools; its result reports whether the media was attached), or `run_shell` (file, ffprobe/ffmpeg) for metadata; tell the user when you cannot view it."
                    } else {
                        "Use `run_shell` (file, ffprobe/ffmpeg) for metadata (no media reader is visible on this run's tool surface), and tell the user when you cannot view it."
                    };
                    return Err(anyhow::anyhow!(
                        "read_file cannot read audio/video as text: {name_for_kind} is a media file. {hint}"
                    ));
                }
                return Err(anyhow::anyhow!(
                    "read_file cannot decode binary file {name_for_kind} as text. Use `run_shell` (file, head -c 4096, xxd, unzip -l, tar -tf) to inspect it, or pass binary=true to get base64."
                ));
            }
            // P20 task 1: mark read so edit_file can enforce read-before-edit.
            // P25 task 2: remember the raw bytes as the CAS baseline.
            //
            // T-P1-19: only a COMPLETE read may become the baseline. A capped
            // read records the read (so the gate is satisfied) but no bytes — a
            // partial baseline would make every later edit look "stale".
            if over_cap {
                super::file_session::mark_read_without_baseline(&canonical);
            } else {
                super::file_session::mark_read(&canonical, &bytes);
            }
            let content = crate::util::decode_text(&bytes);

            let start = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let end = args.get("end_line").and_then(|v| v.as_u64()).map(|e| e as usize);

            let lines: Vec<&str> = content.lines().collect();
            let total_lines = lines.len();
            let start_idx = start.saturating_sub(1);
            let end_idx = end.unwrap_or(lines.len()).min(lines.len());

            // v3.0.6 tool audit (T-P1-9): `keyword` / `pattern` / `context_lines`
            // are the filter `smart_read` always had, and read_file is the entry
            // point that replaced it. Without them the alias re-route DROPPED the
            // filter and answered with the whole file — the 400-line reply to a
            // one-line question, with nothing saying the filter was ignored.
            let keyword = args.get("keyword").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
            let pattern = args.get("pattern").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
            if !keyword.is_empty() || !pattern.is_empty() {
                let re = if pattern.is_empty() {
                    None
                } else {
                    match regex::Regex::new(pattern) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            return Err(anyhow::anyhow!("read_file: invalid 'pattern' regex: {e}"))
                        }
                    }
                };
                let context = args.get("context_lines").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
                let needle = keyword.to_lowercase();
                let hits = |line: &str| -> bool {
                    if let Some(re) = &re {
                        re.is_match(line)
                    } else {
                        line.to_lowercase().contains(&needle)
                    }
                };
                let mut keep = vec![false; total_lines];
                for (i, line) in lines.iter().enumerate() {
                    if hits(line) {
                        let lo = i.saturating_sub(context);
                        let hi = (i + context + 1).min(total_lines);
                        for slot in keep.iter_mut().take(hi).skip(lo) {
                            *slot = true;
                        }
                    }
                }
                let shown: Vec<String> = keep
                    .iter()
                    .enumerate()
                    .filter(|(_, k)| **k)
                    .map(|(i, _)| format!("{:4}: {}", i + 1, lines[i]))
                    .collect();
                let what = if !pattern.is_empty() {
                    format!("pattern {pattern:?}")
                } else {
                    format!("keyword {keyword:?}")
                };
                // P1-32: a filtered read of a >8MiB file only searched the
                // prefix (read_capped). Claiming truncated:false made "no match
                // in the first 8MiB" look like "no match in the file".
                return Ok(format!(
                    "path: {}\ntotal_lines: {}\nreturned_lines: {}\ntruncated: {}\nfilter: {what} (+/-{context} context)\n---\n{}\n---{}",
                    canonical.display(),
                    total_lines,
                    shown.len(),
                    over_cap,
                    if shown.is_empty() { "(no line matches the filter)".to_string() } else { shown.join("\n") },
                    partial_note
                ));
            }

            // T4: large-file symbol outline — when no range is specified and the
            // file exceeds 800 lines, return a compact outline (function/class/struct
            // definitions with line numbers) instead of raw content to avoid
            // context explosion.
            const OUTLINE_THRESHOLD: usize = 800;
            if end.is_none() && start == 1 && total_lines > OUTLINE_THRESHOLD {
                let outline_kws = [
                    "fn ", "def ", "function ", "class ", "struct ", "trait ",
                    "enum ", "interface ", "impl ", "type ", "const ", "pub ",
                    "export ", "module ",
                ];
                let mut outline: Vec<String> = Vec::new();
                for (i, line) in lines.iter().enumerate() {
                    let lower = line.to_lowercase();
                    if outline_kws.iter().any(|k| lower.contains(k)) {
                        let snippet = if line.len() > 120 {
                            let capped: String = line.chars().take(120).collect();
                            format!("{}...", capped)
                        } else {
                            line.to_string()
                        };
                        outline.push(format!("L{}: {}", i + 1, snippet.trim()));
                    }
                    if outline.len() >= 200 {
                        break;
                    }
                }
                return Ok(format!(
                    "path: {}\ntotal_lines: {}\n[outline_mode: file is large (>{OUTLINE_THRESHOLD} lines); showing definition signatures only. Use start_line/end_line to read specific sections.]\n---\n{}\n---{}",
                    canonical.display(),
                    total_lines,
                    outline.join("\n"),
                    partial_note
                ));
            }

            let selected = if start_idx >= end_idx {
                Vec::new()
            } else {
                lines[start_idx..end_idx].to_vec()
            };

            let selected_text = selected.join("\n");
            // T-P2-32: `truncated` describes the RESULT, not the request. It used
            // to be `end < total_lines`, which answered false for
            // `start_line=500` on a 10-line file (0 lines returned, no flag) and
            // could disagree with `returned_lines` for any line window.
            // P1-32: >8MiB file — the unread tail means the result is partial
            // even when the requested window sits inside the prefix.
            let truncated = start_idx > 0 || end_idx < total_lines || over_cap;
            // P1-45: a 0-byte file is EMPTY, not "past the end of the file";
            // and a range beyond the 8MiB prefix says the prefix ended, not the
            // file.
            let range_note = if start_idx >= total_lines {
                if total_lines == 0 && start <= 1 {
                    String::new()
                } else if total_lines == 0 {
                    format!(
                        "\n[range: start_line {start} is past the end of an EMPTY file (0 lines).]"
                    )
                } else if over_cap {
                    format!(
                        "\n[range: start_line {start} is past the end of the first {cap} bytes read ({total_lines} lines); the file is {size} bytes and its tail was NOT read — this is not the end of the file.]"
                    )
                } else {
                    format!(
                        "\n[range: start_line {start} is past the end of the file ({total_lines} lines) — the result is EMPTY, not an empty file.]"
                    )
                }
            } else {
                String::new()
            };

            return Ok(format!(
                "path: {}\ntotal_lines: {}\nreturned_lines: {}\ntruncated: {}\n---\n{}\n---{}",
                canonical.display(),
                total_lines,
                selected.len(),
                truncated,
                format!("{selected_text}{range_note}"),
                partial_note
            ));
        }

        if binary {
            // v1.0.80: a binary read used to pull the WHOLE file and hand the
            // caller its full expansion, with no cap. A 100 MB file became
            // ~133 MB of text, which is both a memory spike here and a request
            // the provider rejects outright. The model cannot use more than a
            // header's worth anyway, so refuse rather than produce a payload
            // nothing downstream can accept.
            const MAX_BINARY_BYTES: u64 = 2 * 1024 * 1024;
            let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
            if size > MAX_BINARY_BYTES {
                return Ok(format!(
                    "path: {}\nsize_bytes: {}\nskipped: binary payload above {} bytes ({} MiB) — \\
                     not inlined. Use a shell tool to inspect it (e.g. `head -c 4096`, `xxd`, `file`).",
                    canonical.display(),
                    size,
                    MAX_BINARY_BYTES,
                    size / (1024 * 1024)
                ));
            }
            let bytes = std::fs::read(&canonical)?;
            let b64 = base64_encode(&bytes);
            return Ok(format!("path: {}\nsize_bytes: {}\nbase64:\n{}", canonical.display(), bytes.len(), b64));
        }

        Ok(String::new())
    }
}

/// Heuristic: does the byte buffer look binary (contains NUL or many non-text
/// bytes in the first 512 bytes)?
fn is_binary(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(512)];
    if probe.is_empty() {
        return false;
    }
    // P17 task 2: HTML is text — never misjudge it as binary.
    let head = probe.to_ascii_lowercase();
    if head.starts_with(b"<!doctype") || head.starts_with(b"<html") {
        return false;
    }
    // P2-56: UTF-16 text carries a BOM and NUL bytes in its ASCII range; it is
    // TEXT (decode_text decodes it) and must not be refused as binary.
    if probe.starts_with(&[0xFF, 0xFE]) || probe.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    let nul = probe.contains(&0);
    if nul {
        return true;
    }
    // Check a PNG/JPEG signature explicitly (common screenshot/vision files).
    let sig = probe;
    if sig.starts_with(&[0x89, b'P', b'N', b'G']) || sig.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return true;
    }
    // P2-56: compressed/archive payloads without an early NUL (bzip2, zstd,
    // 7z, ELF, ...) used to slip through as text and come back as mojibake.
    const BINARY_MAGIC: &[&[u8]] = &[
        &[0x1F, 0x8B],                         // gzip
        b"PK\x03\x04",                         // zip
        b"PK\x05\x06",                         // empty zip
        b"BZh",                                // bzip2
        &[0xFD, b'7', b'z', b'X', b'Z', 0x00], // xz
        &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C], // 7z
        &[0x28, 0xB5, 0x2F, 0xFD],             // zstd
        &[0x7F, b'E', b'L', b'F'],             // ELF
    ];
    if BINARY_MAGIC.iter().any(|m| probe.starts_with(m)) {
        return true;
    }
    // P2-56: non-text ratio. ASCII control bytes other than the common
    // whitespace ones carry no meaning in source/text files; a buffer where
    // more than one byte in ten is such a control is binary even without NUL.
    let control = probe
        .iter()
        .filter(|&&b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)) || b == 0x7F)
        .count();
    if control * 10 > probe.len() {
        return true;
    }
    false
}

/// System-critical areas and credential files.
///
/// v1.0.70 (audit B-06 / O-05): the rules now live in [`crate::path_policy`] so
/// `read_file`, `smart_apply`, `edit_file` and `write_file` cannot disagree. The
/// previous local copy is preserved exactly in behaviour (same segments, same
/// `/var/folders` exemption, same case-insensitive comparison) plus symlink
/// resolution, which it did not do.
fn policy_refusal(canonical: &Path) -> Option<crate::path_policy::PathRefusal> {
    crate::path_policy::refusal(canonical)
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    // Minimal base64 to avoid pulling a crate just for this
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CHARS[(n >> 18) as usize & 63] as char);
        out.push(CHARS[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 { out.push(CHARS[(n >> 6) as usize & 63] as char); } else { out.push('='); }
        if chunk.len() > 2 { out.push(CHARS[n as usize & 63] as char); } else { out.push('='); }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn spec_requires_path() {
        let t = ReadFileTool;
        let spec = t.spec();
        assert!(spec.parameters["required"].as_array().unwrap().contains(&serde_json::json!("path")));
    }

    #[test]
    fn rejects_outside_paths() {
        let t = ReadFileTool;
        // A path in a system-critical area should error
        let r = t.run(serde_json::json!({"path": "C:\\Windows\\System32\\config\\SAM"}));
        assert!(r.is_err() || r.as_ref().unwrap().contains("permission denied"));
    }

    #[test]
    fn reads_anywhere_on_disk() {
        // read_file is now unrestricted outside system areas — a file in the
        // temp dir (outside cwd) must be readable.
        let dir = std::env::temp_dir().join(format!("close_read_any_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("notes.txt");
        std::fs::write(&f, "hello from anywhere").unwrap();

        let t = ReadFileTool;
        let r = t.run(serde_json::json!({"path": f.to_string_lossy()})).unwrap();
        assert!(r.contains("hello from anywhere"), "must read: {r}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_env_secrets_anywhere() {
        // .env protection must work even outside cwd (e.g. a sibling project).
        let dir = std::env::temp_dir().join(format!("close_read_env_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".env");
        std::fs::write(&f, "SECRET=1").unwrap();

        let t = ReadFileTool;
        let err = t
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .expect_err("a secret-file refusal is a failed call (P1-36), not a success");
        assert!(
            err.to_string().contains("Refusing to read secret file"),
            "must refuse .env: {err}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_program_files() {
        let t = ReadFileTool;
        let r = t.run(serde_json::json!({"path": "C:\\Program Files\\SomeApp\\config.ini"}));
        assert!(r.is_err(), "Program Files should be sensitive: {:?}", r);
    }

    #[test]
    fn reads_current_file() {
        let dir = std::env::current_dir().unwrap().join(format!("close_read_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("test.txt");
        let mut fp = std::fs::File::create(&f).unwrap();
        writeln!(fp, "line1").unwrap();
        writeln!(fp, "line2").unwrap();
        writeln!(fp, "line3").unwrap();
        drop(fp);

        let t = ReadFileTool;
        let r = t.run(serde_json::json!({"path": f.to_string_lossy()})).unwrap();
        assert!(r.contains("total_lines: 3"));
        assert!(r.contains("line2"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// T-P1-9: the filter `smart_read` always had, so the alias re-route can
    /// honour `keyword` / `pattern` / `context_lines` instead of dropping them
    /// and answering with the whole file.
    #[test]
    fn keyword_and_pattern_filter_the_lines_with_context() {
        let dir = std::env::temp_dir().join(format!("close_read_filter_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "alpha\nneedle one\nbeta\nneedle two\nomega\n").unwrap();
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy(), "keyword": "needle", "context_lines": 0}))
            .unwrap();
        assert!(out.contains("needle one"), "{out}");
        assert!(out.contains("needle two"), "{out}");
        assert!(!out.contains("alpha"), "the filter must exclude non-matching lines: {out}");
        assert!(out.contains("filter: keyword"), "the filter must be stated: {out}");
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy(), "pattern": "needle t\\w+", "context_lines": 0}))
            .unwrap();
        assert!(out.contains("needle two"), "{out}");
        assert!(!out.contains("needle one"), "{out}");
        // An invalid regex is an error, not a silent fall-back to the whole file.
        let err = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy(), "pattern": "("}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid 'pattern' regex"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P2-32: `truncated` must describe the result. It was `end < total_lines`,
    /// which said false for a start_line past EOF and disagreed with
    /// returned_lines for any line window.
    #[test]
    fn the_truncated_flag_and_range_notes_describe_the_result() {
        let dir = std::env::temp_dir().join(format!("close_read_range_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("ten.txt");
        std::fs::write(&f, "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
        // A window in the middle: the result is a slice, so it IS truncated.
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy(), "start_line": 3, "end_line": 5}))
            .unwrap();
        assert!(out.contains("returned_lines: 3"), "{out}");
        assert!(out.contains("truncated: true"), "a slice is not the whole file: {out}");
        // The whole file: not truncated.
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .unwrap();
        assert!(out.contains("truncated: false"), "{out}");
        // A start past EOF: empty result, said out loud.
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy(), "start_line": 500}))
            .unwrap();
        assert!(out.contains("returned_lines: 0"), "{out}");
        assert!(out.contains("is past the end of the file"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P1-19: a 120 MB single-line file used to be read, decoded and returned
    /// whole (peak RSS 379 MB). The read is bounded now and the reply says so.
    #[test]
    fn a_text_file_over_the_cap_is_cut_and_says_so() {
        let dir = std::env::temp_dir().join(format!("close_read_cap_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("big.txt");
        // ONE line: the shape that made the old path return everything at once.
        let body = "x".repeat(MAX_TEXT_BYTES as usize + 64);
        std::fs::write(&f, &body).unwrap();
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .unwrap();
        assert!(out.contains("bytes_limited: true"), "the cut must be declared: {} chars", out.len());
        assert!(
            out.len() <= MAX_TEXT_BYTES as usize + 4096,
            "the whole file must not be returned, got {} bytes",
            out.len()
        );
        // A normal file must NOT carry the notice.
        let small = dir.join("small.txt");
        std::fs::write(&small, "one line\n").unwrap();
        let out = ReadFileTool
            .run(serde_json::json!({"path": small.to_string_lossy()}))
            .unwrap();
        assert!(!out.contains("bytes_limited"), "a small read is complete: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cap is a byte budget, not a line budget: `read_capped` returns the
    /// prefix and says whether there was more.
    #[test]
    fn read_capped_reports_the_overflow() {
        let dir = std::env::temp_dir().join(format!("close_read_capped_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.bin");
        std::fs::write(&f, vec![b'a'; 4096]).unwrap();
        let (bytes, over) = read_capped(&f, 1024).unwrap();
        assert_eq!(bytes.len(), 1024);
        assert!(over);
        let (bytes, over) = read_capped(&f, 8192).unwrap();
        assert_eq!(bytes.len(), 4096);
        assert!(!over);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_basic() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn image_file_returns_metadata_instead_of_the_old_binary_error() {
        // v4.5.0: a raster image is handled by the image bridge, not refused
        // with the old misleading "binary file not supported" message.
        let dir = std::env::current_dir().unwrap().join(format!("close_bin_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("img.png");
        // Minimal valid-ish PNG signature bytes.
        let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
        std::fs::write(&f, png).unwrap();

        let t = ReadFileTool;
        let r = t.run(serde_json::json!({"path": f.to_string_lossy()}));
        let out = r.expect("an image read must return metadata, not an error");
        assert!(out.contains("media_kind: image"), "{out}");
        assert!(out.contains("media_mime: image/png"), "{out}");
        assert!(out.contains("size_bytes:"), "{out}");
        assert!(!out.contains("you can SEE"), "must not claim the model can see it: {out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_binary_file_error_points_to_run_shell() {
        let dir = std::env::temp_dir().join(format!("close_bin_guidance_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("archive.bin");
        std::fs::write(&f, [0x50, 0x4b, 0x03, 0x04, 0x00, 0x00, 0x14, 0x00]).unwrap();
        let err = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .expect_err("binary archive is not text")
            .to_string();
        assert!(err.contains("run_shell"), "must name the visible alternative: {err}");
        assert!(!err.contains("screenshot") && !err.contains("show_image"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_pdf_as_extracted_text() {
        // v1.0.59: a binary PDF must return extracted text, not the binary error.
        let dir = std::env::current_dir().unwrap().join(format!("close_pdf_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("doc.pdf");
        std::fs::write(&f, b"%PDF-1.4\nstream\nBT (Hello from PDF) Tj ET\nendstream\n%%EOF").unwrap();
        let t = ReadFileTool;
        let r = t.run(serde_json::json!({"path": f.to_string_lossy()})).unwrap();
        assert!(r.contains("extracted text"), "{r}");
        assert!(r.contains("Hello from PDF"), "{r}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn is_binary_detects_png_signature() {
        assert!(is_binary(&[0x89, b'P', b'N', b'G', 0x0D]));
        assert!(is_binary(&[0x00, 0x01, 0x02]));
        assert!(!is_binary(b"hello world"));
    }

    #[test]
    fn reads_embedded_manual() {
        let t = ReadFileTool;
        let out = t.run(serde_json::json!({"path": "/manual"})).unwrap();
        assert!(out.contains("The Manual"), "manual must be served: {out}");
    }

    #[test]
    fn binary_payload_is_refused_above_the_cap() {
        // v1.0.80: the binary branch used to inline the whole file. 3 MiB is
        // over the 2 MiB cap, so the tool must decline and stay short instead
        // of producing ~4 MB of text that no provider will accept.
        let dir = std::env::temp_dir().join("close_read_file_bin_test");
        std::fs::create_dir_all(&dir).ok();
        let f = dir.join("big.bin");
        let bytes = vec![0u8; 3 * 1024 * 1024];
        std::fs::write(&f, &bytes).expect("write");

        let out = ReadFileTool
            .run(serde_json::json!({ "path": f.to_string_lossy(), "binary": true }))
            .expect("tool runs");
        assert!(out.contains("skipped: binary payload above"), "{out}");
        assert!(out.len() < 600, "must stay short, got {} chars", out.len());
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn small_binary_payload_is_still_inlined() {
        let dir = std::env::temp_dir().join("close_read_file_bin_test");
        std::fs::create_dir_all(&dir).ok();
        let f = dir.join("small.bin");
        std::fs::write(&f, b"\x00\x01\x02\x03").expect("write");
        let out = ReadFileTool
            .run(serde_json::json!({ "path": f.to_string_lossy(), "binary": true }))
            .expect("tool runs");
        assert!(out.contains("AAECAw"), "expected the encoded bytes: {out}");
        let _ = std::fs::remove_file(&f);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-56: UTF-16 text (BOM + NUL interleaving) used to be refused as binary.
    #[test]
    fn p2_56_utf16_text_with_bom_is_readable() {
        let dir = std::env::temp_dir().join(format!("close_p2c_utf16_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("note.txt");
        let mut bytes = vec![0xFFu8, 0xFE];
        for unit in "hello\nworld\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&f, &bytes).unwrap();
        let out = ReadFileTool
            .run(serde_json::json!({"path": f.to_string_lossy()}))
            .expect("UTF-16 text must be readable as text");
        assert!(out.contains("hello"), "{out}");
        assert!(out.contains("world"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2-56: a compressed payload with no NUL in its first bytes, or a buffer
    /// dominated by control bytes, used to be decoded as text.
    #[test]
    fn p2_56_nul_free_binary_payloads_are_refused() {
        assert!(is_binary(b"BZh91AY&SY"));
        assert!(is_binary(&[0x01u8; 64]));
        assert!(!is_binary("plain utf-8 文本 with 中文".as_bytes()));
    }
}
