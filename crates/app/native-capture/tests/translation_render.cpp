#include "pch.h"
#include <windows.h>
#include <wincodec.h>
#include <d2d1.h>
#include "Translate/ImageTranslation.h"
#include "Translate/TranslateService.h"
#include "Translate/BergamotEngine.h"
#include "Translate/AiTranslate.h"
#include "Setting.h"
#include "Ocr/LwPpOcrEngine.h"
#include <future>
#include <iostream>

using Microsoft::WRL::ComPtr;
#define CHECK(x) do { if (FAILED(x)) { std::cerr << "failed: " #x; return 2; } } while (0)

const std::filesystem::path& clearDeskCaptureDataPath() {
    static const auto fixture = std::filesystem::current_path();
    return fixture;
}

int wmain(int argc, wchar_t** argv) {
    const bool ai = argc == 3 && std::wstring_view(argv[1]) == L"ai";
    const bool live = ai || (argc == 2 && std::wstring_view(argv[1]) == L"offline");
    CHECK(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    if (ai) {
        Setting::init();
        auto* settings = Setting::get();
        settings->setAiTranslateFormat(L"openai_responses");
        settings->setAiTranslateUrl(argv[2]);
        settings->setAiTranslateModel(L"fixture-model");
        settings->setAiTranslateKey(L"fixture-key");
        const auto cfg = AiTranslate::currentConfig();
        std::promise<bool> ready;
        AiTranslate::testConnection(cfg, [&](bool ok, const std::wstring& message) {
            if (!ok) std::wcerr << message << L'\n';
            ready.set_value(ok);
        });
        if (!ready.get_future().get()) return 10;
        const TranslateRequest sample{L"Hello", L"en", L"zh-CN", L"ai"};
        const auto unauthorized = AiTranslate::translateSync(sample, cfg);
        if (unauthorized.ok || unauthorized.error.find(L"HTTP 401") == std::wstring::npos ||
            unauthorized.error.find(cfg.key) != std::wstring::npos) return 11;
        const auto incomplete = AiTranslate::translateSync(sample, cfg);
        if (incomplete.ok || incomplete.error.find(L"max_output_tokens") == std::wstring::npos) return 12;
    }
    ComPtr<IWICImagingFactory> wic;
    CHECK(CoCreateInstance(CLSID_WICImagingFactory,nullptr,CLSCTX_INPROC_SERVER,IID_PPV_ARGS(&wic)));
    ComPtr<ID2D1Factory> d2d;
    CHECK(D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED,d2d.GetAddressOf()));
    ComPtr<IDWriteFactory> write;
    CHECK(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED,__uuidof(IDWriteFactory),
        reinterpret_cast<IUnknown**>(write.GetAddressOf())));
    constexpr int w = 341, h = 153;
    ComPtr<IWICBitmap> bmp;
    CHECK(wic->CreateBitmap(w,h,GUID_WICPixelFormat32bppPBGRA,WICBitmapCacheOnLoad,&bmp));
    ComPtr<ID2D1RenderTarget> target;
    auto props = D2D1::RenderTargetProperties(D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM,D2D1_ALPHA_MODE_PREMULTIPLIED),96,96);
    CHECK(d2d->CreateWicBitmapRenderTarget(bmp.Get(),props,&target));
    ComPtr<ID2D1SolidColorBrush> blue;
    CHECK(target->CreateSolidColorBrush(D2D1::ColorF(0x009BFAu),&blue));
    ComPtr<IDWriteTextFormat> font;
    CHECK(write->CreateTextFormat(L"Segoe UI",nullptr,DWRITE_FONT_WEIGHT_NORMAL,DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,24,L"en-US",&font));
    font->SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
    font->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
    target->BeginDraw();
    target->Clear(D2D1::ColorF(D2D1::ColorF::White));
    target->DrawText(L"Topic owner",11,font.Get(),{0,0,w,h},blue.Get());
    CHECK(target->EndDraw());
    std::vector<BYTE> src(w*h*4), out(src.size());
    CHECK(bmp->CopyPixels(nullptr,w*4,UINT(src.size()),src.data()));
    OcrRegion r{L"Topic owner",L"",95,59,151,35};
    std::wstring translated = L"主题所有者";
    if (live) {
        auto recognized = LwPpOcrEngine::recognize(w,h,src.data());
        LwPpOcrEngine::release();
        if (!recognized.ok || recognized.regions.size()!=1 || recognized.text!=r.text) return 7;
        r = recognized.regions.front();
        const std::wstring provider = ai ? L"ai" : L"offline";
        TranslateRequest request{r.text,L"en",L"zh-CN",provider};
        TranslateResult result;
        TranslateService::instance().translateSegments({r.text},request,[&](const auto& tr){ result=tr; },false);
        if (!ai) BergamotEngine::release();
        if (!result.ok || result.providerUsed!=provider || result.text!=translated) {
            std::wcerr << L"unexpected translation: " << result.error << L'\n';
            return 8;
        }
        translated = result.text;
        std::cout << "OCR box: " << r.x << ',' << r.y << ' ' << r.w << 'x' << r.h << '\n';
        if (!ai) {
            request.targetLang = L"ru";
            TranslateService::instance().translateSegments({r.text},request,[&](const auto& tr){ result=tr; },false);
            if (result.ok || result.providerUsed!=L"offline" || result.error.empty()) return 9;
        }
    }
    ImageTranslation layer;
    if (layer.prepare(write.Get(),src,w,h,{r},{}) ||
        !layer.prepare(write.Get(),src,w,h,{r},{translated})) return 3;
    target->BeginDraw();
    if (!layer.paint(target.Get())) return 4;
    CHECK(target->EndDraw());
    CHECK(bmp->CopyPixels(nullptr,w*4,UINT(out.size()),out.data()));
    int changed=0, colored=0;
    for (int y=0;y<h;y++) for (int x=0;x<w;x++) {
        auto i=4*(y*w+x);
        if (memcmp(&src[i],&out[i],4)!=0) {
            if (x+1<=r.x || x>=r.x+r.w || y+1<=r.y || y>=r.y+r.h) return 5;
            ++changed;
        }
        if (out[i]>220 && out[i+1]>110 && out[i+1]<190 && out[i+2]<50) ++colored;
    }
    if (changed<300 || colored<80) return 6;
    ComPtr<IWICStream> stream;
    CHECK(wic->CreateStream(&stream));
    CHECK(stream->InitializeFromFilename(ai ? L"translation-ai.png" : live ? L"translation-offline.png" : L"translation-preview.png",GENERIC_WRITE));
    ComPtr<IWICBitmapEncoder> enc;
    CHECK(wic->CreateEncoder(GUID_ContainerFormatPng,nullptr,&enc));
    CHECK(enc->Initialize(stream.Get(),WICBitmapEncoderNoCache));
    ComPtr<IWICBitmapFrameEncode> frame;
    CHECK(enc->CreateNewFrame(&frame,nullptr));
    CHECK(frame->Initialize(nullptr));
    CHECK(frame->WriteSource(bmp.Get(),nullptr));
    CHECK(frame->Commit());
    CHECK(enc->Commit());
    std::cout << "Changed: " << changed << ", blue: " << colored << "\n";
}
