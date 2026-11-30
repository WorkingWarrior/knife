#[cfg(not(target_os = "android"))]
fn main() -> anyhow::Result<()> {
    knife::run_desktop()
}

#[cfg(target_os = "android")]
fn main() {}
