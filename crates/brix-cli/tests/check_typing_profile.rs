//! `brix check --typing-profile cmp1` selects `brix.typing.cmp@1` (Beta 1
//! lane T). The default and `legacy` are byte-identical to alpha.
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn check(source: &str, extra: &[&str]) -> (i32, String) {
    let dir = std::env::temp_dir().join(format!("brix_typing_profile_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("m{}.brix", extra.len()));
    fs::write(&file, source).unwrap();
    let bin = std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")));
    let out = Command::new(bin)
        .arg("check")
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let _ = fs::remove_file(&file);
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn cmp1_closes_the_comparison_leaf_that_legacy_leaves_audited() {
    let src = "let c = 1 < 2\n";
    let (code, legacy) = check(src, &[]);
    assert_eq!(code, 0, "{legacy}");
    assert_eq!(legacy.trim_end(), "  c : Bool @Audited = true");
    let (_, explicit) = check(src, &["--typing-profile", "legacy"]);
    assert_eq!(explicit, legacy, "legacy is the default, byte for byte");
    let (code, cmp1) = check(src, &["--typing-profile", "cmp1"]);
    assert_eq!(code, 0, "{cmp1}");
    assert!(cmp1.contains("c : Bool @Proven = true"), "{cmp1}");
    assert!(cmp1.contains("typing leaf g_cmp: kernel-checked"), "{cmp1}");
    let (_, joined) = check(src, &["--typing-profile=cmp1"]);
    assert_eq!(joined, cmp1);
}

#[test]
fn unknown_typing_profiles_are_a_usage_error() {
    let (code, out) = check("let c = 1\n", &["--typing-profile", "bogus"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("unknown typing profile"), "{out}");
}
