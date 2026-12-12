#pragma once
#include <include/Ling.h>
#include <vector>
#include <string>
#include <functional>
#include <memory>
#include <wrl/client.h>

// 截图 OCR / 翻译的「右侧结果面板」：白底卡片，上方是选区原图，下方是识别（或翻译）出的文字。
// 在文字上拖选，松开鼠标即复制选中片段（不退出截图）；单击某行 = 复制该行。
// 由 ToolOcr 持有，随结果面板一起销毁。
class ToolOcrSide : public Ling::WinBase
{
public:
	ToolOcrSide(const std::vector<BYTE>& pixels, int imgW, int imgH, float dpi);
	~ToolOcrSide();
	// 文字按行给出（一行一个文本控件）；结果更新时重设
	void setLines(const std::vector<std::wstring>& lines);
	// sel：选区的屏幕矩形（物理像素）。优先放右侧，放不下放左侧
	void placeBeside(const RECT& sel);
	// 右键：交给宿主收起面板
	void setOnDismiss(std::function<void()> fn) { onDismiss_ = std::move(fn); }
private:
	void onCreated() override;
	void layout() override;
	BOOL setCursor() override;
	LRESULT onHitTest(const POINT pos) override;
	void rebuild();
	void stopDragging();
	// 选区（跨行，阅读顺序）
	struct Pt { int line{ -1 }; int index{ 0 }; };
	Pt hit(POINT client) const;
	void applySel();
	void clearSel();
	std::wstring selText() const;
	bool copyText(const std::wstring& text);
	void showCopied();
private:
	Ling::Canvas* canvas_{ nullptr };
	Ling::ScrollerBox* scroller_{ nullptr };
	Microsoft::WRL::ComPtr<ID2D1Bitmap1> bitmap_;
	int imgW_{ 1 }, imgH_{ 1 };
	std::vector<std::wstring> lines_;
	std::vector<Ling::TextBox*> boxes_;
	Ling::Node* toast_{ nullptr };
	Ling::Label* toastLabel_{ nullptr };
	float imgH_px_{ 0.f };     // 原图区域高度（逻辑像素）
	float textTop_{ 0.f };     // 文字区顶端（逻辑像素）
	bool dragging_{ false };
	bool moved_{ false };
	Pt a_{}, b_{};
	POINT downPt_{};
	std::function<void()> onDismiss_;
	std::shared_ptr<bool> alive_{ std::make_shared<bool>(true) };
	static constexpr float kPanelW{ 360.f };
	static constexpr float kPad{ 12.f };
	static constexpr float kImgMaxH{ 240.f };
	static constexpr float kTextMaxH{ 320.f };
	static constexpr float kFont{ 14.f };
	static constexpr float kLineH{ 22.f };
	static constexpr float kScrollReserve{ 10.f };
	static constexpr UINT kToastTimerId{ 0x5400 };
};
