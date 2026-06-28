//! egui overlay: an auto-hiding control strip (shown on hover) and a drag-to-select crop mode.
//! Drawn on top of the GL-composited capture. Drag-to-move / scroll-to-resize live in `app` (winit).

use crate::config::Region;
use crate::window::ReplicaState;

pub enum UiAction {
    None,
    Close,
    ResetCrop,
}

pub fn build(ctx: &egui::Context, st: &mut ReplicaState, title: &str) -> UiAction {
    let mut action = UiAction::None;
    let hovered = ctx.input(|i| i.pointer.has_pointer());

    if hovered || st.crop_mode {
        egui::Area::new(egui::Id::new("quillca_ctrl"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 6.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let label = if title.is_empty() { "Quillca" } else { title };
                        ui.label(egui::RichText::new(trim(label, 28)).strong());
                        ui.separator();
                        ui.add(
                            egui::Slider::new(&mut st.opacity, 0.05..=1.0)
                                .show_value(false)
                                .text("opacity"),
                        );
                        ui.checkbox(&mut st.aspect_lock, "aspect");
                        if ui.selectable_label(st.crop_mode, "crop").clicked() {
                            st.crop_mode = !st.crop_mode;
                            st.crop_anchor = None;
                        }
                        if ui.button("⟲").on_hover_text("reset crop").clicked() {
                            action = UiAction::ResetCrop;
                        }
                        if ui.button("✕").on_hover_text("close (Esc)").clicked() {
                            action = UiAction::Close;
                        }
                    });
                });
            });
    }

    if st.crop_mode {
        crop_overlay(ctx, st);
    }
    action
}

/// Drag anywhere to define the crop rectangle (normalized to the window).
fn crop_overlay(ctx: &egui::Context, st: &mut ReplicaState) {
    let screen = ctx.viewport_rect();
    egui::Area::new(egui::Id::new("quillca_crop"))
        .fixed_pos(screen.left_top())
        .show(ctx, |ui| {
            let resp = ui.allocate_rect(screen, egui::Sense::drag());
            let norm = |p: egui::Pos2| {
                (
                    ((p.x - screen.left()) / screen.width()).clamp(0.0, 1.0),
                    ((p.y - screen.top()) / screen.height()).clamp(0.0, 1.0),
                )
            };
            if resp.drag_started() {
                st.crop_anchor = resp.interact_pointer_pos().map(norm);
            }
            if resp.dragged() {
                if let (Some((ax, ay)), Some(p)) = (st.crop_anchor, resp.interact_pointer_pos()) {
                    let (cx, cy) = norm(p);
                    // ponytail: crop is in window/screen space; if it ends up vertically inverted
                    // vs the source on some driver, flip y here (it tracks the shader's flip_y).
                    st.region = Region {
                        x: ax.min(cx),
                        y: ay.min(cy),
                        w: (ax - cx).abs(),
                        h: (ay - cy).abs(),
                    }
                    .sanitized();
                }
            }
            let r = st.region;
            let rect = egui::Rect::from_min_size(
                egui::pos2(screen.left() + r.x * screen.width(), screen.top() + r.y * screen.height()),
                egui::vec2(r.w * screen.width(), r.h * screen.height()),
            );
            ui.painter().rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(2.0, egui::Color32::from_rgb(0xC8, 0x9B, 0x6A)),
                egui::StrokeKind::Inside,
            );
        });
}

fn trim(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}
