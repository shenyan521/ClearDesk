# ClearDesk 本地 MCP

先运行同一版本的 ClearDesk，在 AI 客户端添加 stdio 服务。`command` 填本机构建出的程序路径，例如：

```json
{
  "mcpServers": {
    "cleardesk": {
      "command": "D:\\cdbuild\\cleardesk-native-v3-t02\\release\\cleardesk-mcp.exe"
    }
  }
}
```

程序从标准输入逐行接收 JSON-RPC，使用当前用户的本地命名管道。无需 CLI 或监听端口。使用隔离实例时，在服务的 `env` 中设置 `CLEARDESK_INSTANCE`，与主程序实例名称一致。

| 权限 | 可用工具 |
| --- | --- |
| 默认 | `status_get`、`monitors_list`、`fences_list`、`items_list`、`items_plan_move`、`snapshots_list`、`dock_get`、`clipboard_status`、`battery_get` |
| `CLEARDESK_MCP_WRITE=1` | `fences_create`、`fences_set_bounds`、`items_move`、`snapshots_save`、`snapshots_restore`、`dock_enable` |
| `CLEARDESK_MCP_CAPTURE=1` | `capture_start` 只呼出交互框选，不返回截图 |

默认可读桌面项目名称和路径。剪贴板只返回记录开关和暂停状态，电量只读当前卡片缓存。没有通用命令执行、任意配置写入、读取剪贴板内容或删除文件工具。

整理前先调用 `items_plan_move` 预览，再用相同的 `items` 和 `to` 调用 `items_move`。跨屏调整用 `fences_set_bounds`，`rect` 为物理像素 `{x,y,w,h}`，副屏坐标允许为负。超时后先查询当前状态，不要盲目重复写入。旧版主程序不认识新增的电量、截图与剪贴板方法，需搭配新版使用。
