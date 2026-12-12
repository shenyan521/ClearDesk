#include "pch.h"
#include "Ocr/LwPpOcrEngine.h"
#include "Ocr/SystemOcr.h"
#include <chrono>
#include <iostream>

// No App::init, desktop capture, user settings or network access.
int wmain(int argc, wchar_t** argv) {
    winrt::init_apartment(winrt::apartment_type::multi_threaded);
    const bool system = argc > 1 && std::wstring_view(argv[1]) == L"system";
    auto recognize = system ? SystemOcr::recognize : LwPpOcrEngine::recognize;
    const wchar_t* faces[] = {L"Segoe UI", L"Consolas", L"Arial", L"Microsoft YaHei UI"};
    const wchar_t* samples[] = {L"Press L1 to continue!", L"Level 1! L101", L"L1 1L L! I1l",
        L"C:\\Lab\\L1", L"if (!ok) L1", L"位置 L1 第1列!", L"L1! 1L!", L"Hello! 101"};
    HDC dc = CreateCompatibleDC(nullptr);
    std::cout << "split\tfont\tpx\tdark\texpected\tactual\tus\n";
    for (int face = 0; face < 4; ++face) for (int px : {12, 15, 18, 24}) {
        HFONT font = CreateFontW(-px, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, faces[face]);
        auto oldFont = SelectObject(dc, font);
        for (bool dark : {false, true}) for (auto text : samples) {
            SIZE size{};
            int len = static_cast<int>(wcslen(text));
            GetTextExtentPoint32W(dc, text, len, &size);
            const int w = size.cx + 24, h = size.cy + 16;
            BITMAPINFO info{};
            info.bmiHeader = {sizeof(BITMAPINFOHEADER), w, -h, 1, 32, BI_RGB};
            void* pixels = nullptr;
            auto bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
            if (!bmp || !font) return 2;
            auto oldBmp = SelectObject(dc, bmp);
            SetTextColor(dc, dark ? 0xfafafa : 0x161616);
            SetBkColor(dc, dark ? 0x161616 : 0xfafafa);
            RECT rect{0, 0, w, h};
            if (!ExtTextOutW(dc, 12, 8, ETO_OPAQUE, &rect, text, len, nullptr)) return 3;
            GdiFlush();
            auto start = std::chrono::steady_clock::now();
            auto result = recognize(w, h, static_cast<BYTE*>(pixels));
            auto us = std::chrono::duration_cast<std::chrono::microseconds>(std::chrono::steady_clock::now()-start);
            SelectObject(dc, oldBmp);
            DeleteObject(bmp);
            if (result.engineUnavailable) { std::cerr << Ling::Util::convertToStr(result.error); return 4; }
            for (auto& c : result.text) if (c == '\n' || c == '\r' || c == '\t') c = ' ';
            std::cout << (face < 2 ? "dev" : "holdout") << '\t' << face << '\t' << px << '\t' << dark
                << '\t' << Ling::Util::convertToStr(text) << '\t' << Ling::Util::convertToStr(result.text)
                << '\t' << us.count() << '\n';
        }
        SelectObject(dc, oldFont);
        DeleteObject(font);
    }
    DeleteDC(dc);
    LwPpOcrEngine::release();
}
