#!/usr/bin/env python3
"""Unit tests for scripts/doc-claims.py (no compiler, no network).

The gate exists because two sentences went stale in 3.0.5 and nothing failed:
"only macOS has a real sandbox" (default = []) and "the DMG ships ... Ollama"
(no payload stages it). A gate nobody has seen fail is not a gate, so each test
below BREAKS one claim inside a throwaway copy of the four source-of-truth files
and asserts the script exits non-zero. The real tree is never modified.

Run:  python3 scripts/tests/test_doc_claims.py -v
Exit: 0 when every case behaves, 1 otherwise.
"""
import contextlib
import importlib.util
import io
import re
import shutil
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "doc-claims.py"

spec = importlib.util.spec_from_file_location("doc_claims", SCRIPT)
doc_claims = importlib.util.module_from_spec(spec)
spec.loader.exec_module(doc_claims)

# The smallest tree the gate reads: the three sources of truth plus the two docs
# that must state the sandbox truth.
SOURCES = [
    "Cargo.toml",
    "close-core/Cargo.toml",
    "build/runtime-manifest.toml",
    "close-app/tauri.conf.json",
    "README.md",
    "docs/v3/INSTALL.md",
    # v3.0.6 (DOC-001): the two documents that described the ZIP contents, and
    # that the Ollama contradiction lived in while the gate looked past them.
    "docs/DEPENDENCIES.md",
    "PACKAGING.md",
    # v3.1.x (G05): living user docs and the search implementation the parity
    # row must agree with.
    "docs/USER_MANUAL.md",
    "docs/CAPABILITY-MATRIX.md",
    "close-gui/src/db.rs",
    # v3.2: the sandbox truth is derived from the provider/core source, not from
    # a feature flag.
    "close-core/src/sandbox.rs",
    "close-core/src/sandbox_provider.rs",
]


def run_gate(root):
    """Return (exit_code, report) with the script's own stdout captured."""
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = doc_claims.main(root)
    return code, out.getvalue()


class DocClaimsGate(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="doc-claims-"))
        for rel in SOURCES:
            src = ROOT / rel
            dst = self.tmp / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            if src.is_file():
                shutil.copyfile(src, dst)
            else:
                # 4.1.0 split: a former single file (sandbox.rs) is now a module
                # directory; copy every file of the directory into the fixture.
                shutil.copytree(src.with_suffix(""), dst.with_suffix(""), dirs_exist_ok=True)
        # A real directory that belongs to no manifest entry (tokenizers are
        # fetched per family), so the fixture passes the reverse check.
        marker = self.tmp / "close-app/resources/tokenizers/README-staged.md"
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text("staged at build time\n", encoding="utf-8")
        # v3.0.6 (DOC-001): the per-target payload root is a real directory too,
        # and the packaging doc names it; without it every mention is a false
        # positive and the new check would teach people to ignore it.
        platforms = self.tmp / "close-app/resources/platforms/macos-aarch64/README.md"
        platforms.parent.mkdir(parents=True, exist_ok=True)
        platforms.write_text("put the payload here\n", encoding="utf-8")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def mutate(self, rel, old, new):
        path = self.tmp / rel
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text, "fixture no longer contains the sentence under test")
        path.write_text(text.replace(old, new, 1), encoding="utf-8")

    # -- the honest tree ----------------------------------------------------
    def test_the_committed_tree_passes_the_gate(self):
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 0, report)
        self.assertIn("default build -> kernel", report)

    # -- A: a sandbox claim the default build cannot honour ----------------
    def test_a_sandbox_claim_the_default_build_cannot_honour_turns_it_red(self):
        install = self.tmp / "docs/v3/INSTALL.md"
        install.write_text(
            "# Close Agent\n\n## Known limitations\n\n- Only macOS has a real sandbox; Linux / Windows have a path allowlist only.\n",
            encoding="utf-8",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a false kernel-sandbox claim must fail the gate")
        self.assertIn("kernel sandbox", report)

    def test_a_policy_only_default_claim_after_kernel_source_turns_it_red(self):
        readme = self.tmp / "README.md"
        readme.write_text(
            readme.read_text(encoding="utf-8")
            + "\n\nThe default build is still policy-only on every platform.\n",
            encoding="utf-8",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a stale policy-only claim must fail once the source is kernel-by-default")
        self.assertIn("DEFAULT build", report)

    def test_deleting_a_backend_branch_turns_it_red(self):
        path = self.tmp / "close-core/src/sandbox_provider.rs"
        text = path.read_text(encoding="utf-8")
        self.assertIn('target_os = "macos"', text)
        path.write_text(text.replace('target_os = "macos"', 'target_os = "plan9"'), encoding="utf-8")
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "docs must not claim a backend the source lost")
        self.assertIn("macOS Seat" "belt", report)

    def test_forgetting_a_backend_name_in_readme_turns_it_red(self):
        readme = self.tmp / "README.md"
        text = readme.read_text(encoding="utf-8")
        import re as _re
        text = _re.sub("(?i)seat" + "belt", "profile engine", text)
        readme.write_text(text, encoding="utf-8")
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "README must name every kernel backend")
        self.assertIn("Seat" "belt", report)

    # -- B: a payload nothing stages ---------------------------------------
    def test_an_installer_that_ships_ollama_again_turns_it_red(self):
        self.mutate(
            "README.md",
            "### Self-Evolving Tools",
            "The DMG ships Python, Ollama, the CLI and the tokenizer.\n\n### Self-Evolving Tools",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "an unstageable payload must fail the gate")
        self.assertIn("ollama", report)

    def test_a_bundle_resource_nothing_stages_turns_it_red(self):
        self.mutate(
            "close-app/tauri.conf.json",
            '"resources/python/": "python/",',
            '"resources/ollama/": "ollama/",\n      "resources/python/": "python/",',
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a bundle resource with no payload must fail the gate")
        self.assertIn("bundles resources/ollama/", report)

    # -- D: a payload directory nothing stages ------------------------------
    def test_a_zip_contents_table_that_names_ollama_turns_it_red(self):
        """DOC-001: the exact shape of the contradiction that shipped.

        DEPENDENCIES.md carried the row, build/README.md said the directory must
        not exist, and neither the docs nor the gate compared either with the
        staging manifest. Restoring the row must turn the gate red on its own.
        """
        self.mutate(
            "docs/DEPENDENCIES.md",
            "No system Python",
            "| Ollama | `resources/ollama/ollama.exe` | ollama.com | MIT |\n\nNo system Python".replace('`', chr(96)),
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a resource table naming an unstaged payload must fail")
        self.assertIn("resources/ollama/", report)

    def test_a_retired_claim_next_to_the_row_is_tolerated(self):
        """The gate must allow history, or every correction turns it red."""
        self.mutate(
            "docs/DEPENDENCIES.md",
            "No system Python",
            "| Ollama (removed in 1.0.120) | `resources/ollama/ollama.exe` | ollama.com | MIT |\n\nNo system Python".replace('`', chr(96)),
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 0, report)

    # -- C: a hardcoded version in the install page ------------------------
    def test_a_stale_version_in_the_install_page_turns_it_red(self):
        self.mutate(
            "docs/v3/INSTALL.md",
            "Close-Agent-<ver>-macOS-arm64.dmg",
            "Close-Agent-3.0.0.dmg",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a version that lags the workspace must fail the gate")
        self.assertIn("Close-Agent-3.0.0", report)

    # -- E: living user docs must track the build and the code -------------
    def test_the_retired_project_name_close_pure_turns_it_red(self):
        readme = self.tmp / "README.md"
        readme.write_text(
            readme.read_text(encoding="utf-8") + "\nCloned from close-pure legacy tree.\n",
            encoding="utf-8",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "the retired directory name must fail the gate")
        self.assertIn("close-pure", report)

    def test_a_stale_release_marker_in_a_living_doc_turns_it_red(self):
        manual = self.tmp / "docs/USER_MANUAL.md"
        manual.write_text(
            "**Version**: v1.0.7\n" + manual.read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "an old release header must fail the gate")
        self.assertIn("stale release marker", report)

    def test_a_living_doc_without_the_version_scope_turns_it_red(self):
        manual = self.tmp / "docs/USER_MANUAL.md"
        text = manual.read_text(encoding="utf-8")
        # v4.0.1: derive the <major>.<minor>.x scope from the fixture's own
        # Cargo.toml instead of hardcoding 3.1.x (stale since the 4.0.0 bump).
        cargo = (self.tmp / "Cargo.toml").read_text(encoding="utf-8")
        version = re.search(r'^\s*version\s*=\s*"([^"]+)"', cargo, re.M).group(1)
        major, minor = version.split(".")[:2]
        scope = f"{major}.{minor}.x"
        self.assertIn(scope, text)
        text = re.sub(rf"{major}\.{minor}\.(?:x|\d+)", "the current build", text)
        manual.write_text(text, encoding="utf-8")
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "a doc that never states its version scope must fail")
        self.assertIn("version scope", report)

    def test_parity_row_downgrading_fulltext_search_when_code_has_it_turns_it_red(self):
        self.mutate(
            "docs/CAPABILITY-MATRIX.md",
            "| 6 | Full-text history search | Implemented |",
            "| 6 | Full-text history search | Partial |",
        )
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "the parity row must agree with db.rs::search_all")
        self.assertIn("Full-text history search", report)

    def test_parity_row_claiming_fulltext_search_while_code_is_title_only_turns_it_red(self):
        db = self.tmp / "close-gui/src/db.rs"
        text = db.read_text(encoding="utf-8")
        self.assertIn("pub fn search_all(", text)
        db.write_text(text.replace("pub fn search_all(", "pub fn search_all_legacy("), encoding="utf-8")
        # Keep the parity row Implemented: with search_all removed, the gate sees
        # the title-only search_sessions path and must reject the claim.
        code, report = run_gate(self.tmp)
        self.assertEqual(code, 1, "the parity row must agree with db.rs::search_sessions")
        self.assertIn("Full-text history search", report)


if __name__ == "__main__":
    unittest.main(verbosity=2)
