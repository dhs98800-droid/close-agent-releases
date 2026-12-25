fn wire_chars(specs: &[close_core::tool::ToolSpec]) -> usize {
    let arr: Vec<serde_json::Value> = specs
        .iter()
        .map(|s| {
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": s.name,
                    "description": close_core::tool_docs::wire_summary(&s.name, &s.description),
                    "parameters": close_core::tool_docs::compact_schema(&s.parameters),
                }
            })
        })
        .collect();
    serde_json::to_string(&arr).map(|v| v.chars().count()).unwrap_or(0)
}

fn main() {
    let reg = close_core::tool::ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    let all = reg.specs();
    let core: Vec<_> = all
        .iter()
        .filter(|s| close_core::agent::CORE_WIRE_TOOLS.contains(&s.name.as_str()))
        .cloned()
        .collect();
    let full = wire_chars(&all);
    let search = wire_chars(&core);
    println!("tools total: {}", all.len());
    println!("core on wire: {}", core.len());
    println!("wire FULL  : {full} chars");
    println!("wire SEARCH: {search} chars");
    println!("saved per step: {} chars (~{} tokens)", full - search, (full - search) / 4);
    println!("per 10-step task: ~{} tokens", (full - search) / 4 * 10);
}
