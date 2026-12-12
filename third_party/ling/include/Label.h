#pragma once
#include <string>
#include "Node.h"
#include "Color.h"

namespace Ling {
    class WinBase;

    // 复合组件：外层是一个标准 flex 容器（支持 flexGrow/setBg/对齐 等所有 Node 特性），
    // 内层是一个私有的 Text 节点，负责实际的文本绘制。
    // surface 尺寸只随文字 metric 走，与容器尺寸无关。
    class Label : public Node
    {
    public:
        Label(WinBase* win);
        ~Label();
        std::wstring getText();
        void setText(const std::wstring& text);
        void setFontSize(float val);
        void setFontFamily(const std::wstring& val);
        void setFontWeight(int weight);
        void setColor(Color color);
        void setSelectable(bool val);
        void setHandCursor(bool val);
        void setTextRangeColor(int start, int end, Color color);
        // Clicked text cluster's UTF-16 index. Dragging to select does not fire this event.
        using TextClickHandler = winrt::delegate<Label*, int>;
        class TextClickEvent : public winrt::event<TextClickHandler> {
        public:
            winrt::event_token add(const TextClickHandler& handler);
        private:
            friend class Label;
            explicit TextClickEvent(Label& owner) : owner(owner) {}
            Label& owner;
        };
        TextClickEvent onTextClick{ *this };
    private:
        class Text;
        void subscribeInput();
        int hitText(POINT pos, bool nearest, bool trailing = false) const;
        void onDown(POINT pos, bool isRight);
        void onMove(POINT pos);
        void onUp(POINT pos, bool isRight);
        void clearSelection();
        Text* text{ nullptr };
        bool selectionActive{ false };
        bool selectable{ false }, handCursor{ false }, inputSubscribed{ false };
        bool pressed{ false }, moved{ false };
        POINT pressPos{};
        int selectionAnchor{ 0 }, selectionEnd{ 0 };
        winrt::event_token downTok{}, moveTok{}, upTok{}, cursorTok{}, keyTok{}, blurTok{};
    };
}
