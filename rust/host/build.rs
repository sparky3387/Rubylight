include!("../assets/version_info.rs");

// Embeds the Rubylight icon (rust/assets/butterpollo.ico) as icon resource 1
// of every binary in this crate: Explorer, Start, the taskbar and shortcuts
// show it, and the tray loads it from the executable. Each binary also
// carries version information with its own description.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // A tiny DLL with just the DVC ABI. Embed it so installed and portable
    // hosts use exactly the same factory and require no COM registration.
    println!("cargo:rerun-if-changed=src/workstation_dvc.rs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut compiler = std::process::Command::new(std::env::var_os("RUSTC").unwrap());
    if let Some(linker) = std::env::var_os("RUSTC_LINKER") {
        compiler
            .arg("-C")
            .arg(format!("linker={}", linker.to_string_lossy()));
    }
    let status = compiler
        .args([
            "--edition=2024",
            "--crate-type=cdylib",
            "-Cpanic=abort",
            "-Copt-level=s",
            "--target",
        ])
        .arg(std::env::var_os("TARGET").unwrap())
        .arg("src/workstation_dvc.rs")
        .arg("--out-dir")
        .arg(out)
        .status()
        .expect("building the Work virtual channel");
    assert!(status.success(), "Work virtual channel build failed");
    let icon = manifest.join("../assets/butterpollo.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=../assets/version_info.rs");
    println!("cargo:rerun-if-changed=workstation-approval.rc");
    let path = icon.display().to_string().replace('\\', "/");
    let icon = format!("1 ICON \"{path}\"\n");
    // The service is a crate of its own, rust/service.
    for (bin, file, description) in [
        ("butterpollo", "butterpollo.exe", "Rubylight host"),
        // rust/build.ps1 packages it under this name.
        (
            "butterpollo-start",
            "Start Rubylight.exe",
            "Start Rubylight",
        ),
    ] {
        let mut resources = icon.clone();
        if bin == "butterpollo" {
            resources.push_str(include_str!("workstation-approval.rc"));
        }
        let rc = write_resource(bin, Some(file), &resources, description, false);
        embed_resource::compile_for(&rc, [bin], embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}
