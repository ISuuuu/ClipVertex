//! CopyBox 进程入口（Wave 2-A 实现）。
//!
//! Wave 0 仅保留最小可编译入口，真正的单实例检测、OleGuard、crash.log 与
//! `copybox_ui::host::run_app()` 启动逻辑由 Wave 2-A 补齐。

fn main() {
    println!(
        "CopyBox {} (greenfield scaffold)",
        copybox_core::APP_VERSION
    );
}
