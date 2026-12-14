use egui::{
    Color32, CornerRadius, Context, Id, LayerId, Pos2, Rect, Response, Stroke, StrokeKind, Ui,
    emath::TSTransform,
};

pub const DUR_PRESS_IN: f32 = 0.07;
pub const DUR_PRESS_OUT: f32 = 0.13;
pub const DUR_HOVER: f32 = 0.12;
pub const DUR_POPOVER: f32 = 0.15;
pub const DUR_SCENE: f32 = 0.15;
pub const DUR_MODAL: f32 = 0.18;
pub const DUR_TAB_SLIDE: f32 = 0.18;
pub const DUR_DRAWER: f32 = 0.22;
pub const DUR_RIPPLE: f32 = 0.22;

#[derive(Clone, Copy, Debug)]
struct EnterAnimState {
    key: u64,
    start_time: f64,
}

#[derive(Clone, Copy, Debug)]
struct SlideAnimState {
    from: f32,
    target: f32,
    current: f32,
    start_time: f64,
}

#[derive(Clone, Copy, Debug)]
struct RippleState {
    start_time: f64,
    origin: Pos2,
}

pub fn animations_enabled() -> bool {
    crate::theme::cached_os_animations_enabled()
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    1.0 - (1.0 - c).powi(3)
}

pub fn ease_out_quint(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    1.0 - (1.0 - c).powi(5)
}

pub fn ease_drawer(t: f32) -> f32 {
    cubic_bezier(0.32, 0.72, 0.0, 1.0, t)
}

fn sample_cubic_1d(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

fn sample_cubic_1d_deriv(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

pub fn cubic_bezier(p1x: f32, p1y: f32, p2x: f32, p2y: f32, t: f32) -> f32 {
    let x_target = t.clamp(0.0, 1.0);
    if x_target <= 0.0 {
        return 0.0;
    }
    if x_target >= 1.0 {
        return 1.0;
    }

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut u = x_target;
    for _ in 0..6 {
        let x = sample_cubic_1d(p1x, p2x, u);
        let err = x - x_target;
        if err.abs() < 1e-5 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let d = sample_cubic_1d_deriv(p1x, p2x, u);
        if d.abs() > 1e-5 {
            let next = u - err / d;
            u = if next > lo && next < hi {
                next
            } else {
                0.5 * (lo + hi)
            };
        } else {
            u = 0.5 * (lo + hi);
        }
    }
    sample_cubic_1d(p1y, p2y, u).clamp(0.0, 1.0)
}

pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    a + (b - a) * c
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Transparent-safe unmultiplied RGBA interpolation without double-premultiplication or dark fringes.
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let c = t.clamp(0.0, 1.0);
    if c <= 0.0 {
        return a;
    }
    if c >= 1.0 {
        return b;
    }
    let [ar, ag, ab, aa] = a.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = b.to_srgba_unmultiplied();
    if aa == 0 && ba == 0 {
        return Color32::TRANSPARENT;
    }
    if aa == 0 {
        return Color32::from_rgba_unmultiplied(br, bg, bb, lerp_u8(0, ba, c));
    }
    if ba == 0 {
        return Color32::from_rgba_unmultiplied(ar, ag, ab, lerp_u8(aa, 0, c));
    }
    Color32::from_rgba_unmultiplied(
        lerp_u8(ar, br, c),
        lerp_u8(ag, bg, c),
        lerp_u8(ab, bb, c),
        lerp_u8(aa, ba, c),
    )
}

pub fn scale_rect_center(rect: Rect, scale: f32) -> Rect {
    if (scale - 1.0).abs() <= 1e-4 {
        return rect;
    }
    Rect::from_center_size(rect.center(), rect.size() * scale.max(0.0))
}

pub fn bool_t(
    ctx: &Context,
    id: Id,
    target: bool,
    duration: f32,
    easing: fn(f32) -> f32,
) -> f32 {
    bool_t_with_enabled(ctx, id, target, duration, easing, animations_enabled())
}

fn bool_t_with_enabled(
    ctx: &Context,
    id: Id,
    target: bool,
    duration: f32,
    easing: fn(f32) -> f32,
    enabled: bool,
) -> f32 {
    if !enabled || duration <= 0.0 {
        return if target { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, target, duration, easing)
}

pub fn hover_t(ctx: &Context, id: Id, hovered: bool) -> f32 {
    bool_t(ctx, id.with("m_hov"), hovered, DUR_HOVER, ease_out_cubic)
}

pub fn press_t(ctx: &Context, id: Id, pressed: bool) -> f32 {
    let dur = if pressed { DUR_PRESS_IN } else { DUR_PRESS_OUT };
    bool_t(ctx, id.with("m_prs"), pressed, dur, ease_out_cubic)
}

pub fn enter_t(ctx: &Context, id: Id, trigger_key: u64, duration: f32) -> f32 {
    enter_t_with_enabled(ctx, id, trigger_key, duration, animations_enabled())
}

fn enter_t_with_enabled(
    ctx: &Context,
    id: Id,
    trigger_key: u64,
    duration: f32,
    enabled: bool,
) -> f32 {
    let now = ctx.input(|i| i.time);
    let slot_id = id.with("m_ent");
    if !enabled || duration <= 0.0 {
        ctx.data_mut(|d| {
            d.insert_temp(
                slot_id,
                EnterAnimState {
                    key: trigger_key,
                    start_time: now - f64::from(duration.max(1.0)),
                },
            );
        });
        return 1.0;
    }

    let prev = ctx.data(|d| d.get_temp::<EnterAnimState>(slot_id));
    let start_time = match prev {
        Some(st) if st.key == trigger_key => st.start_time,
        _ => {
            ctx.data_mut(|d| {
                d.insert_temp(
                    slot_id,
                    EnterAnimState {
                        key: trigger_key,
                        start_time: now,
                    },
                );
            });
            now
        }
    };

    let raw = ((now - start_time) as f32 / duration.max(0.001)).clamp(0.0, 1.0);
    if raw < 1.0 {
        ctx.request_repaint();
        ease_out_quint(raw)
    } else {
        1.0
    }
}

pub fn reset_enter(ctx: &Context, id: Id) {
    let slot_id = id.with("m_ent");
    ctx.data_mut(|d| {
        d.remove::<EnterAnimState>(slot_id);
    });
}

pub fn slide_f32(ctx: &Context, id: Id, target: f32, duration: f32) -> f32 {
    slide_f32_with_enabled(ctx, id, target, duration, animations_enabled())
}

fn slide_f32_with_enabled(
    ctx: &Context,
    id: Id,
    target: f32,
    duration: f32,
    enabled: bool,
) -> f32 {
    if !target.is_finite() {
        return 0.0;
    }
    let now = ctx.input(|i| i.time);
    let slot_id = id.with("m_sld");
    if !enabled || duration <= 0.0 {
        ctx.data_mut(|d| {
            d.insert_temp(
                slot_id,
                SlideAnimState {
                    from: target,
                    target,
                    current: target,
                    start_time: now,
                },
            );
        });
        return target;
    }

    let prev = ctx.data(|d| d.get_temp::<SlideAnimState>(slot_id));
    let mut state = match prev {
        Some(st) => st,
        None => {
            let init = SlideAnimState {
                from: target,
                target,
                current: target,
                start_time: now,
            };
            ctx.data_mut(|d| d.insert_temp(slot_id, init));
            return target;
        }
    };

    if (state.target - target).abs() > 0.5 {
        state = SlideAnimState {
            from: state.current,
            target,
            current: state.current,
            start_time: now,
        };
    }

    let raw = ((now - state.start_time) as f32 / duration.max(0.001)).clamp(0.0, 1.0);
    let eased = ease_out_quint(raw);
    let val = lerp_f32(state.from, state.target, eased);
    let settled = raw >= 1.0 || (val - state.target).abs() <= 0.25;
    state.current = if settled { state.target } else { val };
    ctx.data_mut(|d| d.insert_temp(slot_id, state));
    if !settled {
        ctx.request_repaint();
    }
    state.current
}

pub fn slide_range(
    ctx: &Context,
    id: Id,
    target_left: f32,
    target_right: f32,
    duration: f32,
) -> (f32, f32) {
    let left = slide_f32(ctx, id.with("l"), target_left, duration);
    let right = slide_f32(ctx, id.with("r"), target_right, duration);
    (left, right)
}

pub fn paint_click_ripple(
    ui: &Ui,
    resp: &Response,
    rect: Rect,
    radius: f32,
    tint: Color32,
) {
    let ctx = ui.ctx();
    let slot_id = resp.id.with("m_rip");
    if !animations_enabled() || !rect.is_positive() {
        return;
    }
    let now = ctx.input(|i| i.time);
    if resp.clicked() {
        let origin = resp.interact_pointer_pos().unwrap_or_else(|| rect.center());
        ctx.data_mut(|d| {
            d.insert_temp(slot_id, RippleState { start_time: now, origin });
        });
    }

    let Some(state) = ctx.data(|d| d.get_temp::<RippleState>(slot_id)) else {
        return;
    };
    let elapsed = (now - state.start_time) as f32;
    if elapsed < 0.0 || elapsed >= DUR_RIPPLE {
        ctx.data_mut(|d| d.remove::<RippleState>(slot_id));
        return;
    }

    let t = (elapsed / DUR_RIPPLE).clamp(0.0, 1.0);
    let eased = ease_out_cubic(t);
    let alpha = (1.0 - t) * (1.0 - t) * 0.22;
    let wash = tint.gamma_multiply(alpha);
    let rim = tint.gamma_multiply(alpha * 1.4);

    if ui.is_rect_visible(rect) {
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect.expand(1.5)));
        let min_dim = rect.width().min(rect.height());
        if radius >= min_dim * 0.48 {
            let max_r = min_dim * 0.50;
            let cur_r = lerp_f32(min_dim * 0.24, max_r, eased);
            painter.circle_filled(rect.center(), cur_r, wash);
            painter.circle_stroke(rect.center(), cur_r, Stroke::new(1.0, rim));
        } else {
            let _ = state.origin;
            let r = radius.clamp(0.0, 255.0);
            let cur_rect = scale_rect_center(rect, lerp_f32(0.86, 1.0, eased));
            painter.rect(
                cur_rect,
                CornerRadius::from(r),
                wash,
                Stroke::new(1.0, rim),
                StrokeKind::Inside,
            );
        }
    }

    ctx.request_repaint();
}

pub fn paint_press_feedback(ui: &Ui, resp: &Response, radius: f32, dark_surface: bool) {
    if !ui.is_rect_visible(resp.rect) {
        return;
    }
    let ctx = ui.ctx();
    let hov = hover_t(ctx, resp.id, resp.hovered());
    let prs = press_t(ctx, resp.id, resp.is_pointer_button_down_on());
    let r = radius.clamp(0.0, 255.0);
    let overlay_base = if dark_surface {
        Color32::WHITE
    } else {
        Color32::BLACK
    };

    if hov > 0.005 {
        let hover_wash = if dark_surface {
            Color32::WHITE.gamma_multiply(hov * 0.05)
        } else {
            Color32::BLACK.gamma_multiply(hov * 0.035)
        };
        ui.painter()
            .rect_filled(resp.rect, CornerRadius::from(r), hover_wash);
    }

    if prs > 0.005 {
        let press_rect = scale_rect_center(resp.rect, 1.0 - prs * 0.025);
        ui.painter().rect(
            press_rect,
            CornerRadius::from(r),
            overlay_base.gamma_multiply(prs * 0.14),
            Stroke::new(1.0, overlay_base.gamma_multiply(prs * 0.22)),
            StrokeKind::Inside,
        );
    }

    paint_click_ripple(
        ui,
        resp,
        resp.rect,
        r,
        if dark_surface {
            Color32::WHITE
        } else {
            Color32::from_rgb(0x00, 0x68, 0xFF)
        },
    );
}

pub fn apply_layer_enter_transform(
    ctx: &Context,
    layer_id: LayerId,
    rect: Rect,
    t: f32,
    y_slide_px: f32,
    min_scale: f32,
) {
    if t >= 0.999 || !animations_enabled() || !rect.is_positive() {
        return;
    }
    let clamped = t.clamp(0.0, 1.0);
    let scale = lerp_f32(min_scale, 1.0, clamped);
    let dy = (1.0 - clamped) * y_slide_px;
    let center = rect.center();
    let offset = egui::vec2(0.0, dy);
    let transform = TSTransform::from_translation(center.to_vec2() + offset)
        * TSTransform::from_scaling(scale)
        * TSTransform::from_translation(-center.to_vec2());
    ctx.transform_layer_shapes_after_rounding(layer_id, transform);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_curves_hit_endpoints_and_remain_monotonic() {
        for curve in [ease_out_cubic as fn(f32) -> f32, ease_out_quint, ease_drawer] {
            assert!((curve(0.0) - 0.0).abs() < 1e-5);
            assert!((curve(-0.5) - 0.0).abs() < 1e-5);
            assert!((curve(1.0) - 1.0).abs() < 1e-5);
            assert!((curve(1.5) - 1.0).abs() < 1e-5);

            let mut prev = 0.0;
            for step in 1..=20 {
                let x = step as f32 / 20.0;
                let y = curve(x);
                assert!(y >= prev - 1e-5, "curve not monotonic at {x}: {y} < {prev}");
                assert!((0.0..=1.0).contains(&y), "curve out of bounds at {x}: {y}");
                prev = y;
            }
        }
        assert!(ease_out_cubic(0.5) > 0.75);
        assert!(ease_out_quint(0.5) > 0.9);
        assert!(ease_drawer(0.3) > 0.5);
    }

    #[test]
    fn lerp_color_avoids_dark_edge_fringes_when_one_side_transparent() {
        let mid = lerp_color(
            Color32::TRANSPARENT,
            Color32::from_rgba_unmultiplied(240, 244, 250, 200),
            0.5,
        );
        let [mr, mg, mb, ma] = mid.to_srgba_unmultiplied();
        assert_eq!(ma, 100);
        assert!(mr.abs_diff(240) <= 2 && mg.abs_diff(244) <= 2 && mb.abs_diff(250) <= 2);

        let rev = lerp_color(
            Color32::from_rgba_unmultiplied(100, 150, 255, 200),
            Color32::TRANSPARENT,
            0.25,
        );
        let [rr, rg, rb, ra] = rev.to_srgba_unmultiplied();
        assert_eq!(ra, 150);
        assert!(rr.abs_diff(100) <= 2 && rg.abs_diff(150) <= 2 && rb.abs_diff(255) <= 2);
    }

    #[test]
    fn scale_rect_center_preserves_midpoint() {
        let r = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(100.0, 40.0));
        let scaled = scale_rect_center(r, 0.9);
        assert!((scaled.center().x - r.center().x).abs() < 1e-4);
        assert!((scaled.center().y - r.center().y).abs() < 1e-4);
        assert!((scaled.width() - 90.0).abs() < 1e-4);
        assert!((scaled.height() - 36.0).abs() < 1e-4);
    }

    #[test]
    fn enter_and_reset_enter_start_at_zero_and_settle_at_one() {
        let ctx = Context::default();
        let id = Id::unique("test_enter_anim");

        let ri = egui::RawInput {
            time: Some(10.0),
            ..Default::default()
        };
        ctx.begin_pass(ri);
        let t0 = enter_t_with_enabled(&ctx, id, 1, 0.2, true);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        assert!((t0 - 0.0).abs() < 1e-5, "first frame must start at 0, got {t0}");

        let ri2 = egui::RawInput {
            time: Some(10.1),
            ..Default::default()
        };
        ctx.begin_pass(ri2);
        let t_mid = enter_t_with_enabled(&ctx, id, 1, 0.2, true);
        let mut out2 = ctx.end_pass();
        out2.textures_delta.clear();
        assert!(t_mid > 0.0 && t_mid < 1.0, "midpoint should progress cleanly, got {t_mid}");

        let ri3 = egui::RawInput {
            time: Some(10.3),
            ..Default::default()
        };
        ctx.begin_pass(ri3);
        let t_done = enter_t_with_enabled(&ctx, id, 1, 0.2, true);
        let mut out3 = ctx.end_pass();
        out3.textures_delta.clear();
        assert!((t_done - 1.0).abs() < 1e-5);

        reset_enter(&ctx, id);
        let ri4 = egui::RawInput {
            time: Some(10.4),
            ..Default::default()
        };
        ctx.begin_pass(ri4);
        let t_replayed = enter_t_with_enabled(&ctx, id, 1, 0.2, true);
        let mut out4 = ctx.end_pass();
        out4.textures_delta.clear();
        assert!((t_replayed - 0.0).abs() < 1e-5, "reset_enter must restart at 0, got {t_replayed}");
    }

    #[test]
    fn slide_f32_interpolates_and_retargets_interruptibly() {
        let ctx = Context::default();
        let id = Id::unique("test_slide_anim");

        let ri = egui::RawInput {
            time: Some(1.0),
            ..Default::default()
        };
        ctx.begin_pass(ri);
        let v0 = slide_f32_with_enabled(&ctx, id, 100.0, 0.2, true);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        assert!((v0 - 100.0).abs() < 1e-4);

        let ri2 = egui::RawInput {
            time: Some(1.05),
            ..Default::default()
        };
        ctx.begin_pass(ri2);
        let v_start = slide_f32_with_enabled(&ctx, id, 200.0, 0.2, true);
        let mut out2 = ctx.end_pass();
        out2.textures_delta.clear();
        assert!((v_start - 100.0).abs() < 1e-4);

        let ri3 = egui::RawInput {
            time: Some(1.10),
            ..Default::default()
        };
        ctx.begin_pass(ri3);
        let v_mid = slide_f32_with_enabled(&ctx, id, 200.0, 0.2, true);
        let mut out3 = ctx.end_pass();
        out3.textures_delta.clear();
        assert!(v_mid > 150.0 && v_mid < 200.0, "expected mid-slide >150, got {v_mid}");

        let ri4 = egui::RawInput {
            time: Some(1.12),
            ..Default::default()
        };
        ctx.begin_pass(ri4);
        let v_retarget = slide_f32_with_enabled(&ctx, id, 50.0, 0.2, true);
        let mut out4 = ctx.end_pass();
        out4.textures_delta.clear();
        assert!((v_retarget - v_mid).abs() < 1e-3, "retarget must start from current position");

        let ri5 = egui::RawInput {
            time: Some(1.50),
            ..Default::default()
        };
        ctx.begin_pass(ri5);
        let v_done = slide_f32_with_enabled(&ctx, id, 50.0, 0.2, true);
        let mut out5 = ctx.end_pass();
        out5.textures_delta.clear();
        assert!((v_done - 50.0).abs() < 1e-4);
    }
}
