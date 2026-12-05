# CopyHelper

基于 [CopyBox](../CopyBox) 重构中的剪贴板工具项目。

## 状态

Wave 0–2 已完成并合入：核心库、Win32 层、冻结视图与 gfx、主窗口宿主、工作池、子窗口与右键菜单均已重建。`cargo test --workspace` 156 项通过，16 张 Golden PNG 0 像素差分，`--self-test` 通过。剩余 Windows 11 实机交互冒烟。
