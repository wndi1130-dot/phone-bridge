fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let obj = format!("{out}/daemon-res.o");
        if let Ok(status) = std::process::Command::new("windres")
            .args(["app.rc", "-O", "coff", "-o", &obj])
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg-bins={obj}");
            }
        }
    } else if target_env == "msvc" {
        let res = format!("{out}/daemon-res.res");
        if let Ok(status) = std::process::Command::new("rc.exe")
            .args(["/nologo", "/fo", &res, "app.rc"])
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg-bins={res}");
            }
        }
    }
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
}
