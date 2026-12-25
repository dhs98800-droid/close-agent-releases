# WASM plugins and signing

Plugins are WebAssembly modules loaded with wasmtime, constrained by
capabilities and authenticated with ed25519 signatures.

## ABI and host

- `close-abi/src/lib.rs` defines ABI v1: exported entry points, imported host
  function names, and `ABI_VERSION`. The ABI is a small explicit contract, not
  Cap'n Proto.
- `close-plugins/src/host.rs` builds the wasmtime store and links only the host
  functions allowed by the module's capability set.
- `close-plugins/src/tool.rs` exposes a plugin function as a tool;
  `close-plugins/src/bridges.rs` connects plugin calls to the rest of the
  runtime.
- `close-plugins/src/manager.rs` stores installed plugins under the data
  directory and manages enable/disable/remove.

## Signing

`close-plugins/src/sign.rs` verifies an ed25519 signature over the module
digest before a plugin is loaded or updated. `close plugin keygen` and
`close plugin sign` are the CLI surface. The release update manifest uses the
same key format so users learn one signing model.

## Runtime assembly

`close-runtime/src/runtime.rs` and `bootstrap.rs` combine
`close-microkernel` with the plugin manager. `close-runtime` is the assembly
point; it does not own tool policy or UI concerns.

## Tests

- `close-plugins` unit tests cover manifest parsing, capability checks, signing
  and rejection of tampered modules.
- `examples/hello_plugin` is a workspace member built as the minimal WASM
  plugin and used as a test fixture.
