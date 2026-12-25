# STAGED — 空目錄佔位

這裡在交付的 ZIP 裡是**空的**：tokenizer 詞表不隨源碼包出貨。
它必須存在，否則 `tauri.conf.json` 的 `bundle.resources` 會報
`resource path 'resources/tokenizers' doesn't exist`。

放什麼、怎麼填，見 `build/runtime-manifest.toml` 與 `docs/DEPENDENCIES.md`。
