#pragma once
#include "../Ocr/OcrTypes.h"
#include <d2d1_1.h>
#include <dwrite.h>
#include <wrl/client.h>

// Physical coordinates in the unscaled capture. No screen chrome or annotations.
class ImageTranslation {
public:
    bool prepare(IDWriteFactory* factory, const std::vector<BYTE>& image, int width, int height,
        const std::vector<OcrRegion>& regions, const std::vector<std::wstring>& lines);
    bool paint(ID2D1RenderTarget* target) const;
private:
    struct Line {
        D2D1_RECT_F bounds;
        D2D1_COLOR_F paper, ink;
        D2D1_MATRIX_3X2_F transform;
        D2D1_POINT_2F origin;
        float scale;
        Microsoft::WRL::ComPtr<IDWriteTextLayout> layout;
    };
    std::vector<Line> lines_;
    int width_{}, height_{};
};
