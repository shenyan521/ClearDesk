//! ClearDesk large-folder plate, bottom caption and overflow miniatures.
use super::*;

pub struct FolderDraw<'a> {
    pub title: &'a str,
    pub expanded: bool,
    pub opacity: f32,
    pub state: TitleState,
    pub style: FenceStyle,
    pub up_button: bool,
}

pub struct FolderMoreDraw<'a> {
    pub rect: Rect,
    pub icons: &'a [(&'a str, Option<&'a Image>)],
    pub remaining: usize,
    pub hovered: bool,
    pub pressed: bool,
}

impl FenceChrome {
    #[allow(clippy::too_many_arguments)]
    pub fn draw_folder(
        &self,
        session: &DrawingSession<'_>,
        theme: &Theme,
        scale: f32,
        width: f32,
        height: f32,
        folder: &FolderDraw<'_>,
    ) -> Result<()> {
        session.clear(ColorF::TRANSPARENT);
        let px = Px::new(scale);
        let caption_h = theme.title_height.min(height);
        let body_h = (height - caption_h).max(1.0);
        let outer = Rect::from_xywh(1.0, 1.0, (width - 2.0).max(0.0), (body_h - 2.0).max(0.0));
        let radius = 28.0f32
            .min(outer.width().min(outer.height()) * 0.5)
            .max(0.0);
        let mut fill = theme.solid_fill;
        if let Some(tint) = folder.style.tint.filter(|_| !folder.style.tint_title_only) {
            fill = lerp(fill, tint, 0.25);
        }
        fill.a = folder.opacity.clamp(0.0, 1.0);
        if fill.a > 0.0 {
            let brush = session.create_solid_brush(fill)?;
            session.fill_rounded_rect(&RoundedRect::uniform(outer, radius), &brush);
        }
        // Hover reveals an outline only, never a filled plate.
        if folder.state.outline > 0.0 {
            let stroke = session
                .create_solid_brush(with_alpha(theme.selection_stroke, folder.state.outline))?;
            session.draw_rounded_rect(&px.ring(outer, radius), &stroke, px.hair());
        }
        let ink = folder.style.title_color.unwrap_or(theme.text_primary);
        let text = session.create_solid_brush(ink)?;
        let halo = session.create_solid_brush(halo_color(ink, 1.0))?;
        let caption = Rect::from_xywh(48.0, body_h, (width - 120.0).max(1.0), caption_h);
        let format = self.tab_format(folder.style.title_size.max(1));
        draw_caption(session, folder.title, format, &caption, &text, Some(&halo));
        let toggle = Rect::from_xywh(
            (width - 68.0).max(0.0),
            body_h + 4.0,
            60.0,
            (caption_h - 8.0).max(1.0),
        );
        if folder.state.chevron_hover > 0.0 || folder.state.chevron_pressed {
            let brush = session.create_solid_brush(with_alpha(
                theme.subtle_hover,
                if folder.state.chevron_pressed {
                    1.0
                } else {
                    folder.state.chevron_hover
                },
            ))?;
            session.fill_rounded_rect(&RoundedRect::uniform(toggle, 10.0), &brush);
        }
        draw_caption(
            session,
            if folder.expanded { "收起" } else { "展开" },
            &self.count_format,
            &toggle,
            &text,
            Some(&halo),
        );
        if folder.up_button {
            let rect = Rect::from_xywh(8.0, body_h + 4.0, 32.0, (caption_h - 8.0).max(1.0));
            if folder.state.up_hover > 0.0 || folder.state.up_pressed {
                let brush = session.create_solid_brush(with_alpha(theme.subtle_hover, 1.0))?;
                session.fill_rounded_rect(&RoundedRect::uniform(rect, 10.0), &brush);
            }
            session.draw_text("\u{E70E}", &self.glyph_format, &rect, &text);
        }
        Ok(())
    }

    pub fn draw_folder_more(
        &self,
        session: &DrawingSession<'_>,
        theme: &Theme,
        bitmaps: &mut BitmapCache,
        more: &FolderMoreDraw<'_>,
    ) -> Result<()> {
        let cell = more.rect;
        let side = (cell.width().min(cell.height()) - 12.0).clamp(1.0, 60.0);
        let rect = Rect::from_xywh(
            cell.left + (cell.width() - side) / 2.0,
            cell.top + (cell.height() - side) / 2.0,
            side,
            side,
        );
        let brush = session.create_solid_brush(with_alpha(
            theme.text_primary,
            if more.pressed {
                0.22
            } else if more.hovered {
                0.16
            } else {
                0.08
            },
        ))?;
        session.fill_rounded_rect(&RoundedRect::uniform(rect, side * 0.25), &brush);
        let edge = side * 0.28;
        for (i, (key, image)) in more.icons.iter().take(4).enumerate() {
            let dest = Rect::from_xywh(
                rect.left + side * 0.13 + (i % 2) as f32 * side * 0.44,
                rect.top + side * 0.09 + (i / 2) as f32 * side * 0.36,
                edge,
                edge,
            );
            if let Some(image) = image {
                let bitmap = bitmaps.get_or_upload(session, key, image)?;
                session.draw_bitmap(&bitmap, &dest, 1.0);
            } else {
                let dot = session.create_solid_brush(with_alpha(theme.text_primary, 0.55))?;
                session.fill_rounded_rect(&RoundedRect::uniform(dest, edge * 0.25), &dot);
            }
        }
        let ink = theme.text_primary;
        let brush = session.create_solid_brush(ink)?;
        let halo = session.create_solid_brush(halo_color(ink, 1.0))?;
        let caption = Rect::from_xywh(cell.left, rect.bottom - 1.0, cell.width(), 20.0);
        draw_caption(
            session,
            &format!("更多 · {}", more.remaining),
            &self.count_format,
            &caption,
            &brush,
            Some(&halo),
        );
        Ok(())
    }
}
