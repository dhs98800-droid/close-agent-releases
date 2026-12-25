#!/usr/bin/env python3
"""Self-tests for scripts/i18n-docs-check.py: pair contract and --write."""
import importlib.util
import pathlib
import shutil
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "i18n-docs-check.py"
spec = importlib.util.spec_from_file_location("i18n_docs_check", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

EN = """# Title

Intro paragraph.

## Usage

Run it:

```bash
echo hi
```

See [docs](docs/x.md).
"""
ZH = """# 标题

简介段落。

## 用法

运行它：

```bash
echo hi
```

参见 [文档](docs/x.md)。
"""


class I18nDocsTests(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp(prefix="i18n-docs-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        (self.root / "docs" / "i18n").mkdir(parents=True)
        (self.root / "docs" / "i18n" / "scope.txt").write_text("docs/guide.md\n")
        self.en = self.root / "docs" / "guide.md"
        self.zh = self.root / "docs" / "guide.zh.md"
        self.rec = self.root / "docs" / "guide.i18n.yaml"
        self.en.write_text(EN)
        self.zh.write_text(ZH)

    def test_write_then_clean(self):
        problems, summary = mod.audit(self.root, write=True)
        self.assertEqual(problems, [])
        self.assertTrue(self.rec.is_file())
        self.assertIn("en:", self.rec.read_text())
        problems, _ = mod.audit(self.root)
        self.assertEqual(problems, [])

    def test_missing_chinese_counterpart(self):
        self.zh.unlink()
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("missing Chinese counterpart" in p for p in problems), problems)

    def test_missing_record_requires_write(self):
        self.zh.write_text(ZH)
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("missing consistency record" in p for p in problems), problems)

    def test_heading_level_mismatch(self):
        self.zh.write_text(ZH.replace("## 用法", "### 用法"))
        mod.audit(self.root, write=True)
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("heading level sequence" in p for p in problems), problems)

    def test_code_fence_drift(self):
        self.zh.write_text(ZH.replace("echo hi", "echo bye"))
        mod.audit(self.root, write=True)
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("code fence" in p for p in problems), problems)

    def test_link_target_drift(self):
        self.zh.write_text(ZH.replace("docs/x.md", "docs/y.md"))
        mod.audit(self.root, write=True)
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("link #1" in p for p in problems), problems)

    def test_stale_hash_after_one_sided_edit(self):
        mod.audit(self.root, write=True)
        self.en.write_text(EN.replace("Intro paragraph.", "Intro paragraph changed."))
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("en hash" in p for p in problems), problems)
        # --write makes the record current again, and the Chinese edit is needed
        # only if prose must match; the gate's job is to make the act visible.
        mod.audit(self.root, write=True)
        self.assertEqual(mod.audit(self.root)[0], [])

    def test_orphan_chinese_doc_is_refused(self):
        mod.audit(self.root, write=True)
        orphan = self.root / "docs" / "orphan.zh.md"
        orphan.write_text("# 孤儿\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("orphan Chinese doc" in p for p in problems), problems)

    def test_missing_scope_is_unreadable(self):
        (self.root / "docs" / "i18n" / "scope.txt").unlink()
        with self.assertRaises(mod.Unreadable):
            mod.audit(self.root)

    def test_empty_scope_match_is_unreadable(self):
        (self.root / "docs" / "i18n" / "scope.txt").write_text("nothing/*.md\n")
        with self.assertRaises(mod.Unreadable):
            mod.audit(self.root)

    def test_real_repository_is_clean(self):
        problems, summary = mod.audit(ROOT)
        self.assertEqual(problems, [], problems[:5])
        self.assertGreaterEqual(summary["pairs"], 24)


if __name__ == "__main__":
    unittest.main(verbosity=2)
