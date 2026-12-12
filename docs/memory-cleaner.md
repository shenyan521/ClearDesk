# 手动清理低优先级内存缓存

在“设置 → 小组件”中点击“内存清理”，或从托盘、桌面的小组件菜单添加卡片。卡片显示当前内存占用、可用内存和低优先级待机缓存量。点击“清理缓存”并完成管理员授权后，执行一次清理并反馈完成、暂无缓存、取消或失败状态。

添加卡片、启动程序、定时刷新和“立即刷新”只读取状态，没有自动清理触发条件。等待授权或清理期间，所有内存卡片的清理按钮共同停用，避免重复提交。

清理对象限定为 Windows 优先级 0 的待机缓存，不清理应用工作集、不结束进程、不删除用户文件、不冲刷修改页或注册表缓存，也不调整分页文件。

Windows 的可用内存已包含可回收待机页，因此回收待机缓存通常不会明显降低“内存已用”比例，后续再次访问被回收内容时系统会重新读取。本功能不展示虚构的加速百分比或累计释放量。

## 开源实现参考

| 实现 | 参考内容 | 本组件范围 |
| --- | --- | --- |
| [Mem Reduct：src/main.c](https://github.com/henrypp/memreduct/blob/master/src/main.c) | 优先级 0 使用 `MemoryPurgeLowPriorityStandbyList` | 仅优先级 0 待机列表，不启用周期或阈值清理 |
| [System Informer：SystemInformer/memlists.c](https://github.com/winsiderss/systeminformer/blob/master/SystemInformer/memlists.c) | `SeProfileSingleProcessPrivilege` 单次清理命令 | 单次命令与权限要求，不引入常驻提权服务 |
| [PHNT：ntexapi.h](https://github.com/winsiderss/phnt/blob/master/ntexapi.h) | `SYSTEM_MEMORY_LIST_INFORMATION` 与命令值 5 | 核对原生接口结构及 `PageCountByPriority[0]` 统计口径 |

## 实现与权限

- `crates/core/src/widgets.rs`：添加序列化值 `memoryCleaner`。
- `crates/platform/src/memory_cleaner.rs`：只读查询内存状态；清理路径仅调用 `NtSetSystemInformation(SystemMemoryListInformation, MemoryPurgeLowPriorityStandbyList)`。
- 点击清理后，在独立工作线程中通过 `runas` 启动主程序的专用清理入口，主程序保持原权限响应。
- 专用入口仅启用 `SeProfileSingleProcessPrivilege`，执行一次清理后退出，早于日志、单实例、配置与桌面窗口初始化。
- 权限不足、系统不支持或取消 UAC 授权时直接报错或取消，不回退到其他清理手段。
- 内存卡片沿用既有 5～10 秒可见刷新间隔及遮挡暂停策略；仅显示该卡片时，不启动性能监控的 GPU / PDH 采样。
