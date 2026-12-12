#include "pch.h"
#include "ToolOcrSide.h"
#include <include/InputCoordinates.h>
#include <climits>
#include <limits>
#include "../App.h"
#include "../Lang.h"
#include "ToolbarChrome.h"

namespace {
	float measureWrappedLineHeight(const std::wstring& text, float maxWLogical, float dpi,
		float fontLogical, float minHLogical)
	{
		if (text.empty() || dpi <= 0.f) return minHLogical;
		auto* d2d = Ling::D2D::getNoDevice();
		if (!d2d || !d2d->dwriteFactory) return minHLogical;
		auto* fmt = d2d->getTextFormat(L"");
		if (!fmt) return minHLogical;
		const float maxWPx = std::max(1.f, maxWLogical * dpi);
		Microsoft::WRL::ComPtr<IDWriteTextLayout> tl;
		if (FAILED(d2d->dwriteFactory->CreateTextLayout(
				text.data(), static_cast<UINT32>(text.size()),
				fmt, maxWPx, FLT_MAX, tl.GetAddressOf())) || !tl)
			return minHLogical;
		tl->SetFontSize(fontLogical * dpi, { 0, INT_MAX });
		DWRITE_TEXT_METRICS m{};
		if (FAILED(tl->GetMetrics(&m))) return minHLogical;
		const float hLogical = std::ceil(m.height + 2.f * dpi) / dpi;
		return std::max(minHLogical, hLogical);
	}
}

ToolOcrSide::ToolOcrSide(const std::vector<BYTE>& pixels, int imgW, int imgH, float dpi)
	: imgW_(std::max(1, imgW)), imgH_(std::max(1, imgH))
{
	this->dpi = (dpi > 0.f) ? dpi : 1.f;
	App::createBitmapFromBGRA(imgW_, imgH_, pixels, bitmap_.GetAddressOf());

	onMouseDown.add([this](POINT pos, bool isRight) {
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock()) return;
		if (isRight) {
			auto fn = onDismiss_;
			if (fn) {
				if (auto* app = Ling::App::get()) {
					app->dq.TryEnqueue([weak, fn = std::move(fn)]() {
						if (weak.lock()) fn();
					});
				}
				else {
					fn();
				}
			}
			return;
		}
		if (!scroller_ || boxes_.empty()) return;
		if (!scroller_->isPosInContent(pos)) {
			if (!scroller_->isPosIn(pos) && (a_.line >= 0 || b_.line >= 0)) {
				clearSel();
				refresh();
			}
			return;
		}
		const Pt p = hit(pos);
		if (p.line < 0) return;
		dragging_ = true;
		moved_ = false;
		downPt_ = pos;
		a_ = b_ = p;
		if (hwnd) SetCapture(hwnd);
		applySel();
		refresh();
	});
	onMouseMove.add([this](POINT pos) {
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock() || !dragging_) return;
		if (pos.x == INT_MAX || pos.y == INT_MAX) return;
		if (!hwnd || GetCapture() != hwnd) {
			stopDragging();
			return;
		}
		if (std::abs(pos.x - downPt_.x) > 2 || std::abs(pos.y - downPt_.y) > 2) moved_ = true;
		const Pt p = hit(pos);
		if (p.line < 0) return;
		b_ = p;
		applySel();
		refresh();
	});
	onMouseUp.add([this](POINT, bool isRight) {
		if (isRight) return;
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock() || !dragging_) return;
		stopDragging();
		std::wstring text;
		if (moved_) text = selText();
		else if (a_.line >= 0 && a_.line < (int)lines_.size()) {
			// 单击 = 复制整行，并把整行高亮出来
			text = lines_[(size_t)a_.line];
			a_.index = 0;
			b_ = a_;
			b_.index = (int)text.size();
			applySel();
		}
		if (!text.empty() && copyText(text) && weak.lock()) showCopied();
		if (weak.lock()) refresh();
	});
	onCaptureLost.add([this]() {
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock()) return;
		dragging_ = false;
		moved_ = false;
	});
	onDpiChanged.add([this]() {
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock() || !hwnd || !body) return;
		rebuild();
		refresh();
	});
	onDestroy.add([this]() {
		auto weak = std::weak_ptr<bool>(alive_);
		if (weak.lock()) {
			killTimer(kToastTimerId);
			dragging_ = false;
			moved_ = false;
		}
		alive_.reset();
		onDismiss_ = nullptr;
		hwnd = nullptr;
	});
	onTimer.add([this](UINT id) {
		auto weak = std::weak_ptr<bool>(alive_);
		if (!weak.lock() || !hwnd || id != kToastTimerId) return;
		killTimer(kToastTimerId);
		if (toast_) toast_->hide();
		refresh();
	});
}

ToolOcrSide::~ToolOcrSide()
{
	alive_.reset();
	onDismiss_ = nullptr;
	if (hwnd) {
		killTimer(kToastTimerId);
		if (GetCapture() == hwnd) ReleaseCapture();
		close();
		hwnd = nullptr;
	}
}

void ToolOcrSide::onCreated()
{
	body->setBg(0xFFFFFFFF);
	body->setBorderRadius(8.f);
	body->setBorder(1.f, 0xE3E6EAFF);

	// 原图按面板内宽等比缩放，最高 kImgMaxH
	const float innerW = kPanelW - kPad * 2.f;
	float drawH = 0.f;
	if (bitmap_) {
		drawH = std::min((float)imgH_ * innerW / (float)imgW_, kImgMaxH);
	}
	imgH_px_ = drawH;
	textTop_ = kPad + (imgH_px_ > 0.f ? imgH_px_ + kPad : 0.f);

	if (imgH_px_ > 0.f) {
		canvas_ = body->makeChild<Ling::Canvas>();
		canvas_->enableSwapChain();
		canvas_->setPositionType(Ling::Position::Absolute);
		canvas_->setPosition(Ling::Edge::Left, kPad);
		canvas_->setPosition(Ling::Edge::Top, kPad);
		canvas_->setSize(innerW, imgH_px_);
	}

	scroller_ = body->makeChild<Ling::ScrollerBox>();
	scroller_->setPositionType(Ling::Position::Absolute);
	scroller_->setPosition(Ling::Edge::Left, kPad);
	scroller_->setPosition(Ling::Edge::Top, textTop_);
	scroller_->setSize(innerW, kLineH);
	scroller_->content->setFlexShrink(0.f);

	toast_ = body->makeChild<Ling::Node>();
	toast_->setPositionType(Ling::Position::Absolute);
	toast_->setPosition(Ling::Edge::Bottom, 10.f);
	toast_->setPosition(Ling::Edge::Left, kPanelW / 2.f - 40.f);
	toast_->setSize(80.f, 26.f);
	toast_->setBg(0x1F2329E6);
	toast_->setBorderRadius(13.f);
	toast_->setAlignItems(Ling::Align::Center);
	toast_->setJustifyContent(Ling::Justify::Center);
	toastLabel_ = toast_->makeChild<Ling::Label>();
	toastLabel_->setFontSize(12.f);
	toastLabel_->setColor(0xFFFFFFFF);
	toastLabel_->setText(Lang::get(L"ocr.copied"));
	toast_->hide();

	rebuild();
}

void ToolOcrSide::setLines(const std::vector<std::wstring>& lines)
{
	lines_ = lines;
	if (hwnd && body) { rebuild(); refresh(); }
}

void ToolOcrSide::stopDragging()
{
	dragging_ = false;
	if (hwnd && GetCapture() == hwnd) ReleaseCapture();
}

void ToolOcrSide::rebuild()
{
	if (!body || !scroller_ || !scroller_->content) return;
	stopDragging();
	clearSel();
	scroller_->content->removeAllChildren();
	boxes_.clear();
	scroller_->scrollTo(0.f);

	const float innerW = kPanelW - kPad * 2.f;
	const float safeDpi = (this->dpi > 0.f) ? this->dpi : 1.f;
	std::vector<float> lineHeights;
	lineHeights.reserve(lines_.size());
	float contentH = 0.f;
	for (const auto& t : lines_) {
		const float lh = measureWrappedLineHeight(t, innerW, safeDpi, kFont, kLineH);
		lineHeights.push_back(lh);
		contentH += lh;
	}
	const bool needScroll = contentH > kTextMaxH;
	const float textW = needScroll ? std::max(40.f, innerW - kScrollReserve) : innerW;
	if (needScroll) {
		contentH = 0.f;
		for (size_t i = 0; i < lines_.size(); ++i) {
			lineHeights[i] = measureWrappedLineHeight(lines_[i], textW, safeDpi, kFont, kLineH);
			contentH += lineHeights[i];
		}
	}

	const float viewH = lines_.empty() ? kLineH : std::min(std::max(contentH, kLineH), kTextMaxH);
	scroller_->setPosition(Ling::Edge::Top, textTop_);
	scroller_->setSize(innerW, viewH);
	scroller_->content->setSize(textW, contentH);

	float curTop = 0.f;
	for (size_t i = 0; i < lines_.size(); ++i) {
		const float lh = lineHeights[i];
		auto* box = scroller_->content->makeChild<Ling::TextBox>();
		box->setPositionType(Ling::Position::Absolute);
		box->setPosition(Ling::Edge::Left, 0.f);
		box->setPosition(Ling::Edge::Top, curTop);
		box->setSize(textW, lh);
		box->setPadding(0.f);
		box->setScrollBarVisible(false);
		box->setFontSize(kFont);
		box->setColor(0x1F2329FF);
		box->setBg(0);
		box->setSelectionBgColor(0x1890FFFF);
		box->setSelectionTextColor(0xFFFFFFFF);
		box->setMouseSelectionEnabled(false);   // 选区由本类统一接管（可跨行）
		box->setText(lines_[i]);
		boxes_.push_back(box);
		curTop += lh;
	}

	setSize(kPanelW, textTop_ + viewH + kPad + 36.f);   // 底部留给「已复制」提示
	if (toast_) body->bringToFront(toast_);
}

void ToolOcrSide::layout()
{
	Ling::WinBase::layout();
	if (!canvas_ || !bitmap_) return;
	auto* ctx = canvas_->startPaint();
	if (!ctx) return;
	ctx->Clear(D2D1::ColorF(0.96f, 0.965f, 0.97f));   // 原图区浅灰底，图片比例不满时留白不刺眼
	// 等比放进画布，居中
	const float cw = canvas_->w, ch = canvas_->h;
	const float s = std::min(cw / imgW_, ch / imgH_);
	const float dw = imgW_ * s, dh = imgH_ * s;
	const float ox = (cw - dw) / 2.f, oy = (ch - dh) / 2.f;
	ctx->DrawBitmap(bitmap_.Get(), D2D1::RectF(ox, oy, ox + dw, oy + dh), 1.f,
		D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC);
	canvas_->finishPaint();
}

void ToolOcrSide::placeBeside(const RECT& sel)
{
	const RECT wa = ToolbarChrome::workAreaNear(sel);
	const int gap = (int)std::lround(8.f * dpi);
	const int winW = (int)std::lround(w);
	const int winH = (int)std::lround(h);
	int px = (int)sel.right + gap;
	if (px + winW > (int)wa.right) {
		px = (int)sel.left - gap - winW;
		if (px < (int)wa.left) px = (int)wa.right - winW;   // 两边都放不下：贴屏幕右缘，允许压住选区
	}
	int py = (int)sel.top;
	px = std::clamp(px, (int)wa.left, std::max((int)wa.left, (int)wa.right - winW));
	py = std::clamp(py, (int)wa.top, std::max((int)wa.top, (int)wa.bottom - winH));
	setPosition(px, py);
}

ToolOcrSide::Pt ToolOcrSide::hit(POINT p) const
{
	Pt r;
	if (boxes_.empty() || !scroller_ || !scroller_->content) return r;
	const float topEdge = scroller_->y;
	const float botEdge = scroller_->y + scroller_->h;
	if (botEdge <= topEdge) return r;
	POINT clamped = p;
	const LONG minY = (LONG)std::ceil(topEdge);
	const LONG maxY = std::max(minY, (LONG)std::floor(botEdge - 1.f));
	clamped.y = std::clamp<LONG>(clamped.y, minY, maxY);
	const POINT layoutPt = Ling::windowToLayout(*scroller_->content, clamped);
	int best = -1;
	float bestD = FLT_MAX;
	for (size_t i = 0; i < boxes_.size(); ++i) {
		auto* e = boxes_[i];
		if (!e || e->h <= 0.f) continue;
		if ((float)layoutPt.y >= e->y && (float)layoutPt.y <= e->y + e->h) {
			best = (int)i;
			break;
		}
		const float d = std::fabs((float)layoutPt.y - (e->y + e->h * 0.5f));
		if (d < bestD) { bestD = d; best = (int)i; }
	}
	if (best < 0) return r;
	r.line = best;
	r.index = boxes_[(size_t)best]->hitTextIndex(clamped);
	return r;
}

void ToolOcrSide::applySel()
{
	Pt s = a_, e = b_;
	if (s.line > e.line || (s.line == e.line && s.index > e.index)) std::swap(s, e);
	for (int i = 0; i < (int)boxes_.size(); ++i) {
		auto* bx = boxes_[(size_t)i];
		const int len = (int)lines_[(size_t)i].size();
		if (s.line < 0 || i < s.line || i > e.line) { bx->setSelectionRange(0, 0); continue; }
		const int x0 = (i == s.line) ? s.index : 0;
		const int x1 = (i == e.line) ? e.index : len;
		bx->setSelectionRange(std::clamp(x0, 0, len), std::clamp(x1, 0, len));
	}
}

void ToolOcrSide::clearSel()
{
	for (auto* b : boxes_) if (b) b->setSelectionRange(0, 0);
	a_ = b_ = Pt{};
	dragging_ = false;
}

std::wstring ToolOcrSide::selText() const
{
	Pt s = a_, e = b_;
	if (s.line < 0 || e.line < 0) return L"";
	if (s.line > e.line || (s.line == e.line && s.index > e.index)) std::swap(s, e);
	std::wstring out;
	for (int i = s.line; i <= e.line && i < (int)lines_.size(); ++i) {
		const std::wstring& t = lines_[(size_t)i];
		const int len = (int)t.size();
		const int x0 = std::clamp((i == s.line) ? s.index : 0, 0, len);
		const int x1 = std::clamp((i == e.line) ? e.index : len, 0, len);
		if (i > s.line) out += L"\r\n";
		if (x1 > x0) out += t.substr((size_t)x0, (size_t)(x1 - x0));
	}
	return out;
}

bool ToolOcrSide::copyText(const std::wstring& text)
{
	if (!hwnd || text.empty()) return false;
	if (text.size() >= (std::numeric_limits<size_t>::max)() / sizeof(wchar_t)) return false;
	const size_t bytes = (text.size() + 1) * sizeof(wchar_t);
	HGLOBAL hg = GlobalAlloc(GMEM_MOVEABLE, bytes);
	if (!hg) return false;
	void* memory = GlobalLock(hg);
	if (!memory) {
		GlobalFree(hg);
		return false;
	}
	memcpy(memory, text.c_str(), bytes);
	GlobalUnlock(hg);

	if (!OpenClipboard(hwnd)) {
		GlobalFree(hg);
		return false;
	}
	const bool copied = EmptyClipboard() && SetClipboardData(CF_UNICODETEXT, hg);
	CloseClipboard();
	if (!copied) GlobalFree(hg);
	return copied;
}

void ToolOcrSide::showCopied()
{
	if (!toast_ || !hwnd) return;
	toast_->show();
	if (body) body->bringToFront(toast_);
	killTimer(kToastTimerId);
	setTimer(1200, kToastTimerId);
}

BOOL ToolOcrSide::setCursor()
{
	if (dragging_) {
		SetCursor(LoadCursor(nullptr, IDC_IBEAM));
		return TRUE;
	}
	if (hwnd && scroller_ && !boxes_.empty()) {
		POINT p{};
		GetCursorPos(&p);
		ScreenToClient(hwnd, &p);
		if (scroller_->isPosInContent(p)) {
			SetCursor(LoadCursor(nullptr, IDC_IBEAM));
			return TRUE;
		}
	}
	SetCursor(LoadCursor(nullptr, IDC_ARROW));
	return TRUE;
}

LRESULT ToolOcrSide::onHitTest(const POINT)
{
	return HTCLIENT;   // 整块白卡片都接收鼠标，不穿透到截图画布
}
