use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/quickshot.ico");
    println!("cargo:rerun-if-changed=assets/quickshot.rc");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Embed the Explorer icon using the resource compiler from the configured toolchain.
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let tool = if msvc { "rc.exe" } else { "windres.exe" };
    let compiler = env::var_os("RUSTC_LINKER")
        .map(|linker| PathBuf::from(linker).with_file_name(tool))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| tool.into());
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(if msvc {
        "quickshot.res"
    } else {
        "quickshot.o"
    });
    let mut cmd = Command::new(compiler);
    if msvc {
        cmd.args(["/nologo", "/fo"])
            .arg(&output)
            .arg("assets/quickshot.rc");
    } else {
        cmd.args(["-i", "assets/quickshot.rc", "-O", "coff", "-o"])
            .arg(&output);
    }
    match cmd.status() {
        Ok(status) if status.success() => println!("cargo:rustc-link-arg={}", output.display()),
        _ => println!("cargo:warning=Could not embed the Explorer icon using {tool}"),
    }
}
