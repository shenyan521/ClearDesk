#pragma once
#include "ScrollerBox.h"
#include <climits>

namespace Ling {
    // Node x/y remain unscrolled layout coordinates. ScrollerBox moves only its
    // content visual; window input must include every ancestor's scroll offset.
    inline float ancestorScrollY(const Node& node)
    {
        float offset = 0.f;
        for (auto* parent = node.parent; parent; parent = parent->parent) {
            if (const auto* scroller = dynamic_cast<const ScrollerBox*>(parent))
                offset += scroller->getScrollY();
        }
        return offset;
    }

    inline POINT windowToLayout(const Node& node, POINT point)
    {
        // Preserve WinBase's mouse-leave sentinel without overflowing LONG.
        if (point.x != INT_MAX && point.y != INT_MAX)
            point.y += static_cast<LONG>(ancestorScrollY(node));
        return point;
    }
}
