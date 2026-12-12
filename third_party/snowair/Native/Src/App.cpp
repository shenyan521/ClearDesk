#include "pch.h"
#include <dwmapi.h>
#include <atomic>
#include <chrono>
#include <thread>
#include "App.h"
#include "Setting.h"
#include "Tray.h"
#include "TrayIcon.h"
#include "Lang.h"
#include "Update.h"
#include "Util.h"
#include "./Win/WinCap.h"
#include "./Win/WinPin.h"
#include "./Win/WinSetting.h"
#include "./Win/WinImageEdit.h"
#include "./Win/ScreenCapture.h"
#include "./Win/ClipPin.h"
#include "./Win/WinClipboard.h"
#include "Ocr/LwPpOcrEngine.h"
#include "Ocr/OcrInk.h"
#include "Translate/BergamotEngine.h"
#include "Plugin/PluginHost.h"
#include "Net/HttpClient.h"

std::unique_ptr<App> app;

namespace {
    // —— 贴图 / 贴屏全部关掉后的空闲资源回收 ——
    constexpr int kIdleReleaseDelayMs = 1200;
    // 每安排一次回收就 +1：延迟期间又贴了新东西时，旧的那次自动作废
    std::atomic<unsigned> g_idleReleaseGen{ 0 };

    void releaseIdleGraphicsNow()
    {
        // 期间又贴上了新的贴图 / 贴屏：这次不收了
        if (WinPin::hasWindow() || ClipPin::hasAny()) return;
        // 还有别的 Ling 窗口（截图 / 设置 / 工具条 / 菜单）开着：图形设备不能拆
        auto* lingApp = Ling::App::get();
        if (!lingApp || !lingApp->windows.empty()) return;
        // 识别 / 翻译引擎常驻几十到几百 MB，只有贴图和截图会用，这里一并还回去
        LwPpOcrEngine::release();
        BergamotEngine::release();
        // 标注复制缓冲里的形状可能还挂着设备资源，拆设备前先清掉
        AnnotHost::clearShapeClipboard();
        // 图形设备（D3D/D2D + 它内部的显存 / 内存分配池）：一个窗口都没有了就没有用处
        Ling::D2D::dispose();
        // 已释放的页还给系统，任务管理器里能直接看到内存回落
        SetProcessWorkingSetSize(GetCurrentProcess(), (SIZE_T)-1, (SIZE_T)-1);
    }
}

void App::scheduleIdleRelease()
{
    auto* lingApp = Ling::App::get();
    if (!lingApp) return;
    // 延迟一拍再收：关掉一张又马上贴下一张时不会反复重建 D3D 设备。
    // 用工作线程等一拍再回 UI 线程执行（DispatcherQueue 可以从任意线程投递）。
    const auto dq = lingApp->dq;
    const unsigned myGen = ++g_idleReleaseGen;
    std::thread([dq, myGen]() {
        std::this_thread::sleep_for(std::chrono::milliseconds(kIdleReleaseDelayMs));
        if (SnowHttp::isShuttingDown()) return;
        dq.TryEnqueue([myGen]() {
            if (!App::get() || SnowHttp::isShuttingDown()) return;
            if (myGen != g_idleReleaseGen.load()) return;   // 期间又贴过：作废
            releaseIdleGraphicsNow();
        });
    }).detach();
}

namespace {
    // 前台窗口是否占满整个显示器：其他程序的无边框全屏 / 独占全屏都算。
    // 本进程自己的窗口（截图、演示画布、贴图等全屏）不算，避免自己全屏时把热键关掉。
    bool foregroundFullscreen()
    {
        HWND fg = GetForegroundWindow();
        if (!fg || !IsWindowVisible(fg) || IsIconic(fg)) return false;
        DWORD pid{ 0 };
        GetWindowThreadProcessId(fg, &pid);
        if (pid == GetCurrentProcessId()) return false;
        wchar_t cls[64]{};
        GetClassNameW(fg, cls, _countof(cls));
        // 桌面 / 任务栏这类壳窗口本身就是"满屏"的，不算全屏应用
        if (wcscmp(cls, L"Progman") == 0 || wcscmp(cls, L"WorkerW") == 0
            || wcscmp(cls, L"Shell_TrayWnd") == 0) return false;
        // 带标题栏的最大化窗口不算全屏：任务栏设成自动隐藏时，最大化的窗口矩形同样铺满显示器，
        // 只看矩形会误判 —— 用户只是最大化浏览网页就把全局热键全关了。真全屏窗口不处于
        // 「带标题栏 + 最大化」状态（游戏常见的无边框窗口模式即使被最大化也照样算全屏）。
        if (IsZoomed(fg) && (GetWindowLongW(fg, GWL_STYLE) & WS_CAPTION)) return false;
        RECT rc{};
        if (!GetWindowRect(fg, &rc)) return false;
        MONITORINFO mi{ sizeof(MONITORINFO) };
        if (!GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mi)) return false;
        const RECT& m = mi.rcMonitor;
        // 留 1px 容差：部分全屏窗口带不可见的 1px 边框
        return rc.left <= m.left + 1 && rc.top <= m.top + 1
            && rc.right >= m.right - 1 && rc.bottom >= m.bottom - 1;
    }
}


App::~App()
{
    PluginHost::instance().shutdown();
}

namespace {
    UINT_PTR warmupTimer{};
    UINT_PTR fullscreenTimer{};
    bool shortcutsEnabled{};
}

void App::init()
{
    if (app) return;
    SnowHttp::reset();
    WinCap::resetAsyncWorkers();
    shortcutsEnabled = false;
    app.reset(new App());
    fullscreenTimer = SetTimer(nullptr, 0, 2000, +[](HWND, UINT, UINT_PTR, DWORD) {
        auto* settings = Setting::get();
        if (!settings) return;
        if (!shortcutsEnabled) {
            settings->setHotkeysSuppressed(true);
            return;
        }
        settings->setHotkeysSuppressed(settings->getPauseHotkeysFullscreen() && foregroundFullscreen());
    });
}

bool App::pauseCaptureHotkey()
{
    auto* settings = Setting::get();
    return settings && settings->getPauseHotkeysFullscreen() && foregroundFullscreen();
}

void App::enableShortcuts(bool enabled)
{
    if (!app || shortcutsEnabled == enabled) return;
    shortcutsEnabled = enabled;
    Setting::get()->setHotkeysSuppressed(!enabled || pauseCaptureHotkey());
}

void App::dispose()
{
    if (warmupTimer) KillTimer(nullptr, std::exchange(warmupTimer, 0));
    ++g_idleReleaseGen;
    SnowHttp::shutdown();
    WinCap::shutdownAsyncWorkers();
    if (fullscreenTimer) KillTimer(nullptr, std::exchange(fullscreenTimer, 0));
    if (auto* settings = Setting::get()) settings->suspendShortcutKeys();
    WinCap::stopIfRecording();
    WinCap::dispose();
    WinPin::dispose();
    WinImageEdit::dispose();
    WinSetting::dispose();
    TrayIcon::dispose();
    // 标注复制缓冲里的形状可能还挂着设备资源，Ling::dispose 拆设备前先清掉
    AnnotHost::clearShapeClipboard();
    app.reset();
    Lang::dispose();
    Setting::dispose();
    shortcutsEnabled = false;
}

App* App::get()
{
    return app.get();
}

bool App::restartAsAdmin()
{
    // Elevation is not owned by the screenshot feature.
    return false;
}

bool App::restart()
{
    // Process lifecycle is owned by ClearDesk.
    return false;
}

void App::createBitmapFromBGRA(int w, int h, const std::vector<BYTE>& data, ID2D1Bitmap1** img)
{
    if (!img || w <= 0 || h <= 0) return;
    size_t required = 0;
    if (!ocr::bgraByteSize(w, h, required)
        || static_cast<unsigned>(w) > UINT32_MAX / 4u
        || data.size() < required) {
        return;
    }
    auto* d2d = Ling::D2D::get();
    if (!d2d || !d2d->deviceContext) return;
    D2D1_BITMAP_PROPERTIES1 props = {
       .pixelFormat{D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_IGNORE)},
       .dpiX{96.0f}, .dpiY{96.0f}, .bitmapOptions{D2D1_BITMAP_OPTIONS_NONE}
    };
    const UINT32 pitch = static_cast<UINT32>(w) * 4u;
    d2d->deviceContext->CreateBitmap(D2D1::SizeU(static_cast<UINT32>(w), static_cast<UINT32>(h)),
        data.data(), pitch, props, img);
}

void App::takeScreenShot(int x, int y, int w, int h, ID2D1Bitmap1** img)
{
    // GDI 抓屏（BitBlt+GetDIBits）与建位图分开：前者可放工作线程（见 WinCap::init），
    // 这里保留同步实现供兜底路径使用。截图走 ScreenCapture（HDR 屏优先生效），失败回退 GDI。
    auto data = ScreenCapture::captureOrGdi(x, y, w, h);
    createBitmapFromBGRA(w, h, data, img);
}

std::tuple<int, int, int, int> App::getScreenArea()
{
	return std::make_tuple(GetSystemMetrics(SM_XVIRTUALSCREEN), 
        GetSystemMetrics(SM_YVIRTUALSCREEN), 
        GetSystemMetrics(SM_CXVIRTUALSCREEN), 
        GetSystemMetrics(SM_CYVIRTUALSCREEN));
}

bool App::supportsCaptureExclusion()
{
    // 老系统上这个调用不但不失败，还会把窗口变成捕获画面里的一整块黑（实测 build 18363：
    // 返回 TRUE，读回来的 affinity 就是 0x11 —— 内核照存，可那会儿的 DWM 只认"非零即
    // 受保护内容"，一律涂黑）。所以必须自己拦住，让老系统退回"照旧被录进去"。
    // GetVersionEx 会被兼容性清单骗，只有 RtlGetVersion 给的是真版本号
    static const bool supported = []() {
        OSVERSIONINFOW vi{ sizeof(vi) };
        auto rtlGetVersion = (LONG(WINAPI*)(OSVERSIONINFOW*))GetProcAddress(
            GetModuleHandleW(L"ntdll.dll"), "RtlGetVersion");
        return rtlGetVersion && rtlGetVersion(&vi) == 0 && vi.dwBuildNumber >= 19041;
    }();
    return supported;
}

void App::excludeFromCapture(HWND hwnd)
{
    if (!hwnd || !supportsCaptureExclusion()) return;
    SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
}

void App::clearCaptureExclusion(HWND hwnd)
{
	if (!hwnd) return;
	SetWindowDisplayAffinity(hwnd, WDA_NONE);
}

// 托盘「截取全屏」：静默模式下直接抓图；关闭「静默截图」时带整屏选区进入工具栏，由用户手动完成。
void App::captureFullScreenSilent()
{
	auto [sx, sy, sw, sh] = getScreenArea();
	if (sw <= 0 || sh <= 0) return;
	// 「静默截图」关闭：跳过框选直接带选区进标注，显示工具栏，由用户手动完成
	if (!Setting::get()->getSilentCapture()) {
		WinCap::beginWithRect(RECT{ sx, sy, sx + sw, sy + sh });
		return;
	}
	auto pixels = ScreenCapture::captureOrGdi(sx, sy, sw, sh);
	if (pixels.empty()) return;

	// 文件名与「功能设置 → 文件输出 → 手动保存文件名格式」同一套模板（默认 SnowAir_{{YYYY-MM-DD_HH-mm-ss}}），
	// 落到 图片\SnowAir 下；扩展名与编码取「保存格式」（PNG/JPEG/WebP/BMP）。
	// 「仅复制图片」档不落盘
	auto* st = Setting::get();
	const int action = st->getCaptureFinishAction();
	const std::wstring ext = Util::extensionFromSaveFormat(st->getSaveFormat());
	const std::wstring path = (action != 3) ? Util::buildSavePath(
		st->getManualSaveFormat(), Setting::defaultManualSaveFormat(), ext) : std::wstring{};
	const bool saved = !path.empty() && Util::saveToFile(path, sw, sh, pixels.data());

	if (action == 1 && saved) Util::addFileToClipboard(path);
	else if (action == 2 && saved) Util::addFileToClipboardCut(path);
	else Util::saveToClipboard(sw, sh, pixels.data());
	st->setLastCaptureRect(sx, sy, sw, sh);
	if (saved) st->addHistoryFile(path, sw, sh, L"fullscreen", &pixels);
	// 静默截图没有窗口可反馈：托盘图标临时换成绿色的「成功」勾，1.2s 后自动恢复
	TrayIcon::flashSuccess();
}

// 全局热键「截取焦点窗口」：静默模式直接抓当前前台窗口；关闭「静默截图」时改为带窗口选区进入工具栏。
// 与 captureFullScreenSilent 的差别只在"抓哪块"；文件名统一走「手动保存文件名格式」，
// 其中 {{FOCUS_WINDOW_APP_NAME}} 会替换成前台应用名。
void App::captureFocusedWindowSilent()
{
	HWND fg = GetForegroundWindow();
	if (!fg) return;
	DWORD pid = 0;
	GetWindowThreadProcessId(fg, &pid);
	if (!pid) return;
	// 自己的窗口里只认「真正的窗口」：设置页 / 图片编辑页；
	// 截图遮罩、托盘菜单、工具条这些不截（截出来是废图）
	const bool ownWindow = (pid == GetCurrentProcessId());
	if (ownWindow) {
		bool allowed = false;
		if (auto* lapp = Ling::App::get()) {
			for (auto* w : lapp->windows) {
				if (!w || w->hwnd != fg) continue;
				allowed = dynamic_cast<WinSetting*>(w) != nullptr
					|| dynamic_cast<WinImageEdit*>(w) != nullptr;
				break;
			}
		}
		if (!allowed) return;
	}

	// 扩展边框（DWM）比 GetWindowRect 更贴近用户看到的那一圈；取不到再退回 GetWindowRect
	RECT rc{};
	if (FAILED(DwmGetWindowAttribute(fg, DWMWA_EXTENDED_FRAME_BOUNDS, &rc, sizeof(rc)))) {
		if (!GetWindowRect(fg, &rc)) return;
	}
	const int w = rc.right - rc.left;
	const int h = rc.bottom - rc.top;
	if (w <= 0 || h <= 0) return;
	// 「静默截图」关闭：跳过框选，直接把前台窗口区域带进标注工具栏
	if (!Setting::get()->getSilentCapture()) {
		WinCap::beginWithRect(rc);
		return;
	}

	// 应用名要在覆盖/任何窗口出现前取（此刻前台仍是目标窗口）
	std::wstring appName = Util::foregroundAppName();
	// 截自己的窗口时 foregroundAppName 会返回空（同进程不取名字），文件名占位符补一个
	if (appName.empty() && ownWindow) appName = L"SnowAir";
	auto pixels = ScreenCapture::captureOrGdi(rc.left, rc.top, w, h);
	if (pixels.empty()) return;

	const std::wstring ext = Util::extensionFromSaveFormat(Setting::get()->getSaveFormat());
	// 文件名走「手动保存文件名格式」（已并入原焦点窗口格式），仍支持 {{FOCUS_WINDOW_APP_NAME}}
	// 「仅复制图片」档不落盘
	const bool saveFile = Setting::get()->getCaptureFinishAction() != 3;
	const std::wstring path = saveFile ? Util::buildSavePath(
		Setting::get()->getManualSaveFormat(), Setting::defaultManualSaveFormat(), ext, appName) : std::wstring{};
	const bool saved = !path.empty() && Util::saveToFile(path, w, h, pixels.data());

	if (Setting::get()->getCaptureFinishAction() == 1 && saved) Util::addFileToClipboard(path);
	else if (Setting::get()->getCaptureFinishAction() == 2 && saved) Util::addFileToClipboardCut(path);
	else Util::saveToClipboard(w, h, pixels.data());
	Setting::get()->setLastCaptureRect(rc.left, rc.top, w, h);
	if (saved) Setting::get()->addHistoryFile(path, w, h, L"focused", &pixels);
	// 静默截图没有窗口可反馈：托盘图标临时换成绿色的「成功」勾，1.2s 后自动恢复
	TrayIcon::flashSuccess();
}

// 全局热键「重复截图」：静默模式按上次选区直接再抓一次；关闭「静默截图」时带该选区进入工具栏。
void App::captureLastRegionSilent()
{
	int rx = 0, ry = 0, rw = 0, rh = 0;
	if (!Setting::get()->getLastCaptureRect(rx, ry, rw, rh)) return;

	// 分辨率/显示器数量变了就把选区夹回当前虚拟桌面，别抓到桌面外
	auto [sx, sy, sw, sh] = getScreenArea();
	if (sw <= 0 || sh <= 0) return;
	if (rx < sx) { rw -= (sx - rx); rx = sx; }
	if (ry < sy) { rh -= (sy - ry); ry = sy; }
	if (rx + rw > sx + sw) rw = sx + sw - rx;
	if (ry + rh > sy + sh) rh = sy + sh - ry;
	if (rw <= 0 || rh <= 0) return;

	// 「静默截图」关闭：跳过框选，按上次选区直接进入标注工具栏
	if (!Setting::get()->getSilentCapture()) {
		WinCap::beginWithRect(RECT{ rx, ry, rx + rw, ry + rh });
		return;
	}

	auto pixels = ScreenCapture::captureOrGdi(rx, ry, rw, rh);
	if (pixels.empty()) return;

	// 与区域截图收工一致：按「截图完成执行」三档决定存不存文件、剪贴板放位图还是文件
	const int action = Setting::get()->getCaptureFinishAction();
	const auto saved = (action != 3) ? Util::saveCompletedCapture(pixels, rw, rh) : std::wstring{};
	if (!saved.empty() && action == 1) Util::addFileToClipboard(saved);
	else if (!saved.empty() && action == 2) Util::addFileToClipboardCut(saved);
	else Util::saveToClipboard(rw, rh, pixels.data());
	if (!saved.empty()) Setting::get()->addHistoryFile(saved, rw, rh, L"capture", &pixels);
	// 静默截图没有窗口可反馈：托盘图标临时换成绿色的「成功」勾，1.2s 后自动恢复
	TrayIcon::flashSuccess();
}

App::App()
{
    Ling::D2D::addFonts({ L"icon.ttf" });
    Setting::init();
    Lang::init();
    Setting::get()->setHotkeysSuppressed(true);
    Setting::get()->initShortcutKeys();
}