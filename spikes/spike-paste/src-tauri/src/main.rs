#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // --target-window 模式仅运行极简 Win32 编辑框窗口，不启动 Tauri
    if std::env::args().any(|arg| arg == "--target-window") {
        spike_paste_lib::run_target_harness();
        return;
    }
    spike_paste_lib::run();
}
