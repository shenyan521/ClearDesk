---
name: cleardesk-cli
description: Legacy ClearDesk maintenance CLI. Prefer the ClearDesk MCP server for AI desktop operations.
---

# ClearDesk CLI

For AI integration use [ClearDesk MCP](../../docs/MCP.md) and start with `status_get`, `fences_list`, and `items_plan_move`. The commands below are for legacy maintenance only.
The app must already be running. Do not edit its active config.json directly.
The CLI prints JSON, except `skill` and `log`. Exit codes: 0 success, 1 rejected or partially failed,
2 usage, 3 not running, 4 timeout. A timeout does not prove the action was never applied.

## Scope and files

- Virtual fences store membership only. Moving items between them does not move the original files.
- Folder portals are real directories. Renaming an item or moving it into/out of a portal changes real files.
  Explain the destination and obtain authorization for real file operations; use `--dry-run` when inspecting a move.
- Deleting a fence removes the view, not the portal's source directory.
- Prefer ids from `fence list` over ambiguous titles; `inbox` addresses the unclassified fence.
- `--instance NAME` selects a process started with `CLEARDESK_INSTANCE=NAME`.
- Do not turn on hideRealIcons while another desktop manager such as Stardock Fences owns the desktop.
- No upstream updates, feedback uploads or Store integration are provided in this fork.

## Common commands

```text
cleardesk-cli fence create --title Work --rect 100,100,600,400
cleardesk-cli fence create --portal "D:\\Projects"
cleardesk-cli fence move Work --x 200 --y 120
cleardesk-cli fence resize Work --w 700 --h 450
cleardesk-cli fence set Work locked true
cleardesk-cli settings set snapping.enabled false
cleardesk-cli settings set snapping.guideLines false
cleardesk-cli settings set backgroundTransparency 100
cleardesk-cli settings set desktopDockMode true
cleardesk-cli settings set dock.position bottom
cleardesk-cli settings set clipboard.enabled true
cleardesk-cli settings set tools.captureEnabled true
cleardesk-cli fence set Work backgroundTransparency 80
cleardesk-cli fence set Work backgroundTransparency null
cleardesk-cli item list --fence Work
cleardesk-cli describe --schema Settings
cleardesk-cli describe --schema FenceDto
```

Background transparency: 0 is solid, 100 completely transparent; it never fades icons or text.
A per-fence null follows the global value. CLI mutations are immediately persistent; the settings
window's transparency sliders instead keep a draft until Save and restore saved values on Cancel/close.
The legacy `opacity` preset property is compatibility-only: transparent=100, clear=80, solid=0, default=global.
