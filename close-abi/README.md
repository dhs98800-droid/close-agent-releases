# close-abi -- WASM plugin ABI v1 (owns "the interface contract between plugins and the host")

Versioned export/import contract + semver compatibility check. Changing anything here changes the external ABI; every existing plugin
is affected.

> Parent guide: `../AGENT_ATLAS.md`

- Contract types and version constants only, no execution logic; the host implementation lives in `../close-plugins/`.
- Breaking changes must bump the ABI major version and keep a compatibility path for older versions.
- Example plugin: `../examples/hello_plugin/`
