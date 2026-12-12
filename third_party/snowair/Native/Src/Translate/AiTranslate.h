#pragma once
#include "TranslateTypes.h"
#include <functional>
#include <string>
#include <vector>

namespace AiTranslate {

struct Config {
	std::wstring format;   // auto / openai / openai_responses / claude / gemini / azure / ollama
	std::wstring url;
	std::wstring key;
	std::wstring model;
	std::wstring prompt;
};

Config currentConfig();
bool isConfigured();
bool isConfigured(const Config& cfg);

// 根据用户选择的格式与 URL/Key/Model 解析实际请求格式
std::wstring resolveFormat(const Config& cfg);

// 单段文本翻译（快捷翻译 / 单行兜底）
TranslateResult translateSync(const TranslateRequest& req);
TranslateResult translateSync(const TranslateRequest& req, const Config& cfg);

// 批量按行翻译：一次 AI 请求翻译多行，严格返回与 segments 等长的译文向量。
// 若返回 false，outMismatch=true 表示模型返回行数不匹配（可回退并发逐行），否则为配置/网络/鉴权错误。
bool translateBatchSync(const std::vector<std::wstring>& segments,
	const TranslateRequest& base,
	std::vector<std::wstring>& outLines,
	std::wstring& outError,
	bool& outMismatch);

struct ModelListResult {
	std::vector<std::wstring> models;
	std::wstring error;
};

void fetchModels(const Config& cfg, std::function<void(ModelListResult)> cb);

// 测试连接：发一条极短翻译请求并报告延迟或错误
void testConnection(const Config& cfg, std::function<void(bool ok, const std::wstring& message)> cb);

} // namespace AiTranslate
