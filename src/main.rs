#[cfg(not(target_os = "android"))]
fn main() -> anyhow::Result<()> {
    yin_qi_dao::run_desktop()
}

#[cfg(target_os = "android")]
fn main() {}
