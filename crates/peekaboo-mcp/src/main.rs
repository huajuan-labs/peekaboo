//! M0 crate boundary for the MCP server. The stdio JSON-RPC protocol is M2 work.

fn main() {
    let version_flag = std::env::args()
        .nth(1)
        .is_some_and(|arg| arg == "--version" || arg == "-V");
    if version_flag {
        println!("peekaboo-mcp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    eprintln!(
        "peekaboo-mcp: workspace scaffold only (budget {} MB); MCP stdio server is scheduled for M2",
        peekaboo_core::Budget::default().total_mb
    );
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_core_without_ui_crates() {
        assert_eq!(peekaboo_core::Budget::default().total_mb, 140);
    }
}
