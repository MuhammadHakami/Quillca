//! egui overlay. Nothing covers the window by default — options live in a **right-click menu** that
//! pops up only on demand. Drag-to-move / scroll-to-resize live in `app` (winit), so the whole window
//! is draggable whenever the menu is closed.

use crate::config::Region;
use crate::window::ReplicaState;

pub enum UiAction {
    None,
    Close,
    ResetCrop,
    Switch(u32),
}

pub fn build(ctx: &egui::Context, st: &mut ReplicaState, title: &str) -> UiAction {
    let mut action = UiAction::None;

    if st.show_menu {
        let pos = egui::pos2(st.menu_pos.0, st.menu_pos.1);
        let area = egui::Area::new(egui::Id::new("quillca_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(230.0);
                    let label = if title.is_empty() { "Quillca" } else { title };
                    ui.label(egui::RichText::new(trim(label, 30)).strong());
                    ui.separator();
                    ui.add(egui::Slider::new(&mut st.opacity, 0.05..=1.0).text("opacity"));
                    ui.checkbox(&mut st.aspect_lock, "keep aspect ratio");
                    ui.checkbox(&mut st.click_through, "click-through (pass clicks beneath)")
                        .on_hover_text("Takes effect when you close this menu. To turn it back off, alt-tab to the window and press `c`.");
                    if ui.selectable_label(st.crop_mode, "crop region (drag)").clicked() {
                        st.crop_mode = !st.crop_mode;
                        st.crop_anchor = None;
                        st.show_menu = false;
                    }
                    if ui.button("reset crop").clicked() {
                        action = UiAction::ResetCrop;
                        st.show_menu = false;
                    }
                    ui.separator();

                    // Switch the mirrored source to another window (OnTopReplica-style) — a dropdown of
                    // all windows, browsers first.
                    let mut switch_to = None;
                    ui.horizontal(|ui| {
                        ui.label("mirror:");
                        let current = if title.is_empty() { "(window)" } else { title };
                        egui::ComboBox::from_id_salt("quillca_src")
                            .selected_text(trim(current, 26))
                            .width(210.0)
                            .show_ui(ui, |ui| {
                                for (id, t) in &st.menu_windows {
                                    let label = if t.is_empty() { format!("0x{id:08x}") } else { trim(t, 40) };
                                    if ui.selectable_label(false, label).clicked() {
                                        switch_to = Some(*id);
                                    }
                                }
                            });
                    });
                    if let Some(id) = switch_to {
                        action = UiAction::Switch(id);
                        st.show_menu = false;
                    }

                    ui.separator();
                    if ui.button("close window").clicked() {
                        action = UiAction::Close;
                    }
                });
            });
        // Click outside the menu dismisses it.
        if area.response.clicked_elsewhere() {
            st.show_menu = false;
        }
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
                    st.region = Region {
                        x: ax.min(cx),
                        y: ay.min(cy),
                        w: (ax - cx).abs(),
                        h: (ay - cy).abs(),
                    }
                    .sanitized();
                }
            }
            // Commit on release: apply the crop and leave crop mode (one drag = one crop).
            if resp.drag_stopped() {
                st.crop_anchor = None;
                st.crop_mode = false;
            }
            let r = st.region;
            let rect = egui::Rect::from_min_size(
                egui::pos2(
                    screen.left() + r.x * screen.width(),
                    screen.top() + r.y * screen.height(),
                ),
                egui::vec2(r.w * screen.width(), r.h * screen.height()),
            );
            // Dim everything outside the selection so the crop region reads clearly while dragging.
            let painter = ui.painter();
            let shade = egui::Color32::from_black_alpha(120);
            painter.rect_filled(
                egui::Rect::from_min_max(screen.left_top(), egui::pos2(screen.right(), rect.top())),
                0.0,
                shade,
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(screen.left(), rect.bottom()),
                    screen.right_bottom(),
                ),
                0.0,
                shade,
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(screen.left(), rect.top()),
                    egui::pos2(rect.left(), rect.bottom()),
                ),
                0.0,
                shade,
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(rect.right(), rect.top()),
                    egui::pos2(screen.right(), rect.bottom()),
                ),
                0.0,
                shade,
            );
            painter.rect_stroke(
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
