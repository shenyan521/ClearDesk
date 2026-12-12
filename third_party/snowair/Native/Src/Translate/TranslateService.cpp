#include "pch.h"
#include "TranslateService.h"
#include "TranslateLangs.h"
#include "FreeWebTranslate.h"
#include "BergamotEngine.h"
#include "AiTranslate.h"
#include "../Net/HttpClient.h"
#include "../Setting.h"
#include <atomic>
#include <thread>
#include <algorithm>
#include <future>

TranslateService& TranslateService::instance()
{
	static TranslateService inst;
	return inst;
}

std::wstring TranslateService::resolveProvider(const std::wstring& preferred)
{
	std::wstring p = preferred;
	if (p.empty()) {
		if (auto* st = Setting::get()) p = st->getTranslateProvider();
	}
	return TranslateProvider::normalize(p);
}

TranslateResult TranslateService::translateOnce(const TranslateRequest& req)
{
	const std::wstring p = resolveProvider(req.provider);
	if (p == TranslateProvider::Ai)
		return AiTranslate::translateSync(req);
	if (p == TranslateProvider::Offline) {
		if (!TranslateLangs::isZhScriptPair(req.sourceLang, req.targetLang))
			return BergamotEngine::translateSync(req);
		TranslateResult result;
		result.providerUsed = p;
		result.detectedSourceLang = req.sourceLang;
		const DWORD flags = TranslateLangs::baseCode(req.targetLang) == L"zh_hant"
			? LCMAP_TRADITIONAL_CHINESE : LCMAP_SIMPLIFIED_CHINESE;
		const int length = static_cast<int>(req.text.size());
		const int needed = LCMapStringEx(L"zh-CN", flags, req.text.data(), length, nullptr, 0, nullptr, nullptr, 0);
		if (needed > 0) {
			result.text.resize(needed);
			result.ok = LCMapStringEx(L"zh-CN", flags, req.text.data(), length,
				result.text.data(), needed, nullptr, nullptr, 0) == needed;
		}
		return result;
	}

	// 在线引擎是异步回调，这里同步等它回来（调用方本来就在工作线程上）
	std::promise<TranslateResult> prom;
	auto fut = prom.get_future();
	FreeWebTranslate::translate(req, [&prom](const TranslateResult& tr) { prom.set_value(tr); });
	return fut.get();
}

TranslateResult TranslateService::runChain(const TranslateRequest& base, std::vector<std::wstring>& chain)
{
	if (base.text.empty()) {
		TranslateResult r;
		r.ok = true;
		r.providerUsed = resolveProvider(base.provider);
		return r;
	}
	TranslateResult last;
	for (size_t i = 0; i < chain.size(); i++) {
		if (SnowHttp::isShuttingDown()) {
			last.ok = false;
			last.error = L"翻译已取消";
			return last;
		}
		TranslateRequest r = base;
		r.provider = chain[i];
		auto res = translateOnce(r);
		if (res.ok) {
			// 命中的服务提到链首：多段翻译时后续分段直接用它，不再从头逐级试
			std::rotate(chain.begin(), chain.begin() + i, chain.begin() + i + 1);
			return res;
		}
		last = res;
	}
	return last;
}

void TranslateService::translate(const TranslateRequest& req, TranslateCallback cb)
{
	if (req.text.empty()) {
		TranslateResult out;
		out.ok = true;
		out.providerUsed = resolveProvider(req.provider);
		if (cb) cb(out);
		return;
	}
	translateSegments(std::vector<std::wstring>{ req.text }, req, cb);
}

void TranslateService::translateSegments(const std::vector<std::wstring>& segments,
	const TranslateRequest& base, TranslateCallback cb, bool runInBackground)
{
	if (segments.empty()) {
		TranslateResult r;
		r.ok = true;
		r.providerUsed = resolveProvider(base.provider);
		if (cb && !SnowHttp::isShuttingDown()) cb(r);
		return;
	}

	auto work = [segments, base, cb]() {
		// 先按**整段文本**定"整块"方向（比分段各自判更准）：源是 auto 就检测补上；
		// 整块已经是目标语时自动换向（治"选中的英文配目标 en，等于没翻"的老问题）。
		std::wstring joined;
		for (auto& s : segments) {
			if (!joined.empty()) joined += L'\n';
			joined += s;
		}
		const bool srcAuto = base.sourceLang.empty()
			|| _wcsicmp(base.sourceLang.c_str(), L"auto") == 0;
		TranslateRequest req = base;
		TranslateLangs::resolveDirection(req.sourceLang, req.targetLang, joined);
		const bool convertScript = TranslateLangs::isZhScriptPair(req.sourceLang, req.targetLang);

		// Never send the same source text to a provider the user did not select.
		req.provider = resolveProvider(base.provider);
		if (!TranslateProvider::known(req.provider)) {
			TranslateResult failure;
			failure.error = L"请重新选择翻译服务";
			if (cb) cb(failure);
			return;
		}
		std::vector<std::wstring> chain{req.provider};

		TranslateResult r;
		r.ok = true;
		r.providerUsed = req.provider;
		size_t okCount = 0;
		std::wstring lastErr;
		enum class LineAction { Keep, Translate };
		struct LinePlan {
			LineAction action{ LineAction::Translate };
			std::wstring sourceLang;
		};
		std::vector<LinePlan> plans(segments.size());
		for (size_t i = 0; i < segments.size(); i++) {
			// 已是目标语的行原样保留，不送翻译。
			if (!convertScript && TranslateLangs::isSameLang(req.targetLang, segments[i])) {
				plans[i].action = LineAction::Keep;
				okCount++;
				continue;
			}
			LinePlan& plan = plans[i];
			plan.sourceLang = req.sourceLang;
			// 自动检测时按行定源语；显式指定源语时尊重用户设置。
			const bool hasHan = TranslateLangs::countScripts(segments[i]).han > 0;
			if (srcAuto) {
				const std::wstring detected = TranslateLangs::detect(segments[i]);
				if (!detected.empty()) plan.sourceLang = detected;
				if (!detected.empty() && !hasHan
					&& _wcsicmp(detected.c_str(), req.targetLang.c_str()) == 0) {
					plan.action = LineAction::Keep;
					okCount++;
					continue;
				}
			}
			// 拉丁字母占多、又夹汉字的行会被判成 en；目标也是 en 时按中文处理。
			if (srcAuto && hasHan && _wcsicmp(plan.sourceLang.c_str(), req.targetLang.c_str()) == 0)
				plan.sourceLang = L"zh-CN";
		}

		auto translated = segments;

		// Batch failures retain the source; never fan out into additional paid calls.
		if (_wcsicmp(r.providerUsed.c_str(), TranslateProvider::Ai) == 0) {
			std::vector<size_t> todoIdx;
			for (size_t i = 0; i < segments.size(); ++i)
				if (plans[i].action == LineAction::Translate) todoIdx.push_back(i);

			if (!todoIdx.empty()) {
				constexpr size_t kAiChunkSize = 40;
				for (size_t c0 = 0; c0 < todoIdx.size(); c0 += kAiChunkSize) {
					if (SnowHttp::isShuttingDown()) {
						if (lastErr.empty()) lastErr = L"翻译已取消";
						break;
					}
					const size_t c1 = std::min<size_t>(todoIdx.size(), c0 + kAiChunkSize);
					std::vector<std::wstring> batchSegs;
					batchSegs.reserve(c1 - c0);
					for (size_t k = c0; k < c1; ++k) batchSegs.push_back(segments[todoIdx[k]]);

					std::vector<std::wstring> outLines;
					std::wstring err;
					bool mismatch = false;
					if (AiTranslate::translateBatchSync(batchSegs, req, outLines, err, mismatch)) {
						for (size_t k = c0; k < c1; ++k)
							translated[todoIdx[k]] = std::move(outLines[k - c0]);
						okCount += (c1 - c0);
					}
					else {
						lastErr = err.empty() ? L"AI 翻译失败，请重试" : err;
						break;
					}
				}
			}
		}
		else {
			for (size_t i = 0; i < segments.size();) {
				if (SnowHttp::isShuttingDown()) {
					if (lastErr.empty()) lastErr = L"翻译已取消";
					break;
				}
				if (plans[i].action == LineAction::Keep) {
					i++;
					continue;
				}
				// 连续的、同源语的行合成一批；批量失败或行数对不上时并发逐行。
				size_t end = i;
				size_t chars = 0;
				while (end < segments.size() && plans[end].action == LineAction::Translate
					&& plans[end].sourceLang == plans[i].sourceLang && end - i < 20) {
					if (end > i && chars + segments[end].size() > 4000) break;
					chars += segments[end].size();
					end++;
				}

				bool batched = false;
				if (end - i > 1) {
					std::wstring text;
					for (size_t k = i; k < end; k++) {
						if (!text.empty()) text += L'\n';
						text += segments[k];
					}
					TranslateRequest one = req;
					one.sourceLang = plans[i].sourceLang;
					one.text = text;
					auto tr = runChain(one, chain);
					if (tr.ok) {
						std::vector<std::wstring> lines;
						size_t start = 0;
						for (size_t pos = 0; pos <= tr.text.size(); pos++) {
							if (pos != tr.text.size() && tr.text[pos] != L'\n') continue;
							std::wstring line = tr.text.substr(start, pos - start);
							if (!line.empty() && line.back() == L'\r') line.pop_back();
							lines.push_back(std::move(line));
							start = pos + 1;
						}
						if (lines.size() == end - i) {
							for (size_t k = i; k < end; k++) translated[k] = std::move(lines[k - i]);
							okCount += end - i;
							r.providerUsed = tr.providerUsed;
							batched = true;
						}
					}
				}
				if (!batched) {
					const size_t count = end - i;
					if (count == 1) {
						TranslateRequest one = req;
						one.sourceLang = plans[i].sourceLang;
						one.text = segments[i];
						auto tr = runChain(one, chain);
						if (tr.ok) {
							translated[i] = tr.text;
							r.providerUsed = tr.providerUsed;
							okCount++;
						}
						else {
							translated[i] = segments[i];
							if (lastErr.empty()) lastErr = tr.error.empty() ? L"未知错误" : tr.error;
						}
					}
					else {
						// 先用第一行探路确定可用服务（避免多个线程同时在失效服务上重试），
						// 再对剩余行并发请求（最多 6 个并发连接），把 N 次串行 RTT 压成 ~1 次 RTT。
						TranslateRequest probe = req;
						probe.sourceLang = plans[i].sourceLang;
						probe.text = segments[i];
						auto probeRes = runChain(probe, chain);
						if (probeRes.ok) {
							translated[i] = std::move(probeRes.text);
							r.providerUsed = probeRes.providerUsed;
							okCount++;
						}
						else {
							translated[i] = segments[i];
							if (lastErr.empty()) lastErr = probeRes.error.empty() ? L"未知错误" : probeRes.error;
						}

						const size_t rem = count - 1;
						std::vector<TranslateResult> results(rem);
						const size_t workers = std::min<size_t>(6, rem);
						std::atomic<size_t> cursor{ 0 };
						std::vector<std::thread> pool;
						pool.reserve(workers);
						for (size_t w = 0; w < workers; ++w) {
							pool.emplace_back([&, chain]() {
								try { winrt::init_apartment(winrt::apartment_type::multi_threaded); } catch (...) {}
								std::vector<std::wstring> localChain = chain;
								for (;;) {
									if (SnowHttp::isShuttingDown()) break;
									const size_t pos = cursor.fetch_add(1);
									if (pos >= rem) break;
									const size_t idx = i + 1 + pos;
									TranslateRequest one = req;
									one.sourceLang = plans[idx].sourceLang;
									one.text = segments[idx];
									results[pos] = runChain(one, localChain);
								}
							});
						}
						for (auto& t : pool) t.join();
						for (size_t pos = 0; pos < rem; ++pos) {
							const size_t idx = i + 1 + pos;
							if (results[pos].ok) {
								translated[idx] = std::move(results[pos].text);
								r.providerUsed = results[pos].providerUsed;
								okCount++;
							}
							else {
								translated[idx] = segments[idx];
								if (lastErr.empty()) lastErr = results[pos].error.empty() ? L"未知错误" : results[pos].error;
							}
						}
					}
				}
				i = end;
			}
		}

		for (size_t i = 0; i < segments.size(); i++) {
			std::wstring line = std::move(translated[i]);
			// 每段译文只占一行，调用方按 '\n' 与识别框一一对应。
			for (auto& c : line) {
				if (c == L'\r' || c == L'\n') c = L' ';
			}
			if (i) r.text += L'\n';
			r.text += line;
		}
		// 全失败 → 报失败（面板退回显示原文 + 红条）；部分失败 → 出结果，另给个提示
		if (okCount == 0) {
			r.ok = false;
			r.error = lastErr;
		}
		else if (!lastErr.empty()) {
			r.partial = true;
			r.error = lastErr;
		}
		if (cb && !SnowHttp::isShuttingDown()) cb(r);
	};
	if (runInBackground) std::thread(std::move(work)).detach();
	else work();
}
