//! Full-window Now Playing & Karaoke Lyrics view modeled on ytm-rs, with
//! blurred album-art backdrop, syllable-synced sweep animation, multi-provider
//! source picker, translation/romanization toggles, timing offset, and a
//! hover popout `...` menu.

use std::sync::Arc;
use std::time::Duration;

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, Sense, Stroke, UiBuilder, pos2, vec2,
};

use crate::api::models::PlayableItem;
use crate::app::App;
use crate::i18n::{gettext, pgettext};
use crate::lyrics::{LyricsProvider, LyricsSource, SyncKind};
use crate::model::{Action, Loadable, NowPlayingTab, Page, RowContext};
use crate::theme::{self, Icon};

use super::karaoke::KaraokeFrame;
use super::widgets::{self, TrackRow};

const LYRICS_BESIDE_WIDTH: f32 = 660.0;
const COVER_BESIDE_MIN_WIDTH: f32 = 860.0;
const BACKDROP_GLOW: f32 = 0.2;
const BACKDROP_DIM: std::ops::RangeInclusive<f32> = 0.2..=0.32;

pub fn fullscreen(app: &mut App, ui: &mut egui::Ui) {
    egui::CentralPanel::default()
        .frame(Frame::new().fill(theme::Palette::dark().window))
        .show(ui, |ui| {
            let rect = ui.max_rect();
            background(app, ui, rect);
            #[cfg(feature = "milkdrop")]
            if ui
                .interact(rect, ui.id().with("lyrics-backdrop"), Sense::click())
                .clicked()
            {
                app.actions.push(Action::ToggleLyricsMilkdrop);
            }
            let top = theme::titlebar_inset(ui.ctx()) + 16.0;
            if app.now_playing().is_some() && rect.width() >= COVER_BESIDE_MIN_WIDTH {
                with_cover(app, ui, rect, top);
            } else {
                compact_layout(app, ui, rect, top);
            }
        });
}

fn compact_layout(app: &mut App, ui: &mut egui::Ui, rect: Rect, top: f32) {
    let width = fullscreen_content_width(rect.width());
    let header_band = Rect::from_min_max(
        pos2(rect.left() + 20.0, rect.top() + top),
        pos2(rect.right() - 20.0, rect.bottom() - 24.0),
    );
    let mut header = ui.new_child(UiBuilder::new().max_rect(header_band));
    fullscreen_header(app, &mut header);
    let content_top = header.min_rect().bottom() + 14.0;
    let region = Rect::from_min_max(
        pos2(rect.center().x - width / 2.0, content_top),
        pos2(rect.center().x + width / 2.0, rect.bottom() - 24.0),
    );
    let mut content = ui.new_child(UiBuilder::new().max_rect(region));
    track_heading(app, &mut content);
    content.add_space(16.0);
    right_panel_contents(app, &mut content, true);
}

fn with_cover(app: &mut App, ui: &mut egui::Ui, rect: Rect, top: f32) {
    let outer = Rect::from_min_max(
        pos2(rect.left() + 36.0, rect.top() + top),
        pos2(rect.right() - 36.0, rect.bottom() - 28.0),
    );
    let mut header = ui.new_child(UiBuilder::new().max_rect(outer));
    fullscreen_header(app, &mut header);
    let below = Rect::from_min_max(
        pos2(outer.left(), header.min_rect().bottom() + 20.0),
        outer.max,
    );

    let gap = 56.0;
    let queue_width = if app.show_queue_panel {
        app.settings.queue_width.clamp(
            super::queue::FULLSCREEN_COLUMN_MIN,
            super::queue::FULLSCREEN_COLUMN_MAX,
        )
    } else {
        0.0
    };
    let queue_gap = if app.show_queue_panel { gap } else { 0.0 };
    let work_right = below.right() - queue_width - queue_gap;
    if app.show_queue_panel {
        let queue_rect = Rect::from_min_max(
            pos2(below.right() - queue_width, below.top()),
            pos2(below.right(), below.bottom()),
        );
        let mut queue_ui = ui.new_child(UiBuilder::new().max_rect(queue_rect));
        super::queue::fullscreen_column(app, &mut queue_ui);
    }

    let side = ((work_right - below.left()) * 0.36)
        .min(below.height() - 96.0)
        .clamp(220.0, 480.0);
    if app.np_tab == NowPlayingTab::Lyrics && !has_lyrics_words(app) {
        let center_x = (below.left() + work_right) * 0.5;
        let solo_side = ((work_right - below.left()) * 0.42)
            .min(below.height() - 160.0)
            .clamp(220.0, 440.0);
        let cover_h = solo_side + 86.0;
        let cover_top = (below.center().y - (cover_h + 72.0) * 0.5).max(below.top());
        let cover_col = Rect::from_min_size(
            pos2(center_x - solo_side * 0.5, cover_top),
            vec2(solo_side, cover_h),
        );
        big_cover(app, ui, cover_col, Align::Center);
        centered_empty_lyrics_status(
            app,
            ui,
            Rect::from_min_max(
                pos2(below.left(), cover_col.bottom() + 12.0),
                pos2(work_right, below.bottom()),
            ),
        );
        return;
    }

    let right_width = (work_right - below.left() - side - gap).clamp(240.0, LYRICS_BESIDE_WIDTH);
    let group_left = (below.left()
        + (work_right - below.left() - (side + gap + right_width)) * 0.5)
        .max(below.left());
    let cover_col = Rect::from_min_size(
        pos2(group_left, below.center().y - (side + 86.0) / 2.0),
        vec2(side, side + 86.0),
    );
    big_cover(app, ui, cover_col, Align::Min);

    let panel_rect = Rect::from_min_max(
        pos2(cover_col.right() + gap, below.top()),
        pos2(
            (cover_col.right() + gap + right_width).min(work_right),
            below.bottom(),
        ),
    );
    let mut panel_ui = ui.new_child(UiBuilder::new().max_rect(panel_rect));
    right_panel_contents(app, &mut panel_ui, false);
}

fn fullscreen_header(app: &mut App, ui: &mut egui::Ui) {
    let palette = theme::Palette::dark();
    let footprint = fastframe_titlebar::footprint(ui.ctx(), theme::CUSTOM_TOP_BAR_HEIGHT);
    let left_pad = if footprint.left > 0.0 {
        footprint.left + 8.0
    } else {
        0.0
    };
    let right_pad = if footprint.right > 0.0 {
        (footprint.right + 14.0 - 20.0).max(0.0)
    } else {
        0.0
    };
    let full_rect = ui.available_rect_before_wrap();
    let safe_rect = Rect::from_min_max(
        pos2(full_rect.left() + left_pad, full_rect.top()),
        pos2(full_rect.right() - right_pad, full_rect.bottom()),
    );
    let mut header_ui = ui.new_child(UiBuilder::new().max_rect(safe_rect));
    let header_rect = header_ui.available_rect_before_wrap();
    header_ui.horizontal(|ui| {
        if theme::icon_button(
            ui,
            Icon::ChevronDown,
            20.0,
            Color32::from_gray(220),
            Color32::WHITE,
            &gettext(app.locale, "Close"),
        )
        .clicked()
        {
            if app.lyrics_fullscreen.is_some() {
                app.actions.push(Action::SetLyricsFullscreen(false));
            } else {
                app.actions.push(Action::ToggleLyricsPanel);
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let menu_right = ui.cursor().right();
            let (dots_resp, menu_open) = options_menu(app, ui);

            ui.add_space(6.0);
            let fs_icon = if app.lyrics_fullscreen.is_some() {
                Icon::Shrink
            } else {
                Icon::Expand
            };
            let fs_btn = theme::icon_button(
                ui,
                fs_icon,
                16.0,
                Color32::from_gray(220),
                Color32::WHITE,
                &gettext(
                    app.locale,
                    if app.lyrics_fullscreen.is_some() {
                        "Leave full screen (Esc)"
                    } else {
                        "Full screen lyrics"
                    },
                ),
            );
            if fs_btn.clicked() {
                app.actions
                    .push(Action::SetLyricsFullscreen(app.lyrics_fullscreen.is_none()));
            }

            if app.np_tab == NowPlayingTab::Lyrics && !app.lyrics_following {
                ui.add_space(6.0);
                let follow_btn = frosted_tab_pill(
                    ui,
                    &palette,
                    &pgettext(app.locale, "lyrics", "Follow"),
                    false,
                );
                if follow_btn.clicked() {
                    app.actions.push(Action::FollowLyrics);
                }
            }

            let extras_id = egui::Id::new("np-header-extras-state");
            let (full_w, focused) = ui
                .ctx()
                .data(|d| d.get_temp::<(f32, bool)>(extras_id))
                .unwrap_or((220.0, false));
            let near = Rect::from_min_max(
                pos2(ui.cursor().right() - full_w - 36.0, header_rect.top() - 4.0),
                pos2(menu_right + 12.0, header_rect.top() + 44.0),
            );
            let hovered = dots_resp.hovered()
                || fs_btn.hovered()
                || ui
                    .input(|i| i.pointer.hover_pos())
                    .is_some_and(|p| near.contains(p));
            let want_open = hovered || focused || menu_open || app.np_tab != NowPlayingTab::Lyrics;
            let anim_t = ui.ctx().animate_bool_with_time(
                egui::Id::new("np-header-extras-anim"),
                want_open,
                0.18,
            );
            if anim_t <= 0.01 {
                ui.ctx()
                    .data_mut(|d| d.insert_temp(extras_id, (full_w, false)));
                return;
            }
            ui.add_space(6.0);
            let (measured_w, now_focused) = header_extras_strip(app, ui, &palette, full_w, anim_t);
            ui.ctx()
                .data_mut(|d| d.insert_temp(extras_id, (measured_w, now_focused)));
        });
    });
    ui.advance_cursor_after_rect(header_ui.min_rect());
}

fn header_extras_strip(
    app: &mut App,
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    full_w: f32,
    t: f32,
) -> (f32, bool) {
    let (slot, _) = ui.allocate_exact_size(vec2(full_w * t, 32.0), Sense::hover());
    let mut strip_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_max(
                pos2(slot.right() - full_w, slot.top()),
                slot.max,
            ))
            .layout(Layout::right_to_left(Align::Center)),
    );
    strip_ui.set_clip_rect(slot.intersect(ui.clip_rect()));
    strip_ui.multiply_opacity(t);
    strip_ui.spacing_mut().item_spacing.x = 6.0;

    let rel_btn = frosted_tab_pill(
        &mut strip_ui,
        palette,
        &gettext(app.locale, "Related"),
        app.np_tab == NowPlayingTab::Related,
    );
    if rel_btn.clicked() {
        app.actions
            .push(Action::SetNowPlayingTab(NowPlayingTab::Related));
    }

    let up_btn = frosted_tab_pill(
        &mut strip_ui,
        palette,
        &gettext(app.locale, "Up next"),
        app.np_tab == NowPlayingTab::UpNext,
    );
    if up_btn.clicked() {
        app.actions
            .push(Action::SetNowPlayingTab(NowPlayingTab::UpNext));
    }

    let lyr_btn = frosted_tab_pill(
        &mut strip_ui,
        palette,
        &gettext(app.locale, "Lyrics"),
        app.np_tab == NowPlayingTab::Lyrics,
    );
    if lyr_btn.clicked() {
        app.actions
            .push(Action::SetNowPlayingTab(NowPlayingTab::Lyrics));
    }

    let focused = rel_btn.has_focus() || up_btn.has_focus() || lyr_btn.has_focus();
    let measured = strip_ui.min_rect().width().max(180.0);
    (measured, focused)
}

fn frosted_tab_pill(
    ui: &mut egui::Ui,
    _palette: &theme::Palette,
    label: &str,
    active: bool,
) -> egui::Response {
    let font = theme::semibold(13.0);
    let galley = crate::bidi::layout(
        ui.painter(),
        label,
        font,
        if active {
            Color32::BLACK
        } else {
            Color32::WHITE
        },
        200.0,
        1,
        None,
    );
    let size = vec2(galley.size().x + 22.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if active {
            Color32::WHITE
        } else if resp.hovered() {
            Color32::from_rgba_unmultiplied(255, 255, 255, 42)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 22)
        };
        ui.painter().rect_filled(rect, CornerRadius::same(14), fill);
        let text_pos = pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(
            text_pos,
            galley,
            if active {
                Color32::BLACK
            } else {
                Color32::WHITE
            },
        );
    }
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn options_menu(app: &mut App, ui: &mut egui::Ui) -> (egui::Response, bool) {
    let size = vec2(32.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let popup_id = egui::Popup::default_response_id(&resp);
    let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    if ui.is_rect_visible(rect) {
        let fill = if open || resp.hovered() {
            Color32::from_rgba_unmultiplied(255, 255, 255, 44)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 24)
        };
        ui.painter().circle_filled(rect.center(), 16.0, fill);
        let dot_color = if open || resp.hovered() {
            Color32::WHITE
        } else {
            Color32::from_gray(230)
        };
        for dx in [-5.0, 0.0, 5.0] {
            ui.painter()
                .circle_filled(rect.center() + vec2(dx, 0.0), 1.6, dot_color);
        }
    }
    let resp = resp
        .on_hover_text(gettext(app.locale, "Options"))
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    let dark = theme::Palette::dark();
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(
            Frame::new()
                .fill(Color32::from_rgb(24, 24, 30))
                .stroke(Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                ))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(8)),
        )
        .show(|ui| {
            ui.set_width(260.0);
            menu_body_contents(app, ui, &dark);
        });

    (resp, open)
}

fn menu_body_contents(app: &mut App, ui: &mut egui::Ui, palette: &theme::Palette) {
    let Some(now) = app.now_playing() else {
        return;
    };

    // Quick-action top icon bar (Resonix actions only, no duplicate rows below).
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let saved = app.is_saved(&now.uri) == Some(true);
        if menu_icon_btn(
            ui,
            if saved {
                Icon::HeartFilled
            } else {
                Icon::Heart
            },
            if saved {
                palette.accent
            } else {
                Color32::WHITE
            },
            &gettext(
                app.locale,
                if saved {
                    "Remove from Liked Songs"
                } else {
                    "Save to Liked Songs"
                },
            ),
        )
        .clicked()
        {
            app.actions.push(Action::ToggleSaved(now.uri.clone()));
            ui.close();
        }
        if menu_icon_btn(
            ui,
            Icon::ListPlus,
            Color32::WHITE,
            &gettext(app.locale, "Add to queue"),
        )
        .clicked()
        {
            app.actions.push(Action::AddToQueue {
                uri: now.uri.clone(),
                label: now.title.clone(),
            });
            ui.close();
        }
        if menu_icon_btn(
            ui,
            Icon::Radio,
            Color32::WHITE,
            &gettext(app.locale, "Go to song radio"),
        )
        .clicked()
        {
            app.actions.push(Action::Open(Page::Radio(now.uri.clone())));
            ui.close();
        }
    });

    widgets::menu_separator(ui, palette);

    // Lyrics provider selector + Translation + Romanization + Timing controls.
    let active_src = app.active_lyrics_source().cloned();
    let (active_name, active_sync) = match &active_src {
        Some(src) => (src.provider.name(), Some(src.sync)),
        None => ("No lyrics", None),
    };
    let can_pick = !app.lyrics_sources.is_empty();
    let src_row_id = ui.make_persistent_id("np-lyrics-source-sub");
    let prev_src_rect = ui
        .ctx()
        .data(|d| d.get_temp::<Rect>(src_row_id))
        .unwrap_or(Rect::NOTHING);
    let src_open = menu_value_row(
        ui,
        &gettext(app.locale, "Lyrics source"),
        active_name,
        active_sync.map(sync_dot_color),
        can_pick,
        src_row_id,
    );
    let src_hover = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
        src_open.rect.expand(4.0).contains(p) || prev_src_rect.expand(6.0).contains(p)
    });
    if can_pick && (src_open.hovered() || src_hover) {
        let popup_anchor = pos2(ui.max_rect().left() - 294.0, src_open.rect.top() - 4.0);
        let area_resp = egui::Area::new(src_row_id.with("panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(popup_anchor)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(24, 24, 30))
                    .stroke(Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                    ))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(276.0);
                        let sources = app.lyrics_sources.clone();
                        for src in sources {
                            let is_active = active_src
                                .as_ref()
                                .is_some_and(|a| a.provider == src.provider);
                            if source_picker_row(ui, src.provider.name(), src.sync, is_active)
                                .clicked()
                            {
                                app.actions.push(Action::SetLyricsSource(src.provider));
                            }
                        }
                    });
            });
        ui.ctx()
            .data_mut(|d| d.insert_temp(src_row_id, area_resp.response.rect));
    } else {
        ui.ctx().data_mut(|d| d.remove::<Rect>(src_row_id));
    }

    if menu_switch_row(
        ui,
        palette,
        &gettext(app.locale, "Translation"),
        app.lyrics_show_translation,
    )
    .clicked()
    {
        app.actions.push(Action::ToggleLyricsTranslation);
    }

    if menu_switch_row(
        ui,
        palette,
        &gettext(app.locale, "Romanization"),
        app.lyrics_show_romanization,
    )
    .clicked()
    {
        app.actions.push(Action::ToggleLyricsRomanization);
    }

    menu_timing_row(app, ui);

    let has_album = now.album_id.as_deref().is_some_and(|id| !id.is_empty());
    let has_artist = now
        .artists
        .first()
        .and_then(|a| a.id.as_deref())
        .is_some_and(|id| !id.is_empty());
    if has_album || has_artist {
        widgets::menu_separator(ui, palette);
    }
    if let Some(album_id) = now.album_id.clone()
        && !album_id.is_empty()
        && menu_action_row(ui, Icon::Disc, &gettext(app.locale, "Go to album")).clicked()
    {
        app.actions.push(Action::Open(Page::Album(album_id)));
        ui.close();
    }
    if let Some(artist_id) = now
        .artists
        .first()
        .and_then(|a| a.id.as_ref())
        .filter(|id| !id.is_empty())
        .cloned()
        && menu_action_row(ui, Icon::Music, &gettext(app.locale, "Go to artist")).clicked()
    {
        app.actions.push(Action::Open(Page::Artist(artist_id)));
        ui.close();
    }
}

fn sync_dot_color(sync: SyncKind) -> Color32 {
    match sync {
        SyncKind::Syllable => Color32::from_rgb(0x4a, 0xde, 0x80),
        SyncKind::Word => Color32::from_rgb(0x60, 0xa5, 0xfa),
        SyncKind::Line => Color32::from_rgb(0xfb, 0xbf, 0x24),
        SyncKind::Unsynced => Color32::from_gray(145),
    }
}

fn menu_icon_btn(ui: &mut egui::Ui, icon: Icon, tint: Color32, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(42.0, 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(8),
                Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            );
        }
        theme::paint_icon(ui, icon, rect, 16.0, tint);
    }
    resp.on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn menu_value_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    dot: Option<Color32>,
    opens: bool,
    _id: egui::Id,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), 30.0),
        if opens {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if ui.is_rect_visible(rect) {
        if opens && resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(7),
                Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            );
        }
        ui.painter().text(
            pos2(rect.left() + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            theme::regular(13.5),
            Color32::WHITE,
        );
        let val_x = rect.right() - if opens { 22.0 } else { 8.0 };
        let val_galley = crate::bidi::layout(
            ui.painter(),
            value,
            theme::regular(12.5),
            Color32::from_gray(180),
            120.0,
            1,
            Some(crate::bidi::ELLIPSIS),
        );
        let val_w = val_galley.size().x;
        ui.painter().galley(
            pos2(val_x - val_w, rect.center().y - val_galley.size().y * 0.5),
            val_galley,
            Color32::from_gray(180),
        );
        if let Some(color) = dot {
            ui.painter()
                .circle_filled(pos2(val_x - val_w - 8.0, rect.center().y), 3.0, color);
        }
        if opens {
            let arrow_rect = Rect::from_center_size(
                pos2(rect.right() - 12.0, rect.center().y),
                vec2(12.0, 12.0),
            );
            theme::paint_icon(
                ui,
                Icon::ChevronRight,
                arrow_rect,
                12.0,
                Color32::from_gray(170),
            );
        }
    }
    resp.on_hover_cursor(if opens {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn source_picker_row(
    ui: &mut egui::Ui,
    name: &str,
    sync: SyncKind,
    active: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(7),
                Color32::from_rgba_unmultiplied(255, 255, 255, 22),
            );
        }
        ui.painter().circle_filled(
            pos2(rect.left() + 12.0, rect.center().y),
            3.0,
            sync_dot_color(sync),
        );
        ui.painter().text(
            pos2(rect.left() + 24.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            theme::regular(13.5),
            Color32::WHITE,
        );
        let tag_x = rect.right() - if active { 26.0 } else { 10.0 };
        ui.painter().text(
            pos2(tag_x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            sync.label(),
            theme::regular(12.0),
            Color32::from_gray(165),
        );
        if active {
            let check_rect = Rect::from_center_size(
                pos2(rect.right() - 12.0, rect.center().y),
                vec2(12.0, 12.0),
            );
            theme::paint_icon(ui, Icon::Check, check_rect, 12.0, Color32::WHITE);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn menu_switch_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    label: &str,
    on: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(7),
                Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            );
        }
        ui.painter().text(
            pos2(rect.left() + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            theme::regular(13.5),
            Color32::WHITE,
        );
        let pill =
            Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(28.0, 16.0));
        let bg = if on {
            palette.accent
        } else {
            Color32::from_gray(75)
        };
        ui.painter().rect_filled(pill, CornerRadius::same(8), bg);
        let knob_x = if on {
            pill.right() - 8.0
        } else {
            pill.left() + 8.0
        };
        ui.painter()
            .circle_filled(pos2(knob_x, pill.center().y), 5.5, Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn menu_timing_row(app: &mut App, ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().text(
        pos2(rect.left() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        gettext(app.locale, "Timing"),
        theme::regular(13.5),
        Color32::WHITE,
    );
    let mut sub = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(vec2(4.0, 0.0)))
            .layout(Layout::right_to_left(Align::Center)),
    );
    sub.spacing_mut().item_spacing.x = 4.0;
    if theme::icon_button(
        &mut sub,
        Icon::ChevronRight,
        13.0,
        Color32::from_gray(200),
        Color32::WHITE,
        &gettext(app.locale, "Later (+0.1s)"),
    )
    .clicked()
    {
        app.actions.push(Action::ShiftLyricsTiming(100));
    }
    let secs = f64::from(app.lyrics_offset_ms) / 1000.0;
    let label = if app.lyrics_offset_ms == 0 {
        "0.0s".to_string()
    } else {
        format!("{secs:+.1}s")
    };
    let time_resp = sub.add(
        egui::Label::new(
            egui::RichText::new(label)
                .font(theme::regular(12.5))
                .color(Color32::from_gray(215)),
        )
        .sense(Sense::click()),
    );
    if time_resp.double_clicked() {
        app.actions.push(Action::ShiftLyricsTiming(0));
    }
    if theme::icon_button(
        &mut sub,
        Icon::ChevronLeft,
        13.0,
        Color32::from_gray(200),
        Color32::WHITE,
        &gettext(app.locale, "Earlier (-0.1s)"),
    )
    .clicked()
    {
        app.actions.push(Action::ShiftLyricsTiming(-100));
    }
}

fn menu_action_row(ui: &mut egui::Ui, icon: Icon, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(7),
                Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            );
        }
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(15.0, 15.0));
        theme::paint_icon(ui, icon, icon_rect, 15.0, Color32::from_gray(210));
        ui.painter().text(
            pos2(rect.left() + 30.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            theme::regular(13.5),
            Color32::WHITE,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn has_lyrics_words(app: &App) -> bool {
    app.active_lyrics_source()
        .is_some_and(|s| !s.lines.is_empty())
        || matches!(
            &app.lyrics,
            Loadable::Loaded(Some(l)) if !l.instrumental && !l.lines.is_empty()
        )
}

fn centered_status_line(ui: &mut egui::Ui, text: &str, font: egui::FontId, color: Color32) {
    let wrap_w = ui.available_width().max(120.0);
    let galley = crate::bidi::layout(ui.painter(), text, font, color, wrap_w, usize::MAX, None);
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().galley(rect.min, galley, color);
    }
}

fn centered_empty_lyrics_status(app: &mut App, ui: &mut egui::Ui, area: Rect) {
    let palette = theme::Palette::dark();
    let mut box_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Center)),
    );
    box_ui.spacing_mut().item_spacing.y = 8.0;
    match &app.lyrics {
        Loadable::NotLoaded | Loadable::Loading => {
            widgets::loading_row(&mut box_ui, &palette, app.locale);
        }
        Loadable::Failed(error) => {
            let message =
                gettext(app.locale, "Couldn't fetch the lyrics: {error}").replace("{error}", error);
            centered_status_line(
                &mut box_ui,
                &message,
                theme::regular(13.0),
                Color32::from_gray(225),
            );
            if theme::pill_button(
                &mut box_ui,
                &palette,
                &gettext(app.locale, "Try again"),
                false,
            )
            .clicked()
            {
                app.actions.push(Action::RetryLyrics);
            }
        }
        Loadable::Loaded(Some(l)) if l.instrumental => {
            centered_status_line(
                &mut box_ui,
                &gettext(app.locale, "Instrumental"),
                theme::semibold(15.0),
                Color32::WHITE,
            );
            centered_status_line(
                &mut box_ui,
                &gettext(app.locale, "No timed lyrics for this track."),
                theme::regular(13.0),
                Color32::from_gray(210),
            );
        }
        Loadable::Loaded(None) | Loadable::Loaded(Some(_)) => {
            centered_status_line(
                &mut box_ui,
                &gettext(app.locale, "No lyrics"),
                theme::semibold(15.0),
                Color32::WHITE,
            );
            centered_status_line(
                &mut box_ui,
                &gettext(app.locale, "No lyrics found for this track."),
                theme::regular(13.0),
                Color32::from_gray(210),
            );
        }
    }
}

fn right_panel_contents(app: &mut App, ui: &mut egui::Ui, centered: bool) {
    match app.np_tab {
        NowPlayingTab::Lyrics => fullscreen_contents(app, ui, centered),
        NowPlayingTab::UpNext => up_next_contents(app, ui),
        NowPlayingTab::Related => related_contents(app, ui),
    }
}

fn up_next_contents(app: &mut App, ui: &mut egui::Ui) {
    let dark = theme::Palette::dark();
    let Some(queue) = app.queue.get().cloned() else {
        widgets::empty_state(
            ui,
            &dark,
            Icon::ListMusic,
            &gettext(app.locale, "Up next is empty"),
            &gettext(app.locale, "Queue tracks to see them here."),
        );
        return;
    };
    let tracks: Vec<_> = queue.queue.into_iter().collect();
    if tracks.is_empty() {
        widgets::empty_state(
            ui,
            &dark,
            Icon::ListMusic,
            &gettext(app.locale, "Up next is empty"),
            &gettext(app.locale, "No upcoming tracks queued."),
        );
        return;
    }
    let uris: Arc<[String]> = tracks
        .iter()
        .map(|i| i.uri().to_string())
        .collect::<Vec<_>>()
        .into();
    let context = RowContext::Uris(Arc::clone(&uris));
    crate::autoscroll::show(
        ui,
        egui::ScrollArea::vertical()
            .id_salt("np-up-next-scroll")
            .auto_shrink([false, false]),
        egui::Vec2b::new(false, true),
        |ui| {
            for (index, item) in tracks.iter().enumerate() {
                widgets::track_row(
                    ui,
                    app,
                    TrackRow {
                        index,
                        number: Some(index + 1),
                        item,
                        context: &context,
                        show_cover: true,
                        show_album: false,
                        added_at: None,
                        added_by: None,
                        show_added_by: false,
                        show_plays: false,
                        compact: true,
                        thin: false,
                        shift: 0.0,
                        picked: false,
                        picked_songs: &[],
                        picked_positions: &[],
                        position: None,
                    },
                );
            }
        },
    );
}

fn related_contents(app: &mut App, ui: &mut egui::Ui) {
    let dark = theme::Palette::dark();
    let Some(now) = app.now_playing() else {
        return;
    };
    if !app.radio_pages.contains_key(&now.uri) {
        app.ensure_loaded(Page::Radio(now.uri.clone()));
    }
    let tracks_opt = app
        .radio_pages
        .get(&now.uri)
        .and_then(|p| p.songs.get())
        .cloned();
    let Some(tracks) = tracks_opt else {
        widgets::loading_row(ui, &dark, app.locale);
        return;
    };
    if tracks.is_empty() {
        widgets::empty_state(
            ui,
            &dark,
            Icon::Radio,
            &gettext(app.locale, "No related tracks"),
            &gettext(app.locale, "Try starting song radio from the menu."),
        );
        return;
    }
    let uris: Arc<[String]> = tracks
        .iter()
        .map(|t| t.uri.clone())
        .collect::<Vec<_>>()
        .into();
    let context = RowContext::Uris(Arc::clone(&uris));
    crate::autoscroll::show(
        ui,
        egui::ScrollArea::vertical()
            .id_salt(("np-related-scroll", &now.uri))
            .auto_shrink([false, false]),
        egui::Vec2b::new(false, true),
        |ui| {
            for (index, track) in tracks.iter().enumerate() {
                let item = PlayableItem::Track(track.clone());
                widgets::track_row(
                    ui,
                    app,
                    TrackRow {
                        index,
                        number: None,
                        item: &item,
                        context: &context,
                        show_cover: true,
                        show_album: false,
                        added_at: None,
                        added_by: None,
                        show_added_by: false,
                        show_plays: false,
                        compact: true,
                        thin: false,
                        shift: 0.0,
                        picked: false,
                        picked_songs: &[],
                        picked_positions: &[],
                        position: None,
                    },
                );
            }
        },
    );
}

fn big_cover(app: &mut App, ui: &mut egui::Ui, column: Rect, align: Align) {
    let Some(now) = app.now_playing() else {
        return;
    };
    let side = column.width();
    let cover = Rect::from_min_size(column.min, vec2(side, side));
    let radius = 10.0;
    ui.painter().add(
        egui::epaint::Shadow {
            offset: [0, 18],
            blur: 48,
            spread: 0,
            color: Color32::from_black_alpha(140),
        }
        .as_shape(cover, radius),
    );
    widgets::playing_cover(
        ui,
        &theme::Palette::dark(),
        app.backend.art(),
        "fullscreen-lyrics",
        now.art_url.as_deref().or(now.art_small.as_deref()),
        cover,
        radius,
    );
    let art = now.art_url.is_some() || now.art_small.is_some();
    cover_opens_immersive(app, ui, cover, art);
    let words = Rect::from_min_max(pos2(column.left(), cover.bottom() + 18.0), column.max);
    let mut text = ui.new_child(
        UiBuilder::new()
            .max_rect(words)
            .layout(Layout::top_down(align)),
    );
    text.spacing_mut().item_spacing.y = 4.0;
    text.add(
        egui::Label::new(
            egui::RichText::new(&now.title)
                .font(theme::semibold(22.0))
                .color(Color32::WHITE),
        )
        .truncate(),
    );
    text.add(
        egui::Label::new(
            egui::RichText::new(&now.subtitle)
                .font(theme::regular(14.0))
                .color(Color32::from_gray(225)),
        )
        .truncate(),
    );
}

fn fullscreen_content_width(viewport_width: f32) -> f32 {
    let available = (viewport_width - 48.0).max(0.0);
    (viewport_width * 0.72).clamp(400.0, 960.0).min(available)
}

fn preferred_backdrop_art(small: Option<String>, large: Option<String>) -> Option<String> {
    small.or(large)
}

fn backdrop_dim(glow: f32) -> f32 {
    (BACKDROP_GLOW / glow.max(0.01)).clamp(*BACKDROP_DIM.start(), *BACKDROP_DIM.end())
}

#[cfg(feature = "milkdrop")]
fn milkdrop_backdrop(app: &mut App, ui: &mut egui::Ui, rect: Rect) -> bool {
    use crate::milkdrop::pane::{Picture, UV};
    if !app.milkdrop_behind_lyrics() {
        return false;
    }
    let ctx = ui.ctx().clone();
    let pixels = rect.size() * ctx.pixels_per_point();
    let picture = app.milkdrop_picture(&ctx, [pixels.x, pixels.y]);
    let Picture::Frame(texture) = picture else {
        if picture == Picture::Waiting {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            app.actions.push(Action::LeaveImmersive);
        }
        return false;
    };
    app.immersive_arrived();
    let dim = ctx.animate_value_with_time(
        egui::Id::new("lyrics-backdrop-dim"),
        backdrop_dim(app.milkdrop_glow()),
        crate::motion::seconds(&ctx, 0.5),
    );
    let tint = Color32::from_gray((dim * 255.0).round() as u8);
    ui.painter()
        .with_clip_rect(rect)
        .image(texture, rect, UV, tint);
    if app.now_playing().is_some_and(|now| now.playing) {
        theme::visualiser_frame(&ctx, Some(app.milkdrop_pane_fps()));
    }
    true
}

#[cfg(feature = "milkdrop")]
pub fn immersive(app: &mut App, ui: &mut egui::Ui) -> bool {
    use crate::milkdrop::pane::{Picture, UV};
    let ctx = ui.ctx().clone();
    let rect = ctx.viewport_rect();
    ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
    let pixels = rect.size() * ctx.pixels_per_point();
    match app.milkdrop_picture(&ctx, [pixels.x, pixels.y]) {
        Picture::Frame(texture) => {
            ui.painter().image(texture, rect, UV, Color32::WHITE);
        }
        Picture::Waiting => ctx.request_repaint_after(Duration::from_millis(100)),
        Picture::None => app.actions.push(Action::LeaveImmersive),
    }
    if app.now_playing().is_some_and(|now| now.playing) {
        theme::visualiser_frame(&ctx, Some(app.milkdrop_pane_fps()));
    }
    let moved = ctx.input(|input| input.pointer.delta() != egui::Vec2::ZERO);
    let now = ctx.input(|input| input.time);
    let left = app.immersive_controls(moved, now);
    match left {
        Some(left) => ctx.request_repaint_after(Duration::from_secs_f64(left)),
        None => ctx.set_cursor_icon(egui::CursorIcon::None),
    }
    left.is_some()
}

#[cfg(feature = "milkdrop")]
pub fn immersive_click(app: &mut App, ui: &mut egui::Ui) {
    egui::CentralPanel::default()
        .frame(Frame::new())
        .show(ui, |ui| {
            let rect = ui.max_rect();
            if ui
                .interact(rect, ui.id().with("immersive"), Sense::click())
                .clicked()
            {
                app.actions.push(Action::LeaveImmersive);
            }
        });
}

fn cover_opens_immersive(app: &mut App, ui: &egui::Ui, cover: Rect, art: bool) {
    #[cfg(feature = "milkdrop")]
    if art
        && ui
            .interact(cover, ui.id().with("lyrics-cover"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    {
        app.actions.push(Action::EnterImmersive);
    }
    #[cfg(not(feature = "milkdrop"))]
    let _ = (app, ui, cover, art);
}

fn background(app: &mut App, ui: &mut egui::Ui, rect: Rect) {
    theme::apply_local(ui, &theme::Palette::dark());
    #[cfg(feature = "milkdrop")]
    if milkdrop_backdrop(app, ui, rect) {
        return;
    }
    let art = app
        .now_playing()
        .and_then(|now| preferred_backdrop_art(now.art_small, now.art_url));
    let painter = ui.painter().with_clip_rect(rect);
    if let Some(texture) = app
        .lyrics_backdrop
        .texture(ui.ctx(), app.backend.art(), art.as_deref())
    {
        painter.image(
            texture.id(),
            rect,
            cover_uv(rect.size(), texture.size_vec2()),
            Color32::from_gray(180),
        );
    }
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(120));
    widgets::paint_vertical_gradient(
        ui,
        rect,
        Color32::from_black_alpha(0),
        Color32::from_black_alpha(95),
    );
}

fn cover_uv(view: egui::Vec2, image: egui::Vec2) -> Rect {
    let ratio = (view.x / view.y.max(1.0)) / (image.x / image.y.max(1.0));
    let size = if ratio > 1.0 {
        vec2(1.0, 1.0 / ratio)
    } else {
        vec2(ratio, 1.0)
    };
    Rect::from_center_size(pos2(0.5, 0.5), size)
}

fn track_heading(app: &mut App, ui: &mut egui::Ui) {
    if let Some(now) = app.now_playing() {
        ui.horizontal(|ui| {
            let size = 52.0;
            let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
            widgets::playing_cover(
                ui,
                &theme::Palette::dark(),
                app.backend.art(),
                "lyrics-heading",
                app.small_art(&now, size),
                rect,
                4.0,
            );
            let art = now.art_url.is_some() || now.art_small.is_some();
            cover_opens_immersive(app, ui, rect, art);
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&now.title)
                            .font(theme::semibold(22.0))
                            .color(Color32::WHITE),
                    )
                    .truncate(),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&now.subtitle)
                            .font(theme::regular(13.0))
                            .color(Color32::from_gray(235)),
                    )
                    .truncate(),
                );
            });
        });
    }
}

fn fullscreen_contents(app: &mut App, ui: &mut egui::Ui, centered: bool) {
    let palette = theme::Palette::dark();
    let Some(now) = app.now_playing() else {
        widgets::empty_state(
            ui,
            &palette,
            Icon::Mic,
            &gettext(app.locale, "Nothing playing"),
            &gettext(app.locale, "Play a song to see its lyrics."),
        );
        return;
    };

    let source: Option<LyricsSource> = app.active_lyrics_source().cloned().or_else(|| {
        if let Loadable::Loaded(Some(legacy)) = &app.lyrics {
            LyricsSource::from_legacy(LyricsProvider::Lrclib, legacy)
        } else {
            None
        }
    });

    let Some(src) = source else {
        match &app.lyrics {
            Loadable::NotLoaded | Loadable::Loading => {
                widgets::loading_row(ui, &palette, app.locale);
            }
            Loadable::Failed(error) => {
                let message = gettext(app.locale, "Couldn't fetch the lyrics: {error}")
                    .replace("{error}", error);
                ui.add_space(8.0);
                theme::text(ui, message, theme::regular(13.0), palette.text);
                ui.add_space(8.0);
                if theme::pill_button(ui, &palette, &gettext(app.locale, "Try again"), false)
                    .clicked()
                {
                    app.actions.push(Action::RetryLyrics);
                }
            }
            Loadable::Loaded(None) => {
                widgets::empty_state(
                    ui,
                    &palette,
                    Icon::Mic,
                    &gettext(app.locale, "No lyrics"),
                    &gettext(app.locale, "No lyrics found for this track."),
                );
            }
            Loadable::Loaded(Some(l)) if l.instrumental => {
                widgets::empty_state(
                    ui,
                    &palette,
                    Icon::Music,
                    &gettext(app.locale, "Instrumental"),
                    &gettext(app.locale, "No timed lyrics for this track."),
                );
            }
            Loadable::Loaded(Some(_)) => {}
        }
        return;
    };

    let viewport = ui.available_rect_before_wrap();
    let frame = KaraokeFrame {
        source: &src,
        track_uri: &now.uri,
        playing: now.playing,
        pos_ms: i64::from(now.position_ms) + i64::from(app.lyrics_offset_ms),
        now: ui.input(|i| i.time),
        rect: viewport,
        centered,
        following: app.lyrics_following,
        show_translation: app.lyrics_show_translation,
        show_romanization: app.lyrics_show_romanization,
    };
    let out = app.karaoke_view.show(ui, frame);

    if let Some(seek_ms) = out.seek_ms {
        app.actions.push(Action::Seek(seek_ms));
        app.actions.push(Action::FollowLyrics);
    }
    if out.pause_follow && app.lyrics_following {
        app.actions.push(Action::PauseLyricsFollow);
    }
    if !app.actions.iter().any(|action| {
        matches!(
            action,
            Action::FollowLyrics | Action::SetLyricsFullscreen(false)
        )
    }) {
        app.actions.push(Action::LyricsLineShown(out.active_line));
    }
    if now.playing || out.animating {
        ui.ctx().request_repaint_after(Duration::from_millis(16));
    }
}

#[cfg(test)]
mod tests {
    use super::{fullscreen_content_width, preferred_backdrop_art};

    #[test]
    fn fullscreen_backdrop_prefers_small_art_with_large_art_as_fallback() {
        let small = "small".to_string();
        let large = "large".to_string();
        assert_eq!(
            preferred_backdrop_art(Some(small.clone()), Some(large.clone())),
            Some(small)
        );
        assert_eq!(
            preferred_backdrop_art(None, Some(large.clone())),
            Some(large)
        );
        assert_eq!(preferred_backdrop_art(None, None), None);
    }

    #[test]
    fn fullscreen_content_width_never_inverts_a_narrow_viewport() {
        for viewport_width in [0.0, 24.0, 47.0, 48.0, 64.0, 760.0, 2_000.0] {
            let width = fullscreen_content_width(viewport_width);
            assert!(width >= 0.0);
            assert!(width <= (viewport_width - 48.0).max(0.0));
        }
        assert_eq!(fullscreen_content_width(47.0), 0.0);
        assert_eq!(fullscreen_content_width(2_000.0), 960.0);
    }

    #[test]
    fn white_is_dimmed_until_the_words_read_on_it() {
        let dim = super::backdrop_dim(1.0);
        let linear = |value: f32| ((value + 0.055) / 1.055).powf(2.4);
        let contrast = 1.05 / (linear(dim) + 0.05);
        assert!(contrast >= 7.0, "{contrast}");
    }

    #[test]
    fn a_dark_picture_is_dimmed_less_but_never_left_alone() {
        assert!(super::backdrop_dim(0.1) > super::backdrop_dim(1.0));
        assert!(super::backdrop_dim(0.0) <= 0.32);
    }
}
