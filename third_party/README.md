# ClearDesk 本地集成组件

这些源码构建进 ClearDesk 主程序或随发布包提供，不会作为独立应用、DLL、托盘程序或后台更新客户端安装。

截图、剪贴板、OCR、硬件状态读取及其他本地功能均由 ClearDesk 统一管理，数据目录、进程生命周期、快捷键和设置入口也由主程序负责。

许可证文件与对应源码归档随发布包提供。构建入口位于 `crates/app/native-capture`，相关 Rust 模块位于 `crates/clipboard`、`crates/platform` 和 `third_party`。
