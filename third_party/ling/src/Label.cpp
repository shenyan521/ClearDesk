#include "pch.h"
#include "../include/Label.h"
#include "../include/WinBase.h"
#include "../include/D2D.h"
#include "../include/Util.h"
#include "../include/InputCoordinates.h"

namespace Ling {

    // Keep the text surface on a measured child so flex still owns alignment and sizing.
    class Label::Text final : public Node
    {
    public:
        explicit Text(WinBase* win) : Node(win)
        {
            YGNodeSetContext(node, this);
            YGNodeSetMeasureFunc(node, [](YGNodeConstRef node, float, YGMeasureMode, float, YGMeasureMode) -> YGSize {
                const auto* self = static_cast<const Text*>(YGNodeGetContext(node));
                DWRITE_TEXT_METRICS metrics{};
                if (self->dwrite) self->dwrite->GetMetrics(&metrics);
                return { std::ceil(metrics.width), std::ceil(metrics.height) };
            });
        }

        void rebuild()
        {
            dwrite.Reset();
            const auto d2d = D2D::get();
            if (d2d && d2d->dwriteFactory && !value.empty()) {
                const auto format = d2d->getTextFormat(family);
                if (SUCCEEDED(d2d->dwriteFactory->CreateTextLayout(value.data(), (UINT32)value.size(),
                    format, FLT_MAX, FLT_MAX, dwrite.GetAddressOf()))) {
                    dwrite->SetFontSize(fontSize * win->dpi, { 0, INT_MAX });
                    dwrite->SetFontWeight(weight, { 0, INT_MAX });
                    if (!family.empty()) dwrite->SetFontFamilyName(family.c_str(), { 0, INT_MAX });
                }
            }
            YGNodeMarkDirty(node);
            win->refresh();
        }

        void paint()
        {
            const int pxW = (int)w, pxH = (int)h;
            visual.IsVisible(dwrite && pxW > 0 && pxH > 0);
            if (!visual.IsVisible()) return;
            if (!surface) {
                surface = D2D::get()->createDrawingSurface(win->compositor, (float)pxW, (float)pxH);
                visual.Brush(win->compositor.CreateSurfaceBrush(surface));
            }
            else if (const auto size = surface.SizeInt32(); size.Width != pxW || size.Height != pxH) {
                surface.Resize({ pxW, pxH });
            }

            auto drawing = surface.as<ABI::Windows::UI::Composition::ICompositionDrawingSurfaceInterop>();
            ComPtr<ID2D1DeviceContext> ctx;
            POINT offset{};
            if (FAILED(drawing->BeginDraw(nullptr, __uuidof(ID2D1DeviceContext),
                reinterpret_cast<void**>(ctx.GetAddressOf()), &offset))) return;
            ctx->SetTransform(D2D1::Matrix3x2F::Translation((float)offset.x, (float)offset.y));
            ctx->Clear(0);
            ComPtr<ID2D1SolidColorBrush> brush;
            if (SUCCEEDED(ctx->CreateSolidColorBrush(color.getD2DColor(), brush.GetAddressOf()))) {
                if (selStart < selEnd) {
                    UINT32 count = 0;
                    dwrite->HitTestTextRange(selStart, selEnd - selStart, 0.f, 0.f, nullptr, 0, &count);
                    std::vector<DWRITE_HIT_TEST_METRICS> hits(count);
                    if (count && SUCCEEDED(dwrite->HitTestTextRange(selStart, selEnd - selStart, 0.f, 0.f,
                        hits.data(), count, &count))) {
                        brush->SetColor(Color(0x99C9EF99).getD2DColor());
                        for (const auto& hit : hits)
                            ctx->FillRectangle(D2D1::RectF(hit.left, hit.top, hit.left + hit.width, hit.top + hit.height), brush.Get());
                        brush->SetColor(color.getD2DColor());
                    }
                }
                for (const auto& run : colors) {
                    ComPtr<ID2D1SolidColorBrush> effect;
                    if (SUCCEEDED(ctx->CreateSolidColorBrush(run.color.getD2DColor(), effect.GetAddressOf())))
                        dwrite->SetDrawingEffect(effect.Get(), { (UINT32)run.start, (UINT32)(run.end - run.start) });
                }
                ctx->DrawTextLayout({ 0.f, 0.f }, dwrite.Get(), brush.Get());
                if (!colors.empty()) dwrite->SetDrawingEffect(nullptr, { 0, (UINT32)value.size() });
            }
            drawing->EndDraw();
        }

        void setRangeColor(int start, int end, Color newColor)
        {
            const int length = (int)value.size();
            start = std::clamp(start, 0, length);
            end = std::clamp(end, 0, length);
            if (end <= start) return;
            // Replace intersecting runs; leave existing highlights outside the requested range intact.
            std::vector<ColorRun> next;
            for (const auto& run : colors) {
                if (run.end <= start || run.start >= end) next.push_back(run);
                else {
                    if (run.start < start) next.push_back({ run.start, start, run.color });
                    if (run.end > end) next.push_back({ end, run.end, run.color });
                }
            }
            if (!(newColor == color)) next.push_back({ start, end, newColor });
            colors = std::move(next);
            win->refresh();
        }

        void setSelection(int start, int end)
        {
            if (selStart == start && selEnd == end) return;
            selStart = start;
            selEnd = end;
            win->refresh();
        }

        struct ColorRun { int start, end; Color color; };
        std::vector<ColorRun> colors;
        std::wstring value, family;
        float fontSize{ 12.f };
        DWRITE_FONT_WEIGHT weight{ DWRITE_FONT_WEIGHT_NORMAL };
        Color color{ 0x333333FF };
        ComPtr<IDWriteTextLayout> dwrite;

    private:
        void layout() override { Node::layout(); paint(); }
        void onDpiChanged() override { rebuild(); }
        winrt::Windows::UI::Composition::CompositionDrawingSurface surface{ nullptr };
        int selStart{ 0 }, selEnd{ 0 };
    };

    Label::Label(WinBase* win) : Node(win)
    {
        text = makeChild<Text>();
    }

    Label::~Label()
    {
        if (!inputSubscribed) return;
        win->onMouseDown.remove(downTok);
        win->onMouseMove.remove(moveTok);
        win->onMouseUp.remove(upTok);
        win->onCursor.remove(cursorTok);
        win->onKeyDown.remove(keyTok);
        win->onBlur.remove(blurTok);
        if (pressed && selectable && GetCapture() == win->hwnd) ReleaseCapture();
    }

    std::wstring Label::getText() { return text->value; }

    void Label::setText(const std::wstring& value)
    {
        if (text->value == value) return;
        clearSelection();
        text->value = value;
        text->colors.clear();
        text->rebuild();
    }

    void Label::setFontSize(float value)
    {
        if (text->fontSize == value) return;
        text->fontSize = value;
        text->rebuild();
    }

    void Label::setFontFamily(const std::wstring& value)
    {
        if (text->family == value) return;
        text->family = value;
        text->rebuild();
    }

    void Label::setFontWeight(int weight)
    {
        const auto value = static_cast<DWRITE_FONT_WEIGHT>(std::clamp(weight, 1, 999));
        if (text->weight == value) return;
        text->weight = value;
        text->rebuild();
    }

    void Label::setColor(Color color)
    {
        if (text->color == color) return;
        text->color = color;
        text->paint();
    }

    void Label::setTextRangeColor(int start, int end, Color color) { text->setRangeColor(start, end, color); }

    void Label::setSelectable(bool value)
    {
        if (selectable == value) return;
        if (!value) clearSelection();
        selectable = value;
        if (value) subscribeInput();
    }

    void Label::setHandCursor(bool value)
    {
        handCursor = value;
        if (value) subscribeInput();
    }

    winrt::event_token Label::TextClickEvent::add(const TextClickHandler& handler)
    {
        owner.subscribeInput();
        return winrt::event<TextClickHandler>::add(handler);
    }

    void Label::subscribeInput()
    {
        if (inputSubscribed) return;
        inputSubscribed = true;
        const auto weak = getWeakThis();
        downTok = win->onMouseDown.add([this, weak](POINT pos, bool right) { if (weak.lock()) onDown(pos, right); });
        moveTok = win->onMouseMove.add([this, weak](POINT pos) { if (weak.lock()) onMove(pos); });
        upTok = win->onMouseUp.add([this, weak](POINT pos, bool right) { if (weak.lock()) onUp(pos, right); });
        blurTok = win->onBlur.add([this, weak]() { if (weak.lock()) clearSelection(); });
        cursorTok = win->onCursor.add([this, weak](bool* handled) {
            if (!weak.lock() || (!handCursor && !selectable)) return;
            POINT pos{};
            if (!GetCursorPos(&pos) || !ScreenToClient(win->hwnd, &pos)) return;
            if (!(selectable && pressed && moved) && hitText(pos, false) < 0) return;
            SetCursor(LoadCursor(nullptr, handCursor && !(pressed && moved) ? IDC_HAND : IDC_IBEAM));
            *handled = true;
        });
        keyTok = win->onKeyDown.add([this, weak](UINT key) {
            if (!weak.lock() || !selectable || !selectionActive) return;
            if (key == VK_ESCAPE) clearSelection();
            else if (GetKeyState(VK_CONTROL) & 0x8000) {
                if (key == 'A') {
                    selectionAnchor = 0;
                    selectionEnd = (int)text->value.size();
                    text->setSelection(selectionAnchor, selectionEnd);
                }
                else if (key == 'C' && selectionAnchor != selectionEnd) {
                    const auto [start, end] = std::minmax(selectionAnchor, selectionEnd);
                    Util::setTextToClipboard(text->value.substr(start, end - start));
                }
            }
        });
    }

    int Label::hitText(POINT pos, bool nearest, bool trailing) const
    {
        if (!text->dwrite || pos.x == INT_MAX) return -1;
        const auto layoutPos = windowToLayout(*text, pos);
        const float lx = layoutPos.x - text->x, ly = layoutPos.y - text->y;
        if (!nearest && (lx < 0.f || ly < 0.f || lx >= text->w || ly >= text->h)) return -1;
        if (!nearest && !text->isPosIn(pos)) return -1;
        for (auto* ancestor = static_cast<const Node*>(text); ancestor; ancestor = ancestor->parent) {
            if (!ancestor->visual.IsVisible()) return -1;
        }
        DWRITE_HIT_TEST_METRICS hit{};
        BOOL tail = FALSE, inside = FALSE;
        if (FAILED(text->dwrite->HitTestPoint(lx, ly, &tail, &inside, &hit))) return -1;
        if (!nearest && (!inside || !hit.isText || hit.width <= 0.f || hit.textPosition >= text->value.size())) return -1;
        const auto index = hit.textPosition + (trailing && tail ? hit.length : 0);
        return (int)std::min<size_t>(index, text->value.size());
    }

    void Label::clearSelection()
    {
        if (pressed && selectable && GetCapture() == win->hwnd) ReleaseCapture();
        pressed = selectionActive = false;
        selectionAnchor = selectionEnd = 0;
        text->setSelection(0, 0);
    }

    void Label::onDown(POINT pos, bool isRight)
    {
        if (isRight) return;
        clearSelection();
        if ((!selectable && !onTextClick) || hitText(pos, false) < 0) return;
        pressed = true;
        moved = false;
        pressPos = pos;
        if (selectable) {
            selectionActive = true;
            selectionAnchor = selectionEnd = hitText(pos, true, true);
            SetCapture(win->hwnd);
        }
    }

    void Label::onMove(POINT pos)
    {
        if (!pressed || pos.x == INT_MAX) return;
        if (selectable && GetCapture() != win->hwnd) { pressed = false; return; }
        if (std::abs(pos.x - pressPos.x) >= GetSystemMetrics(SM_CXDRAG) ||
            std::abs(pos.y - pressPos.y) >= GetSystemMetrics(SM_CYDRAG)) moved = true;
        if (!selectable || !moved) return;
        const int end = hitText(pos, true, true);
        if (end < 0) return;
        selectionEnd = end;
        const auto [start, finish] = std::minmax(selectionAnchor, selectionEnd);
        text->setSelection(start, finish);
    }

    void Label::onUp(POINT pos, bool isRight)
    {
        if (isRight || !pressed) return;
        onMove(pos);
        if (!pressed) return;
        pressed = false;
        if (selectable && GetCapture() == win->hwnd) ReleaseCapture();
        if (moved) return;
        const int glyph = hitText(pos, false);
        if (glyph >= 0 && glyph == hitText(pressPos, false)) onTextClick(this, glyph);
    }
}
