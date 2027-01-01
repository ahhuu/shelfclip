// Release 下隐藏控制台窗口；若带 --auto-bench 参数运行，仍可通过文件输出基准结果
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    spike_window_mem_lib::run();
}
