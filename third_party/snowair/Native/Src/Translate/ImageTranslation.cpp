#include <windows.h>
#include "ImageTranslation.h"
#include <algorithm>
#include <array>
#include <cmath>

namespace {
using Pixel = std::array<int, 3>;
using Histogram = std::array<std::array<unsigned, 256>, 3>;
void add(Histogram& histogram, const BYTE* pixel) {
    for (int c = 0; c < 3; ++c) ++histogram[c][pixel[c]];
}
Pixel median(const Histogram& histogram, unsigned count) {
    Pixel result{};
    for (int c = 0; c < 3; ++c) {
        unsigned acc = 0;
        while (result[c] < 255 && (acc += histogram[c][result[c]]) <= count / 2) ++result[c];
    }
    return result;
}
D2D1_COLOR_F color(Pixel p) { return D2D1::ColorF(p[2]/255.f, p[1]/255.f, p[0]/255.f); }
int distance(const BYTE* p, Pixel bg) {
    return std::max({std::abs(p[0]-bg[0]), std::abs(p[1]-bg[1]), std::abs(p[2]-bg[2])});
}
}

bool ImageTranslation::prepare(IDWriteFactory* factory, const std::vector<BYTE>& image, int width,
    int height, const std::vector<OcrRegion>& regions, const std::vector<std::wstring>& lines) {
    lines_.clear();
    if (!factory || width <= 0 || height <= 0 || image.size() / 4 < size_t(width) * height
        || regions.empty() || lines.size() != regions.size()) return false;
    width_ = width;
    height_ = height;
    const auto pixel = [&](int x, int y) { return image.data() + 4 * (size_t(y) * width + x); };
    for (size_t i = 0; i < regions.size(); ++i) {
        const auto& r = regions[i];
        if (lines[i].empty() || lines[i] == r.text || r.w <= 0 || r.h <= 0) continue;
        const int l = std::clamp(int(std::floor(r.x)), 0, width);
        const int t = std::clamp(int(std::floor(r.y)), 0, height);
        const int right = std::clamp(int(std::ceil(r.x+r.w)), 0, width);
        const int bottom = std::clamp(int(std::ceil(r.y+r.h)), 0, height);
        if (l >= right || t >= bottom) continue;
        Histogram border{}, strokes{};
        for (int x=l; x<right; ++x) { add(border, pixel(x,t)); add(border, pixel(x,bottom-1)); }
        for (int y=t; y<bottom; ++y) { add(border, pixel(l,y)); add(border, pixel(right-1,y)); }
        auto bg = median(border, 2 * (right-l+bottom-t));
        // The strongest strokes retain the original hue, unlike an average of antialiased edges.
        std::array<unsigned, 256> contrast{};
        unsigned count = 0;
        for (int y=t; y<bottom; ++y) for (int x=l; x<right; ++x) {
            int d = distance(pixel(x,y),bg);
            if (d >= 24) { ++contrast[d]; ++count; }
        }
        if (!count) continue;
        int threshold = 255;
        for (unsigned n=0; threshold>24 && (n += contrast[threshold]) < (count+3)/4; --threshold) {}
        unsigned strong = 0;
        int topInk = bottom, bottomInk = t;
        for (int y=t; y<bottom; ++y) for (int x=l; x<right; ++x) {
            auto p = pixel(x,y);
            if (distance(p,bg) < threshold) continue;
            add(strokes,p); ++strong;
            topInk = std::min(topInk,y); bottomInk = std::max(bottomInk,y);
        }
        float w=r.w, h=r.h, cx=r.x+w/2, cy=r.y+h/2, angle=0;
        if (r.rotated) {
            w = std::hypot(r.quadX[1]-r.quadX[0], r.quadY[1]-r.quadY[0]);
            h = std::hypot(r.quadX[3]-r.quadX[0], r.quadY[3]-r.quadY[0]);
            angle = r.angle * 57.2957795f;
        }
        if (w < 1 || h < 1 || !strong) continue;
        auto text = lines[i];
        if (r.bullet && !text.starts_with(L"•")) text.insert(0,L"• ");
        if (r.vertical) {
            std::wstring column;
            for (auto ch : text) {
                if (!column.empty() && !IS_LOW_SURROGATE(ch)) column.push_back(L'\n');
                column.push_back(ch);
            }
            text = std::move(column);
        }
        const float em = std::max(1.f, r.vertical ? w*.9f : r.rotated ? h*.82f :
            std::min(h, (bottomInk-topInk+1)*1.15f));
        Microsoft::WRL::ComPtr<IDWriteTextFormat> format;
        if (FAILED(factory->CreateTextFormat(L"Microsoft YaHei UI", nullptr,
            r.bold ? DWRITE_FONT_WEIGHT_BOLD : DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL, em, L"zh-CN", &format))) return false;
        format->SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        Line line{};
        if (FAILED(factory->CreateTextLayout(text.data(), UINT32(text.size()), format.Get(),
            100000.f, 100000.f, &line.layout))) return false;
        DWRITE_TEXT_METRICS m{};
        if (FAILED(line.layout->GetMetrics(&m)) || m.width <= 0 || m.height <= 0) return false;
        line.scale = std::min({1.f, w/m.width, h/m.height});
        const bool centered = regions.size() == 1 || r.vertical || r.rotated;
        line.origin = {centered ? -m.width*.5f : -w*.5f/line.scale, -m.height*.5f};
        line.bounds = {-w/2, -h/2, w/2, h/2};
        line.transform = D2D1::Matrix3x2F::Rotation(angle) * D2D1::Matrix3x2F::Translation(cx,cy);
        line.paper = color(bg);
        line.ink = color(median(strokes,strong));
        lines_.push_back(std::move(line));
    }
    return true;
}

bool ImageTranslation::paint(ID2D1RenderTarget* target) const {
    Microsoft::WRL::ComPtr<ID2D1SolidColorBrush> brush;
    if (FAILED(target->CreateSolidColorBrush(D2D1::ColorF(0u), &brush))) return false;
    D2D1_MATRIX_3X2_F saved;
    target->GetTransform(&saved);
    auto aa = target->GetTextAntialiasMode();
    target->SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
    target->PushAxisAlignedClip({0,0,float(width_),float(height_)}, D2D1_ANTIALIAS_MODE_ALIASED);
    for (const auto& line : lines_) {
        auto matrix = D2D1::Matrix3x2F::ReinterpretBaseType(&line.transform);
        target->SetTransform(*matrix * saved);
        brush->SetColor(line.paper);
        target->FillRectangle(line.bounds,brush.Get());
        target->SetTransform(D2D1::Matrix3x2F::Scale(line.scale,line.scale) * line.transform * saved);
        brush->SetColor(line.ink);
        target->DrawTextLayout(line.origin,line.layout.Get(),brush.Get(),D2D1_DRAW_TEXT_OPTIONS_NO_SNAP);
    }
    target->PopAxisAlignedClip();
    target->SetTransform(saved);
    target->SetTextAntialiasMode(aa);
    return true;
}
