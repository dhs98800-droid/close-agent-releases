#!/usr/bin/env python3
"""Self-tests for scripts/english-only-check.py.

The gate is the ratchet that keeps the repository English-only, so it needs
its own tests: it must catch a Chinese character, a bilingual document, a
locale overlay that came back, and a broken dictionary - and it must stay
silent on a clean tree.
"""
import importlib.util
import json
import pathlib
import shutil
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "english-only-check.py"
spec = importlib.util.spec_from_file_location("english_only_check", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

ALLOWLIST = """# allowlist header
some/third-party.min.js\tthird-party minified library
"""

# A Chinese character, built at runtime so this file stays ASCII.
HAN = chr(0x4F60)
# A full-width form.
FULLWIDTH = chr(0xFF0C)

EN_DICT = {
    "schema": 1,
    "locale": "en",
    "name": "English",
    "fallback": "en",
    "strings": {"app.title": "Close Agent"},
}


def write(root, rel, text):
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


class EnglishOnlyCheckTests(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp(prefix="english-only-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        write(self.root, "build/english-only-allowlist.txt", ALLOWLIST)
        write(self.root, "close-gui/i18n.manifest.json", json.dumps({
            "version": 2,
            "schema": 1,
            "fallback": "en",
            "built_in_locales": ["en"],
            "locales": [{"code": "en", "file": "lang/en.json"}],
        }))
        write(self.root, "close-gui/web/lang/en.json", json.dumps(EN_DICT))
        write(self.root, "close-cli/src/i18n/en.json", json.dumps(EN_DICT))
        write(self.root, "close-gui/web/index.html", "<html></html>")
        write(self.root, "docs/guide.md", "# Guide\n\nPlain English prose.\n")
        write(self.root, "src/lib.rs", "pub fn answer() -> u32 { 42 }\n")
        # The allowlisted third-party file really holds the text the waiver
        # covers, so the ratchet does not report the waiver as stale.
        write(self.root, "some/third-party.min.js", "var x = '%s';\n" % HAN)

    def audit(self):
        return mod.audit(self.root)

    def test_a_clean_tree_has_no_problems(self):
        problems, summary = self.audit()
        self.assertEqual(problems, [])
        self.assertEqual(summary["problems"], 0)

    def test_a_chinese_character_is_caught(self):
        write(self.root, "docs/guide.md", "# Guide\n\nHello %s\n" % HAN)
        problems, _ = self.audit()
        self.assertTrue(problems, "a Chinese character must be reported")
        self.assertTrue(any("docs/guide.md" in p for p in problems))

    def test_a_full_width_form_is_caught(self):
        write(self.root, "src/lib.rs", "const S: &str = \"a%sb\";\n" % FULLWIDTH)
        problems, _ = self.audit()
        self.assertTrue(any("src/lib.rs" in p for p in problems))

    def test_the_allowlisted_path_is_not_reported(self):
        write(self.root, "some/third-party.min.js", "var x = '%s';\n" % HAN)
        problems, _ = self.audit()
        self.assertEqual(problems, [], "an allowlisted path must be skipped")

    def test_a_stale_allowlist_entry_fails(self):
        write(self.root, "build/english-only-allowlist.txt", ALLOWLIST + "gone/file.js\tno longer needed\n")
        problems, _ = self.audit()
        self.assertTrue(any("stale allowlist entry" in p for p in problems))

    def test_an_allowlist_entry_without_a_reason_fails(self):
        write(self.root, "build/english-only-allowlist.txt", ALLOWLIST + "no-reason/file.js\n")
        problems, _ = self.audit()
        self.assertTrue(any("without a reason" in p for p in problems))

    def test_a_bilingual_document_is_caught(self):
        write(self.root, "docs/guide.zh.md", "# %s\n" % HAN)
        problems, _ = self.audit()
        self.assertTrue(any("bilingual document leftover" in p for p in problems))

    def test_a_consistency_record_is_caught(self):
        write(self.root, "docs/guide.i18n.yaml", "en: 0123456789abcdef\n")
        problems, _ = self.audit()
        self.assertTrue(any("bilingual document leftover" in p for p in problems))

    def test_a_locale_overlay_is_caught(self):
        write(self.root, "close-gui/web/i18n-de.js", "var UI_STRINGS = {};\n")
        problems, _ = self.audit()
        self.assertTrue(any("locale overlay" in p for p in problems))

    def test_a_second_built_in_locale_is_caught(self):
        write(self.root, "close-gui/i18n.manifest.json", json.dumps({
            "version": 2,
            "schema": 1,
            "fallback": "en",
            "built_in_locales": ["en", "de"],
            "locales": [
                {"code": "en", "file": "lang/en.json"},
                {"code": "de", "file": "lang/de.json"},
            ],
        }))
        problems, _ = self.audit()
        self.assertTrue(any("built-in language is English only" in p for p in problems))

    def test_a_broken_english_dictionary_is_caught(self):
        write(self.root, "close-gui/web/lang/en.json", json.dumps({
            "schema": 2,
            "locale": "en",
            "fallback": "en",
            "strings": {"app.title": "Close Agent"},
        }))
        problems, _ = self.audit()
        self.assertTrue(any("schema must be 1" in p for p in problems))

    def test_a_missing_english_dictionary_is_caught(self):
        (self.root / "close-cli/src/i18n/en.json").unlink()
        problems, _ = self.audit()
        self.assertTrue(any("built-in English dictionary is missing" in p for p in problems))

    def test_a_non_ascii_english_dictionary_is_caught(self):
        write(self.root, "close-cli/src/i18n/en.json", json.dumps({
            "schema": 1,
            "locale": "en",
            "fallback": "en",
            "strings": {"app.title": HAN},
        }, ensure_ascii=False))
        problems, _ = self.audit()
        self.assertTrue(any("plain ASCII" in p for p in problems))


    # --- escaped code points (v5.3.1 P1-2) ---------------------------------

    def test_an_escaped_rust_code_point_is_caught(self):
        esc = chr(92) + "u{4f60}"
        write(self.root, "src/lib.rs", 'const S: &str = "%s";\n' % esc)
        problems, _ = self.audit()
        self.assertTrue(
            any("src/lib.rs" in p and "escaped non-English" in p for p in problems),
            problems,
        )

    def test_an_escaped_json_code_point_is_caught(self):
        esc = chr(92) + "u4f60"
        write(self.root, "docs/note.json", '{"text": "%s"}\n' % esc)
        problems, _ = self.audit()
        self.assertTrue(any("docs/note.json" in p for p in problems), problems)

    def test_an_escaped_full_width_code_point_is_caught(self):
        esc = chr(92) + "u{ff0c}"
        write(self.root, "src/lib.rs", 'const S: &str = "%s";\n' % esc)
        problems, _ = self.audit()
        self.assertTrue(any("src/lib.rs" in p for p in problems), problems)

    def test_an_escaped_latin_code_point_is_not_reported(self):
        esc = chr(92) + "u00e9"
        write(self.root, "src/lib.rs", 'const S: &str = "caf%s";\n' % esc)
        problems, _ = self.audit()
        self.assertEqual(problems, [])

    def test_an_allowlisted_escaped_file_is_not_reported(self):
        esc = chr(92) + "u4f60"
        write(self.root, "some/third-party.min.js", 'var x = "%s";\n' % esc)
        problems, _ = self.audit()
        self.assertEqual(problems, [], "an allowlisted path must also skip escaped code points")

    def test_a_waiver_for_an_escaped_file_goes_stale_when_removed(self):
        esc = chr(92) + "u4f60"
        write(self.root, "src/legacy.js", 'var x = "%s";\n' % esc)
        write(
            self.root,
            "build/english-only-allowlist.txt",
            ALLOWLIST + "src/legacy.js\tlegacy local data only\n",
        )
        problems, _ = self.audit()
        self.assertEqual(problems, [], problems)
        write(self.root, "src/legacy.js", "var x = 1;\n")
        problems, _ = self.audit()
        self.assertTrue(any("stale allowlist entry" in p for p in problems), problems)


if __name__ == "__main__":
    unittest.main()