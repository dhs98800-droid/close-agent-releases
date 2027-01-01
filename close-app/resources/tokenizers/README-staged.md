# STAGED - empty directory placeholder

This directory is **empty** in the delivered ZIP: the tokenizer vocabulary does
not ship with the source package.
It must exist, otherwise `bundle.resources` in `tauri.conf.json` fails with
`resource path 'resources/tokenizers' doesn't exist`.

For what to put here and how to fill it in, see `build/runtime-manifest.toml`
and `docs/DEPENDENCIES.md`.
