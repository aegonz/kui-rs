// The end-to-end probe's `src/main.rs` (copied into a crate the test makes):
// sleeps for the milliseconds its first argument names, prints its other
// arguments and `PROBE_ENV`, and exits with the code `PROBE_EXIT` names.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ms = args.first().and_then(|a| a.parse().ok()).unwrap_or(0);
    std::thread::sleep(std::time::Duration::from_millis(ms));
    let env = std::env::var("PROBE_ENV").unwrap_or_default();
    println!(
        "probe ran {:?} env={env}",
        args.get(1..).unwrap_or_default()
    );
    let code = std::env::var("PROBE_EXIT")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    std::process::exit(code);
}
