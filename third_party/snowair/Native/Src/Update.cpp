#include "Update.h"

namespace {
winrt::event<winrt::delegate<>>& rackChangedEvent()
{
    static winrt::event<winrt::delegate<>> event;
    return event;
}
}

std::wstring Update::pendingVersion()
{
    return {};
}

std::wstring Update::rackLatestVersion()
{
    return {};
}

bool Update::rackUpdateAvailable()
{
    return false;
}

winrt::event<winrt::delegate<>>& Update::onRackUpdateChanged()
{
    return rackChangedEvent();
}

void Update::checkRackUpdate(bool)
{
}

void Update::checkLater()
{
}
