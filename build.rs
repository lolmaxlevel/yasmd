fn main() {
    println!("cargo:rerun-if-changed=assets/yasmd.rc");
    println!("cargo:rerun-if-changed=assets/yasmd.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() != "windows" {
        return;
    }

    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let (mut compiler, resource) = if std::env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        let mut rc = std::process::Command::new("rc.exe");
        rc.arg("/fo");
        (rc, out.join("yasmd.res"))
    } else {
        let executable = std::env::var_os("WINDRES").unwrap_or_else(|| "windres".into());
        let mut windres = std::process::Command::new(executable);
        windres.args(["-O", "coff", "-o"]);
        (windres, out.join("yasmd.o"))
    };
    let status = compiler
        .arg(&resource)
        .arg("assets/yasmd.rc")
        .status()
        .expect("Windows resource compiler");
    assert!(status.success(), "Failed to embed YASMD icon");
    println!("cargo:rustc-link-arg-bin=yasmd={}", resource.display());
}
