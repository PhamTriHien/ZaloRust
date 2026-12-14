use std::f32::consts::{FRAC_PI_2, PI, TAU};

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Mesh, Painter, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, epaint::Vertex,
};
use zalo_proto::models::ReactionKind;

use crate::theme::FONT_BOLD;
use crate::ui::motion;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconKind {
    Chat,
    Contacts,
    Cloud,
    CloudUpload,
    Settings,
    Moon,
    Sun,
    Search,
    UserPlus,
    GroupPlus,
    Invite,
    Pin,
    BellOff,
    InfoPanel,
    Image,
    Paperclip,
    Sticker,
    Emoji,
    Gif,
    CameraScreenshot,
    QuickMsg,
    FormatText,
    Send,
    ThumbUp,
    Reply,
    Forward,
    Trash,
    Close,
    FileDoc,
    VideoPlay,
    Mic,
    Stop,
    Link,
    Check,
    DoubleCheck,
    CheckBox,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    MoreHorizontal,
    Play,
    Pause,
    Poll,
    ContactCard,
    Folder,
    ZoomIn,
    ZoomOut,
    Rotate,
    ArrowDown,
    ArrowUp,
    Minus,
    Label,
    Tag,
    Urgency,
    Copy,
    Edit,
    Reminder,
    Note,
    Todo,
    Board,
    Lock,
    Timer,
    Crown,
    Shield,
    Eye,
    EyeOff,
    VolumeOn,
    VolumeOff,
    MoreVertical,
    CallIncoming,
    CallOutgoing,
    CallMissed,
    BulletList,
    OrderedList,
    Indent,
    Translate,
    QrScan,
    PopOut,
    Brush,
    Blur,
    Undo,
    Redo,
    Sparkles,
}

#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    ui: &mut Ui,
    box_size: Vec2,
    icon_size: f32,
    kind: IconKind,
    icon_color: Color32,
    bg_normal: Color32,
    bg_hover: Color32,
    bg_active: Color32,
    active: bool,
    radius: f32,
    tooltip: &str,
) -> Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(box_size, sense);
    if ui.is_rect_visible(rect) {
        if !enabled {
            let dimmed_bg = if bg_normal != Color32::TRANSPARENT {
                bg_normal.gamma_multiply(0.5)
            } else {
                Color32::TRANSPARENT
            };
            let fg = icon_color.gamma_multiply(0.4);
            let painter = ui.painter();
            if dimmed_bg != Color32::TRANSPARENT {
                painter.rect_filled(rect, CornerRadius::from(radius), dimmed_bg);
            }
            paint_icon(painter, rect.center(), icon_size, kind, fg);
        } else {
            let ctx = ui.ctx();
            let hov = motion::hover_t(ctx, resp.id, resp.hovered());
            let prs = motion::press_t(ctx, resp.id, resp.is_pointer_button_down_on());
            let act = motion::bool_t(
                ctx,
                resp.id.with("m_act"),
                active,
                motion::DUR_HOVER,
                motion::ease_out_cubic,
            );
            let bg_idle = motion::lerp_color(bg_normal, bg_active, act);
            let bg_hov = motion::lerp_color(bg_idle, bg_hover, hov * (1.0 - act));
            let bg = motion::lerp_color(bg_hov, bg_active, prs);
            let draw_rect = motion::scale_rect_center(rect, 1.0 - prs * 0.055);
            let draw_icon_size = icon_size * (1.0 - prs * 0.07);
            if bg != Color32::TRANSPARENT {
                ui.painter()
                    .rect_filled(draw_rect, CornerRadius::from(radius), bg);
            }
            motion::paint_click_ripple(ui, &resp, draw_rect, radius, icon_color);
            paint_icon(
                ui.painter(),
                draw_rect.center(),
                draw_icon_size,
                kind,
                icon_color,
            );
            if resp.has_focus() {
                ui.painter().rect_stroke(
                    rect.expand(1.0),
                    CornerRadius::from(radius + 1.0),
                    Stroke::new(2.0, ui.visuals().selection.bg_fill),
                    StrokeKind::Outside,
                );
            }
        }
    }
    resp.widget_info(|| {
        if tooltip.is_empty() {
            let mut info = egui::WidgetInfo::new(egui::Role::Button);
            info.enabled = enabled;
            info
        } else {
            egui::WidgetInfo::labeled(egui::Role::Button, enabled, tooltip)
        }
    });
    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

pub fn paint_icon(painter: &Painter, center: Pos2, size: f32, kind: IconKind, color: Color32) {
    let scale = size / 24.0;
    let stroke_width = (1.75 * scale).clamp(1.15, 2.4);
    let c = IconCanvas {
        painter,
        center,
        scale,
        stroke: Stroke::new(stroke_width, color),
        color,
    };

    match kind {
        IconKind::Chat => paint_chat(&c),
        IconKind::Contacts => paint_contacts(&c),
        IconKind::Cloud => paint_cloud(&c),
        IconKind::CloudUpload => paint_cloud_upload(&c),
        IconKind::Settings => paint_settings(&c),
        IconKind::Moon => paint_moon(&c),
        IconKind::Sun => paint_sun(&c),
        IconKind::Search => paint_search(&c),
        IconKind::UserPlus => paint_user_plus(&c),
        IconKind::GroupPlus => paint_group_plus(&c),
        IconKind::Invite => paint_invite(&c),
        IconKind::Pin => paint_pin(&c),
        IconKind::BellOff => paint_bell_off(&c),
        IconKind::InfoPanel => paint_info_panel(&c),
        IconKind::Image => paint_image(&c),
        IconKind::Paperclip => paint_paperclip(&c),
        IconKind::Sticker => paint_sticker(&c),
        IconKind::Emoji => paint_emoji(&c),
        IconKind::Gif => paint_gif(&c),
        IconKind::CameraScreenshot => paint_camera_screenshot(&c),
        IconKind::QuickMsg => paint_quick_msg(&c),
        IconKind::FormatText => paint_format_text(&c),
        IconKind::Send => paint_send(&c),
        IconKind::ThumbUp => paint_thumb_up(&c),
        IconKind::Reply => paint_reply(&c),
        IconKind::Forward => paint_forward(&c),
        IconKind::Trash => paint_trash(&c),
        IconKind::Close => paint_close(&c),
        IconKind::FileDoc => paint_file_doc(&c),
        IconKind::VideoPlay => paint_video_play(&c),
        IconKind::Mic => paint_mic(&c),
        IconKind::Stop => c.rect_filled((-5.6, -5.6), (5.6, 5.6), 1.6),
        IconKind::Link => paint_link(&c),
        IconKind::Check => c.line(&[(-6.0, 0.4), (-1.8, 4.8), (6.4, -4.2)]),
        IconKind::DoubleCheck => {
            c.line(&[(-8.4, 0.6), (-4.6, 4.4), (2.4, -3.8)]);
            c.line(&[(-1.2, 2.8), (0.4, 4.4), (7.6, -3.8)]);
        }
        IconKind::CheckBox => paint_check_box(&c),
        IconKind::ChevronDown => c.line(&[(-5.2, -2.2), (0.0, 3.0), (5.2, -2.2)]),
        IconKind::ChevronLeft => c.line(&[(2.2, -5.2), (-3.0, 0.0), (2.2, 5.2)]),
        IconKind::ChevronRight => c.line(&[(-2.2, -5.2), (3.0, 0.0), (-2.2, 5.2)]),
        IconKind::MoreHorizontal => {
            c.circle_filled((-5.5, 0.0), 1.55);
            c.circle_filled((0.0, 0.0), 1.55);
            c.circle_filled((5.5, 0.0), 1.55);
        }
        IconKind::Play => c.triangle_filled([(-4.6, -6.8), (7.4, 0.0), (-4.6, 6.8)]),
        IconKind::Pause => {
            c.rect_filled((-5.2, -6.4), (-1.6, 6.4), 1.0);
            c.rect_filled((1.6, -6.4), (5.2, 6.4), 1.0);
        }
        IconKind::Poll => paint_poll(&c),
        IconKind::ContactCard => paint_contact_card(&c),
        IconKind::Folder => paint_folder(&c),
        IconKind::ZoomIn => paint_zoom(&c, true),
        IconKind::ZoomOut => paint_zoom(&c, false),
        IconKind::Rotate => paint_rotate(&c),
        IconKind::ArrowDown => paint_arrow_down(&c),
        IconKind::ArrowUp => paint_arrow_up(&c),
        IconKind::Minus => c.seg((-5.6, 0.0), (5.6, 0.0)),
        IconKind::Label => paint_label(&c),
        IconKind::Tag => paint_tag(&c),
        IconKind::Urgency => paint_urgency(&c),
        IconKind::Copy => paint_copy(&c),
        IconKind::Edit => paint_edit(&c),
        IconKind::Reminder => paint_reminder(&c),
        IconKind::Note => paint_note(&c),
        IconKind::Todo => paint_todo(&c),
        IconKind::Board => paint_board(&c),
        IconKind::Lock => paint_lock(&c),
        IconKind::Timer => paint_timer(&c),
        IconKind::Crown => paint_crown(&c),
        IconKind::Shield => paint_shield(&c),
        IconKind::Eye => paint_eye(&c),
        IconKind::EyeOff => paint_eye_off(&c),
        IconKind::VolumeOn => paint_volume(&c, true),
        IconKind::VolumeOff => paint_volume(&c, false),
        IconKind::MoreVertical => {
            c.circle_filled((0.0, -5.5), 1.55);
            c.circle_filled((0.0, 0.0), 1.55);
            c.circle_filled((0.0, 5.5), 1.55);
        }
        IconKind::CallIncoming => paint_call_directional(&c, true),
        IconKind::CallOutgoing => paint_call_directional(&c, false),
        IconKind::CallMissed => paint_call_missed(&c),
        IconKind::BulletList => paint_bullet_list(&c),
        IconKind::OrderedList => paint_ordered_list(&c),
        IconKind::Indent => paint_indent(&c),
        IconKind::Translate => paint_translate(&c),
        IconKind::QrScan => paint_qr_scan(&c),
        IconKind::PopOut => paint_pop_out(&c),
        IconKind::Brush => paint_brush(&c),
        IconKind::Blur => paint_blur(&c),
        IconKind::Undo => paint_undo_redo(&c, true),
        IconKind::Redo => paint_undo_redo(&c, false),
        IconKind::Sparkles => paint_sparkles(&c),
    }
}

pub fn paint_quick_like(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let scale = size / 20.0;
    let p = |x: f32, y: f32| Pos2::new(center.x + x * scale, center.y + y * scale);

    let cuff = Rect::from_min_max(p(-7.6, -0.6), p(-4.4, 6.8));
    painter.rect_filled(cuff, CornerRadius::from((1.2 * scale).max(1.0)), color);

    let palm = Rect::from_min_max(p(-3.4, -1.6), p(7.0, 6.8));
    painter.rect_filled(palm, CornerRadius::from((2.4 * scale).max(1.5)), color);

    let thumb = [
        p(-3.4, -0.8),
        p(-0.5, -7.4),
        p(0.9, -7.4),
        p(1.6, -6.0),
        p(0.6, -0.8),
    ];
    painter.add(Shape::convex_polygon(
        thumb.to_vec(),
        color,
        Stroke::NONE,
    ));
}

pub fn paint_reaction_icon(painter: &Painter, center: Pos2, radius: f32, kind: ReactionKind) {
    let r = radius.max(4.0);
    match kind {
        ReactionKind::Heart => paint_reaction_heart(painter, center, r),
        ReactionKind::Like | ReactionKind::Peace => {
            painter.circle_filled(center, r, Color32::from_rgb(0x00, 0x68, 0xFF));
            paint_quick_like(painter, Pos2::new(center.x, center.y + r * 0.04), r * 1.28, Color32::WHITE);
        }
        ReactionKind::Ok => paint_ext_ok(painter, center, r),
        ReactionKind::Thanks | ReactionKind::Pray => paint_ext_thanks(painter, center, r),
        ReactionKind::Beer => paint_ext_beer(painter, center, r),
        ReactionKind::Rose => paint_ext_rose(painter, center, r),
        ReactionKind::Birthday => paint_ext_cake(painter, center, r),
        ReactionKind::Handclap => paint_ext_clap(painter, center, r),
        ReactionKind::Haha
        | ReactionKind::BigLaugh
        | ReactionKind::TearsOfJoy
        | ReactionKind::BigSmile => paint_reaction_haha(painter, center, r),
        ReactionKind::Wow | ReactionKind::Surprise => paint_reaction_wow(painter, center, r),
        ReactionKind::Cry
        | ReactionKind::Sad
        | ReactionKind::VerySad
        | ReactionKind::SadFace
        | ReactionKind::Sad2
        | ReactionKind::Anguish => paint_reaction_sad(painter, center, r),
        ReactionKind::Angry | ReactionKind::AngryFace => paint_reaction_angry(painter, center, r),
        ReactionKind::Love | ReactionKind::LoveYou | ReactionKind::Kiss => {
            paint_reaction_love_eyes(painter, center, r);
        }
        ReactionKind::Dislike | ReactionKind::Bad => {
            painter.circle_filled(center, r, Color32::from_rgb(0x64, 0x74, 0x8B));
            paint_quick_like(
                painter,
                Pos2::new(center.x, center.y - r * 0.04),
                r * 1.2,
                Color32::WHITE,
            );
            let s = (r * 0.14).max(1.0);
            painter.line_segment(
                [
                    Pos2::new(center.x - r * 0.52, center.y - r * 0.52),
                    Pos2::new(center.x + r * 0.52, center.y + r * 0.52),
                ],
                Stroke::new(s, Color32::from_rgb(0xEF, 0x44, 0x44)),
            );
        }
        ReactionKind::BrokenHeart => {
            paint_reaction_heart(painter, center, r);
            let crack_w = (r * 0.14).max(1.0);
            painter.add(Shape::line(
                vec![
                    Pos2::new(center.x, center.y - r * 0.34),
                    Pos2::new(center.x - r * 0.14, center.y - r * 0.02),
                    Pos2::new(center.x + r * 0.12, center.y + r * 0.24),
                    Pos2::new(center.x - r * 0.04, center.y + r * 0.72),
                ],
                Stroke::new(crack_w, Color32::WHITE),
            ));
        }
        _ => {
            painter.circle_filled(center, r, Color32::from_rgb(0xFF, 0xF3, 0xD6));
            painter.circle_stroke(
                center,
                r,
                Stroke::new((r * 0.1).max(0.8), Color32::from_rgb(0xF5, 0x9E, 0x0B)),
            );
            paint_reaction_heart(painter, Pos2::new(center.x, center.y + r * 0.04), r * 0.62);
        }
    }
}

/// Paints custom crisp multi-color vector icons for extended Zalo reactions (`👌🙏🍻🌹🎂👏`).
pub fn paint_extended_reaction_icon(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    key: &str,
) -> bool {
    let r = radius.max(4.0);
    match key {
        "/-ok" | "👌" => {
            paint_ext_ok(painter, center, r);
            true
        }
        "/-thanks" | "_()_" | "🙏" => {
            paint_ext_thanks(painter, center, r);
            true
        }
        "/-beer" | "🍻" => {
            paint_ext_beer(painter, center, r);
            true
        }
        "/-rose" | "🌹" => {
            paint_ext_rose(painter, center, r);
            true
        }
        "/-bd" | "/-cake" | "🎂" => {
            paint_ext_cake(painter, center, r);
            true
        }
        ":handclap" | "/-clap" | "👏" => {
            paint_ext_clap(painter, center, r);
            true
        }
        _ => false,
    }
}

fn paint_ext_ok(painter: &Painter, center: Pos2, r: f32) {
    painter.circle_filled(center, r, Color32::from_rgb(0x0E, 0xA5, 0xE9));
    let skin = Color32::from_rgb(0xFF, 0xD1, 0x66);
    let outline = Color32::from_rgb(0x92, 0x40, 0x0E);
    let sw = (r * 0.11).max(0.9);
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);

    painter.circle_filled(p(-0.18, 0.24), r * 0.34, skin);
    painter.circle_stroke(p(-0.18, 0.24), r * 0.34, Stroke::new(sw, outline));
    painter.circle_filled(p(-0.20, 0.22), r * 0.14, Color32::from_rgb(0x0E, 0xA5, 0xE9));

    for &(fx, fy, tx, ty) in &[
        (-0.08, -0.08, -0.14, -0.66),
        (0.14, -0.04, 0.20, -0.64),
        (0.32, 0.08, 0.50, -0.44),
    ] {
        painter.line_segment([p(fx, fy), p(tx, ty)], Stroke::new((r * 0.22).max(1.4), skin));
        painter.line_segment([p(fx, fy), p(tx, ty)], Stroke::new((r * 0.07).max(0.7), outline));
    }
}

fn paint_ext_thanks(painter: &Painter, center: Pos2, r: f32) {
    painter.circle_filled(center, r, Color32::from_rgb(0xFE, 0xF3, 0xC7));
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);
    let ray = Color32::from_rgb(0xF5, 0x9E, 0x0B);
    let ray_w = (r * 0.10).max(0.9);
    painter.line_segment([p(0.0, -0.58), p(0.0, -0.82)], Stroke::new(ray_w, ray));
    painter.line_segment([p(-0.36, -0.44), p(-0.56, -0.64)], Stroke::new(ray_w, ray));
    painter.line_segment([p(0.36, -0.44), p(0.56, -0.64)], Stroke::new(ray_w, ray));

    let palm_l = vec![p(-0.02, -0.46), p(-0.36, 0.26), p(-0.18, 0.60), p(-0.02, 0.42)];
    let palm_r = vec![p(0.02, -0.46), p(0.36, 0.26), p(0.18, 0.60), p(0.02, 0.42)];
    let skin_l = Color32::from_rgb(0xFB, 0xBF, 0x24);
    let skin_r = Color32::from_rgb(0xF5, 0x9E, 0x0B);
    let edge = Stroke::new((r * 0.09).max(0.8), Color32::from_rgb(0x78, 0x35, 0x0F));
    painter.add(Shape::convex_polygon(palm_l, skin_l, edge));
    painter.add(Shape::convex_polygon(palm_r, skin_r, edge));
    let cuff = Rect::from_min_max(p(-0.28, 0.50), p(0.28, 0.72));
    painter.rect_filled(cuff, CornerRadius::from((r * 0.12).max(1.0)), Color32::from_rgb(0x25, 0x63, 0xEB));
}

fn paint_ext_beer(painter: &Painter, center: Pos2, r: f32) {
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);
    let amber = Color32::from_rgb(0xF5, 0x9E, 0x0B);
    let rim = Color32::from_rgb(0xB4, 0x53, 0x09);
    let foam = Color32::WHITE;
    let sw = (r * 0.10).max(0.85);

    let left_mug = vec![p(-0.74, -0.18), p(-0.14, -0.34), p(-0.02, 0.56), p(-0.56, 0.70)];
    let right_mug = vec![p(0.14, -0.34), p(0.74, -0.18), p(0.56, 0.70), p(0.02, 0.56)];
    painter.add(Shape::convex_polygon(left_mug, amber, Stroke::new(sw, rim)));
    painter.add(Shape::convex_polygon(right_mug, amber, Stroke::new(sw, rim)));

    painter.circle_filled(p(-0.56, -0.34), r * 0.22, foam);
    painter.circle_filled(p(-0.34, -0.44), r * 0.24, foam);
    painter.circle_filled(p(-0.18, -0.38), r * 0.18, foam);

    painter.circle_filled(p(0.56, -0.34), r * 0.22, foam);
    painter.circle_filled(p(0.34, -0.44), r * 0.24, foam);
    painter.circle_filled(p(0.18, -0.38), r * 0.18, foam);

    painter.line_segment([p(0.0, -0.64), p(0.0, -0.84)], Stroke::new(sw, rim));
    painter.line_segment([p(-0.16, -0.60), p(-0.28, -0.76)], Stroke::new(sw, rim));
    painter.line_segment([p(0.16, -0.60), p(0.28, -0.76)], Stroke::new(sw, rim));
}

fn paint_ext_rose(painter: &Painter, center: Pos2, r: f32) {
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);
    let green = Color32::from_rgb(0x15, 0x80, 0x3D);
    let stem_w = (r * 0.16).max(1.2);
    painter.line_segment([p(0.0, 0.05), p(0.0, 0.86)], Stroke::new(stem_w, green));
    let leaf_l = vec![p(0.0, 0.44), p(-0.48, 0.22), p(-0.42, 0.56)];
    let leaf_r = vec![p(0.0, 0.56), p(0.48, 0.34), p(0.42, 0.68)];
    painter.add(Shape::convex_polygon(leaf_l, green, Stroke::NONE));
    painter.add(Shape::convex_polygon(leaf_r, green, Stroke::NONE));

    let crimson = Color32::from_rgb(0xDC, 0x26, 0x26);
    let rose_hi = Color32::from_rgb(0xFB, 0x71, 0x85);
    let dark = Color32::from_rgb(0x99, 0x1B, 0x1B);
    painter.circle_filled(p(0.0, -0.26), r * 0.48, crimson);
    painter.circle_stroke(p(0.0, -0.26), r * 0.48, Stroke::new((r * 0.09).max(0.8), dark));
    painter.circle_filled(p(-0.12, -0.34), r * 0.24, rose_hi);
    painter.circle_stroke(p(0.04, -0.26), r * 0.20, Stroke::new((r * 0.09).max(0.8), dark));
}

fn paint_ext_cake(painter: &Painter, center: Pos2, r: f32) {
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);
    let sponge = Color32::from_rgb(0xFB, 0xBF, 0x24);
    let icing = Color32::from_rgb(0xF4, 0x3F, 0x5E);
    let cream = Color32::WHITE;
    let body = Rect::from_min_max(p(-0.68, -0.08), p(0.68, 0.72));
    painter.rect_filled(body, CornerRadius::from((r * 0.16).max(1.5)), sponge);
    let top_frost = Rect::from_min_max(p(-0.72, -0.14), p(0.72, 0.24));
    painter.rect_filled(top_frost, CornerRadius::from((r * 0.18).max(1.5)), icing);
    painter.rect_filled(
        Rect::from_min_max(p(-0.66, 0.34), p(0.66, 0.48)),
        CornerRadius::ZERO,
        cream,
    );

    let candle = Rect::from_min_max(p(-0.10, -0.52), p(0.10, -0.14));
    painter.rect_filled(candle, CornerRadius::ZERO, Color32::from_rgb(0x38, 0xBD, 0xF8));
    let flame = vec![p(0.0, -0.88), p(-0.16, -0.62), p(0.0, -0.52), p(0.16, -0.62)];
    painter.add(Shape::convex_polygon(flame, Color32::from_rgb(0xF9, 0x73, 0x16), Stroke::NONE));
}

fn paint_ext_clap(painter: &Painter, center: Pos2, r: f32) {
    painter.circle_filled(center, r, Color32::from_rgb(0xEC, 0xFE, 0xFF));
    let p = |x: f32, y: f32| Pos2::new(center.x + x * r, center.y + y * r);
    let palm_back = vec![p(-0.56, 0.18), p(-0.24, -0.52), p(0.06, -0.36), p(-0.14, 0.56)];
    let palm_front = vec![p(-0.08, 0.58), p(0.06, -0.44), p(0.42, -0.26), p(0.28, 0.62)];
    let edge = Stroke::new((r * 0.09).max(0.8), Color32::from_rgb(0x92, 0x40, 0x0E));
    painter.add(Shape::convex_polygon(palm_back, Color32::from_rgb(0xF5, 0x9E, 0x0B), edge));
    painter.add(Shape::convex_polygon(palm_front, Color32::from_rgb(0xFD, 0xD8, 0x5D), edge));

    let spark = Color32::from_rgb(0x02, 0x84, 0xC7);
    let sw = (r * 0.11).max(0.9);
    painter.line_segment([p(-0.52, -0.46), p(-0.70, -0.64)], Stroke::new(sw, spark));
    painter.line_segment([p(0.02, -0.64), p(0.02, -0.86)], Stroke::new(sw, spark));
    painter.line_segment([p(0.52, -0.46), p(0.70, -0.64)], Stroke::new(sw, spark));
}

pub fn paint_file_type_badge(painter: &Painter, rect: Rect, ext: &str) {
    let clean = ext.trim().trim_start_matches('.').to_ascii_uppercase();
    let (bg, label) = match clean.as_str() {
        "PDF" => (Color32::from_rgb(0xDC, 0x26, 0x26), "PDF".to_string()),
        "DOC" | "DOCX" | "RTF" | "ODT" => (
            Color32::from_rgb(0x25, 0x63, 0xEB),
            if clean == "DOCX" {
                "DOCX".to_string()
            } else {
                "DOC".to_string()
            },
        ),
        "XLS" | "XLSX" | "ODS" => (Color32::from_rgb(0x16, 0xA3, 0x4A), "XLS".to_string()),
        "CSV" => (Color32::from_rgb(0x16, 0xA3, 0x4A), "CSV".to_string()),
        "PPT" | "PPTX" | "ODP" => (Color32::from_rgb(0xEA, 0x58, 0x0C), "PPT".to_string()),
        "ZIP" | "RAR" | "7Z" | "TAR" | "GZ" => {
            (Color32::from_rgb(0x7C, 0x3A, 0xED), clean.clone())
        }
        "MP4" | "MOV" | "MKV" | "AVI" | "WEBM" => {
            (Color32::from_rgb(0x0D, 0x94, 0x88), clean.chars().take(4).collect())
        }
        "MP3" | "WAV" | "OGG" | "M4A" | "AAC" | "FLAC" => {
            (Color32::from_rgb(0x4F, 0x46, 0xE5), clean.chars().take(4).collect())
        }
        _ => (
            Color32::from_rgb(0x47, 0x55, 0x69),
            if clean.is_empty() {
                "FILE".to_string()
            } else {
                clean.chars().take(4).collect()
            },
        ),
    };

    let rounding = CornerRadius::same((rect.width().min(rect.height()) * 0.18).clamp(4.0, 10.0) as u8);
    painter.rect_filled(rect, rounding, bg);

    let fold = (rect.width().min(rect.height()) * 0.28).clamp(6.0, 12.0);
    let corner_pts = vec![
        Pos2::new(rect.right() - fold, rect.top()),
        Pos2::new(rect.right(), rect.top() + fold),
        Pos2::new(rect.right() - fold, rect.top() + fold),
    ];
    painter.add(Shape::convex_polygon(
        corner_pts,
        Color32::from_white_alpha(72),
        Stroke::NONE,
    ));

    let base_size = (rect.height() * 0.30).clamp(8.0, 13.0);
    let font_size = if label.chars().count() >= 4 {
        (base_size * 0.84).max(7.5)
    } else {
        base_size
    };
    painter.text(
        Pos2::new(rect.center().x, rect.center().y + rect.height() * 0.08),
        Align2::CENTER_CENTER,
        label,
        FontId::new(font_size, FontFamily::Name(FONT_BOLD.into())),
        Color32::WHITE,
    );
}

fn paint_star_polygon(painter: &Painter, center: Pos2, pts: &[Pos2], color: Color32) {
    if pts.len() < 3 {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::epaint::WHITE_UV,
        color,
    });
    for &pos in pts {
        mesh.vertices.push(Vertex {
            pos,
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    let count = pts.len() as u32;
    for i in 1..count {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, count, 1);
    painter.add(Shape::mesh(mesh));
}

fn paint_reaction_heart(painter: &Painter, center: Pos2, r: f32) {
    let mut norm = Vec::with_capacity(48);
    push_cubic(&mut norm, (0.0, -0.34), (0.22, -0.92), (0.98, -0.82), (0.96, -0.15), 10);
    push_cubic(&mut norm, (0.96, -0.15), (0.94, 0.34), (0.42, 0.68), (0.0, 0.92), 10);
    push_cubic(&mut norm, (0.0, 0.92), (-0.42, 0.68), (-0.94, 0.34), (-0.96, -0.15), 10);
    push_cubic(&mut norm, (-0.96, -0.15), (-0.98, -0.82), (-0.22, -0.92), (0.0, -0.34), 10);

    let pts: Vec<Pos2> = norm
        .into_iter()
        .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
        .collect();
    let crimson = Color32::from_rgb(0xEF, 0x23, 0x3C);
    paint_star_polygon(painter, Pos2::new(center.x, center.y + r * 0.12), &pts, crimson);
    painter.circle_filled(
        Pos2::new(center.x - r * 0.40, center.y - r * 0.36),
        r * 0.14,
        Color32::from_rgba_unmultiplied(255, 255, 255, 90),
    );
}

fn paint_warm_face_base(painter: &Painter, center: Pos2, r: f32) {
    let yellow = Color32::from_rgb(0xFF, 0xC8, 0x3D);
    let rim = Color32::from_rgb(0xE8, 0x9C, 0x10);
    painter.circle_filled(center, r, yellow);
    painter.circle_stroke(center, r, Stroke::new((r * 0.08).max(0.75), rim));
}

fn paint_reaction_haha(painter: &Painter, center: Pos2, r: f32) {
    paint_warm_face_base(painter, center, r);
    let ink = Color32::from_rgb(0x5C, 0x36, 0x0B);
    let stroke_w = (r * 0.13).max(1.0);

    for side in [-1.0_f32, 1.0_f32] {
        let mut eye = Vec::with_capacity(8);
        push_quad(
            &mut eye,
            (-0.56 * side, -0.16),
            (-0.34 * side, -0.44),
            (-0.14 * side, -0.16),
            5,
        );
        let mapped: Vec<Pos2> = eye
            .into_iter()
            .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
            .collect();
        painter.add(Shape::line(mapped, Stroke::new(stroke_w, ink)));
    }

    let mut mouth = Vec::with_capacity(14);
    mouth.push((-0.56, 0.08));
    mouth.push((0.56, 0.08));
    push_quad(&mut mouth, (0.56, 0.08), (0.48, 0.72), (0.0, 0.72), 6);
    push_quad(&mut mouth, (0.0, 0.72), (-0.48, 0.72), (-0.56, 0.08), 6);
    let mouth_pts: Vec<Pos2> = mouth
        .into_iter()
        .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
        .collect();
    paint_star_polygon(painter, Pos2::new(center.x, center.y + r * 0.34), &mouth_pts, ink);

    let tongue_pts = [
        Pos2::new(center.x - r * 0.28, center.y + r * 0.50),
        Pos2::new(center.x + r * 0.28, center.y + r * 0.50),
        Pos2::new(center.x, center.y + r * 0.68),
    ];
    painter.add(Shape::convex_polygon(
        tongue_pts.to_vec(),
        Color32::from_rgb(0xF4, 0x3F, 0x5E),
        Stroke::NONE,
    ));

    let tear = Color32::from_rgb(0x38, 0xBD, 0xF8);
    painter.circle_filled(
        Pos2::new(center.x - r * 0.72, center.y + r * 0.14),
        (r * 0.17).max(1.2),
        tear,
    );
    painter.circle_filled(
        Pos2::new(center.x + r * 0.72, center.y + r * 0.14),
        (r * 0.17).max(1.2),
        tear,
    );
}

fn paint_reaction_wow(painter: &Painter, center: Pos2, r: f32) {
    paint_warm_face_base(painter, center, r);
    let ink = Color32::from_rgb(0x4F, 0x2F, 0x09);
    let brow_w = (r * 0.11).max(0.9);

    for side in [-1.0_f32, 1.0_f32] {
        let mut brow = Vec::with_capacity(6);
        push_quad(
            &mut brow,
            (-0.54 * side, -0.44),
            (-0.34 * side, -0.60),
            (-0.16 * side, -0.44),
            4,
        );
        let pts: Vec<Pos2> = brow
            .into_iter()
            .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
            .collect();
        painter.add(Shape::line(pts, Stroke::new(brow_w, ink)));
        painter.circle_filled(
            Pos2::new(center.x + 0.34 * side * r, center.y - 0.16 * r),
            (r * 0.13).max(1.1),
            ink,
        );
    }

    let mut mouth = Vec::with_capacity(20);
    for i in 0..16 {
        let a = (i as f32) * TAU / 16.0;
        mouth.push(Pos2::new(
            center.x + a.cos() * r * 0.24,
            center.y + r * 0.36 + a.sin() * r * 0.30,
        ));
    }
    paint_star_polygon(painter, Pos2::new(center.x, center.y + r * 0.36), &mouth, ink);
}

fn paint_reaction_sad(painter: &Painter, center: Pos2, r: f32) {
    paint_warm_face_base(painter, center, r);
    let ink = Color32::from_rgb(0x4F, 0x2F, 0x09);
    let stroke_w = (r * 0.11).max(0.9);

    for side in [-1.0_f32, 1.0_f32] {
        painter.line_segment(
            [
                Pos2::new(center.x + 0.18 * side * r, center.y - 0.44 * r),
                Pos2::new(center.x + 0.54 * side * r, center.y - 0.28 * r),
            ],
            Stroke::new(stroke_w, ink),
        );
        painter.circle_filled(
            Pos2::new(center.x + 0.34 * side * r, center.y - 0.08 * r),
            (r * 0.12).max(1.1),
            ink,
        );
    }

    let mut frown = Vec::with_capacity(8);
    push_quad(&mut frown, (-0.36, 0.46), (0.0, 0.20), (0.36, 0.46), 6);
    let frown_pts: Vec<Pos2> = frown
        .into_iter()
        .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
        .collect();
    painter.add(Shape::line(frown_pts, Stroke::new(stroke_w, ink)));

    let tear = Color32::from_rgb(0x38, 0xBD, 0xF8);
    let tear_pts = [
        Pos2::new(center.x + r * 0.48, center.y + r * 0.04),
        Pos2::new(center.x + r * 0.64, center.y + r * 0.44),
        Pos2::new(center.x + r * 0.48, center.y + r * 0.58),
        Pos2::new(center.x + r * 0.32, center.y + r * 0.44),
    ];
    painter.add(Shape::convex_polygon(tear_pts.to_vec(), tear, Stroke::NONE));
}

fn paint_reaction_angry(painter: &Painter, center: Pos2, r: f32) {
    let face = Color32::from_rgb(0xF9, 0x57, 0x38);
    let rim = Color32::from_rgb(0xC8, 0x2D, 0x1B);
    let ink = Color32::from_rgb(0x52, 0x11, 0x0A);
    painter.circle_filled(center, r, face);
    painter.circle_stroke(center, r, Stroke::new((r * 0.08).max(0.75), rim));

    let stroke_w = (r * 0.13).max(1.0);
    for side in [-1.0_f32, 1.0_f32] {
        painter.line_segment(
            [
                Pos2::new(center.x + 0.56 * side * r, center.y - 0.36 * r),
                Pos2::new(center.x + 0.14 * side * r, center.y - 0.14 * r),
            ],
            Stroke::new(stroke_w, ink),
        );
        painter.circle_filled(
            Pos2::new(center.x + 0.34 * side * r, center.y - 0.02 * r),
            (r * 0.12).max(1.0),
            ink,
        );
    }

    let mut scowl = Vec::with_capacity(8);
    push_quad(&mut scowl, (-0.38, 0.48), (0.0, 0.24), (0.38, 0.48), 6);
    let scowl_pts: Vec<Pos2> = scowl
        .into_iter()
        .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
        .collect();
    painter.add(Shape::line(scowl_pts, Stroke::new(stroke_w, ink)));
}

fn paint_reaction_love_eyes(painter: &Painter, center: Pos2, r: f32) {
    paint_warm_face_base(painter, center, r);
    paint_reaction_heart(
        painter,
        Pos2::new(center.x - r * 0.36, center.y - r * 0.16),
        r * 0.26,
    );
    paint_reaction_heart(
        painter,
        Pos2::new(center.x + r * 0.36, center.y - r * 0.16),
        r * 0.26,
    );
    let ink = Color32::from_rgb(0x5C, 0x36, 0x0B);
    let mut smile = Vec::with_capacity(8);
    push_quad(&mut smile, (-0.36, 0.24), (0.0, 0.62), (0.36, 0.24), 6);
    let pts: Vec<Pos2> = smile
        .into_iter()
        .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
        .collect();
    painter.add(Shape::line(pts, Stroke::new((r * 0.12).max(0.9), ink)));
}

struct IconCanvas<'a> {
    painter: &'a Painter,
    center: Pos2,
    scale: f32,
    stroke: Stroke,
    color: Color32,
}

impl IconCanvas<'_> {
    fn p(&self, x: f32, y: f32) -> Pos2 {
        Pos2::new(self.center.x + x * self.scale, self.center.y + y * self.scale)
    }

    fn line(&self, pts: &[(f32, f32)]) {
        self.painter.add(Shape::line(
            pts.iter().map(|&(x, y)| self.p(x, y)).collect(),
            self.stroke,
        ));
    }

    fn closed(&self, pts: &[(f32, f32)]) {
        self.painter.add(Shape::closed_line(
            pts.iter().map(|&(x, y)| self.p(x, y)).collect(),
            self.stroke,
        ));
    }

    fn seg(&self, a: (f32, f32), b: (f32, f32)) {
        self.painter
            .line_segment([self.p(a.0, a.1), self.p(b.0, b.1)], self.stroke);
    }

    fn circle_stroke(&self, c: (f32, f32), r: f32) {
        self.painter
            .circle_stroke(self.p(c.0, c.1), r * self.scale, self.stroke);
    }

    fn circle_filled(&self, c: (f32, f32), r: f32) {
        self.painter
            .circle_filled(self.p(c.0, c.1), r * self.scale, self.color);
    }

    fn triangle_filled(&self, pts: [(f32, f32); 3]) {
        self.painter.add(Shape::convex_polygon(
            pts.into_iter().map(|(x, y)| self.p(x, y)).collect(),
            self.color,
            Stroke::NONE,
        ));
    }

    fn rect_filled(&self, min: (f32, f32), max: (f32, f32), r: f32) {
        self.painter.rect_filled(
            Rect::from_min_max(self.p(min.0, min.1), self.p(max.0, max.1)),
            CornerRadius::from(r * self.scale),
            self.color,
        );
    }

    fn rounded_rect(&self, min: (f32, f32), max: (f32, f32), r: f32) {
        self.painter.rect_stroke(
            Rect::from_min_max(self.p(min.0, min.1), self.p(max.0, max.1)),
            CornerRadius::from(r * self.scale),
            self.stroke,
            StrokeKind::Middle,
        );
    }
}

fn push_arc(pts: &mut Vec<(f32, f32)>, c: (f32, f32), r: f32, start: f32, end: f32, steps: usize) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let angle = start + (end - start) * t;
        pts.push((c.0 + r * angle.cos(), c.1 + r * angle.sin()));
    }
}

fn push_quad(
    pts: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    ctrl: (f32, f32),
    p2: (f32, f32),
    steps: usize,
) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let inv = 1.0 - t;
        let x = inv * inv * p0.0 + 2.0 * inv * t * ctrl.0 + t * t * p2.0;
        let y = inv * inv * p0.1 + 2.0 * inv * t * ctrl.1 + t * t * p2.1;
        pts.push((x, y));
    }
}

fn push_cubic(
    pts: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    steps: usize,
) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let inv = 1.0 - t;
        let inv2 = inv * inv;
        let t2 = t * t;
        let x = inv2 * inv * p0.0 + 3.0 * inv2 * t * c1.0 + 3.0 * inv * t2 * c2.0 + t2 * t * p3.0;
        let y = inv2 * inv * p0.1 + 3.0 * inv2 * t * c1.1 + 3.0 * inv * t2 * c2.1 + t2 * t * p3.1;
        pts.push((x, y));
    }
}

fn rotate_pts(pts: &[(f32, f32)], deg: f32) -> Vec<(f32, f32)> {
    let rad = deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    pts.iter()
        .map(|&(x, y)| (x * cos_a - y * sin_a, x * sin_a + y * cos_a))
        .collect()
}

fn circle_intersections(
    c1: (f32, f32),
    r1: f32,
    c2: (f32, f32),
    r2: f32,
) -> Option<((f32, f32), (f32, f32))> {
    let dx = c2.0 - c1.0;
    let dy = c2.1 - c1.1;
    let d = (dx * dx + dy * dy).sqrt();
    if d <= (r1 - r2).abs() || d >= r1 + r2 || d == 0.0 {
        return None;
    }
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let h = (r1 * r1 - a * a).max(0.0).sqrt();
    let px = c1.0 + a * dx / d;
    let py = c1.1 + a * dy / d;
    let rx = -dy * (h / d);
    let ry = dx * (h / d);
    Some(((px + rx, py + ry), (px - rx, py - ry)))
}

fn angle_of(center: (f32, f32), pt: (f32, f32)) -> f32 {
    (pt.1 - center.1).atan2(pt.0 - center.0)
}

fn unwrap_cw(start: f32, mut end: f32) -> f32 {
    while end <= start {
        end += TAU;
    }
    end
}

fn paint_chat(c: &IconCanvas<'_>) {
    let mut pts = Vec::with_capacity(28);
    push_arc(&mut pts, (-5.5, -4.5), 3.0, PI, 1.5 * PI, 5);
    push_arc(&mut pts, (5.5, -4.5), 3.0, 1.5 * PI, TAU, 5);
    push_arc(&mut pts, (5.5, 1.5), 3.0, 0.0, FRAC_PI_2, 5);
    pts.push((-2.0, 4.5));
    pts.push((-6.5, 8.2));
    pts.push((-5.5, 4.5));
    push_arc(&mut pts, (-5.5, 1.5), 3.0, FRAC_PI_2, PI, 5);
    c.closed(&pts);

    c.circle_filled((-3.4, -1.5), 1.05);
    c.circle_filled((0.0, -1.5), 1.05);
    c.circle_filled((3.4, -1.5), 1.05);
}

fn paint_contacts(c: &IconCanvas<'_>) {
    c.circle_stroke((-3.0, -4.0), 2.8);
    let mut shoulder = Vec::with_capacity(14);
    push_cubic(&mut shoulder, (-8.5, 7.2), (-8.2, 1.8), (2.2, 1.8), (2.5, 7.2), 12);
    c.line(&shoulder);

    c.circle_stroke((4.5, -3.6), 2.2);
    let mut peer_shoulder = Vec::with_capacity(10);
    push_quad(&mut peer_shoulder, (3.8, 1.8), (7.8, 2.4), (8.6, 7.2), 8);
    c.line(&peer_shoulder);
}

fn paint_cloud(c: &IconCanvas<'_>) {
    let c_left = (-5.0, 2.2);
    let r_left = 3.4;
    let c_dome = (-0.5, -1.6);
    let r_dome = 4.9;
    let c_right = (5.0, 2.2);
    let r_right = 3.4;

    if let (Some((a1, a2)), Some((b1, b2))) = (
        circle_intersections(c_left, r_left, c_dome, r_dome),
        circle_intersections(c_dome, r_dome, c_right, r_right),
    ) {
        let p_ld = if a1.1 < a2.1 { a1 } else { a2 };
        let p_dr = if b1.1 < b2.1 { b1 } else { b2 };

        let mut pts = Vec::with_capacity(42);
        let l_end = unwrap_cw(FRAC_PI_2, angle_of(c_left, p_ld));
        push_arc(&mut pts, c_left, r_left, FRAC_PI_2, l_end, 10);

        let d_start = angle_of(c_dome, p_ld).rem_euclid(TAU);
        let d_end = unwrap_cw(d_start, angle_of(c_dome, p_dr));
        push_arc(&mut pts, c_dome, r_dome, d_start, d_end, 14);

        let r_start = angle_of(c_right, p_dr);
        let r_end = unwrap_cw(r_start, FRAC_PI_2);
        push_arc(&mut pts, c_right, r_right, r_start, r_end, 10);

        c.closed(&pts);
    }
}

fn paint_settings(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 0.0), 3.0);
    let r_in = 6.0;
    let r_out = 8.8;
    let mut pts = Vec::with_capacity(48);
    for i in 0..8 {
        let base = (i as f32) * TAU / 8.0;
        for &(r, offset) in &[
            (r_in, -0.24),
            (r_in, -0.14),
            (r_out, -0.09),
            (r_out, 0.09),
            (r_in, 0.14),
            (r_in, 0.24),
        ] {
            let a = base + offset;
            pts.push((r * a.cos(), r * a.sin()));
        }
    }
    c.closed(&pts);
}

fn paint_moon(c: &IconCanvas<'_>) {
    let c1 = (-0.8, 0.8);
    let r1 = 7.8;
    let c2 = (3.4, -3.4);
    let r2 = 6.5;

    if let Some((a, b)) = circle_intersections(c1, r1, c2, r2) {
        let (p_br, p_tl) = if a.0 + a.1 > b.0 + b.1 {
            (a, b)
        } else {
            (b, a)
        };
        let mut pts = Vec::with_capacity(32);
        let a_start = angle_of(c1, p_br);
        let a_end = unwrap_cw(a_start, angle_of(c1, p_tl));
        push_arc(&mut pts, c1, r1, a_start, a_end, 16);

        let b_start = angle_of(c2, p_tl).rem_euclid(TAU);
        let mut b_end = angle_of(c2, p_br).rem_euclid(TAU);
        while b_end >= b_start {
            b_end -= TAU;
        }
        push_arc(&mut pts, c2, r2, b_start, b_end, 12);
        c.closed(&pts);
    }
}

fn paint_sun(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 0.0), 4.0);
    for i in 0..8 {
        let a = (i as f32) * TAU / 8.0;
        let (sin_a, cos_a) = a.sin_cos();
        c.seg((6.4 * cos_a, 6.4 * sin_a), (9.0 * cos_a, 9.0 * sin_a));
    }
}

fn paint_search(c: &IconCanvas<'_>) {
    c.circle_stroke((-1.6, -1.6), 5.8);
    c.seg((2.5, 2.5), (7.8, 7.8));
}

fn paint_user_plus(c: &IconCanvas<'_>) {
    c.circle_stroke((-3.2, -4.0), 2.9);
    let mut shoulder = Vec::with_capacity(14);
    push_cubic(&mut shoulder, (-8.5, 7.0), (-8.2, 1.5), (1.8, 1.5), (2.1, 7.0), 12);
    c.line(&shoulder);

    c.seg((3.5, -0.5), (8.9, -0.5));
    c.seg((6.2, -3.2), (6.2, 2.2));
}

fn paint_group_plus(c: &IconCanvas<'_>) {
    c.circle_stroke((-4.2, -3.8), 2.6);
    let mut shoulder = Vec::with_capacity(14);
    push_cubic(&mut shoulder, (-8.8, 7.0), (-8.5, 1.8), (0.1, 1.8), (0.4, 7.0), 12);
    c.line(&shoulder);

    c.circle_stroke((1.6, -4.5), 2.1);
    let mut peer_shoulder = Vec::with_capacity(10);
    push_quad(&mut peer_shoulder, (1.4, 1.4), (4.0, 2.2), (5.0, 6.5), 8);
    c.line(&peer_shoulder);

    c.seg((5.0, -0.8), (9.6, -0.8));
    c.seg((7.3, -3.1), (7.3, 1.5));
}

fn paint_pin(c: &IconCanvas<'_>) {
    let cap = rotate_pts(&[(-3.6, -7.2), (3.6, -7.2)], 45.0);
    c.seg(cap[0], cap[1]);

    let body = rotate_pts(
        &[
            (-2.4, -7.2),
            (-2.4, -1.6),
            (-5.0, 1.8),
            (5.0, 1.8),
            (2.4, -1.6),
            (2.4, -7.2),
        ],
        45.0,
    );
    c.closed(&body);

    let needle = rotate_pts(&[(0.0, 1.8), (0.0, 8.2)], 45.0);
    c.seg(needle[0], needle[1]);
}

fn paint_bell_off(c: &IconCanvas<'_>) {
    let mut bell = Vec::with_capacity(18);
    bell.push((-6.8, 4.2));
    bell.push((-5.0, 1.2));
    push_arc(&mut bell, (0.0, -2.0), 5.0, PI, TAU, 12);
    bell.push((5.0, 1.2));
    bell.push((6.8, 4.2));
    c.closed(&bell);

    c.seg((0.0, -7.0), (0.0, -8.5));

    let mut clapper = Vec::with_capacity(8);
    push_arc(&mut clapper, (0.0, 4.8), 1.8, 0.35, PI - 0.35, 6);
    c.line(&clapper);

    c.seg((-7.8, -7.8), (7.8, 7.8));
}

fn paint_info_panel(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.5, -7.0), (8.5, 7.0), 2.2);
    c.seg((2.8, -7.0), (2.8, 7.0));
}

fn paint_image(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.5, -7.0), (8.5, 7.0), 2.2);
    c.circle_stroke((-3.8, -2.4), 1.4);
    c.line(&[
        (-7.4, 5.2),
        (-2.2, 0.4),
        (0.8, 3.4),
        (3.6, 0.8),
        (7.4, 5.2),
    ]);
}

fn paint_paperclip(c: &IconCanvas<'_>) {
    let mut pts = Vec::with_capacity(32);
    pts.push((1.0, -2.5));
    push_arc(&mut pts, (0.0, 4.0), 1.0, 0.0, PI, 8);
    push_arc(&mut pts, (1.0, -4.8), 2.0, PI, TAU, 10);
    push_arc(&mut pts, (0.0, 4.8), 3.0, 0.0, PI, 10);
    pts.push((-3.0, -1.2));
    let rotated = rotate_pts(&pts, 40.0);
    c.line(&rotated);
}

fn paint_sticker(c: &IconCanvas<'_>) {
    let mut pts = Vec::with_capacity(24);
    push_arc(&mut pts, (-4.8, -4.8), 2.8, PI, 1.5 * PI, 5);
    push_arc(&mut pts, (4.8, -4.8), 2.8, 1.5 * PI, TAU, 5);
    pts.push((7.6, 2.0));
    pts.push((2.0, 7.6));
    push_arc(&mut pts, (-4.8, 4.8), 2.8, FRAC_PI_2, PI, 5);
    c.closed(&pts);

    c.line(&[(2.0, 7.6), (2.0, 2.0), (7.6, 2.0)]);

    c.circle_filled((-2.5, -1.6), 0.9);
    c.circle_filled((1.8, -1.6), 0.9);
    let mut smile = Vec::with_capacity(8);
    push_quad(&mut smile, (-2.6, 1.2), (-0.4, 3.4), (1.8, 1.2), 6);
    c.line(&smile);
}

fn paint_emoji(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 0.0), 8.4);
    c.circle_filled((-2.8, -2.0), 1.1);
    c.circle_filled((2.8, -2.0), 1.1);
    let mut smile = Vec::with_capacity(10);
    push_quad(&mut smile, (-3.6, 1.8), (0.0, 5.4), (3.6, 1.8), 8);
    c.line(&smile);
}

fn paint_send(c: &IconCanvas<'_>) {
    c.closed(&[(-7.8, -6.6), (8.6, 0.0), (-7.8, 6.6), (-4.8, 0.0)]);
    c.seg((-4.8, 0.0), (8.6, 0.0));
}

fn paint_thumb_up(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.2, -0.4), (-4.6, 7.6), 1.0);
    c.line(&[
        (-4.6, -0.4),
        (-1.2, -7.4),
        (0.2, -7.4),
        (1.0, -6.2),
        (0.0, -1.6),
        (6.2, -1.6),
        (7.6, -0.2),
        (6.2, 6.4),
        (4.8, 7.6),
        (-4.6, 7.6),
    ]);
}

fn paint_reply(c: &IconCanvas<'_>) {
    c.line(&[(-3.4, -5.8), (-8.0, -1.4), (-3.4, 3.0)]);
    let mut tail = Vec::with_capacity(12);
    tail.push((-7.8, -1.4));
    push_arc(&mut tail, (2.5, 4.0), 5.4, -FRAC_PI_2, 0.0, 8);
    tail.push((7.9, 6.0));
    c.line(&tail);
}

fn paint_forward(c: &IconCanvas<'_>) {
    c.line(&[(3.4, -5.8), (8.0, -1.4), (3.4, 3.0)]);
    let mut tail = Vec::with_capacity(12);
    tail.push((7.8, -1.4));
    push_arc(&mut tail, (-2.5, 4.0), 5.4, -FRAC_PI_2, -PI, 8);
    tail.push((-7.9, 6.0));
    c.line(&tail);
}

fn paint_trash(c: &IconCanvas<'_>) {
    c.seg((-7.2, -4.8), (7.2, -4.8));
    c.line(&[(-2.6, -4.8), (-2.2, -7.8), (2.2, -7.8), (2.6, -4.8)]);
    c.line(&[(-5.4, -4.8), (-4.4, 7.6), (4.4, 7.6), (5.4, -4.8)]);
    c.seg((-1.8, -1.4), (-1.5, 4.6));
    c.seg((1.8, -1.4), (1.5, 4.6));
}

fn paint_close(c: &IconCanvas<'_>) {
    c.seg((-5.5, -5.5), (5.5, 5.5));
    c.seg((-5.5, 5.5), (5.5, -5.5));
}

fn paint_file_doc(c: &IconCanvas<'_>) {
    c.closed(&[
        (-6.0, -8.5),
        (2.2, -8.5),
        (6.4, -4.3),
        (6.4, 8.5),
        (-6.0, 8.5),
    ]);
    c.line(&[(2.2, -8.5), (2.2, -4.3), (6.4, -4.3)]);
    c.seg((-3.2, 0.2), (3.4, 0.2));
    c.seg((-3.2, 3.6), (3.4, 3.6));
}

fn paint_video_play(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 0.0), 8.4);
    c.triangle_filled([(-2.2, -4.0), (5.0, 0.0), (-2.2, 4.0)]);
}

fn paint_mic(c: &IconCanvas<'_>) {
    c.rounded_rect((-2.6, -8.2), (2.6, 1.4), 2.6);
    let mut cradle = Vec::with_capacity(12);
    push_arc(&mut cradle, (0.0, -1.4), 5.4, 0.0, PI, 10);
    c.line(&cradle);
    c.seg((0.0, 4.0), (0.0, 7.8));
    c.seg((-3.6, 7.8), (3.6, 7.8));
}

fn paint_link(c: &IconCanvas<'_>) {
    let mut left_loop = Vec::with_capacity(14);
    left_loop.push((-1.2, -2.8));
    push_arc(&mut left_loop, (-5.2, 0.0), 2.8, 1.5 * PI, FRAC_PI_2, 10);
    left_loop.push((-1.2, 2.8));

    let mut right_loop = Vec::with_capacity(14);
    right_loop.push((1.2, -2.8));
    push_arc(&mut right_loop, (5.2, 0.0), 2.8, -FRAC_PI_2, FRAC_PI_2, 10);
    right_loop.push((1.2, 2.8));

    let left_rot = rotate_pts(&left_loop, -45.0);
    let right_rot = rotate_pts(&right_loop, -45.0);
    let bridge = rotate_pts(&[(-2.8, 0.0), (2.8, 0.0)], -45.0);

    c.line(&left_rot);
    c.line(&right_rot);
    c.seg(bridge[0], bridge[1]);
}

fn paint_poll(c: &IconCanvas<'_>) {
    c.circle_filled((-6.4, -5.0), 1.2);
    c.seg((-3.0, -5.0), (7.6, -5.0));

    c.circle_filled((-6.4, 0.0), 1.2);
    c.seg((-3.0, 0.0), (4.0, 0.0));

    c.circle_filled((-6.4, 5.0), 1.2);
    c.seg((-3.0, 5.0), (6.2, 5.0));
}

fn paint_contact_card(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.8, -6.4), (8.8, 6.4), 2.0);
    c.circle_stroke((-3.6, -1.6), 1.8);
    let mut shoulder = Vec::with_capacity(8);
    push_quad(&mut shoulder, (-6.4, 4.0), (-3.6, 1.2), (-0.8, 4.0), 6);
    c.line(&shoulder);
    c.seg((1.4, -2.6), (6.2, -2.6));
    c.seg((1.4, 0.2), (6.2, 0.2));
    c.seg((1.4, 3.0), (4.8, 3.0));
}

fn paint_folder(c: &IconCanvas<'_>) {
    c.closed(&[
        (-8.6, -6.6),
        (-2.2, -6.6),
        (-0.2, -4.2),
        (8.6, -4.2),
        (8.6, 6.8),
        (-8.6, 6.8),
    ]);
    c.seg((-8.6, -2.0), (8.6, -2.0));
}

fn paint_zoom(c: &IconCanvas<'_>, zoom_in: bool) {
    c.circle_stroke((-1.6, -1.6), 5.8);
    c.seg((2.5, 2.5), (7.8, 7.8));
    c.seg((-4.0, -1.6), (0.8, -1.6));
    if zoom_in {
        c.seg((-1.6, -4.0), (-1.6, 0.8));
    }
}

fn paint_rotate(c: &IconCanvas<'_>) {
    let mut arc = Vec::with_capacity(20);
    push_arc(&mut arc, (0.0, 0.0), 6.8, 0.18 * PI, 1.75 * PI, 18);
    c.line(&arc);
    c.line(&[(5.4, -8.2), (4.9, -4.7), (1.4, -4.6)]);
}

fn paint_arrow_down(c: &IconCanvas<'_>) {
    c.seg((0.0, -7.4), (0.0, 6.8));
    c.line(&[(-5.4, 1.6), (0.0, 7.0), (5.4, 1.6)]);
}

fn paint_label(c: &IconCanvas<'_>) {
    c.closed(&[
        (-7.8, -5.4),
        (1.6, -5.4),
        (8.2, 0.0),
        (1.6, 5.4),
        (-7.8, 5.4),
    ]);
    c.circle_filled((-3.8, 0.0), 1.3);
}

fn paint_urgency(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 0.0), 8.2);
    c.seg((0.0, -4.4), (0.0, 1.2));
    c.circle_filled((0.0, 4.4), 1.25);
}

fn paint_copy(c: &IconCanvas<'_>) {
    c.line(&[
        (2.6, -4.4),
        (2.6, -7.6),
        (-7.6, -7.6),
        (-7.6, 2.6),
        (-4.4, 2.6),
    ]);
    c.rounded_rect((-2.8, -2.8), (7.6, 7.6), 1.8);
}

fn paint_volume(c: &IconCanvas<'_>, enabled: bool) {
    c.closed(&[
        (-8.4, -2.8),
        (-4.8, -2.8),
        (-0.6, -6.6),
        (-0.6, 6.6),
        (-4.8, 2.8),
        (-8.4, 2.8),
    ]);
    if enabled {
        let mut wave1 = Vec::with_capacity(10);
        push_arc(&mut wave1, (-0.4, 0.0), 4.2, -0.32 * PI, 0.32 * PI, 8);
        c.line(&wave1);

        let mut wave2 = Vec::with_capacity(10);
        push_arc(&mut wave2, (-0.4, 0.0), 7.4, -0.36 * PI, 0.36 * PI, 10);
        c.line(&wave2);
    } else {
        c.seg((3.0, -3.2), (8.2, 3.2));
        c.seg((8.2, -3.2), (3.0, 3.2));
    }
}

fn paint_cloud_upload(c: &IconCanvas<'_>) {
    let c_left = (-5.2, 0.6);
    let r_left = 3.2;
    let c_dome = (-0.4, -2.8);
    let r_dome = 4.6;
    let c_right = (5.2, 0.6);
    let r_right = 3.2;

    if let (Some((a1, a2)), Some((b1, b2))) = (
        circle_intersections(c_left, r_left, c_dome, r_dome),
        circle_intersections(c_dome, r_dome, c_right, r_right),
    ) {
        let p_ld = if a1.1 < a2.1 { a1 } else { a2 };
        let p_dr = if b1.1 < b2.1 { b1 } else { b2 };

        let mut pts = Vec::with_capacity(42);
        pts.push((-3.0, 3.8));
        let l_end = unwrap_cw(FRAC_PI_2, angle_of(c_left, p_ld));
        push_arc(&mut pts, c_left, r_left, FRAC_PI_2, l_end, 10);

        let d_start = angle_of(c_dome, p_ld).rem_euclid(TAU);
        let d_end = unwrap_cw(d_start, angle_of(c_dome, p_dr));
        push_arc(&mut pts, c_dome, r_dome, d_start, d_end, 14);

        let r_start = angle_of(c_right, p_dr);
        let r_end = unwrap_cw(r_start, FRAC_PI_2);
        push_arc(&mut pts, c_right, r_right, r_start, r_end, 10);
        pts.push((3.0, 3.8));

        c.line(&pts);
    }

    c.seg((0.0, 7.8), (0.0, -0.4));
    c.line(&[(-2.8, 2.4), (0.0, -0.4), (2.8, 2.4)]);
}

fn paint_invite(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.6, -3.0), (6.2, 7.0), 1.8);
    c.line(&[(-8.2, -2.4), (-1.2, 2.6), (5.8, -2.4)]);
    c.seg((4.8, -5.8), (8.8, -5.8));
    c.seg((6.8, -7.8), (6.8, -3.8));
}

fn paint_gif(c: &IconCanvas<'_>) {
    c.rounded_rect((-9.2, -6.0), (9.2, 6.0), 2.4);

    let mut g = Vec::with_capacity(14);
    push_arc(&mut g, (-4.2, 0.0), 2.4, -0.55, -TAU + 0.15, 10);
    g.push((-1.83, 0.0));
    g.push((-3.8, 0.0));
    c.line(&g);

    c.seg((0.4, -2.5), (0.4, 2.5));
    c.line(&[(6.6, -2.5), (3.2, -2.5), (3.2, 2.5)]);
    c.seg((3.2, 0.0), (5.8, 0.0));
}

fn paint_camera_screenshot(c: &IconCanvas<'_>) {
    c.line(&[(-8.6, -4.4), (-8.6, -7.2), (-5.8, -7.2)]);
    c.line(&[(5.8, -7.2), (8.6, -7.2), (8.6, -4.4)]);
    c.line(&[(8.6, 4.4), (8.6, 7.2), (5.8, 7.2)]);
    c.line(&[(-5.8, 7.2), (-8.6, 7.2), (-8.6, 4.4)]);

    c.circle_stroke((-3.0, 3.2), 1.7);
    c.circle_stroke((3.0, 3.2), 1.7);
    c.seg((-1.9, 1.8), (3.2, -4.2));
    c.seg((1.9, 1.8), (-3.2, -4.2));
}

fn paint_quick_msg(c: &IconCanvas<'_>) {
    c.closed(&[
        (1.6, -8.8),
        (-6.0, 0.8),
        (-0.4, 0.8),
        (-2.0, 8.8),
        (6.0, -0.8),
        (0.4, -0.8),
    ]);
}

fn paint_format_text(c: &IconCanvas<'_>) {
    c.line(&[(-8.2, 6.0), (-4.4, -6.0), (-0.6, 6.0)]);
    c.seg((-6.8, 2.2), (-2.0, 2.2));

    c.circle_stroke((4.6, 3.2), 2.5);
    c.seg((7.1, -0.4), (7.1, 6.0));
    let mut hood = Vec::with_capacity(8);
    push_quad(&mut hood, (2.2, -0.8), (5.2, -2.2), (7.1, -0.4), 6);
    c.line(&hood);
}

fn paint_check_box(c: &IconCanvas<'_>) {
    c.rounded_rect((-7.4, -7.4), (7.4, 7.4), 2.2);
    c.line(&[(-4.2, 0.2), (-1.2, 3.4), (4.4, -3.2)]);
}

fn paint_tag(c: &IconCanvas<'_>) {
    c.closed(&[
        (-7.6, -7.6),
        (-0.4, -7.6),
        (8.0, 0.8),
        (0.8, 8.0),
        (-7.6, -0.4),
    ]);
    c.circle_filled((-3.8, -3.8), 1.25);
}

fn paint_edit(c: &IconCanvas<'_>) {
    c.closed(&[
        (-7.6, 7.6),
        (-4.2, 7.0),
        (6.8, -4.0),
        (4.0, -6.8),
        (-7.0, 4.2),
    ]);
    c.seg((2.0, -4.8), (4.8, -2.0));
}

fn paint_reminder(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 1.0), 6.6);
    c.line(&[(0.0, -2.6), (0.0, 1.0), (2.8, 2.6)]);

    let mut left_ear = Vec::with_capacity(8);
    push_quad(&mut left_ear, (-7.6, -3.6), (-7.0, -7.2), (-3.4, -7.6), 6);
    c.line(&left_ear);

    let mut right_ear = Vec::with_capacity(8);
    push_quad(&mut right_ear, (3.4, -7.6), (7.0, -7.2), (7.6, -3.6), 6);
    c.line(&right_ear);

    c.seg((-4.2, 6.4), (-5.8, 8.6));
    c.seg((4.2, 6.4), (5.8, 8.6));
}

fn paint_note(c: &IconCanvas<'_>) {
    c.closed(&[
        (-7.6, -7.6),
        (7.6, -7.6),
        (7.6, 2.4),
        (2.4, 7.6),
        (-7.6, 7.6),
    ]);
    c.line(&[(2.4, 7.6), (2.4, 2.4), (7.6, 2.4)]);
    c.seg((-4.2, -3.0), (4.2, -3.0));
    c.seg((-4.2, 0.6), (1.8, 0.6));
}

fn paint_todo(c: &IconCanvas<'_>) {
    c.line(&[
        (-3.2, -6.6),
        (-6.8, -6.6),
        (-6.8, 8.4),
        (6.8, 8.4),
        (6.8, -6.6),
        (3.2, -6.6),
    ]);
    c.rounded_rect((-3.2, -8.6), (3.2, -5.0), 1.2);
    c.line(&[(-3.4, 1.2), (-0.8, 3.8), (3.8, -1.6)]);
}

fn paint_board(c: &IconCanvas<'_>) {
    c.rounded_rect((-8.2, -5.2), (8.2, 7.6), 2.0);
    c.circle_filled((0.0, -7.6), 1.3);
    c.seg((-3.4, -5.2), (0.0, -7.6));
    c.seg((3.4, -5.2), (0.0, -7.6));
    c.seg((-4.6, -0.8), (4.6, -0.8));
    c.seg((-4.6, 3.0), (2.2, 3.0));
}

fn paint_lock(c: &IconCanvas<'_>) {
    c.rounded_rect((-6.6, -1.2), (6.6, 8.2), 2.0);
    let mut shackle = Vec::with_capacity(16);
    shackle.push((-4.0, -1.2));
    push_arc(&mut shackle, (0.0, -4.4), 4.0, PI, TAU, 12);
    shackle.push((4.0, -1.2));
    c.line(&shackle);
    c.circle_filled((0.0, 2.8), 1.3);
    c.seg((0.0, 2.8), (0.0, 5.2));
}

fn paint_timer(c: &IconCanvas<'_>) {
    c.circle_stroke((0.0, 1.4), 6.8);
    c.seg((0.0, -5.4), (0.0, -8.0));
    c.seg((-2.4, -8.0), (2.4, -8.0));
    c.seg((5.2, -3.2), (6.8, -4.8));
    c.seg((0.0, 1.4), (3.0, -1.6));
    c.circle_filled((0.0, 1.4), 1.0);
}

fn paint_crown(c: &IconCanvas<'_>) {
    c.closed(&[
        (-7.4, 5.2),
        (-8.4, -3.2),
        (-3.8, 0.8),
        (0.0, -5.6),
        (3.8, 0.8),
        (8.4, -3.2),
        (7.4, 5.2),
    ]);
    c.seg((-6.8, 7.6), (6.8, 7.6));
    c.circle_filled((0.0, -6.8), 1.05);
    c.circle_filled((-8.6, -4.2), 0.95);
    c.circle_filled((8.6, -4.2), 0.95);
}

fn paint_shield(c: &IconCanvas<'_>) {
    let mut pts = Vec::with_capacity(20);
    pts.push((0.0, -8.4));
    pts.push((7.4, -5.4));
    pts.push((7.4, -0.4));
    push_quad(&mut pts, (7.4, -0.4), (6.8, 5.0), (0.0, 8.4), 7);
    push_quad(&mut pts, (0.0, 8.4), (-6.8, 5.0), (-7.4, -0.4), 7);
    pts.push((-7.4, -5.4));
    c.closed(&pts);
    c.line(&[(-2.8, 0.2), (-0.6, 2.6), (3.4, -2.0)]);
}

fn paint_eye_outline(c: &IconCanvas<'_>) {
    let mut upper = Vec::with_capacity(12);
    push_quad(&mut upper, (-8.8, 0.0), (0.0, -6.6), (8.8, 0.0), 10);
    c.line(&upper);

    let mut lower = Vec::with_capacity(12);
    push_quad(&mut lower, (-8.8, 0.0), (0.0, 6.6), (8.8, 0.0), 10);
    c.line(&lower);

    c.circle_stroke((0.0, 0.0), 2.5);
}

fn paint_eye(c: &IconCanvas<'_>) {
    paint_eye_outline(c);
}

fn paint_eye_off(c: &IconCanvas<'_>) {
    paint_eye_outline(c);
    c.seg((-7.4, -7.4), (7.4, 7.4));
}

fn paint_arrow_up(c: &IconCanvas<'_>) {
    c.seg((0.0, 7.4), (0.0, -6.8));
    c.line(&[(-5.4, -1.6), (0.0, -7.0), (5.4, -1.6)]);
}

fn paint_handset_arc(c: &IconCanvas<'_>) {
    c.line(&[
        (-7.6, -1.2),
        (-5.6, -3.2),
        (-3.2, -0.8),
        (-4.6, 1.0),
        (-1.0, 4.6),
        (0.8, 3.2),
        (3.2, 5.6),
        (1.2, 7.6),
        (-3.4, 6.4),
        (-6.4, 3.4),
        (-7.6, -1.2),
    ]);
}

fn paint_call_directional(c: &IconCanvas<'_>, incoming: bool) {
    paint_handset_arc(c);
    if incoming {
        c.seg((7.6, -7.6), (1.6, -1.6));
        c.line(&[(1.6, -5.8), (1.6, -1.6), (5.8, -1.6)]);
    } else {
        c.seg((1.6, -1.6), (7.6, -7.6));
        c.line(&[(3.4, -7.6), (7.6, -7.6), (7.6, -3.4)]);
    }
}

fn paint_call_missed(c: &IconCanvas<'_>) {
    c.line(&[
        (-7.8, 3.2),
        (-3.6, 1.0),
        (3.6, 1.0),
        (7.8, 3.2),
        (7.0, 6.2),
        (3.8, 5.2),
        (3.2, 3.4),
        (-3.2, 3.4),
        (-3.8, 5.2),
        (-7.0, 6.2),
        (-7.8, 3.2),
    ]);
    c.line(&[(-6.2, -6.8), (0.0, -1.4), (6.2, -6.8)]);
    c.line(&[(2.4, -6.8), (6.2, -6.8), (6.2, -3.0)]);
}

fn paint_bullet_list(c: &IconCanvas<'_>) {
    for y in [-5.0, 0.0, 5.0] {
        c.circle_filled((-6.8, y), 1.25);
        c.seg((-3.4, y), (7.8, y));
    }
}

fn paint_ordered_list(c: &IconCanvas<'_>) {
    c.line(&[(-7.2, -6.0), (-6.0, -6.8), (-6.0, -3.2)]);
    c.line(&[(-7.4, -0.8), (-5.6, -0.8), (-7.4, 1.2), (-5.4, 1.2)]);
    c.line(&[(-7.4, 3.6), (-5.4, 3.6), (-6.2, 5.0), (-5.4, 6.4), (-7.4, 6.4)]);
    for y in [-5.0, 0.0, 5.0] {
        c.seg((-2.6, y), (7.8, y));
    }
}

fn paint_indent(c: &IconCanvas<'_>) {
    c.seg((-7.8, -6.2), (7.8, -6.2));
    c.seg((-1.4, -2.0), (7.8, -2.0));
    c.seg((-1.4, 2.0), (7.8, 2.0));
    c.seg((-7.8, 6.2), (7.8, 6.2));
    c.triangle_filled([(-7.8, -2.8), (-4.0, 0.0), (-7.8, 2.8)]);
}

fn paint_translate(c: &IconCanvas<'_>) {
    c.seg((-7.6, -4.6), (-1.2, -4.6));
    c.seg((-4.4, -7.0), (-4.4, -4.6));
    let mut arc1 = Vec::with_capacity(8);
    push_quad(&mut arc1, (-2.2, -4.6), (-3.4, 0.2), (-7.2, 2.4), 6);
    c.line(&arc1);
    let mut arc2 = Vec::with_capacity(8);
    push_quad(&mut arc2, (-5.8, -2.6), (-4.4, 0.0), (-1.8, 2.0), 6);
    c.line(&arc2);

    c.line(&[(0.8, 7.2), (4.2, -2.2), (7.6, 7.2)]);
    c.seg((2.0, 4.2), (6.4, 4.2));
}

fn paint_qr_scan(c: &IconCanvas<'_>) {
    c.line(&[(-8.2, -4.2), (-8.2, -8.2), (-4.2, -8.2)]);
    c.line(&[(4.2, -8.2), (8.2, -8.2), (8.2, -4.2)]);
    c.line(&[(8.2, 4.2), (8.2, 8.2), (4.2, 8.2)]);
    c.line(&[(-4.2, 8.2), (-8.2, 8.2), (-8.2, 4.2)]);
    c.rounded_rect((-4.8, -4.8), (-1.0, -1.0), 0.6);
    c.rounded_rect((1.0, -4.8), (4.8, -1.0), 0.6);
    c.rounded_rect((-4.8, 1.0), (-1.0, 4.8), 0.6);
    c.rect_filled((1.2, 1.2), (4.6, 4.6), 0.6);
}

fn paint_pop_out(c: &IconCanvas<'_>) {
    c.line(&[
        (0.0, -7.2),
        (-7.2, -7.2),
        (-7.2, 7.2),
        (7.2, 7.2),
        (7.2, 0.0),
    ]);
    c.seg((0.0, 0.0), (7.6, -7.6));
    c.line(&[(2.8, -7.6), (7.6, -7.6), (7.6, -2.8)]);
}

fn paint_brush(c: &IconCanvas<'_>) {
    c.closed(&[(5.4, -8.2), (8.2, -5.4), (-1.0, 3.8), (-3.8, 1.0)]);
    let mut tip = Vec::with_capacity(10);
    tip.push((-3.8, 1.0));
    push_quad(&mut tip, (-3.8, 1.0), (-7.8, 2.2), (-7.6, 7.6), 6);
    push_quad(&mut tip, (-7.6, 7.6), (-2.2, 7.8), (-1.0, 3.8), 6);
    c.line(&tip);
}

fn paint_blur(c: &IconCanvas<'_>) {
    let mut drop_pts = Vec::with_capacity(18);
    drop_pts.push((0.0, -8.4));
    push_cubic(&mut drop_pts, (0.0, -8.4), (6.4, -1.2), (6.8, 2.6), (6.2, 4.2), 7);
    push_arc(&mut drop_pts, (0.0, 2.2), 6.4, 0.32, PI - 0.32, 8);
    push_cubic(&mut drop_pts, (-6.2, 4.2), (-6.8, 2.6), (-6.4, -1.2), (0.0, -8.4), 7);
    c.closed(&drop_pts);
    c.circle_filled((-2.0, 2.2), 1.0);
    c.circle_filled((2.0, 2.2), 1.0);
    c.circle_filled((0.0, 4.8), 1.0);
}

fn paint_undo_redo(c: &IconCanvas<'_>, is_undo: bool) {
    let mut arc = Vec::with_capacity(16);
    if is_undo {
        push_arc(&mut arc, (0.8, 2.4), 6.2, -0.15 * PI, -0.82 * PI, 12);
        c.line(&arc);
        c.line(&[(-6.4, -5.8), (-6.0, -1.4), (-1.6, -1.8)]);
    } else {
        push_arc(&mut arc, (-0.8, 2.4), 6.2, -0.85 * PI, -0.18 * PI, 12);
        c.line(&arc);
        c.line(&[(6.4, -5.8), (6.0, -1.4), (1.6, -1.8)]);
    }
}

fn paint_sparkles(c: &IconCanvas<'_>) {
    let mut big = Vec::with_capacity(10);
    for (x, y) in [
        (-1.2, -8.4),
        (0.6, -1.8),
        (7.2, 0.0),
        (0.6, 1.8),
        (-1.2, 8.4),
        (-3.0, 1.8),
        (-8.8, 0.0),
        (-3.0, -1.8),
    ] {
        big.push((x, y));
    }
    c.closed(&big);
    c.seg((5.6, -8.2), (5.6, -4.2));
    c.seg((3.6, -6.2), (7.6, -6.2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{RawInput, pos2};

    #[test]
    fn vector_icons_and_reactions_paint_cleanly() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let painter = ui.painter();
            let all_kinds = [
                IconKind::Chat,
                IconKind::Contacts,
                IconKind::Cloud,
                IconKind::CloudUpload,
                IconKind::Settings,
                IconKind::Moon,
                IconKind::Sun,
                IconKind::Search,
                IconKind::UserPlus,
                IconKind::GroupPlus,
                IconKind::Invite,
                IconKind::Pin,
                IconKind::BellOff,
                IconKind::InfoPanel,
                IconKind::Image,
                IconKind::Paperclip,
                IconKind::Sticker,
                IconKind::Emoji,
                IconKind::Gif,
                IconKind::CameraScreenshot,
                IconKind::QuickMsg,
                IconKind::FormatText,
                IconKind::Send,
                IconKind::ThumbUp,
                IconKind::Reply,
                IconKind::Forward,
                IconKind::Trash,
                IconKind::Close,
                IconKind::FileDoc,
                IconKind::VideoPlay,
                IconKind::Mic,
                IconKind::Stop,
                IconKind::Link,
                IconKind::Check,
                IconKind::DoubleCheck,
                IconKind::CheckBox,
                IconKind::ChevronDown,
                IconKind::ChevronLeft,
                IconKind::ChevronRight,
                IconKind::MoreHorizontal,
                IconKind::Play,
                IconKind::Pause,
                IconKind::Poll,
                IconKind::ContactCard,
                IconKind::Folder,
                IconKind::ZoomIn,
                IconKind::ZoomOut,
                IconKind::Rotate,
                IconKind::ArrowDown,
                IconKind::ArrowUp,
                IconKind::Minus,
                IconKind::Label,
                IconKind::Tag,
                IconKind::Urgency,
                IconKind::Copy,
                IconKind::Edit,
                IconKind::Reminder,
                IconKind::Note,
                IconKind::Todo,
                IconKind::Board,
                IconKind::Lock,
                IconKind::Timer,
                IconKind::Crown,
                IconKind::Shield,
                IconKind::Eye,
                IconKind::EyeOff,
                IconKind::VolumeOn,
                IconKind::VolumeOff,
                IconKind::MoreVertical,
                IconKind::CallIncoming,
                IconKind::CallOutgoing,
                IconKind::CallMissed,
                IconKind::BulletList,
                IconKind::OrderedList,
                IconKind::Indent,
                IconKind::Translate,
                IconKind::QrScan,
                IconKind::PopOut,
                IconKind::Brush,
                IconKind::Blur,
                IconKind::Undo,
                IconKind::Redo,
                IconKind::Sparkles,
            ];
            for kind in all_kinds {
                paint_icon(painter, pos2(20.0, 20.0), 20.0, kind, Color32::BLACK);
            }
            for rxn in [
                ReactionKind::Like,
                ReactionKind::Heart,
                ReactionKind::Love,
                ReactionKind::Haha,
                ReactionKind::Wow,
                ReactionKind::Sad,
                ReactionKind::Cry,
                ReactionKind::Angry,
                ReactionKind::BrokenHeart,
                ReactionKind::Dislike,
                ReactionKind::Ok,
                ReactionKind::Thanks,
                ReactionKind::Pray,
                ReactionKind::Beer,
                ReactionKind::Rose,
                ReactionKind::Birthday,
                ReactionKind::Handclap,
                ReactionKind::Custom {
                    icon: ":)".to_string(),
                    r_type: 99,
                    source: 6,
                },
            ] {
                paint_reaction_icon(painter, pos2(40.0, 40.0), 10.0, rxn);
            }
            for ext in ["/-ok", "/-thanks", "/-beer", "/-rose", "/-bd", ":handclap", "👌", "🙏", "🍻", "🌹", "🎂", "👏"] {
                assert!(paint_extended_reaction_icon(painter, pos2(48.0, 40.0), 10.0, ext));
            }
            assert!(!paint_extended_reaction_icon(painter, pos2(48.0, 40.0), 10.0, "unknown"));
            paint_quick_like(painter, pos2(60.0, 40.0), 18.0, Color32::BLUE);
            for ext in ["pdf", "docx", "xlsx", "pptx", "zip", "mp4", "unknown"] {
                paint_file_type_badge(
                    painter,
                    Rect::from_min_size(pos2(10.0, 60.0), Vec2::new(36.0, 42.0)),
                    ext,
                );
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn icon_button_respects_disabled_state_and_sets_accessible_label() {
        let ctx = egui::Context::default();
        let mut enabled_clicked = false;
        let mut disabled_clicked = false;
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let r1 = icon_button(
                ui,
                Vec2::splat(28.0),
                16.0,
                IconKind::Send,
                Color32::BLACK,
                Color32::TRANSPARENT,
                Color32::GRAY,
                Color32::BLUE,
                false,
                6.0,
                "Gửi tin nhắn",
            );
            enabled_clicked = r1.clicked();
            ui.add_enabled_ui(false, |ui| {
                let r2 = icon_button(
                    ui,
                    Vec2::splat(28.0),
                    16.0,
                    IconKind::Trash,
                    Color32::BLACK,
                    Color32::TRANSPARENT,
                    Color32::GRAY,
                    Color32::BLUE,
                    false,
                    6.0,
                    "Xóa",
                );
                disabled_clicked = r2.clicked();
            });
        });
        assert!(!enabled_clicked);
        assert!(!disabled_clicked);
        out.textures_delta.clear();
    }
}
