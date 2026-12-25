#!/usr/bin/env python3
"""Unit tests for the universal runtime path contract (no binaries required)."""

import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "verify_macos_universal",
    Path(__file__).parents[1] / "verify-macos-universal.py",
)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class UniversalPathContractTests(unittest.TestCase):
    def test_core_executables_must_be_fat(self):
        path = "Contents/MacOS/close-app"
        self.assertEqual(MODULE.classify(path, {"arm64", "x86_64"}, "/x/Close Agent.app"), "universal")
        self.assertEqual(MODULE.classify(path, {"arm64"}, "/x/Close Agent.app"), "invalid_core")
        self.assertEqual(MODULE.classify(path, {"x86_64"}, "/x/Close Agent.app"), "invalid_core")

    def test_ollama_entry_points_must_be_fat(self):
        path = "Contents/Resources/ollama/llama-server"
        self.assertEqual(MODULE.classify(path, {"arm64", "x86_64"}, "/x/Close Agent.app"), "universal")
        self.assertEqual(MODULE.classify(path, {"arm64"}, "/x/Close Agent.app"), "invalid_core")

    def test_intel_dylibs_are_valid_in_both_layouts(self):
        nested = "Contents/Resources/ollama/libggml.dylib"
        official = "Contents/Resources/libggml.dylib"
        self.assertEqual(MODULE.classify(nested, {"x86_64"}, "/x/Close Agent.app"), "intel_runtime")
        self.assertEqual(MODULE.classify(official, {"x86_64"}, "/x/Ollama.app"), "intel_runtime")

    def test_metal_is_apple_silicon_only(self):
        nested = "Contents/Resources/ollama/mlx_metal_v4/libmlx.dylib"
        official = "Contents/Resources/mlx_metal_v4/libmlx.dylib"
        self.assertEqual(MODULE.classify(nested, {"arm64"}, "/x/Close Agent.app"), "apple_silicon_runtime")
        self.assertEqual(MODULE.classify(official, {"arm64"}, "/x/Ollama.app"), "apple_silicon_runtime")
        self.assertEqual(MODULE.classify(nested, {"x86_64"}, "/x/Close Agent.app"), "invalid_thin")

    def test_unexpected_thin_files_fail(self):
        python = "Contents/Resources/python/lib/libpython.dylib"
        random = "Contents/Resources/ollama/libunexpected.dylib"
        self.assertEqual(MODULE.classify(python, {"x86_64"}, "/x/Close Agent.app"), "invalid_core")
        self.assertEqual(MODULE.classify(random, {"arm64"}, "/x/Close Agent.app"), "invalid_thin")


if __name__ == "__main__":
    unittest.main()
