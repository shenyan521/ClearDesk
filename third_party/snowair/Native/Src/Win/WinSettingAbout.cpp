#include "pch.h"
#include <array>
#include <chrono>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <thread>
#include <winrt/Windows.Web.Http.h>
#include <winrt/Windows.Web.Http.Filters.h>
#include <winrt/Windows.Web.Http.Headers.h>
#include <winrt/Windows.System.Threading.h>

#include "../Lang.h"
#include "../Setting.h"
#include "../Ocr/OcrPackVariant.h"
#include "../Ocr/OcrRuntimeManager.h"
#include "../Ocr/OcrModelManager.h"
#include "../Tool/IconCodes.h"
#include "../Update.h"
#include "../Util.h"
#include "WinSetting.h"
#include "WinSettingAbout.h"
#include "SettingTheme.h"
#include "SettingWidgets.h"

// 关于页（逐项对齐 design/about-page.html 已确认的版本）：
//   ① 配图 520×176，水平居中，顶部被卡片裁掉 14px，下沿压住标题 39px（图在字上面）
//   ② SnowAir 大字 56px / 600
//   ③ 版本号 + Lite beta 胶囊（高 22 / 字号 11.5 / 间距 9）
//   ④ 口号 13.5px 实色
//   ⑤ 按钮组 margin-top:auto → 顶到卡片底部；按钮高 36 / 圆角 8 / 间距 10
//   ⑥ 分隔线 + 配置目录（含打开目录按钮）+ © 城迷 · Liuyiran · 更新日志
// 页面高度恒等于卡片高度（WinSetting::loadPage 里直接挂 cardNode），
// 这样 ⑤ 的 auto 边距才有可分配空间，底部信息才会贴卡片底。
// 配图压字的实现：图片行高只占 176-39，图本身 176 向下溢出；再 bringToFront 提到标题之上。

namespace {

// 配图展示尺寸（逻辑像素）：宽 524，高度按原图 1045:384 的比例算 → ≈192.5。
// 宽高比跟原图一致，ImageBox 就会正好按宽度铺满、不再缩到 479。
constexpr float kArtW{ 524.f };
constexpr float kArtH{ kArtW * 384.f / 1045.f };
// 设计稿里配图的 margin-top 是 -44（内容区上内边距 30），即顶部被卡片裁掉 14px
constexpr float kArtTopClip{ 14.f };
// 标题被配图压住的深度：设计稿里配图下沿 162、标题起点 123 → 39。
// 实机里图片底部带一圈透明留白，所以取值要更大，标题上沿才会真正落到图纸上。
// 每个 +1 = 标题上移 1px（压得更深）。
constexpr float kArtOverlap{ 62.f };

// 用户交流气泡：左边二维码 88×88，右边两段文字（标题 + 说明、标题 + 群号）。
// 文本列宽/块高按内容实测（见 showCommunityTip），四周留白由 HoverTip 统一按 12 算。
constexpr float kCommunityQr{ 88.f };
constexpr float kCommunityGap{ 12.f };       // 二维码与文字的间距
constexpr float kCommunityTextWMax{ 240.f }; // 文本列宽兜底（实测失败时用）
constexpr const wchar_t* kCommunityDesc{ L"欢迎加入频道反馈问题和建议。" };
constexpr float kCommunityTitleH{ 18.f };
constexpr float kCommunityNumberH{ 16.f };
constexpr float kCommunityTitleGap{ 2.f };   // 标题与它下面那行
constexpr float kCommunitySectionGap{ 14.f }; // 两段之间
constexpr float kCommunityBodySize{ 12.f };  // 正文（说明句 / 群号）字号

// 内嵌的图片是 RCDATA，而 Ling::Image 只认文件路径（内部会整块读进内存再解码）。
// 所以先落到 %TEMP%，加载完立刻删掉 —— 不在用户配置目录里留垃圾。
// 返回路径；调用方用完负责删除（loadImg 是同步的，返回后即可删）。
std::wstring writeResToTemp(const wchar_t* resName, const wchar_t* fileName)
{
	auto [data, size] = Ling::Util::getRes(resName);
	if (data == nullptr || size == 0) return {};

	wchar_t tmp[MAX_PATH]{};
	if (GetTempPathW(MAX_PATH, tmp) == 0) return {};

	auto file = std::filesystem::path{ tmp } / fileName;
	std::ofstream out(file, std::ios::binary | std::ios::trunc);
	if (!out) return {};
	out.write(static_cast<const char*>(data), static_cast<std::streamsize>(size));
	out.close();
	if (!out) return {};
	return file.wstring();
}

std::wstring writeArtToTemp()
{
	return writeResToTemp(L"about", L"SnowAir-about-art.png");
}

// 旧版本会把图留在配置目录里，此处一并清理
void removeLegacyArtFile()
{
	const auto legacy = Setting::get()->getDataPath() / L"about-art.png";
	std::error_code ec;
	std::filesystem::remove(legacy, ec);
}

// 整行居中的容器（水平居中 + 交叉轴居中）
Ling::Node* centerRow(Ling::Node* parent)
{
	auto* row = parent->makeChild<Ling::Node>();
	row->setWidthPercent(100.f);
	row->setFlexDirection(Ling::FlexDirection::Row);
	row->setJustifyContent(Ling::Justify::Center);
	row->setAlignItems(Ling::Align::Center);
	return row;
}

// 只读胶囊（版本号 / Lite beta）。故意不用 Button：不能点，就不该出现手型光标。
Ling::Node* badge(Ling::Node* parent, const std::wstring& text, bool accent)
{
	auto* box = parent->makeChild<Ling::Node>();
	box->setHeight(22.f);
	box->setBorderRadius(SettingTheme::radiusFull);
	box->setPadding(10.f, 0.f, 10.f, 0.f);
	box->setBorder(1.f, accent ? SettingTheme::successBorder : SettingTheme::border);
	box->setBg(accent ? SettingTheme::successBg : SettingTheme::card);
	box->setAlignItems(Ling::Align::Center);
	box->setJustifyContent(Ling::Justify::Center);

	auto* label = box->makeChild<Ling::Label>();
	label->setText(text);
	label->setFontSize(11.5f);
	label->setColor(accent ? SettingTheme::accentGreen : SettingTheme::textSecondary);
	return box;
}

// 会自转的图标 Label：检查更新时让刷新图标转起来。
// 走 Composition 标量动画（合成线程跑，不占 UI 线程、不用定时器）。
class SpinLabel : public Ling::Label
{
public:
	explicit SpinLabel(Ling::WinBase* w) : Ling::Label(w) {}

	void startSpin()
	{
		auto compositor = visual.Compositor();
		auto anim = compositor.CreateScalarKeyFrameAnimation();
		anim.InsertKeyFrame(1.0f, 360.f);
		anim.Duration(std::chrono::milliseconds(900));
		anim.IterationBehavior(winrt::Windows::UI::Composition::AnimationIterationBehavior::Forever);
		visual.StartAnimation(L"RotationAngleInDegrees", anim);
	}
	void stopSpin()
	{
		visual.StopAnimation(L"RotationAngleInDegrees");
		visual.RotationAngleInDegrees(0.f);
	}
protected:
	void layout() override
	{
		Ling::Label::layout();
		// 绕自身中心转：CenterPoint 是视觉局部坐标，必须等 layout 拿到真实 w/h 再设
		visual.CenterPoint({ w * 0.5f, h * 0.5f, 0.f });
	}
};

// 图标 + 文字的按钮：Button 只负责背景/圆角/命中与悬停，图标和文字用两个 Label 手动摆。
// （Button 内置的 Text 置空；这也是侧栏菜单项一直在用的做法）
Ling::Button* iconButton(Ling::Node* parent, const wchar_t* glyph, const std::wstring& text,
	bool primary, std::function<void()> onClick,
	Ling::Label** outLabel = nullptr, SpinLabel** outIcon = nullptr)
{
	auto* btn = parent->makeChild<Ling::Button>();
	btn->setText(L"");
	btn->setHeight(36.f);
	btn->setBorderRadius(8.f);
	btn->setPadding(16.f, 0.f, 16.f, 0.f);
	btn->setFlexDirection(Ling::FlexDirection::Row);
	btn->setJustifyContent(Ling::Justify::Center);
	btn->setAlignItems(Ling::Align::Center);
	if (primary) {
		btn->setBorder(1.f, SettingTheme::primary);
		btn->setBg(SettingTheme::primary);
		btn->setHoverBg(SettingTheme::primaryHover);
	}
	else {
		btn->setBorder(1.f, SettingTheme::border);
		btn->setBg(SettingTheme::card);
		btn->setHoverBg(SettingTheme::accent);
	}

	const uint32_t fg = primary ? SettingTheme::primaryForeground : SettingTheme::foreground;

	auto* icon = btn->makeChild<SpinLabel>();
	icon->setText(glyph);
	icon->setFontFamily(Icon::Family);
	icon->setFontSize(15.f);
	icon->setColor(fg);
	icon->setMarginRight(7.f);

	auto* label = btn->makeChild<Ling::Label>();
	label->setText(text);
	label->setFontSize(SettingTheme::fontBase);
	label->setColor(fg);

	if (onClick) {
		btn->onClick.add([onClick](Ling::Button*) { onClick(); });
	}
	if (outLabel) *outLabel = label;
	if (outIcon) *outIcon = icon;
	return btn;
}

// "v0.1.12" / "0.1.12" / "v0.1.12-beta" → {0,1,12}；认不出来就全 0（等于「不比本地新」）
std::array<int, 3> parseVersionTag(const std::wstring& tag)
{
	std::array<int, 3> ver{ 0, 0, 0 };
	int idx = 0;
	std::wstring digits;
	auto flush = [&]() {
		if (digits.empty() || idx >= 3) { digits.clear(); return; }
		try { ver[idx++] = std::stoi(digits); }
		catch (...) {}
		digits.clear();
	};
	for (wchar_t ch : tag) {
		if (ch >= L'0' && ch <= L'9') digits.push_back(ch);
		else flush();
	}
	flush();
	return ver;
}

} // namespace

WinSettingAbout::WinSettingAbout(Ling::WinBase* parent) : Ling::Node(parent)
{
	setFlexDirection(Ling::FlexDirection::Column);
	setWidthPercent(100.f);
	YGNodeStyleSetMinWidth(node, 0.f);

	auto* titleRow = centerRow(this);
	titleRow->setMarginTop(32.f);
	auto* title = titleRow->makeChild<Ling::Label>();
	title->setText(L"ClearDesk");
	title->setFontSize(32.f);
	title->setFontWeight(600);
	title->setColor(SettingTheme::textPrimary);
	auto* metaRow = centerRow(this);
	metaRow->setMarginTop(12.f);
	const auto ver = Util::getAppVersion();
	badge(metaRow, wfmt(L"v%d.%d.%d", ver[0], ver[1], ver[2]), false);
	auto* credits = centerRow(this)->makeChild<Ling::Label>();
	credits->setMarginTop(24.f);
    credits->setText(L"ClearDesk 本地截图工具");
    credits->setColor(SettingTheme::textSecondary);
    auto* actions = centerRow(this);
    actions->setMarginTop(20.f);
    iconButton(actions, Icon::Folder, Lang::get(L"about.openDataDir"), false, []() {
        const auto dir = Setting::get()->getDataPath();
        std::error_code ec;
        std::filesystem::create_directories(dir, ec);
        if (!ec) ShellExecuteW(nullptr, L"open", dir.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
    });
}


WinSettingAbout::~WinSettingAbout()
{
	// 页面会被「切页」销毁：把挂在宿主窗口上的进度计时器和订阅一起撤掉，
	// 否则定时器回调会打到已经释放的 this 上（切到别的页就崩）
	if (win) {
		win->killTimer(kAuthorQuoteTimerId);
		if (authorQuoteTimerTok_.value) win->onTimer.remove(authorQuoteTimerTok_);
	}
	if (rackChangedTok_.value) Update::onRackUpdateChanged().remove(rackChangedTok_);
}

// 彩蛋：悬停逐字点亮，完成后显示气泡
void WinSettingAbout::startAuthorQuoteProgress()
{
	if (!win) return;
	resetAuthorQuoteChars();
	win->setTimer(kAuthorQuoteLitStepMs, kAuthorQuoteTimerId);
}

void WinSettingAbout::resetAuthorQuoteChars()
{
	authorQuoteLit_ = 0;
	for (auto* ch : authorChars_) ch->setColor(SettingTheme::textTertiary);
}

void WinSettingAbout::showAuthorQuoteNow()
{
	if (!authorBtn_ || !win) return;
	if (!authorQuoteTip_) {
		authorQuoteTip_ = std::make_unique<SettingUi::HoverTip>(win);
		authorQuoteTip_->onHidden = [this]() { resetAuthorQuoteChars(); };
	}
	authorQuoteTip_->showFor(authorBtn_, Lang::get(L"about.authorQuote"));
}

void WinSettingAbout::stopAuthorQuoteProgress()
{
	if (win) win->killTimer(kAuthorQuoteTimerId);
	if (authorQuoteTip_ && authorQuoteTip_->isShown()) {
		if (authorBtn_) authorQuoteTip_->hideFor(authorBtn_);
		return;
	}
	resetAuthorQuoteChars();
	if (authorQuoteTip_ && authorBtn_) authorQuoteTip_->hideFor(authorBtn_);
}

bool WinSettingAbout::cursorOverAuthor() const
{
	if (!win || !win->hwnd || !authorBtn_) return false;
	POINT cur{};
	if (!GetCursorPos(&cur)) return false;
	ScreenToClient(win->hwnd, &cur);
	return authorBtn_->isPosIn(cur);
}

// 用户交流：二维码 + 群名 + 群号（去掉原来的说明句 / 扫码标题）
void WinSettingAbout::showCommunityTip(Ling::Button* btn)
{
	if (!btn || !win) return;
	if (!communityTip_) communityTip_ = std::make_unique<SettingUi::HoverTip>(win);

	const std::wstring group = L"用户交流群";
	// 文本列宽按说明句实测、块高按文字实测（说明句是两行），气泡紧贴内容
	float textW = kCommunityTextWMax, textH = 0.f;
	if (auto lay = Ling::D2D::makeTextLayout(kCommunityDesc, kCommunityBodySize * win->dpi)) {
		DWRITE_TEXT_METRICS m{};
		if (SUCCEEDED(lay->GetMetrics(&m))) {
			textW = std::ceil(m.width / win->dpi) + 1.f;
			textH = m.height / win->dpi;
		}
	}
	// 块高 = 标题 + 2 + 说明 + 14 + 群名 + 2 + 群号；和二维码取大者
	const float blockH = kCommunityTitleH + kCommunityTitleGap + textH + kCommunitySectionGap
		+ kCommunityTitleH + kCommunityTitleGap + kCommunityNumberH;
	const float contentH = (std::max)(kCommunityQr, blockH);
	communityTip_->showCustom(btn, kCommunityQr + kCommunityGap + textW, contentH, [this, group](Ling::Node* content) {
		// 气泡配色跟着主题反着来：深色主题给浅底 + 黑码，浅色主题给深底 + 白码
		const bool dark = SettingTheme::isDark();
		const uint32_t textMain = dark ? 0x262626FFu : 0xFFFFFFFFu;
		const uint32_t textSub = dark ? 0x6A6A6AFFu : 0xB5B5B5FFu;

		auto* row = content->makeChild<Ling::Node>();
		row->setFlexDirection(Ling::FlexDirection::Row);
		row->setAlignItems(Ling::Align::FlexStart);   // 文字列与二维码顶部对齐

		auto* qr = row->makeChild<Ling::ImageBox>();
		qr->setSize(kCommunityQr, kCommunityQr);
		qr->setFlexShrink(0.f);
		if (const auto path = writeResToTemp(dark ? L"qrcode_black" : L"qrcode_white",
			dark ? L"SnowAir-qrcode-black.png" : L"SnowAir-qrcode-white.png"); !path.empty()) {
			qr->loadImg(path, kCommunityQr * win->dpi, kCommunityQr * win->dpi);
			std::error_code ec;
			std::filesystem::remove(path, ec);
		}

		auto* col = row->makeChild<Ling::Node>();
		col->setFlexShrink(0.f);
		col->setMarginLeft(kCommunityGap);
		col->setFlexDirection(Ling::FlexDirection::Column);
		col->setJustifyContent(Ling::Justify::Center);

		// 文字颜色跟着气泡底色走：深色主题是浅底深字，浅色主题是深底浅字
		auto* title = col->makeChild<Ling::Label>();
		title->setText(L"扫码加入腾讯频道");
		title->setFontSize(13.f);
		title->setFontWeight(600);
		title->setColor(textMain);
		title->setFlexShrink(0.f);

		auto* desc = col->makeChild<Ling::Label>();
		desc->setText(kCommunityDesc);
		desc->setFontSize(kCommunityBodySize);
		desc->setColor(textSub);
		desc->setMarginTop(kCommunityTitleGap);

		auto* groupTitle = col->makeChild<Ling::Label>();
		groupTitle->setText(group);
		groupTitle->setFontSize(13.f);
		groupTitle->setFontWeight(600);
		groupTitle->setColor(textMain);
		groupTitle->setMarginTop(kCommunitySectionGap);
		groupTitle->setFlexShrink(0.f);

		auto* number = col->makeChild<Ling::Button>();
		number->setBg(0);
		number->setBorder(0.f, 0);
		number->setHoverBg(0);
		number->setPadding(0.f, 0.f, 0.f, 0.f);
		number->setMarginTop(kCommunityTitleGap);
		number->setFlexDirection(Ling::FlexDirection::Row);
		number->setAlignItems(Ling::Align::Center);
		number->setJustifyContent(Ling::Justify::Start);

		auto* numberText = number->makeChild<Ling::Label>();
		numberText->setText(L"191023631");
		numberText->setFontSize(kCommunityBodySize);
		numberText->setColor(textSub);
		number->onEnter.add([numberText](Ling::Button*) { numberText->setColor(SettingTheme::brand); });
		number->onLeave.add([numberText, textSub](Ling::Button*) { numberText->setColor(textSub); });
		number->onClick.add([this](Ling::Button*) {
			// 点群号：气泡此刻在光标下，必须无条件收，否则会压在新开的页面前
			if (communityTip_) communityTip_->hideTip();
			ShellExecuteW(nullptr, L"open", L"https://qm.qq.com/q/XtZoOTO1KU", nullptr, nullptr, SW_SHOWNORMAL);
		});
	});
}

void WinSettingAbout::layout()
{
	Ling::Node::layout();
	if (!artHost_) return;
	// 水平居中；顶部再上移 14px 被卡片圆角裁掉（视觉上像图从卡片顶边伸出来）
	const float left = std::round((w - kArtW) * 0.5f);
	artHost_->visual.Offset({ left, -kArtTopClip, 0.f });
}

void WinSettingAbout::startCheck()
{
    checking_ = false;
    appChecked_ = true;
    appOk_ = true;
    appUpdate_ = false;
    rackChecked_ = true;
    rackUpdate_ = false;
    ocrUpdate_ = false;
    updateAction_ = false;
    actionIsDownload_ = false;
    if (spinIcon_) spinIcon_(false);
    applyCheckButton();
    setStatus(L"ClearDesk 已禁用联网更新检查", L"", SettingTheme::textTertiary);
}

void WinSettingAbout::onCheckButton()
{
	if (!updateAction_) {
		startCheck();
		return;
	}
    updateAction_ = false;
    actionIsDownload_ = false;
    applyCheckButton();
    if (auto app = Ling::App::get()) {
        app->dq.TryEnqueue([]() { WinSetting::init(6); });
    }
}

void WinSettingAbout::applyCheckButton()
{
	if (!checkBtn_ || !checkLabel_ || !checkIconLabel_) return;
	if (updateAction_) {
		checkLabel_->setText(Lang::get(L"about.updateNowBtn"));
		checkIconLabel_->setText(Icon::Download);
		// 与版本号旁的「Lite beta」胶囊同一套配色：保留绿色描边；
		// 悬停只轻微加深底色，不改变描边、不做明显的颜色跳变
		checkBtn_->setBorder(1.f, SettingTheme::successBorder);
		// 检查结果回来时鼠标通常还停在按钮上；Button 在 hover 态会忽略 setBorder，
		// 所以必须同步 hover 边框色，否则浅色模式下会残留默认的深色描边
		checkBtn_->setHoverBorderColor(SettingTheme::successBorder);
		checkBtn_->setBg(SettingTheme::successBg);
		checkBtn_->setHoverBg(SettingTheme::successHover);
		checkBtn_->setBorderRadius(8.f);
	}
	else {
		checkLabel_->setText(Lang::get(L"about.checkUpdate"));
		checkIconLabel_->setText(Icon::Refresh);
		checkBtn_->setBorder(1.f, SettingTheme::primary);
		checkBtn_->setHoverBorderColor(SettingTheme::primary);
		checkBtn_->setBg(SettingTheme::primary);
		checkBtn_->setHoverBg(SettingTheme::primaryHover);
		checkBtn_->setBorderRadius(8.f);
	}
	updateCheckTextColor();
}

void WinSettingAbout::updateCheckTextColor()
{
	if (!checkLabel_ || !checkIconLabel_) return;
	const uint32_t fg = updateAction_
		? (checkHovered_ ? SettingTheme::accentGreenHover : SettingTheme::accentGreen)
		: SettingTheme::primaryForeground;
	checkIconLabel_->setColor(fg);
	checkLabel_->setColor(fg);
}

void WinSettingAbout::resetCheckButton()
{
	// 正在检查时别把「检查中…」改回默认
	if (checking_) return;
	updateAction_ = false;
	actionIsDownload_ = false;
	applyCheckButton();
}

void WinSettingAbout::setStatus(const std::wstring& text, const std::wstring& time, uint32_t dotColor)
{
	if (statusText_) statusText_->setText(text);
	if (statusTime_) statusTime_->setText(time);
	if (statusDot_)  statusDot_->setBg(dotColor);
}

void WinSettingAbout::onCheckFinished(int seq, bool ok, const std::wstring& remoteTag)
{
	if (seq != checkSeq_) return;   // 又点了一次：这次结果已过期，丢弃

	appChecked_ = true;
	appOk_ = ok;
	appUpdate_ = false;
	if (ok) {
		const auto remote = parseVersionTag(remoteTag);
		const auto local = Util::getAppVersion();
		appUpdate_ = remote > local;
	}
	if (rackChecked_) finishCheck();
}

void WinSettingAbout::onRackCheckFallback(int seq)
{
	// 晾衣架请求超时/失败不会发事件：主程序结果回来后按缓存收尾
	if (seq != checkSeq_ || !checking_ || !appChecked_ || rackChecked_) return;
	rackChecked_ = true;
	rackUpdate_ = Update::rackUpdateAvailable();
	finishCheck();
}

void WinSettingAbout::finishCheck()
{
	if (!checking_ || !appChecked_) return;
	checking_ = false;
	renderCheckResult();
}

void WinSettingAbout::renderCheckResult()
{
	if (spinIcon_) spinIcon_(false);
	updateAction_ = false;
	actionIsDownload_ = false;

	if (rackUpdate_ && appUpdate_) {
		setStatus(Lang::get(L"about.rackAndAppUpdate"), Lang::get(L"about.justNow"), SettingTheme::success);
		updateAction_ = true;
		actionIsDownload_ = true;   // 两者都有：优先打开主程序下载页
	}
	else if (appUpdate_) {
		setStatus(Lang::get(L"about.appUpdate"), Lang::get(L"about.justNow"), SettingTheme::success);
		updateAction_ = true;
		actionIsDownload_ = true;
	}
	else if (rackUpdate_ && ocrUpdate_) {
		setStatus(Lang::get(L"about.componentUpdate"), Lang::get(L"about.justNow"), SettingTheme::success);
		updateAction_ = true;       // 跳插件集成，由用户在插件页更新
	}
	else if (ocrUpdate_) {
		setStatus(Lang::get(L"about.ocrUpdate"), Lang::get(L"about.justNow"), SettingTheme::success);
		updateAction_ = true;
	}
	else if (rackUpdate_) {
		setStatus(Lang::get(L"about.rackUpdate"), Lang::get(L"about.justNow"), SettingTheme::success);
		updateAction_ = true;       // 只跳插件集成，仍由用户在插件页点更新
	}
	else if (appChecked_ && !appOk_) {
		setStatus(Lang::get(L"about.checkFailed"), L"", SettingTheme::destructive);
	}
	else if (appChecked_) {
		setStatus(Lang::get(L"about.upToDate"), Lang::get(L"about.justNow"), SettingTheme::success);
	}
	else {
		setStatus(Lang::get(L"about.notChecked"), L"", SettingTheme::textTertiary);
	}
	applyCheckButton();
}
