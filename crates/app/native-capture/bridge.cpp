#include "pch.h"
#include "App.h"
#include "Setting.h"
#include "Win/WinCap.h"
#include "Win/WinSetting.h"
#include <filesystem>

namespace {
    std::filesystem::path dataPath;
    bool initialized{};

    template<class F> HRESULT invoke(F&& fn) noexcept {
        try { fn(); return S_OK; }
        catch (winrt::hresult_error const& error) { return error.code().value; }
        catch (std::bad_alloc const&) { return E_OUTOFMEMORY; }
        catch (...) { return E_FAIL; }
    }
}

const std::filesystem::path& clearDeskCaptureDataPath() { return dataPath; }

extern "C" HRESULT cleardesk_capture_init(const wchar_t* root) noexcept {
    if (initialized) return S_OK;
    if (!root || !*root) return E_INVALIDARG;
    return invoke([&] {
        dataPath = root;
        if (!Ling::init()) winrt::throw_hresult(RPC_E_CHANGED_MODE);
        try {
            App::init();
            initialized = true;
        } catch (...) {
            App::dispose();
            Ling::dispose();
            throw;
        }
    });
}

extern "C" HRESULT cleardesk_capture_enable(int enabled) noexcept {
    if (!initialized) return E_UNEXPECTED;
    return invoke([&] { App::enableShortcuts(enabled != 0); });
}

extern "C" HRESULT cleardesk_capture_begin(int fromHotkey) noexcept {
    if (!initialized) return E_UNEXPECTED;
    return invoke([&] {
        if (!fromHotkey || !App::pauseCaptureHotkey()) WinCap::init();
    });
}

extern "C" HRESULT cleardesk_capture_embed(HWND parent) noexcept {
    if (!initialized) return E_UNEXPECTED;
    return invoke([&] { WinSetting::embed(parent); });
}

extern "C" HRESULT cleardesk_capture_settings_layout(HWND parent, int x, int y, int width, int height, int visible, int darkMode) noexcept {
    if (!initialized) return E_UNEXPECTED;
    return invoke([&] { WinSetting::syncEmbedded(parent, x, y, width, height, visible != 0, darkMode); });
}

extern "C" void cleardesk_capture_shutdown() noexcept {
    if (!initialized) return;
    initialized = false;
    invoke([] { App::dispose(); });
    invoke([] { Ling::dispose(); });
}
