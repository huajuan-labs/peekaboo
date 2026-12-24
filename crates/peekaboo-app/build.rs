// GPUI's `Action` derive uses `inventory::submit!`, whose expansion references
// `target_os = "qnx"`. Declare `qnx` as a known target_os value so `-D warnings`
// does not fail on `unexpected_cfgs` without suppressing the lint globally.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(target_os, values(\"qnx\"))");
}
