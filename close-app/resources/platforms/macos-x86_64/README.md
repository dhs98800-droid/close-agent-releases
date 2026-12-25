# macOS x86_64 runtime resources

Same layout as `platforms/macos-aarch64/`, but built for **Intel Macs**.

This target is declared in `build/targets.toml` so the directory layout is
ready, but it is **not built or tested by the 1.0.72 release**. Do not claim
Intel support until:

1. `platforms/macos-x86_64/python` is filled in (there is no `ollama/` to fill: the
   bundled engine was removed in 1.0.120),
2. a build has been produced on (or cross-compiled and smoke-tested for) that
   architecture,
3. `docs/PLATFORM-PORTS.md` is updated with the verification date.
