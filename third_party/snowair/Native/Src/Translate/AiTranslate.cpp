#include "pch.h"
#include "AiTranslate.h"
#include "../Net/HttpClient.h"
#include "../Setting.h"
#include <algorithm>
#include <charconv>
#include <regex>
#include <chrono>
#include <cwctype>
#include <map>
#include <thread>
#include <roapi.h>
#include <winrt/Windows.Data.Json.h>

namespace AiTranslate {
namespace {

using namespace winrt::Windows::Data::Json;

constexpr int kAiTimeoutSec = 90;
constexpr int kModelListTimeoutSec = 20;

// 测试连接、快捷翻译和逐行兜底都可能在各自的原生线程上运行。
struct RequestApartment {
	RequestApartment() {
		const auto hr = RoInitialize(RO_INIT_MULTITHREADED);
		if (hr != RPC_E_CHANGED_MODE) winrt::check_hresult(hr);
		initialized = SUCCEEDED(hr);
	}
	~RequestApartment() { if (initialized) RoUninitialize(); }
	bool initialized = false;
};

std::wstring trim(const std::wstring& s)
{
	size_t b = 0, e = s.size();
	while (b < e && iswspace(s[b])) ++b;
	while (e > b && iswspace(s[e - 1])) --e;
	return s.substr(b, e - b);
}

std::wstring toLower(std::wstring s)
{
	for (auto& c : s) c = static_cast<wchar_t>(towlower(c));
	return s;
}

bool containsI(const std::wstring& hay, const std::wstring& needle)
{
	return toLower(hay).find(toLower(needle)) != std::wstring::npos;
}

bool endsWithI(const std::wstring& s, const std::wstring& suffix)
{
	return s.size() >= suffix.size() && _wcsicmp(s.c_str() + s.size() - suffix.size(), suffix.c_str()) == 0;
}

struct UrlParts {
	std::wstring base;
	std::wstring query;
	bool exact = false;
};

UrlParts splitUrl(std::wstring url)
{
	url = trim(url);
	UrlParts out;
	if (url.ends_with(L'#')) {
		url.pop_back();
		url = trim(url);
		out.exact = true;
	}
	const auto q = url.find(L'?');
	out.base = url.substr(0, q);
	while (out.base.ends_with(L'/')) out.base.pop_back();
	if (q != std::wstring::npos) out.query = url.substr(q);
	return out;
}

std::wstring urlPath(const std::wstring& base)
{
	const auto scheme = base.find(L"://");
	const auto start = base.find(L'/', scheme == std::wstring::npos ? 0 : scheme + 3);
	return start == std::wstring::npos ? L"" : base.substr(start);
}

bool hasQueryParam(const std::wstring& query, const std::wstring& name)
{
	return containsI(query, L"?" + name + L"=") || containsI(query, L"&" + name + L"=");
}

bool hasVersionSegment(const std::wstring& path)
{
	const auto lower = toLower(path);
	if (lower.find(L"/compatible-mode") != std::wstring::npos || lower.find(L"/openai") != std::wstring::npos
		|| lower.find(L"/api/") != std::wstring::npos || lower.ends_with(L"/api")) return true;
	for (size_t i = 0; i + 2 < lower.size(); ++i) {
		if (lower[i] == L'/' && lower[i + 1] == L'v' && iswdigit(lower[i + 2])) return true;
	}
	return false;
}

void stripEndpoint(std::wstring& base, std::initializer_list<const wchar_t*> suffixes)
{
	const auto path = urlPath(base);
	for (const auto* suffix : suffixes) {
		if (endsWithI(path, suffix)) {
			base.resize(base.size() - std::char_traits<wchar_t>::length(suffix));
			return;
		}
	}
}

struct ApiTarget {
	std::wstring url;
	std::wstring model;
	std::map<std::wstring, std::wstring> headers;
};

bool buildTarget(const Config& cfg, const std::wstring& fmt, bool listing, ApiTarget& target, std::wstring& error)
{
	auto url = splitUrl(cfg.url);
	const auto key = trim(cfg.key);
	target.model = trim(cfg.model);
	const bool geminiKeyInUrl = fmt == L"gemini" && hasQueryParam(url.query, L"key");
	if (fmt != L"ollama" && key.empty() && !geminiKeyInUrl) {
		error = L"请先在「截图设置 → 识别模型 → 翻译」中填写 AI API Key";
		return false;
	}

	const auto path = urlPath(url.base);
	std::wstring suffix;
	if (fmt == L"ollama") {
		if (!key.empty()) target.headers[L"Authorization"] = L"Bearer " + key;
		if (url.base.empty()) url.base = L"http://localhost:11434";
		if (target.model.empty()) target.model = L"qwen2.5:7b";
		const bool generate = endsWithI(path, L"/api/generate");
		if (!url.exact || listing) {
			stripEndpoint(url.base, { L"/api/chat", L"/api/generate", L"/api/tags", L"/api" });
			suffix = listing ? L"/api/tags" : (generate ? L"/api/generate" : L"/api/chat");
		}
	}
	else if (fmt == L"gemini") {
		if (!geminiKeyInUrl) target.headers[L"x-goog-api-key"] = key;
		if (url.base.empty()) url.base = L"https://generativelanguage.googleapis.com";
		const auto modelPath = toLower(path).rfind(L"/models/");
		if (modelPath != std::wstring::npos) {
			const auto modelStart = modelPath + 8;
			const auto action = path.find(L':', modelStart);
			if (target.model.empty()) target.model = path.substr(modelStart, action - modelStart);
			if (!url.exact || listing) url.base.resize(url.base.size() - (path.size() - modelPath));
		}
		else if (!url.exact || listing) stripEndpoint(url.base, { L"/models" });
		if (target.model.starts_with(L"models/")) target.model.erase(0, 7);
		if (target.model.empty()) target.model = L"gemini-2.5-flash";
		if (!url.exact || listing) {
			if (!hasVersionSegment(urlPath(url.base))) url.base += L"/v1beta";
			suffix = listing ? L"/models" : L"/models/" + target.model + L":generateContent";
		}
	}
	else if (fmt == L"azure") {
		if (url.base.empty()) {
			error = L"请填写 Azure OpenAI 的资源地址或部署地址";
			return false;
		}
		target.headers[L"api-key"] = key;
		const bool legacy = containsI(path, L"/deployments/") || hasQueryParam(url.query, L"api-version");
		if (listing && legacy) {
			error = L"Azure 旧版部署接口无法列出部署名称，请手动填写部署名称，或使用 /openai/v1 接口";
			return false;
		}
		if (!url.exact || listing) {
			stripEndpoint(url.base, { L"/chat/completions", L"/models" });
			if (legacy) {
				if (!containsI(urlPath(url.base), L"/deployments/")) {
					if (target.model.empty()) {
						error = L"请在模型名称中填写 Azure OpenAI 的部署名称";
						return false;
					}
					stripEndpoint(url.base, { L"/openai" });
					url.base += L"/openai/deployments/" + target.model;
				}
				if (!hasQueryParam(url.query, L"api-version")) {
					url.query += url.query.empty() ? L"?" : L"&";
					url.query += L"api-version=2024-10-21";
				}
			}
			else if (!endsWithI(urlPath(url.base), L"/openai/v1")) {
				stripEndpoint(url.base, { L"/openai" });
				url.base += L"/openai/v1";
			}
			suffix = listing ? L"/models" : L"/chat/completions";
		}
		if (target.model.empty() && !listing && !legacy) {
			error = L"请在模型名称中填写 Azure OpenAI 的部署名称";
			return false;
		}
	}
	else {
		const bool claude = fmt == L"claude";
		if (claude) {
			target.headers[L"x-api-key"] = key;
			target.headers[L"anthropic-version"] = L"2023-06-01";
		}
		else target.headers[L"Authorization"] = L"Bearer " + key;
		if (url.base.empty()) url.base = claude ? L"https://api.anthropic.com" : L"https://api.openai.com";
		if (target.model.empty()) target.model = claude ? L"claude-haiku-4-5" : L"gpt-4o-mini";
		if (!url.exact || listing) {
			stripEndpoint(url.base, { L"/chat/completions", L"/responses", L"/messages", L"/models" });
			if (!hasVersionSegment(urlPath(url.base))) url.base += L"/v1";
			if (listing) suffix = L"/models";
			else if (claude) suffix = L"/messages";
			else suffix = fmt == L"openai_responses" ? L"/responses" : L"/chat/completions";
		}
	}
	target.url = url.base + suffix + url.query;
	return true;
}
std::wstring langDisplayName(const std::wstring& code)
{
	if (code.empty() || _wcsicmp(code.c_str(), L"auto") == 0) return L"auto-detected source language";
	if (_wcsicmp(code.c_str(), L"zh-CN") == 0 || _wcsicmp(code.c_str(), L"zh") == 0) return L"Simplified Chinese";
	if (_wcsicmp(code.c_str(), L"zh-TW") == 0 || _wcsicmp(code.c_str(), L"zh-Hant") == 0) return L"Traditional Chinese";
	if (_wcsicmp(code.c_str(), L"en") == 0) return L"English";
	if (_wcsicmp(code.c_str(), L"ja") == 0) return L"Japanese";
	if (_wcsicmp(code.c_str(), L"ko") == 0) return L"Korean";
	if (_wcsicmp(code.c_str(), L"fr") == 0) return L"French";
	if (_wcsicmp(code.c_str(), L"de") == 0) return L"German";
	if (_wcsicmp(code.c_str(), L"es") == 0) return L"Spanish";
	if (_wcsicmp(code.c_str(), L"ru") == 0) return L"Russian";
	return code;
}

std::wstring stripThinkAndFences(std::wstring text)
{
	// 去除推理模型的 <think>...</think> 思考段
	for (;;) {
		const size_t open = toLower(text).find(L"<think>");
		if (open == std::wstring::npos) break;
		const size_t close = toLower(text).find(L"</think>", open);
		if (close == std::wstring::npos) {
			text.erase(open);
			break;
		}
		text.erase(open, (close + 8) - open);
	}
	text = trim(text);
	// 去除 ```json / ``` 包裹
	if (text.size() >= 6 && text.rfind(L"```", 0) == 0) {
		const size_t nl = text.find(L'\n');
		if (nl != std::wstring::npos) {
			text.erase(0, nl + 1);
			const size_t endFence = text.rfind(L"```");
			if (endFence != std::wstring::npos) text.erase(endFence);
		}
	}
	return trim(text);
}

std::wstring safeError(std::wstring error, const std::wstring& key)
{
	if (!key.empty()) {
		for (size_t pos = 0; (pos = error.find(key, pos)) != std::wstring::npos; pos += 3)
			error.replace(pos, key.size(), L"***");
	}
	static const std::wregex token(LR"((sk-|AIza)[A-Za-z0-9_-]+)");
	error = std::regex_replace(error, token, L"***");
	if (error.size() > 200) {
		size_t end = 200;
		if (error[end - 1] >= 0xD800 && error[end - 1] <= 0xDBFF) --end;
		error.resize(end);
	}
	return error;
}

std::wstring jsonString(const JsonObject& object, const wchar_t* key)
{
	JsonValue value{ nullptr };
	if (object.HasKey(key)) value = object.GetNamedValue(key);
	return value && value.ValueType() == JsonValueType::String ? value.GetString().c_str() : L"";
}

std::wstring extractJsonError(const JsonObject& obj)
{
	if (obj.HasKey(L"error")) {
		auto ev = obj.GetNamedValue(L"error");
		if (ev.ValueType() == JsonValueType::Object) {
			auto eo = ev.GetObjectW();
			for (auto key : {L"message", L"code", L"type"}) {
				auto text = jsonString(eo, key);
				if (!text.empty()) return text;
			}
		}
		else if (ev.ValueType() == JsonValueType::String) {
			return ev.GetString().c_str();
		}
	}
	const auto message = jsonString(obj, L"message");
	return message.empty() ? jsonString(obj, L"detail") : message;
}

std::wstring parseOpenAiText(const JsonObject& obj)
{
	if (!obj.HasKey(L"choices")) return {};
	auto choices = obj.GetNamedArray(L"choices");
	if (choices.Size() == 0) return {};
	auto c0 = choices.GetObjectAt(0);
	if (c0.HasKey(L"message")) {
		auto msg = c0.GetNamedObject(L"message");
		if (msg.HasKey(L"content")) {
			auto cv = msg.GetNamedValue(L"content");
			if (cv.ValueType() == JsonValueType::String) return cv.GetString().c_str();
			if (cv.ValueType() == JsonValueType::Array) {
				std::wstring out;
				for (auto const& part : cv.GetArray()) {
					if (part.ValueType() != JsonValueType::Object) continue;
					auto po = part.GetObjectW();
					if (po.HasKey(L"text")) out += po.GetNamedString(L"text", L"").c_str();
				}
				return out;
			}
		}
	}
	if (c0.HasKey(L"text")) return c0.GetNamedString(L"text", L"").c_str();
	return {};
}

std::wstring parseResponsesText(const JsonObject& obj)
{
	if (obj.HasKey(L"output_text")) {
		auto v = obj.GetNamedValue(L"output_text");
		if (v.ValueType() == JsonValueType::String) return v.GetString().c_str();
	}
	if (!obj.HasKey(L"output")) return {};
	std::wstring out;
	for (auto const& item : obj.GetNamedArray(L"output")) {
		if (item.ValueType() != JsonValueType::Object) continue;
		auto io = item.GetObjectW();
		if (!io.HasKey(L"content")) continue;
		for (auto const& part : io.GetNamedArray(L"content")) {
			if (part.ValueType() != JsonValueType::Object) continue;
			auto po = part.GetObjectW();
			if (po.HasKey(L"text")) out += po.GetNamedString(L"text", L"").c_str();
		}
	}
	return out;
}

std::wstring parseClaudeText(const JsonObject& obj)
{
	if (!obj.HasKey(L"content")) return {};
	std::wstring out;
	for (auto const& part : obj.GetNamedArray(L"content")) {
		if (part.ValueType() != JsonValueType::Object) continue;
		auto po = part.GetObjectW();
		const std::wstring type = po.GetNamedString(L"type", L"text").c_str();
		if (type == L"thinking") continue;
		if (po.HasKey(L"text")) out += po.GetNamedString(L"text", L"").c_str();
	}
	return out;
}

std::wstring parseGeminiText(const JsonObject& obj)
{
	if (!obj.HasKey(L"candidates")) return {};
	auto cands = obj.GetNamedArray(L"candidates");
	if (cands.Size() == 0) return {};
	auto c0 = cands.GetObjectAt(0);
	if (!c0.HasKey(L"content")) return {};
	auto content = c0.GetNamedObject(L"content");
	if (!content.HasKey(L"parts")) return {};
	std::wstring out;
	for (auto const& part : content.GetNamedArray(L"parts")) {
		if (part.ValueType() != JsonValueType::Object) continue;
		auto po = part.GetObjectW();
		if (po.GetNamedBoolean(L"thought", false)) continue;
		if (po.HasKey(L"text")) out += po.GetNamedString(L"text", L"").c_str();
	}
	return out;
}

std::wstring parseOllamaText(const JsonObject& obj)
{
	if (obj.HasKey(L"message")) {
		auto msg = obj.GetNamedObject(L"message");
		if (msg.HasKey(L"content")) return msg.GetNamedString(L"content", L"").c_str();
	}
	if (obj.HasKey(L"response")) return obj.GetNamedString(L"response", L"").c_str();
	return {};
}

std::wstring requestError(std::wstring message, const Config& cfg)
{
	const auto query = splitUrl(cfg.url).query;
	const auto keyParam = toLower(query).find(L"key=");
	if (keyParam != std::wstring::npos) {
		const auto start = keyParam + 4;
		message = safeError(std::move(message), query.substr(start, query.find(L'&', start) - start));
	}
	return safeError(std::move(message), trim(cfg.key));
}

bool readResponse(const SnowHttp::Response& response, const Config& cfg, JsonObject& object, std::wstring& error)
{
	JsonValue value{ nullptr };
	if (JsonValue::TryParse(winrt::to_hstring(response.body), value) && value.ValueType() == JsonValueType::Object)
		object = value.GetObjectW();
	// A successful Responses API envelope includes `error: null`.
	const bool errorValue = object && object.HasKey(L"error") &&
		object.GetNamedValue(L"error").ValueType() != JsonValueType::Null;
	const bool isResponses = object && resolveFormat(cfg) == L"openai_responses";
	const auto status = isResponses ? jsonString(object, L"status") : L"";
	if (!response.ok || errorValue || status == L"failed" || status == L"cancelled" || status == L"incomplete") {
		std::wstring message = object ? extractJsonError(object) : L"";
		if (message.empty() && status == L"incomplete" && object.HasKey(L"incomplete_details")) {
			const auto details = object.GetNamedValue(L"incomplete_details");
			if (details.ValueType() == JsonValueType::Object) message = jsonString(details.GetObjectW(), L"reason");
		}
		if (message.empty() && !status.empty() && response.ok) message = L"AI 请求状态：" + status;
		if (message.empty()) message = response.error;
		if (!response.ok && response.status) {
			const auto httpStatus = L"HTTP " + std::to_wstring(response.status);
			if (!message.starts_with(httpStatus)) message = message.empty() ? httpStatus : httpStatus + L" · " + message;
		}
		error = message.empty() ? L"AI 接口返回错误" : requestError(std::move(message), cfg);
		return false;
	}
	if (!object) {
		error = L"AI 接口返回的内容不是有效的 JSON 对象";
		return false;
	}
	return true;
}

// 统一执行一次 AI 请求并返回纯文本输出。
bool invokeAi(const Config& cfg, const std::wstring& sysPrompt, const std::wstring& userPrompt,
	std::wstring& outText, std::wstring& outError)
{
	const auto fmt = resolveFormat(cfg);
	ApiTarget target;
	if (!buildTarget(cfg, fmt, false, target, outError)) return false;
	JsonObject root;
	if (fmt != L"gemini" && !target.model.empty())
		root.SetNamedValue(L"model", JsonValue::CreateStringValue(target.model));

	if (fmt == L"gemini") {
		if (!sysPrompt.empty()) {
			JsonObject system, part;
			part.SetNamedValue(L"text", JsonValue::CreateStringValue(sysPrompt));
			JsonArray parts; parts.Append(part);
			system.SetNamedValue(L"parts", parts);
			root.SetNamedValue(L"systemInstruction", system);
		}
		JsonObject content, part;
		part.SetNamedValue(L"text", JsonValue::CreateStringValue(userPrompt));
		JsonArray parts; parts.Append(part);
		content.SetNamedValue(L"role", JsonValue::CreateStringValue(L"user"));
		content.SetNamedValue(L"parts", parts);
		JsonArray contents; contents.Append(content);
		root.SetNamedValue(L"contents", contents);
	}
	else if (fmt == L"openai_responses") {
		if (!sysPrompt.empty()) root.SetNamedValue(L"instructions", JsonValue::CreateStringValue(sysPrompt));
		root.SetNamedValue(L"input", JsonValue::CreateStringValue(userPrompt));
	}
	else {
		const bool claude = fmt == L"claude";
		const bool ollama = fmt == L"ollama";
		if (claude) {
			root.SetNamedValue(L"max_tokens", JsonValue::CreateNumberValue(4096));
			if (!sysPrompt.empty()) root.SetNamedValue(L"system", JsonValue::CreateStringValue(sysPrompt));
		}
		if (ollama) root.SetNamedValue(L"stream", JsonValue::CreateBooleanValue(false));
		if (ollama && endsWithI(urlPath(splitUrl(target.url).base), L"/api/generate")) {
			if (!sysPrompt.empty()) root.SetNamedValue(L"system", JsonValue::CreateStringValue(sysPrompt));
			root.SetNamedValue(L"prompt", JsonValue::CreateStringValue(userPrompt));
		}
		else {
			JsonArray messages;
			auto append = [&messages](const wchar_t* role, const std::wstring& text) {
				JsonObject message;
				message.SetNamedValue(L"role", JsonValue::CreateStringValue(role));
				message.SetNamedValue(L"content", JsonValue::CreateStringValue(text));
				messages.Append(message);
			};
			if (!claude && !sysPrompt.empty()) append(L"system", sysPrompt);
			append(L"user", userPrompt);
			root.SetNamedValue(L"messages", messages);
		}
	}

	const auto response = SnowHttp::post(target.url, winrt::to_string(root.Stringify()),
		L"application/json", target.headers, kAiTimeoutSec);
	JsonObject obj{ nullptr };
	if (!readResponse(response, cfg, obj, outError)) return false;

	std::wstring text;
	if (fmt == L"claude") text = parseClaudeText(obj);
	else if (fmt == L"gemini") text = parseGeminiText(obj);
	else if (fmt == L"openai_responses") text = parseResponsesText(obj);
	else if (fmt == L"ollama") text = parseOllamaText(obj);
	else text = parseOpenAiText(obj);
	outText = stripThinkAndFences(text);
	if (outText.empty()) {
		outError = L"AI 返回了空译文";
		return false;
	}
	return true;
}

bool parseJsonStringArray(const std::wstring& raw, size_t expectedCount, std::vector<std::wstring>& out)
{
	const std::wstring text = stripThinkAndFences(raw);
	size_t start = 0, depth = 0;
	bool quoted = false, escaped = false;
	for (size_t pos = 0; pos < text.size(); ++pos) {
		const wchar_t ch = text[pos];
		if (quoted) {
			if (escaped) escaped = false;
			else if (ch == L'\\') escaped = true;
			else if (ch == L'"') quoted = false;
			continue;
		}
		if (ch == L'"' && depth) quoted = true;
		else if (ch == L'[') {
			if (depth++ == 0) start = pos;
		}
		else if (ch == L']' && depth && --depth == 0) {
			JsonArray array{ nullptr };
			if (!JsonArray::TryParse(winrt::hstring(text.substr(start, pos - start + 1)), array)
				|| array.Size() != expectedCount) continue;
			std::vector<std::wstring> lines;
			lines.reserve(expectedCount);
			for (const auto& value : array) {
				if (value.ValueType() == JsonValueType::String) lines.emplace_back(value.GetString().c_str());
				else if (value.ValueType() == JsonValueType::Number) {
					char digits[32];
					const auto [end, ec] = std::to_chars(digits, digits + sizeof(digits), value.GetNumber());
					if (ec != std::errc{}) break;
					lines.emplace_back(digits, end);
				}
				else break;
			}
			if (lines.size() == expectedCount) {
				out = std::move(lines);
				return true;
			}
		}
	}
	return false;
}

} // namespace

Config currentConfig()
{
	Config c;
	if (auto* s = Setting::get()) {
		c.format = s->getAiTranslateFormat();
		c.url = s->getAiTranslateUrl();
		c.key = s->getAiTranslateKey();
		c.model = s->getAiTranslateModel();
		c.prompt = s->getAiTranslatePrompt();
	}
	return c;
}

bool isConfigured(const Config& cfg)
{
	ApiTarget target;
	std::wstring error;
	return buildTarget(cfg, resolveFormat(cfg), false, target, error);
}

bool isConfigured()
{
	return isConfigured(currentConfig());
}

std::wstring resolveFormat(const Config& cfg)
{
	const auto format = toLower(trim(cfg.format));
	if (!format.empty() && format != L"auto") return format;
	const auto url = splitUrl(cfg.url);
	const auto path = toLower(urlPath(url.base));
	const auto authority = toLower(url.base.substr(0, url.base.size() - path.size()));
	const auto key = trim(cfg.key);
	const auto model = toLower(trim(cfg.model));
	if (path.ends_with(L"/responses")) return L"openai_responses";
	if (authority.ends_with(L".openai.azure.com") || authority.ends_with(L".services.ai.azure.com")
		|| path.find(L"/openai/deployments/") != std::wstring::npos) return L"azure";
	if (path.ends_with(L"/chat/completions") || path.ends_with(L"/openai")) return L"openai";
	if (path.ends_with(L"/api/chat") || path.ends_with(L"/api/generate") || path.ends_with(L"/api/tags")
		|| authority.ends_with(L":11434")) return L"ollama";
	if (path.ends_with(L"/messages") || authority.ends_with(L"//api.anthropic.com")) return L"claude";
	if (authority.ends_with(L"//generativelanguage.googleapis.com") || path.ends_with(L":generatecontent")) return L"gemini";
	if (key.starts_with(L"sk-ant-") || (url.base.empty() && model.starts_with(L"claude"))) return L"claude";
	if (key.starts_with(L"AIza") || (url.base.empty() && model.starts_with(L"gemini"))) return L"gemini";
	return L"openai";
}

void fetchModels(const Config& cfg, std::function<void(ModelListResult)> cb)
{
	std::thread([cfg, cb = std::move(cb)]() {
		ModelListResult result;
		try {
			const RequestApartment apartment;
			const auto format = resolveFormat(cfg);
			const bool gemini = format == L"gemini";
			const bool ollama = format == L"ollama";
			ApiTarget target;
			if (buildTarget(cfg, format, true, target, result.error)) {
				const auto response = SnowHttp::get(target.url, target.headers, kModelListTimeoutSec);
				JsonObject object{ nullptr };
				if (readResponse(response, cfg, object, result.error)) {
					const auto items = object.GetNamedArray(gemini || ollama ? L"models" : L"data", nullptr);
					if (items) for (const auto& item : items) {
						if (item.ValueType() != JsonValueType::Object) continue;
						const auto entry = item.GetObjectW();
						std::wstring id = entry.GetNamedString(gemini || ollama ? L"name" : L"id", L"").c_str();
						if (ollama && id.empty()) id = entry.GetNamedString(L"model", L"").c_str();
						if (gemini) {
							const auto methods = entry.GetNamedArray(L"supportedGenerationMethods", nullptr);
							if (methods && std::none_of(methods.begin(), methods.end(), [](const IJsonValue& method) {
								return method.ValueType() == JsonValueType::String && method.GetString() == L"generateContent";
							})) continue;
							if (id.starts_with(L"models/")) id.erase(0, 7);
						}
						if (!id.empty()) result.models.push_back(std::move(id));
					}
					std::sort(result.models.begin(), result.models.end());
					result.models.erase(std::unique(result.models.begin(), result.models.end()), result.models.end());
					if (!items) result.error = L"模型列表的返回格式不匹配，请确认接口格式和 API 地址";
					else if (result.models.empty()) result.error = L"接口未返回可用模型，请手动填写模型名称";
				}
			}
		}
		catch (const winrt::hresult_error& error) {
			result.models.clear();
			result.error = requestError(error.message().c_str(), cfg);
		}
		if (cb) cb(std::move(result));
	}).detach();
}

TranslateResult translateSync(const TranslateRequest& req, const Config& cfg)
try {
	TranslateResult r;
	r.providerUsed = TranslateProvider::Ai;
	if (req.text.empty()) {
		r.ok = true;
		return r;
	}
	const RequestApartment apartment;
	const std::wstring tgt = langDisplayName(req.targetLang);
	const std::wstring custom = trim(cfg.prompt);
	std::wstring sysPrompt = L"You are a professional translator. Translate the user's text into " + tgt
		+ L". Output ONLY the translation without any explanation, quotes, or extra commentary. Preserve line breaks.";
	if (!custom.empty()) sysPrompt += L"\nAdditional instruction: " + custom;
	r.ok = invokeAi(cfg, sysPrompt, req.text, r.text, r.error);
	return r;
}
catch (const winrt::hresult_error& error) {
	TranslateResult r;
	r.providerUsed = TranslateProvider::Ai;
	r.error = requestError(error.message().c_str(), cfg);
	return r;
}

TranslateResult translateSync(const TranslateRequest& req)
try {
	const RequestApartment apartment;
	return translateSync(req, currentConfig());
}
catch (const winrt::hresult_error& error) {
	TranslateResult r;
	r.providerUsed = TranslateProvider::Ai;
	r.error = safeError(error.message().c_str(), L"");
	return r;
}

bool translateBatchSync(const std::vector<std::wstring>& segments,
	const TranslateRequest& base,
	std::vector<std::wstring>& outLines,
	std::wstring& outError,
	bool& outMismatch)
try {
	outMismatch = false;
	outLines.clear();
	if (segments.empty()) return true;
	const RequestApartment apartment;
	const Config cfg = currentConfig();
	const std::wstring tgt = langDisplayName(base.targetLang);
	const std::wstring custom = trim(cfg.prompt);

	JsonArray inputArr;
	for (const auto& seg : segments) inputArr.Append(JsonValue::CreateStringValue(seg));

	std::wstring sysPrompt =
		L"You are a precise OCR overlay translator. Translate every string in the input JSON array into " + tgt + L". "
		L"The strings represent consecutive visual text lines from a screenshot (lines may belong to the same sentence or separate UI items). "
		L"Return ONLY a valid JSON array of strings with the EXACT SAME number of elements (" + std::to_wstring(segments.size()) + L"), "
		L"mapping 1-to-1 so each translated element fits cleanly over its original line position. "
		L"Do NOT merge, split, skip, or add items, and do NOT include markdown fences or explanations.";
	if (!custom.empty()) sysPrompt += L"\nAdditional instruction: " + custom;

	std::wstring raw;
	try {
		if (!invokeAi(cfg, sysPrompt, inputArr.Stringify().c_str(), raw, outError)) return false;
	}
	catch (const winrt::hresult_error& error) {
		outError = requestError(error.message().c_str(), cfg);
		return false;
	}
	if (parseJsonStringArray(raw, segments.size(), outLines)) return true;

	// 兜底按换行拆一次（部分模型忽略 JSON 数组但老实输出了 N 行）。
	std::vector<std::wstring> byLine;
	size_t start = 0;
	for (size_t pos = 0; pos <= raw.size(); ++pos) {
		if (pos != raw.size() && raw[pos] != L'\n') continue;
		std::wstring line = raw.substr(start, pos - start);
		if (!line.empty() && line.back() == L'\r') line.pop_back();
		byLine.push_back(std::move(line));
		start = pos + 1;
	}
	if (byLine.size() == segments.size()) {
		outLines = std::move(byLine);
		return true;
	}

	outMismatch = true;
	outError = L"AI 返回行数与原文不匹配";
	return false;
}
catch (const winrt::hresult_error& error) {
	outError = safeError(error.message().c_str(), L"");
	return false;
}

void testConnection(const Config& cfg, std::function<void(bool ok, const std::wstring& message)> cb)
{
	std::thread([cfg, cb]() {
		const auto t0 = std::chrono::steady_clock::now();
		TranslateRequest req;
		req.text = L"Hello";
		req.sourceLang = L"en";
		req.targetLang = L"zh-CN";
		req.provider = TranslateProvider::Ai;
		auto res = translateSync(req, cfg);
		const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(
			std::chrono::steady_clock::now() - t0).count();
		if (res.ok) {
			const std::wstring fmt = resolveFormat(cfg);
			if (cb) cb(true, L"连接成功 (" + fmt + L" · " + std::to_wstring(ms) + L"ms)");
		}
		else {
			if (cb) cb(false, res.error.empty() ? L"连接失败" : res.error);
		}
	}).detach();
}

} // namespace AiTranslate
