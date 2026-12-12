//! Maps each subcommand to one or more protocol calls. Client-side batching (`--all`,
//! `--glob`) lives here too; the server has no bulk methods.

use std::io::Read;

use pecofence_core::rules::{Cond, RuleSet, StrOp, TypeCategory, glob_match};
use pecofence_ipc::{ErrorCode, IpcError, Method, Rect, Response};
use serde_json::{Value, json};

use crate::cli::split_set_args;
use crate::cli::{
    BackupCmd, Command, ConfigCmd, FenceCmd, ItemCmd, LedgerCmd, MonitorCmd, PeekCmd, RuleAddArgs,
    RuleCmd, SettingsCmd, SnapshotCmd,
};
use crate::output::{Reply, Style};
use crate::{client, describe, local, output};

const SET_USAGE: &str =
    "Usage: cleardesk-cli fence set <FENCE> <PROP> <VALUE>  |  fence set --all <PROP> <VALUE>";

/// The transport used by batches: one method in, one server envelope (or a transport error)
/// out. A closure so tests can drive `for_each_fence` without a pipe.
type Send<'a> = &'a dyn Fn(Method) -> Result<Response, IpcError>;

pub struct Ctx {
    pub instance: Option<String>,
    pub timeout_ms: u32,
    /// Output shape (streamed `watch` lines honour it too).
    pub style: Style,
}

impl Ctx {
    fn send(&self, method: Method) -> Result<Response, IpcError> {
        client::send(self.instance.as_deref(), method, self.timeout_ms)
    }

    fn call(&self, method: Method) -> Result<Reply, IpcError> {
        reply_from(self.send(method)?)
    }
}

fn reply_from(response: Response) -> Result<Reply, IpcError> {
    if !response.ok {
        let mut error = response
            .error
            .unwrap_or_else(|| IpcError::internal("ClearDesk reported a failure without details"));
        // A method this CLI knows but the app does not: same protocol version, older app.
        if error.code == ErrorCode::Usage
            && error.message.contains("unknown variant")
            && error.hint.as_deref().is_none_or(|h| !h.contains("older"))
        {
            error = error.hint(
                "The running ClearDesk is older than this CLI and lacks this command; update the app",
            );
        }
        return Err(error);
    }
    Ok(Reply {
        result: response.result.unwrap_or(Value::Null),
        warning: response.warning,
        partial_failure: false,
    })
}

/// Errors that concern the connection rather than one fence: repeating the call for the next
/// fence would only repeat the failure, so batches stop at the first one.
fn is_transport_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NotRunning | ErrorCode::Timeout | ErrorCode::Busy | ErrorCode::VersionMismatch
    )
}

pub fn run(ctx: &Ctx, command: Command) -> Result<Reply, IpcError> {
    match command {
        Command::Status => ctx.call(Method::StatusGet),
        Command::Battery => ctx.call(Method::BatteryGet),
        Command::ClipboardStatus => ctx.call(Method::ClipboardStatus),
        Command::Capture => ctx.call(Method::CaptureStart),
        Command::Quit => ctx.call(Method::AppQuit),
        Command::Monitor {
            cmd: MonitorCmd::List,
        } => ctx.call(Method::MonitorsList),
        Command::Describe { schema } => describe::run(schema.as_deref()).map(Reply::new),
        Command::Skill => {
            // Verbatim text, not JSON: the file is meant to be redirected into a skills folder.
            crate::output::print_text(
                include_str!("../../../skills/cleardesk-cli/SKILL.md"),
                false,
            );
            std::process::exit(0);
        }
        Command::Fence { cmd } => run_fence(ctx, cmd),
        Command::Item { cmd } => run_item(ctx, cmd),
        Command::Settings { cmd } => run_settings(ctx, cmd),
        Command::Rule { cmd } => run_rule(ctx, cmd),
        Command::Snapshot { cmd } => run_snapshot(ctx, cmd),
        Command::Config {
            cmd: ConfigCmd::Export { file },
        } => ctx.call(Method::ConfigExport { path: file }),
        Command::Config {
            cmd: ConfigCmd::Import { file },
        } => ctx.call(Method::ConfigImport { path: file }),
        Command::Config {
            cmd: ConfigCmd::Check { file },
        } => {
            let path = match file {
                Some(f) => std::path::PathBuf::from(f),
                None => paths(ctx).config,
            };
            let (report, failed) = local::check_config(&path)?;
            Ok(Reply {
                result: report,
                warning: None,
                partial_failure: failed,
            })
        }
        Command::Paths => Ok(Reply::new(paths(ctx).to_json())),
        Command::Ledger {
            cmd: LedgerCmd::Dump,
        } => Ok(Reply::new(ledger_dump(ctx))),
        Command::Restore { all, ledger } => restore_command(ctx, all, ledger),
        Command::Log { follow, lines } => {
            local::print_log(&paths(ctx).log, lines, follow)?;
            std::process::exit(0);
        }
        Command::Watch {
            fence,
            events,
            once,
            heartbeat,
        } => watch(ctx, fence, events, once, heartbeat),
        Command::Backup {
            cmd: BackupCmd::List,
        } => ctx.call(Method::BackupsList),
        Command::Backup {
            cmd: BackupCmd::Restore { file },
        } => ctx.call(Method::BackupsRestore { path: file }),
        Command::Peek {
            cmd: PeekCmd::Start,
        } => ctx.call(Method::PeekStart),
        Command::Peek { cmd: PeekCmd::End } => ctx.call(Method::PeekEnd),
    }
}
/// Where the app keeps its files: asks a running instance first (`status.get`), otherwise the
/// default locations.
fn paths(ctx: &Ctx) -> local::Paths {
    let from_status = ctx
        .call(Method::StatusGet)
        .ok()
        .and_then(|r| r.result["configPath"].as_str().map(str::to_string));
    local::resolve(ctx.instance.as_deref(), from_status)
}

/// The ledger sits next to the config file the app writes (plan §7.4).
fn ledger_path(ctx: &Ctx) -> std::path::PathBuf {
    paths(ctx).config_dir().join("ownership.json")
}

/// ledger dump: prints the file as written. A missing ledger is reported, not created: a dump
/// must not look like a running session.
fn ledger_dump(ctx: &Ctx) -> Value {
    let path = ledger_path(ctx);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<pecofence_core::ownership::Ledger>(&text) {
            Ok(ledger) => json!({
                "ledger": path.display().to_string(),
                "schema": ledger.schema,
                "session": ledger.session,
                "cleanShutdown": ledger.session.clean_shutdown,
                "quickHidden": ledger.quick_hidden,
                "userFlags": ledger.user_flags,
                "display": ledger.display,
                "entries": ledger.entries.len(),
                "possiblyHidden": ledger.possibly_hidden().len(),
                "owners": ledger.entries.iter().filter(|entry| entry.owner.fence().is_some()).count(),
                "states": ledger.entries.iter().map(|entry| format!("{:?}", entry.state)).collect::<Vec<_>>(),
                "detail": ledger.entries,
            }),
            Err(error) => json!({
                "ledger": path.display().to_string(),
                "ok": false,
                "error": format!("unreadable ledger: {error}"),
            }),
        },
        Err(error) => json!({
            "ledger": path.display().to_string(),
            "exists": error.kind() != std::io::ErrorKind::NotFound,
            "ok": false,
            "error": format!("{error}"),
            "hint": "the app writes it on first run with the native-icon layout",
        }),
    }
}

/// restore --all: the emergency path the uninstaller, the watchdog and the user share. Needs no
/// running app; it talks to the desktop view directly (plan §11).
fn restore_command(
    ctx: &Ctx,
    all: bool,
    ledger_override: Option<String>,
) -> Result<Reply, IpcError> {
    if !all {
        return Err(IpcError::usage("restore needs --all"));
    }
    use pecofence_core::ownership::Ledger;
    use pecofence_platform::{com, desktop_view, recovery};

    let path = ledger_override
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ledger_path(ctx));
    let mut ledger = Ledger::load_or_new(&path, std::process::id())
        .map_err(|error| IpcError::internal(format!("ledger: {error}")))?;
    let _ole =
        com::OleGuard::init().map_err(|error| IpcError::internal(format!("COM: {error}")))?;
    let view = desktop_view::DesktopView::acquire()
        .map_err(|error| IpcError::internal(format!("desktop view: {error}")))?;
    let report = recovery::force_restore_session(&mut ledger, &view);
    ledger
        .save(&path)
        .map_err(|error| IpcError::internal(format!("save ledger: {error}")))?;
    let mut result = report.to_json();
    if let Some(map) = result.as_object_mut() {
        map.insert("ledger".into(), json!(path.display().to_string()));
        map.insert("saved".into(), json!(true));
        map.insert("clean".into(), json!(report.is_clean()));
    }
    Ok(Reply::new(result))
}

/// `watch`: prints each event as one JSON document (`--once`: returns the first as the result).
/// Heartbeats are dropped unless asked for. The stream ends only when the app closes it, which
/// is reported as an error (exit 1) so a script loop notices.
fn watch(
    ctx: &Ctx,
    fence: Option<String>,
    events: Vec<String>,
    once: bool,
    heartbeat: bool,
) -> Result<Reply, IpcError> {
    let events: Vec<String> = events
        .into_iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect();
    let method = Method::EventsSubscribe {
        fence,
        events: (!events.is_empty()).then_some(events),
    };
    let mut first: Option<Reply> = None;
    let style = &ctx.style;
    let finished = client::stream(ctx.instance.as_deref(), method, ctx.timeout_ms, |line| {
        let reply = match reply_from(line) {
            Ok(reply) => reply,
            Err(error) => Reply::new(output::error_payload(&error)),
        };
        if !heartbeat && reply.result["event"] == "heartbeat" {
            return true;
        }
        if once {
            first = Some(reply);
            return false;
        }
        output::print_text(&style.render(&style.shape(reply)), true);
        true
    })?;
    match (finished, first) {
        (true, Some(event)) => Ok(event),
        (true, None) => Ok(Reply::new(Value::Null)),
        (false, _) => Err(IpcError::internal("ClearDesk closed the event stream")
            .hint("The app exited or was restarted; run `cleardesk-cli watch` again")),
    }
}

// ---- fences ------------------------------------------------------------------------------

fn run_fence(ctx: &Ctx, cmd: FenceCmd) -> Result<Reply, IpcError> {
    match cmd {
        FenceCmd::List => ctx.call(Method::FencesList),
        FenceCmd::Get { fence } => ctx.call(Method::FencesGet { fence }),
        FenceCmd::Create {
            android_folder,
            title,
            rect,
            monitor,
            portal,
            below,
            above,
            right_of,
            left_of,
            size,
        } => {
            // The app would resolve a relative folder against its own working directory.
            let portal =
                portal.map(|p| std::path::absolute(&p).map_or(p, |a| a.display().to_string()));
            let placement = [
                (Side::Below, below),
                (Side::Above, above),
                (Side::RightOf, right_of),
                (Side::LeftOf, left_of),
            ]
            .into_iter()
            .find_map(|(side, anchor)| anchor.map(|a| (side, a)));
            let Some((side, anchor)) = placement else {
                if size.is_some() {
                    return Err(IpcError::usage(
                        "--size goes with --below, --above, --right-of or --left-of",
                    )
                    .hint("Use --rect X,Y,W,H for an absolute position and size"));
                }
                return ctx.call(Method::FencesCreate {
                    android_folder,
                    title,
                    rect,
                    monitor,
                    portal,
                });
            };
            let (rect, overlaps) = placed_rect(ctx, side, &anchor, size)?;
            let mut reply = ctx.call(Method::FencesCreate {
                android_folder,
                title,
                rect: Some(rect),
                monitor: None,
                portal,
            })?;
            if !overlaps.is_empty() {
                let w = format!("the new fence overlaps {}", overlaps.join(", "));
                reply.warning = Some(match reply.warning.take() {
                    Some(existing) => format!("{existing}; {w}"),
                    None => w,
                });
            }
            Ok(reply)
        }
        FenceCmd::Fit { fence } => ctx.call(Method::FencesFit { fence }),
        FenceCmd::Delete { fence } => ctx.call(Method::FencesDelete { fence }),
        FenceCmd::Rename { fence, title } => ctx.call(Method::FencesRename { fence, title }),
        FenceCmd::Move {
            fence,
            rect,
            x,
            y,
            monitor,
        } => {
            if let Some(monitor) = monitor {
                return ctx.call(Method::FencesMoveToMonitor { fence, monitor });
            }
            if let Some(rect) = rect {
                return ctx.call(Method::FencesSetBounds { fence, rect });
            }
            let (id, current) = current_rect(ctx, &fence)?;
            let rect = Rect {
                x: x.unwrap_or(current.x),
                y: y.unwrap_or(current.y),
                ..current
            };
            ctx.call(Method::FencesSetBounds { fence: id, rect })
        }
        FenceCmd::Resize { fence, w, h } => {
            let (id, current) = current_rect(ctx, &fence)?;
            let rect = Rect {
                w: w.unwrap_or(current.w),
                h: h.unwrap_or(current.h),
                ..current
            };
            if rect.w <= 0 || rect.h <= 0 {
                return Err(IpcError::new(
                    ErrorCode::InvalidValue,
                    "width and height must be positive",
                ));
            }
            ctx.call(Method::FencesSetBounds { fence: id, rect })
        }
        FenceCmd::Set { args, all, string } => {
            let (fence, prop, value) =
                split_set_args(&args, all).map_err(|m| IpcError::usage(m).hint(SET_USAGE))?;
            let value = parse_value(value, string);
            let prop = prop.to_string();
            if all {
                for_each_fence(&|m| ctx.send(m), |fence| Method::FencesSetOption {
                    fence,
                    prop: prop.clone(),
                    value: value.clone(),
                })
            } else {
                ctx.call(Method::FencesSetOption {
                    fence: fence.unwrap_or_default().to_string(),
                    prop,
                    value,
                })
            }
        }
        FenceCmd::Roll { fence, all } => roll(ctx, fence, all, true),
        FenceCmd::Unroll { fence, all } => roll(ctx, fence, all, false),
        FenceCmd::Merge { fence, into } => ctx.call(Method::FencesMerge { fence, into }),
        FenceCmd::Detach { fence } => ctx.call(Method::FencesDetach { tab: fence }),
        FenceCmd::HideAll => ctx.call(Method::FencesSetVisible { visible: false }),
        FenceCmd::ShowAll => ctx.call(Method::FencesSetVisible { visible: true }),
        FenceCmd::OpenOptions { fence } => ctx.call(Method::FencesOpenOptions { fence }),
    }
}

fn roll(ctx: &Ctx, fence: Option<String>, all: bool, rolled: bool) -> Result<Reply, IpcError> {
    if all {
        for_each_fence(&|m| ctx.send(m), |fence| Method::FencesRoll {
            fence,
            rolled,
        })
    } else {
        ctx.call(Method::FencesRoll {
            fence: fence.unwrap_or_default(),
            rolled,
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FenceSummary {
    id: String,
    title: String,
    #[serde(default)]
    rect: Option<Rect>,
    #[serde(default)]
    monitor: String,
    #[serde(default)]
    tab_host: Option<Value>,
}

fn fetch_fence_rect(ctx: &Ctx, fence: &str) -> Result<FenceSummary, IpcError> {
    let val = ctx
        .call(Method::FencesGet {
            fence: fence.to_string(),
        })?
        .result;
    let summary: FenceSummary = serde_json::from_value(val)
        .map_err(|e| IpcError::internal(format!("invalid fence response: {e}")))?;
    if summary.rect.is_some() {
        return Ok(summary);
    }
    Err(IpcError::new(
        ErrorCode::Unsupported,
        format!(
            "fence {:?} has no on-screen geometry: its monitor {} is disconnected",
            summary.title, summary.monitor
        ),
    )
    .hint(
        "Reconnect that monitor, or `fence move <FENCE> --monitor <ID>` (see `monitor list`) to bring the fence to a connected one",
    ))
}

/// `fences.get`, returning the fence's id (so later calls skip selector resolution) and its
/// expanded rectangle. Hosted tabs report their host's `rect`; only a fence whose monitor is
/// disconnected has none.
fn current_rect(ctx: &Ctx, fence: &str) -> Result<(String, Rect), IpcError> {
    let summary = fetch_fence_rect(ctx, fence)?;
    let rect = summary.rect.expect("checked in fetch_fence_rect");
    Ok((summary.id, rect))
}

/// `fences.list`, then one call per fence. Hosted tabs are skipped (their options and roll
/// state belong to the host). A per-fence server error is recorded and the batch goes on; a
/// transport error (`not_running`, `timeout`, `busy`, `version_mismatch`) aborts it at once,
/// since every following call would fail the same way.
fn for_each_fence(send: Send<'_>, make: impl Fn(String) -> Method) -> Result<Reply, IpcError> {
    let list = reply_from(send(Method::FencesList)?)?.result;
    let fences: Vec<FenceSummary> = serde_json::from_value(list).unwrap_or_default();
    let mut results = Vec::new();
    let mut changed = false;
    let mut failed = false;
    let mut warnings = Vec::new();
    for f in &fences {
        if f.tab_host.as_ref().is_some_and(Value::is_string) {
            results.push(json!({ "fence": f.id, "title": f.title, "skipped": "tab" }));
            continue;
        }
        match send(make(f.id.clone())).and_then(reply_from) {
            Ok(reply) => {
                let this_changed = reply.result["changed"].as_bool().unwrap_or(false);
                changed |= this_changed;
                if let Some(w) = reply.warning {
                    warnings.push(format!("{}: {w}", f.title));
                }
                results.push(json!({ "fence": f.id, "title": f.title, "changed": this_changed }));
            }
            Err(error) if is_transport_error(error.code) => return Err(error),
            Err(error) => {
                failed = true;
                results.push(json!({ "fence": f.id, "title": f.title, "error": error }));
            }
        }
    }
    Ok(Reply {
        result: json!({ "changed": changed, "results": results }),
        warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
        partial_failure: failed,
    })
}

/// Which side of the anchor fence `fence create --below/--above/--right-of/--left-of` uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Below,
    Above,
    RightOf,
    LeftOf,
}

impl Side {
    fn flag(self) -> &'static str {
        match self {
            Side::Below => "--below",
            Side::Above => "--above",
            Side::RightOf => "--right-of",
            Side::LeftOf => "--left-of",
        }
    }
}

/// Pure: a `w`×`h` rect `gap` px away from `anchor` on `side`, the near edges aligned (left
/// edges above / below, top edges left / right).
pub fn place(side: Side, anchor: Rect, w: i32, h: i32, gap: i32) -> Rect {
    let (x, y) = match side {
        Side::Below => (anchor.x, anchor.y + anchor.h + gap),
        Side::Above => (anchor.x, anchor.y - gap - h),
        Side::RightOf => (anchor.x + anchor.w + gap, anchor.y),
        Side::LeftOf => (anchor.x - gap - w, anchor.y),
    };
    Rect { x, y, w, h }
}

/// Pure: `inner` lies completely inside `outer`.
pub fn inside(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

/// Pure: the two rects share some area (touching edges do not count).
pub fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// The rect for a placed `fence create`, and the titles of fences it would overlap. The gap is
/// `snapping.gapPx` (DIPs) at the anchor monitor's DPI; the rect must fit that work area.
fn placed_rect(
    ctx: &Ctx,
    side: Side,
    anchor: &str,
    size: Option<(i32, i32)>,
) -> Result<(Rect, Vec<String>), IpcError> {
    let anchor_dto = fetch_fence_rect(ctx, anchor)?;
    let anchor_rect = anchor_dto.rect.expect("checked in fetch_fence_rect");
    let monitors: Vec<pecofence_ipc::MonitorDto> =
        serde_json::from_value(ctx.call(Method::MonitorsList)?.result).unwrap_or_default();
    let monitor = monitors.iter().find(|m| m.id == anchor_dto.monitor);
    let work = monitor.map(|m| m.work_area);
    let dpi = monitor.map_or(96, |m| m.dpi.max(96)) as f32;
    let gap_dip = ctx
        .call(Method::SettingsGet {
            path: Some("snapping.gapPx".into()),
        })
        .ok()
        .and_then(|r| r.result.as_i64())
        .unwrap_or(8)
        .clamp(0, 64) as f32;
    let gap = (gap_dip * dpi / 96.0).round() as i32;
    let (w, h) = size.unwrap_or((anchor_rect.w, anchor_rect.h));
    let rect = place(side, anchor_rect, w, h, gap);
    if let Some(work) = work
        && !inside(rect, work)
    {
        return Err(IpcError::new(
            ErrorCode::InvalidValue,
            format!(
                "a {w}x{h} fence {} {:?} would leave the work area of its monitor",
                side.flag(),
                anchor_dto.title
            ),
        )
        .hint("Pass a smaller --size, pick another side, or give an explicit --rect")
        .details(json!({ "rect": rect, "workArea": work })));
    }
    let fences: Vec<FenceSummary> =
        serde_json::from_value(ctx.call(Method::FencesList)?.result).unwrap_or_default();
    let overlaps = fences
        .into_iter()
        .filter(|f| !f.tab_host.as_ref().is_some_and(Value::is_string))
        .filter(|f| f.rect.is_some_and(|r| intersects(rect, r)))
        .map(|f| f.title)
        .collect();
    Ok((rect, overlaps))
}

// ---- items -------------------------------------------------------------------------------

fn run_item(ctx: &Ctx, cmd: ItemCmd) -> Result<Reply, IpcError> {
    match cmd {
        ItemCmd::List { fence, kind, ext } => {
            let reply = ctx.call(Method::ItemsList { fence })?;
            Ok(Reply {
                result: filter_items(reply.result, kind.as_deref(), ext.as_deref()),
                ..reply
            })
        }
        ItemCmd::Rename {
            item,
            name,
            keep_ext,
        } => ctx.call(Method::ItemsRename {
            item,
            name,
            keep_ext,
        }),
        ItemCmd::Move {
            items,
            glob,
            from,
            to,
            dry_run,
        } => {
            let items = match glob {
                None => items,
                Some(pattern) => {
                    // Without --from the pattern runs over every fence, including folder
                    // portals, whose items are real files: moving them would move the files
                    // out of the folder. Portal items are therefore only taken when the caller
                    // named the fence (`--from`) and that fence is the portal itself, which is
                    // the only fence `items.list` reports them under.
                    let include_portal = from.is_some();
                    let list = ctx.call(Method::ItemsList { fence: from })?.result;
                    let ids = glob_item_ids(&pattern, &list, include_portal);
                    if ids.is_empty() {
                        return Err(IpcError::new(
                            ErrorCode::ItemNotFound,
                            format!("no item matches {pattern:?}"),
                        )
                        .hint(
                            "Run `cleardesk-cli item list` to see names and paths; items inside a folder portal are only matched with --from <that portal>",
                        ));
                    }
                    ids
                }
            };
            if dry_run {
                // A method of its own: an older app refuses it instead of moving.
                return ctx.call(Method::ItemsPlanMove { items, to });
            }
            ctx.call(Method::ItemsMove { items, to })
        }
    }
}

/// `item list --kind/--ext`: keeps the items whose `kind` equals `kind` and/or whose `ext`
/// equals `ext` (dot optional, case-insensitive). Anything that is not a list passes through.
pub fn filter_items(list: Value, kind: Option<&str>, ext: Option<&str>) -> Value {
    if kind.is_none() && ext.is_none() {
        return list;
    }
    let Value::Array(items) = list else {
        return list;
    };
    let kind = kind.map(|k| k.trim().to_ascii_lowercase());
    let ext = ext.map(normalize_ext);
    Value::Array(
        items
            .into_iter()
            .filter(|item| {
                kind.as_deref().is_none_or(|k| {
                    item["kind"]
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case(k))
                }) && ext.as_deref().is_none_or(|e| {
                    item["ext"]
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case(e))
                })
            })
            .collect(),
    )
}

/// Ids of the items whose file name (last path component, with extension) or display name
/// matches `pattern`. Items shown by a folder portal (`assignedBy == "portal"`, i.e. real
/// files of that folder) are left out unless `include_portal`.
pub fn glob_item_ids(pattern: &str, list: &Value, include_portal: bool) -> Vec<String> {
    list.as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| include_portal || item["assignedBy"].as_str() != Some("portal"))
                .filter(|item| {
                    let file_name = item["path"]
                        .as_str()
                        .map(|p| p.rsplit(['\\', '/']).next().unwrap_or(p))
                        .unwrap_or_default();
                    let name = item["name"].as_str().unwrap_or_default();
                    (!file_name.is_empty() && glob_match(pattern, file_name))
                        || (!name.is_empty() && glob_match(pattern, name))
                })
                .filter_map(|item| item["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ---- settings ----------------------------------------------------------------------------

fn run_settings(ctx: &Ctx, cmd: SettingsCmd) -> Result<Reply, IpcError> {
    match cmd {
        SettingsCmd::Get { path } => ctx.call(Method::SettingsGet { path }),
        SettingsCmd::Set {
            path,
            value,
            string,
        } => ctx.call(Method::SettingsPatch {
            path,
            value: parse_value(&value, string),
        }),
        SettingsCmd::OpenUi => ctx.call(Method::SettingsOpenUi),
    }
}

/// `true` → bool, `48` → number, `null` → null, `{"a":1}` → object; anything that is not JSON
/// (or everything, with `force_string`) is a string.
pub fn parse_value(text: &str, force_string: bool) -> Value {
    if force_string {
        return Value::String(text.to_string());
    }
    serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

// ---- rules -------------------------------------------------------------------------------

fn run_rule(ctx: &Ctx, cmd: RuleCmd) -> Result<Reply, IpcError> {
    match cmd {
        RuleCmd::List => ctx.call(Method::RulesGet),
        RuleCmd::Add(args) => {
            let args = *args;
            let all_of = build_conds(&args)?;
            ctx.call(Method::RulesAdd {
                name: args.name,
                target: args.to,
                all_of,
                index: args.index,
            })
        }
        RuleCmd::Remove { rule } => ctx.call(Method::RulesRemove { rule }),
        RuleCmd::Enable { rule } => ctx.call(Method::RulesEnable {
            rule,
            enabled: true,
        }),
        RuleCmd::Disable { rule } => ctx.call(Method::RulesEnable {
            rule,
            enabled: false,
        }),
        RuleCmd::Move { rule, to } => ctx.call(Method::RulesMove { rule, to }),
        RuleCmd::Import { file } => {
            let bytes = read_file_or_stdin(&file)?;
            let text = decode_utf8_text(&bytes, &file)?;
            let rules: RuleSet = serde_json::from_str(&text).map_err(|e| {
                IpcError::new(
                    ErrorCode::ValidationFailed,
                    format!("{file} is not a RuleSet: {e}"),
                )
                .hint(
                    "Expected the shape of `cleardesk-cli rule list` / `describe --schema RuleSet`",
                )
            })?;
            ctx.call(Method::RulesSet { rules })
        }
        RuleCmd::Apply { dry_run } => ctx.call(Method::RulesApply { dry_run }),
    }
}

fn read_file_or_stdin(file: &str) -> Result<Vec<u8>, IpcError> {
    if file == "-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|e| IpcError::internal(format!("cannot read stdin: {e}")))?;
        Ok(bytes)
    } else {
        std::fs::read(file)
            .map_err(|e| IpcError::new(ErrorCode::InvalidValue, format!("cannot read {file}: {e}")))
    }
}

const UTF8_HINT: &str = "Save the file as UTF-8 (PowerShell: `| Set-Content -Encoding utf8`)";

/// Text of a JSON file as written by common Windows tools: a UTF-8 BOM is dropped, UTF-16
/// (what `>` redirection produces in Windows PowerShell 5) is rejected with a fix, anything
/// else must be valid UTF-8.
pub fn decode_utf8_text(bytes: &[u8], source: &str) -> Result<String, IpcError> {
    let has_utf16_bom = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    // JSON text never contains NUL; UTF-16 text that is mostly ASCII is about half NULs.
    let nul_count = bytes.iter().filter(|b| **b == 0).count();
    let mostly_nul = bytes.len() >= 4 && nul_count * 4 >= bytes.len();
    if has_utf16_bom || mostly_nul {
        return Err(IpcError::new(
            ErrorCode::InvalidValue,
            format!("{source} is UTF-16 encoded; the CLI reads UTF-8"),
        )
        .hint(UTF8_HINT));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(bytes.to_vec()).map_err(|e| {
        IpcError::new(
            ErrorCode::InvalidValue,
            format!("{source} is not valid UTF-8: {e}"),
        )
        .hint(UTF8_HINT)
    })
}

fn normalize_ext(e: &str) -> String {
    let e = e.trim().to_ascii_lowercase();
    if e.is_empty() || e.starts_with('.') {
        e
    } else {
        format!(".{e}")
    }
}

fn parse_type(name: &str) -> Result<TypeCategory, IpcError> {
    TypeCategory::parse(name.trim()).ok_or_else(|| {
        let allowed: Vec<&str> = TypeCategory::ALL.iter().map(|(n, _)| *n).collect();
        IpcError::invalid_value(format!("unknown --type {name:?}"), &allowed)
    })
}

/// The `Cond` list for `rule add`, in flag order; `--json` conditions come last.
pub fn build_conds(args: &RuleAddArgs) -> Result<Vec<Cond>, IpcError> {
    let mut conds = Vec::new();
    let exts: Vec<String> = args
        .ext
        .iter()
        .map(|e| normalize_ext(e))
        .filter(|e| !e.is_empty())
        .collect();
    if !exts.is_empty() {
        conds.push(Cond::Ext(exts));
    }
    if !args.types.is_empty() {
        let types = args
            .types
            .iter()
            .map(|t| parse_type(t))
            .collect::<Result<Vec<_>, _>>()?;
        conds.push(Cond::Type(types));
    }
    let names = [
        (StrOp::Contains, &args.name_contains),
        (StrOp::NotContains, &args.name_not_contains),
        (StrOp::StartsWith, &args.starts_with),
        (StrOp::EndsWith, &args.ends_with),
        (StrOp::Is, &args.name_is),
    ];
    for (op, value) in names {
        if let Some(value) = value {
            conds.push(Cond::Name {
                op,
                value: value.clone(),
            });
        }
    }
    if let Some(glob) = &args.glob {
        conds.push(Cond::Glob(glob.clone()));
    }
    if args.folders_only {
        conds.push(Cond::FoldersOnly);
    }
    if args.files_only {
        conds.push(Cond::FilesOnly);
    }
    if args.plain_files {
        conds.push(Cond::PlainFiles);
    }
    if let Some(json) = &args.json {
        let extra: Vec<Cond> = serde_json::from_str(json).map_err(|e| {
            IpcError::new(
                ErrorCode::InvalidValue,
                format!("--json is not an array of Cond objects: {e}"),
            )
            .hint("See `cleardesk-cli describe --schema Cond`")
        })?;
        conds.extend(extra);
    }
    if conds.is_empty() {
        return Err(IpcError::usage("rule add needs at least one condition"));
    }
    Ok(conds)
}

// ---- snapshots ---------------------------------------------------------------------------

fn run_snapshot(ctx: &Ctx, cmd: SnapshotCmd) -> Result<Reply, IpcError> {
    match cmd {
        SnapshotCmd::List => ctx.call(Method::SnapshotsList),
        SnapshotCmd::Save { name } => ctx.call(Method::SnapshotsSave { name }),
        SnapshotCmd::Restore { id } => ctx.call(Method::SnapshotsRestore { id }),
        SnapshotCmd::Delete { id } => ctx.call(Method::SnapshotsDelete { id }),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn placement_aligns_edges_and_keeps_the_gap() {
        let a = Rect {
            x: 100,
            y: 200,
            w: 400,
            h: 300,
        };
        assert_eq!(
            place(Side::Below, a, 400, 100, 16),
            Rect {
                x: 100,
                y: 516,
                w: 400,
                h: 100
            }
        );
        assert_eq!(
            place(Side::Above, a, 400, 100, 16),
            Rect {
                x: 100,
                y: 84,
                w: 400,
                h: 100
            }
        );
        assert_eq!(
            place(Side::RightOf, a, 50, 60, 16),
            Rect {
                x: 516,
                y: 200,
                w: 50,
                h: 60
            }
        );
        assert_eq!(
            place(Side::LeftOf, a, 50, 60, 16),
            Rect {
                x: 34,
                y: 200,
                w: 50,
                h: 60
            }
        );
        let work = Rect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2064,
        };
        assert!(inside(a, work));
        assert!(!inside(place(Side::Above, a, 400, 300, 16), work));
        assert!(intersects(
            a,
            Rect {
                x: 499,
                y: 499,
                w: 10,
                h: 10
            }
        ));
        // Edge to edge is not an overlap.
        assert!(!intersects(
            a,
            Rect {
                x: 500,
                y: 200,
                w: 10,
                h: 10
            }
        ));
        assert_eq!(Side::RightOf.flag(), "--right-of");
    }

    #[test]
    fn values_parse_as_json_first_then_text() {
        assert_eq!(parse_value("true", false), Value::Bool(true));
        assert_eq!(parse_value("48", false), json!(48));
        assert_eq!(parse_value("-1.5", false), json!(-1.5));
        assert_eq!(parse_value("null", false), Value::Null);
        assert_eq!(parse_value("a b", false), json!("a b"));
        assert_eq!(parse_value("list", false), json!("list"));
        assert_eq!(parse_value("#ff8800", false), json!("#ff8800"));
        assert_eq!(parse_value("\"quoted\"", false), json!("quoted"));
        assert_eq!(parse_value("[1,2]", false), json!([1, 2]));
        assert_eq!(parse_value("48", true), json!("48"));
        assert_eq!(parse_value("true", true), json!("true"));
    }

    fn item_list() -> Value {
        json!([
            {"id": "a", "name": "Report", "path": "C:\\Users\\me\\Desktop\\Report.PDF", "assignedBy": "user"},
            {"id": "b", "name": "notes", "path": "C:/Users/me/Desktop/notes.txt", "assignedBy": "rule"},
            {"id": "c", "name": "This PC", "path": null, "assignedBy": "user"},
            {"id": "d", "name": "photo", "path": "C:\\Users\\me\\Desktop\\photo.jpeg", "assignedBy": "migration"},
            {"id": "p", "name": "invoice", "path": "D:\\Portal\\invoice.pdf", "assignedBy": "portal"},
        ])
    }

    #[test]
    fn item_filters_match_kind_and_ext() {
        let list = json!([
            {"id": "a", "kind": "documents", "ext": ".pdf"},
            {"id": "b", "kind": "documents", "ext": ".docx"},
            {"id": "c", "kind": "images", "ext": ".png"},
            {"id": "d", "kind": "folders", "ext": ""},
        ]);
        let ids = |v: Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            ids(filter_items(list.clone(), Some("Documents"), None)),
            vec!["a", "b"]
        );
        assert_eq!(
            ids(filter_items(list.clone(), None, Some("pdf"))),
            vec!["a"]
        );
        assert_eq!(
            ids(filter_items(list.clone(), None, Some(".PNG"))),
            vec!["c"]
        );
        assert_eq!(
            ids(filter_items(list.clone(), Some("documents"), Some("docx"))),
            vec!["b"]
        );
        assert_eq!(ids(filter_items(list.clone(), None, None)).len(), 4);
        assert_eq!(filter_items(json!(null), Some("x"), None), json!(null));
    }

    #[test]
    fn glob_matches_file_name_or_display_name_case_insensitively() {
        let list = item_list();
        assert_eq!(glob_item_ids("*.pdf", &list, false), vec!["a"]);
        assert_eq!(glob_item_ids("*.jp?g", &list, false), vec!["d"]);
        assert_eq!(glob_item_ids("this pc", &list, false), vec!["c"]);
        assert_eq!(glob_item_ids("n*", &list, false), vec!["b"]);
        assert_eq!(glob_item_ids("*", &list, false).len(), 4);
        assert!(glob_item_ids("*.exe", &list, false).is_empty());
        assert!(glob_item_ids("*", &json!(null), false).is_empty());
    }

    #[test]
    fn glob_skips_portal_items_unless_asked_for() {
        let list = item_list();
        // Without --from: the portal's real file is never picked up by a desktop-wide glob.
        assert_eq!(glob_item_ids("*.pdf", &list, false), vec!["a"]);
        assert_eq!(
            glob_item_ids("invoice*", &list, false),
            Vec::<String>::new()
        );
        // With --from <portal>: the caller named the folder, so its files are fair game.
        assert_eq!(glob_item_ids("*.pdf", &list, true), vec!["a", "p"]);
        assert_eq!(glob_item_ids("*", &list, true).len(), 5);
    }

    // ---- for_each_fence -----------------------------------------------------------------

    fn fence(id: &str, title: &str, tab_host: Option<&str>) -> Value {
        json!({ "id": id, "title": title, "tabHost": tab_host })
    }

    fn fence_of(method: &Method) -> &str {
        match method {
            Method::FencesSetOption { fence, .. } | Method::FencesRoll { fence, .. } => fence,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// A fake transport: `fences.list` returns `fences`, every other call is answered by
    /// `answer(fence_id)`; the ids called are recorded in order.
    fn fake<'a>(
        fences: Value,
        calls: &'a RefCell<Vec<String>>,
        answer: impl Fn(&str) -> Result<Response, IpcError> + 'a,
    ) -> impl Fn(Method) -> Result<Response, IpcError> + 'a {
        move |method| {
            if method == Method::FencesList {
                return Ok(Response::ok(fences.clone()));
            }
            let id = fence_of(&method).to_string();
            calls.borrow_mut().push(id.clone());
            answer(&id)
        }
    }

    fn set_locked(fence: String) -> Method {
        Method::FencesSetOption {
            fence,
            prop: "locked".into(),
            value: json!(true),
        }
    }

    #[test]
    fn batch_aggregates_changed_and_skips_hosted_tabs() {
        let fences = json!([
            fence("a", "A", None),
            fence("b", "B", Some("a")),
            fence("c", "C", None),
        ]);
        let calls = RefCell::new(Vec::new());
        let send = fake(fences, &calls, |id| {
            Ok(Response::ok(json!({ "changed": id == "c" })))
        });
        let reply = for_each_fence(&send, set_locked).unwrap();
        assert_eq!(*calls.borrow(), vec!["a", "c"]);
        assert!(!reply.partial_failure);
        assert_eq!(reply.warning, None);
        assert_eq!(
            reply.result,
            json!({
                "changed": true,
                "results": [
                    { "fence": "a", "title": "A", "changed": false },
                    { "fence": "b", "title": "B", "skipped": "tab" },
                    { "fence": "c", "title": "C", "changed": true },
                ]
            })
        );

        let calls = RefCell::new(Vec::new());
        let send = fake(json!([fence("a", "A", None)]), &calls, |_| {
            Ok(Response::ok(json!({ "changed": false })).with_warning("not saved"))
        });
        let reply = for_each_fence(&send, set_locked).unwrap();
        assert_eq!(reply.result["changed"], json!(false));
        assert_eq!(reply.warning.as_deref(), Some("A: not saved"));
    }

    #[test]
    fn batch_records_server_errors_and_goes_on() {
        let fences = json!([
            fence("a", "A", None),
            fence("b", "B", None),
            fence("c", "C", None),
        ]);
        let calls = RefCell::new(Vec::new());
        let send = fake(fences, &calls, |id| {
            if id == "b" {
                Ok(Response::err(IpcError::new(
                    ErrorCode::Unsupported,
                    "inbox fence",
                )))
            } else {
                Ok(Response::ok(json!({ "changed": true })))
            }
        });
        let reply = for_each_fence(&send, set_locked).unwrap();
        assert_eq!(*calls.borrow(), vec!["a", "b", "c"]);
        assert!(reply.partial_failure, "exit code 1");
        assert_eq!(reply.result["changed"], json!(true));
        let results = reply.result["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(results[1]["error"]["code"], "unsupported");
        assert!(results[1].get("changed").is_none());
        assert_eq!(results[2]["changed"], json!(true));
    }

    #[test]
    fn batch_aborts_on_transport_errors() {
        for code in [
            ErrorCode::Timeout,
            ErrorCode::NotRunning,
            ErrorCode::Busy,
            ErrorCode::VersionMismatch,
        ] {
            let fences = json!([
                fence("a", "A", None),
                fence("b", "B", None),
                fence("c", "C", None),
            ]);
            let calls = RefCell::new(Vec::new());
            let send = fake(fences, &calls, |id| {
                if id == "b" {
                    Err(IpcError::new(code, "transport"))
                } else {
                    Ok(Response::ok(json!({ "changed": true })))
                }
            });
            let err = for_each_fence(&send, |f| Method::FencesRoll {
                fence: f,
                rolled: true,
            })
            .unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(*calls.borrow(), vec!["a", "b"], "{code:?}: stopped at b");
        }
        assert_eq!(ErrorCode::Timeout.exit_code(), 4);
        assert_eq!(ErrorCode::NotRunning.exit_code(), 3);
        assert_eq!(ErrorCode::Busy.exit_code(), 1);

        // A failing `fences.list` is the same error, not an empty batch.
        let send = |_: Method| -> Result<Response, IpcError> {
            Err(IpcError::new(ErrorCode::NotRunning, "no pipe"))
        };
        assert_eq!(
            for_each_fence(&send, set_locked).unwrap_err().code,
            ErrorCode::NotRunning
        );
    }

    // ---- rule import text -----------------------------------------------------------------

    #[test]
    fn rule_import_strips_bom_and_rejects_utf16() {
        let plain = br#"{"rules":[]}"#;
        assert_eq!(decode_utf8_text(plain, "f").unwrap(), r#"{"rules":[]}"#);
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(plain);
        assert_eq!(decode_utf8_text(&bom, "f").unwrap(), r#"{"rules":[]}"#);

        let utf16le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("{}".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let err = decode_utf8_text(&utf16le, "rules.json").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("UTF-16"), "{}", err.message);
        assert!(
            err.hint
                .as_deref()
                .unwrap()
                .contains("Set-Content -Encoding utf8"),
            "{:?}",
            err.hint
        );

        let utf16be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("{}".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(
            decode_utf8_text(&utf16be, "f").unwrap_err().code,
            ErrorCode::InvalidValue
        );

        // No BOM, but every other byte is NUL: still UTF-16.
        let bare_utf16: Vec<u8> =
            r#"{"rules":[]}"#.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let err = decode_utf8_text(&bare_utf16, "f").unwrap_err();
        assert!(err.message.contains("UTF-16"));

        let err = decode_utf8_text(&[0xC3, 0x28, b'{', b'}'], "f").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("UTF-8"));
    }

    fn add_args() -> RuleAddArgs {
        RuleAddArgs {
            name: "r".into(),
            to: "Docs".into(),
            ext: vec![],
            types: vec![],
            name_contains: None,
            name_not_contains: None,
            starts_with: None,
            ends_with: None,
            name_is: None,
            glob: None,
            folders_only: false,
            files_only: false,
            plain_files: false,
            json: None,
            index: None,
        }
    }

    #[test]
    fn rule_conditions_are_built_from_flags() {
        let mut a = add_args();
        a.ext = vec!["PDF".into(), ".docx".into(), " ".into()];
        a.types = vec!["Images".into(), "video".into()];
        a.name_contains = Some("draft".into());
        a.name_not_contains = Some("final".into());
        a.starts_with = Some("20".into());
        a.ends_with = Some("_v2".into());
        a.name_is = Some("todo.txt".into());
        a.glob = Some("*.bak".into());
        a.files_only = true;
        a.json = Some(r#"[{"cond":"idleDays","value":{"min":30}}]"#.into());
        let conds = build_conds(&a).unwrap();
        assert_eq!(
            conds,
            vec![
                Cond::Ext(vec![".pdf".into(), ".docx".into()]),
                Cond::Type(vec![TypeCategory::Images, TypeCategory::Video]),
                Cond::Name {
                    op: StrOp::Contains,
                    value: "draft".into()
                },
                Cond::Name {
                    op: StrOp::NotContains,
                    value: "final".into()
                },
                Cond::Name {
                    op: StrOp::StartsWith,
                    value: "20".into()
                },
                Cond::Name {
                    op: StrOp::EndsWith,
                    value: "_v2".into()
                },
                Cond::Name {
                    op: StrOp::Is,
                    value: "todo.txt".into()
                },
                Cond::Glob("*.bak".into()),
                Cond::FilesOnly,
                Cond::IdleDays { min: 30 },
            ]
        );

        let mut a = add_args();
        a.folders_only = true;
        assert_eq!(build_conds(&a).unwrap(), vec![Cond::FoldersOnly]);

        let mut a = add_args();
        a.plain_files = true;
        assert_eq!(build_conds(&a).unwrap(), vec![Cond::PlainFiles]);
    }

    #[test]
    fn rule_conditions_reject_unknown_types_and_bad_json() {
        let mut a = add_args();
        a.types = vec!["apps".into()];
        let err = build_conds(&a).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.details.unwrap()["allowed"].as_array().unwrap().len() == 9);

        let mut a = add_args();
        a.json = Some("{}".into());
        assert_eq!(build_conds(&a).unwrap_err().code, ErrorCode::InvalidValue);

        assert_eq!(build_conds(&add_args()).unwrap_err().code, ErrorCode::Usage);
    }
}
