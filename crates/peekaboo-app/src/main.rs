//! GUI shell crate boundary. CPUI stays in `spikes/m05-cpui` until the M0.5 gate passes on macOS Retina.

fn main() {
    let version_flag = std::env::args()
        .nth(1)
        .is_some_and(|arg| arg == "--version" || arg == "-V");
    if version_flag {
        println!("peekaboo-gui {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    eprintln!(
        "peekaboo-gui: shell lands in M1; default budget is {} MB (unverified target)",
        peekaboo_core::Budget::default().total_mb
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn app_depends_only_on_core_for_now() {
        assert_eq!(peekaboo_core::Budget::default().tile_cache_mb, 48);
    }
}
