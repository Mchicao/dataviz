#[cfg(target_os = "linux")]
mod checks;

fn main() {
    #[cfg(target_os = "linux")]
    checks::run();
}
