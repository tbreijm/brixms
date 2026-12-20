use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(command: &mut Command) -> String {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("cannot run {command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?} failed\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("Lean tool output is UTF-8")
}

fn main() {
    println!("cargo:rerun-if-changed=lean/ChaseRefutation.lean");
    println!("cargo:rerun-if-changed=lean/lean-toolchain");
    println!("cargo:rerun-if-env-changed=BRIX_LEAN");
    if env::var_os("CARGO_FEATURE_LEAN_CHASE_REFUTATION").is_none() {
        return;
    }
    assert_eq!(
        env::var_os("HOST"),
        env::var_os("TARGET"),
        "lean-chase-refutation requires a native build"
    );
    let program = env::var_os("BRIX_LEAN").unwrap_or_else(|| "lean".into());
    let lean = || {
        let mut command = Command::new(&program);
        command.current_dir("lean");
        command
    };
    let version = run(lean().arg("--version"));
    assert!(
        version.starts_with("Lean (version 4.19.0,"),
        "the chase checker requires lean/lean-toolchain, got {version}"
    );
    let prefix = run(lean().arg("--print-prefix"));
    let leanc = Path::new(prefix.trim())
        .join("bin")
        .join(format!("leanc{}", env::consts::EXE_SUFFIX));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    let c = out.join("brix-chase-refutation.c");
    let binary = out.join("brix-chase-refutation.bin");
    run(lean()
        .arg("-DwarningAsError=true")
        .arg("-c")
        .arg(&c)
        .arg("ChaseRefutation.lean"));
    let mut link = Command::new(leanc);
    match env::consts::OS {
        "macos" => {
            link.arg("-Wl,-dead_strip");
        }
        "linux" => {
            link.arg("-Wl,--gc-sections");
        }
        _ => {}
    }
    run(link.arg(&c).arg("-o").arg(binary));
}
