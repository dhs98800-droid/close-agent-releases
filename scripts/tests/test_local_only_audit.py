#!/usr/bin/env python3
"""Self-tests for scripts/local-only-audit.py: bad fixtures must be refused."""
import importlib.util
import pathlib
import shutil
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "local-only-audit.py"
spec = importlib.util.spec_from_file_location("local_only_audit", SCRIPT)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


class LocalOnlyAuditTests(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp(prefix="local-only-"))
        self.addCleanup(shutil.rmtree, self.root, True)
        (self.root / "docs").mkdir(parents=True)
        (self.root / "close-gui" / "web").mkdir(parents=True)
        (self.root / "close-cli" / "src").mkdir(parents=True)
        (self.root / "close-core" / "src").mkdir(parents=True)
        (self.root / "README.md").write_text("Close Agent is local-first and runs against any generic endpoint.\n")
        (self.root / "close-gui" / "web" / "index.html").write_text("<title>Close Agent</title>\n")
        (self.root / "close-gui" / "web" / "i18n-core.js").write_text('var UI_STRINGS = { en: { "welcome.helper": "Local endpoints only" } };\n')
        (self.root / "close-core" / "src" / "vendors.rs").write_text('v("ollama", "Ollama", &["11434"], X, 4096, false, Local),\n')
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = []\n')

    def test_clean_fixture_passes(self):
        problems, summary = mod.audit(self.root)
        self.assertEqual(problems, [])
        self.assertGreaterEqual(summary["scanned"], 4)

    def test_cloud_word_in_docs_is_refused(self):
        (self.root / "README.md").write_text("It runs in the cloud.\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("README.md" in p for p in problems), problems)

    def test_cloud_exclusive_vendor_in_docs_is_refused(self):
        (self.root / "docs" / "security.md").write_text("Supports Azure OpenAI and AWS Bedrock.\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("security.md" in p for p in problems), problems)

    def test_cloud_terms_in_docs_are_refused(self):
        (self.root / "docs" / "security.md").write_text("Supports cloud sync and account sign-in.\n")
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("security.md" in p for p in problems), problems)

    def test_cloud_copy_in_ui_dictionary_is_refused(self):
        (self.root / "close-gui" / "web" / "i18n-core.js").write_text(
            'var UI_STRINGS = { en: { "welcome.helper": "Your own endpoints, cloud or self-hosted" } };\n'
        )
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("i18n-core.js" in p for p in problems), problems)

    def test_cloud_exclusive_vendor_url_in_html_is_refused(self):
        (self.root / "close-gui" / "web" / "index.html").write_text(
            '<option value="https://api.cloudflare.com/client/v4/accounts/x/ai/v1"></option>\n'
        )
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("index.html" in p for p in problems), problems)

    def test_cloud_exclusive_vendor_in_backend_is_refused(self):
        (self.root / "close-core" / "src" / "vendors.rs").write_text(
            'v("azure", "Azure OpenAI", &["openai.azure.com"], X, 1, true, Relay),\n'
        )
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("vendors.rs" in p for p in problems), problems)

    def test_cloud_sdk_dependency_is_refused(self):
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = []\n[workspace.dependencies]\naws-sdk-s3 = "1"\n')
        problems, _ = mod.audit(self.root)
        self.assertTrue(any("Cargo.toml" in p for p in problems), problems)

    def test_empty_tree_is_unreadable(self):
        empty = pathlib.Path(tempfile.mkdtemp(prefix="local-only-empty-"))
        self.addCleanup(shutil.rmtree, empty, True)
        with self.assertRaises(FileNotFoundError):
            mod.audit(empty)

    def test_real_repository_is_clean(self):
        problems, summary = mod.audit(ROOT)
        self.assertEqual(problems, [])
        self.assertGreaterEqual(summary["scanned"], 50)


if __name__ == "__main__":
    unittest.main(verbosity=2)
