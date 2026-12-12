#pragma once
#include <filesystem>
#include <memory>
#include <shlobj.h>
#include "OcrPackVariant.h"
#include "../Setting.h"

namespace PluginPaths {
	inline bool insideDirectory(const std::filesystem::path& path, const std::filesystem::path& directory)
	{
		std::error_code ec;
		const auto resolved = std::filesystem::weakly_canonical(path, ec);
		if (ec || !resolved.is_absolute()) return true;
		const auto base = std::filesystem::weakly_canonical(directory, ec);
		if (ec) return true;
		auto part = resolved.begin();
		for (const auto& component : base) {
			if (part == resolved.end() || _wcsicmp(part->c_str(), component.c_str()) != 0) return false;
			++part;
		}
		return true;
	}

	inline const std::filesystem::path& executableDirectory()
	{
		static const auto path = [] {
			wchar_t executable[32768];
			const DWORD length = GetModuleFileNameW(nullptr, executable, _countof(executable));
			return length && length < _countof(executable)
				? std::filesystem::path{ executable }.parent_path() : std::filesystem::path{};
		}();
		return path;
	}

	inline bool installed()
	{
		std::error_code ec;
		const auto& dir = executableDirectory();
		return !dir.empty() && std::filesystem::is_regular_file(dir / L"cleardesk-installed", ec);
	}

	inline bool canLoadBinary(const std::filesystem::path& dll)
	{
		return !executableDirectory().empty()
			&& (!installed() || !insideDirectory(dll, executableDirectory() / L"data"));
	}

	// 安装版的共享 data 目录只存数据。插件默认放在当前用户的 LocalAppData 下。
	inline std::filesystem::path root()
	{
		auto* s = Setting::get();
		if (!s) return std::filesystem::path{ L"plugin" };
		std::error_code ec;
		const auto& installDir = executableDirectory();
		const bool installed = PluginPaths::installed();
		const auto data = installDir / L"data";
		const std::filesystem::path custom{ s->getPluginDir() };
		if (!custom.empty() && std::filesystem::is_directory(custom, ec)
			&& (!installed || !insideDirectory(custom, data))) return custom;
		const auto besideExe = installDir / L"plugin";
		if (installed) {
			PWSTR local = nullptr;
			if (SUCCEEDED(SHGetKnownFolderPath(FOLDERID_LocalAppData, 0, nullptr, &local)) && local) {
				std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> owner(local, CoTaskMemFree);
				const auto perUser = std::filesystem::path{ local } / L"ClearDesk" / L"capture" / L"plugin";
				if (!insideDirectory(perUser, data)) return perUser;
			}
			return besideExe;
		}
		if (!installDir.empty() && std::filesystem::is_directory(besideExe, ec)) return besideExe;
		return s->getDataPath() / L"plugin";
	}
	inline std::filesystem::path ocrModels() { return root() / L"ocr-models"; }
	// 运行时（lw_ppocr_c.dll + VC 运行库）与模型档位无关，各档共用一份
	inline std::filesystem::path ocrRuntime(OcrPackVariant) { return root() / L"ocr-runtime" / L"ppocr-v6"; }
	inline std::filesystem::path ocrBin() { return root() / L"ocr-bin"; }
	inline std::filesystem::path translateRoot() { return root() / L"translate"; }
	inline std::filesystem::path bergamotDll() { return translateRoot() / L"bergamot.dll"; }
	inline std::filesystem::path translateModels() { return translateRoot() / L"models"; }
}
