use std::path::PathBuf;

/// 自动探测 Windows SDK 中的 x64 rc.exe，解决精简版 VS Build Tools 下 tauri-winres 无法自动定位的问题
fn ensure_rc_exe_env() {
    if std::env::var_os("RC").is_some() {
        return;
    }
    let kits_bin = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = std::fs::read_dir(&kits_bin) else {
        return;
    };

    let mut candidates: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let version_dir = entry.file_name().to_string_lossy().to_string();
            let rc_path = entry.path().join("x64").join("rc.exe");
            if rc_path.is_file() {
                Some((version_dir, rc_path))
            } else {
                None
            }
        })
        .collect();

    // 按 SDK 版本号倒序取最新版
    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    if let Some((_, rc_path)) = candidates.first() {
        std::env::set_var("RC", rc_path);
    }
}

fn main() {
    // 显式监听图标文件变更，防止 Cargo 复用旧版 resource.lib 导致内嵌图标未刷新
    println!("cargo:rerun-if-changed=icons");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    println!("cargo:rerun-if-changed=icons/128x128.png");
    println!("cargo:rerun-if-changed=icons/128x128@2x.png");
    ensure_rc_exe_env();
    tauri_build::build()
}
