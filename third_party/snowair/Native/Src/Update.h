#pragma once

#include <include/Ling.h>
#include <string>

// ClearDesk 不执行独立组件的联网更新；这些接口仅保留给旧设置页调用，统一返回离线状态。
class Update
{
public:
    static void checkLater();
    static std::wstring pendingVersion();
    static void checkRackUpdate(bool force = false);
    static std::wstring rackLatestVersion();
    static bool rackUpdateAvailable();
    static winrt::event<winrt::delegate<>>& onRackUpdateChanged();
};
